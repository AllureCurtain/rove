use super::*;
use crate::ModelToolSchema;
use serde_json::Value;

fn schema(parameters: Value) -> ModelToolSchema {
    ModelToolSchema {
        name: "inspect".to_string(),
        description: "Inspect the workspace".to_string(),
        parameters,
    }
}

#[test]
fn accepts_the_executable_schema_subset() {
    schema(serde_json::json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": 200},
            "options": {
                "type": "object",
                "properties": {
                    "depth": {"type": "integer", "minimum": 0, "maximum": 8},
                    "mode": {"type": "string", "enum": ["fast", "full"], "default": "fast"},
                    "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 8}
                },
                "required": ["mode"],
                "additionalProperties": false
            }
        },
        "required": ["path"],
        "additionalProperties": false
    }))
    .validate()
    .unwrap();
}

#[test]
fn accepts_the_published_dialect_annotation_and_still_rejects_unknown_keywords() {
    // The exact declaration the official filesystem MCP server publishes on
    // every tool, at the root and on a nested node.
    schema(serde_json::json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "path": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "string"
            }
        },
        "required": ["path"],
        "additionalProperties": false
    }))
    .validate()
    .unwrap();

    // Accepting the dialect declaration must not open the allowlist: other
    // unenforceable keywords stay refused, including `$`-prefixed ones.
    for keyword in [
        "$id",
        "$dynamicRef",
        "unevaluatedProperties",
        "patternProperties",
    ] {
        let mut parameters = serde_json::json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {}
        });
        parameters[keyword] = serde_json::json!("x");
        let rejected = schema(parameters).validate().unwrap_err();
        assert!(
            matches!(
                rejected,
                ToolSchemaValidationError::UnsupportedKeyword { keyword: ref found, .. }
                    if found == keyword
            ),
            "{keyword} must stay unsupported, got {rejected:?}"
        );
    }
}

#[test]
fn bounds_the_dialect_annotation_value() {
    for (label, dialect) in [
        ("object", serde_json::json!({"nested": {"deep": "payload"}})),
        (
            "array",
            serde_json::json!(["http://json-schema.org/draft-07/schema#"]),
        ),
        ("number", serde_json::json!(7)),
        ("empty", serde_json::json!("")),
        ("oversized", serde_json::json!("x".repeat(512 + 1))),
    ] {
        let rejected = schema(serde_json::json!({
            "$schema": dialect,
            "type": "object",
            "properties": {}
        }))
        .validate()
        .unwrap_err();
        assert!(
            matches!(
                rejected,
                ToolSchemaValidationError::InvalidKeyword {
                    keyword: "$schema",
                    ..
                }
            ),
            "an {label} dialect declaration must be refused, got {rejected:?}"
        );
    }
}

#[test]
fn rejects_unsupported_or_unenforceable_schema_shapes() {
    for parameters in [
        serde_json::json!({"type":"object", "oneOf": []}),
        serde_json::json!({"type":"object", "required": [7]}),
        serde_json::json!({"type":"object", "properties": {"x": {"pattern": "["}}}),
    ] {
        assert!(schema(parameters).validate().is_err());
    }
}

#[test]
fn enforces_depth_size_and_catalog_limits() {
    let mut nested = serde_json::json!({"type": "string"});
    for _ in 0..MAX_TOOL_SCHEMA_DEPTH {
        nested = serde_json::json!({
            "type": "object",
            "properties": {"next": nested}
        });
    }
    assert!(matches!(
        schema(nested).validate(),
        Err(ToolSchemaValidationError::SchemaTooDeep { .. })
    ));

    let mut oversized = schema(serde_json::json!({
        "type": "object",
        "properties": {}
    }));
    oversized.description = "x".repeat(MAX_TOOL_DESCRIPTION_BYTES + 1);
    assert!(matches!(
        oversized.validate(),
        Err(ToolSchemaValidationError::DescriptionTooLarge { .. })
    ));

    let tools = (0..=MAX_MODEL_TOOLS)
        .map(|index| ModelToolSchema {
            name: format!("tool_{index}"),
            description: String::new(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        validate_model_tools(&tools),
        Err(ToolSchemaValidationError::TooManyTools {
            max: MAX_MODEL_TOOLS
        })
    );
}

#[test]
fn rejects_duplicate_or_nonportable_tool_names() {
    let first = schema(serde_json::json!({"type": "object", "properties": {}}));
    let duplicate = first.clone();
    assert!(matches!(
        validate_model_tools(&[first, duplicate]),
        Err(ToolSchemaValidationError::DuplicateName { .. })
    ));

    let mut invalid = schema(serde_json::json!({"type": "object", "properties": {}}));
    invalid.name = "mcp tool".to_string();
    assert!(matches!(
        invalid.validate(),
        Err(ToolSchemaValidationError::InvalidName { .. })
    ));
}

#[test]
fn composition_nullable_and_exclusive_branches_are_enforced() {
    let tool = schema(serde_json::json!({
        "type":"object",
        "properties": {
            "nullable": {"anyOf":[{"type":"string","pattern":"^[a-z]+$"},{"type":"null"}]},
            "choice": {"oneOf":[{"type":"number"},{"type":"integer"}]},
            "tag": {"const":"resource"},
            "typed": {"type":["string","null"]}
        },
        "required":["nullable","choice","tag"], "additionalProperties":false
    }));
    tool.validate().unwrap();
    for value in [
        serde_json::json!({"nullable":null,"choice":1.5,"tag":"resource"}),
        serde_json::json!({"nullable":"ok","choice":1.5,"tag":"resource","typed":null}),
    ] {
        validate_tool_value(&tool.parameters, &value).unwrap();
    }
    for value in [
        serde_json::json!({"nullable":false,"choice":1.5,"tag":"resource"}),
        serde_json::json!({"nullable":"123","choice":1.5,"tag":"resource"}),
        serde_json::json!({"nullable":null,"choice":1,"tag":"resource"}),
        serde_json::json!({"nullable":null,"choice":"1","tag":"resource"}),
        serde_json::json!({"nullable":null,"choice":1.5,"tag":"other"}),
        serde_json::json!({"nullable":null,"choice":1.5,"tag":"resource","typed":1}),
    ] {
        assert!(
            validate_tool_value(&tool.parameters, &value).is_err(),
            "{value}"
        );
    }
}

#[test]
fn local_references_resolve_escaped_pointers_and_obey_dialect_siblings() {
    for (dialect, constrained) in [
        ("http://json-schema.org/draft-07/schema#", false),
        ("https://json-schema.org/draft/2019-09/schema", true),
        ("https://json-schema.org/draft/2020-12/schema", true),
    ] {
        let tool = schema(serde_json::json!({
            "$schema":dialect,"type":"object",
            "$defs":{"a/b~c ü":{"type":"string"}},
            "properties":{"x":{"$ref":"#/$defs/a~1b~0c%20%C3%BC","minLength":3}},
            "required":["x"]
        }));
        tool.validate().unwrap();
        validate_tool_value(&tool.parameters, &serde_json::json!({"x":"long"})).unwrap();
        assert!(validate_tool_value(&tool.parameters, &serde_json::json!({"x":3})).is_err());
        assert_eq!(
            validate_tool_value(&tool.parameters, &serde_json::json!({"x":"a"})).is_err(),
            constrained
        );
    }
}

#[test]
fn reference_authority_cycles_and_hidden_payload_targets_are_rejected() {
    for reference in [
        "https://example.com/schema",
        "file:///tmp/schema.json",
        "other.json",
        "#anchor",
        "#/$defs/missing",
        "#/%GG",
        "#/%FF",
        "#/$defs/bad~2",
        "#/default",
        "#/properties",
        "#",
    ] {
        let tool = schema(
            serde_json::json!({"type":"object", "default":{"type":"string"}, "properties":{"x":{"$ref":reference}}}),
        );
        assert!(tool.validate().is_err(), "{reference}");
        assert!(
            validate_tool_value(&tool.parameters, &serde_json::json!({"x":"anything"})).is_err()
        );
    }
    let cyclic = schema(
        serde_json::json!({"type":"object","$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}}}),
    );
    assert!(cyclic.validate().is_err());
}

#[test]
fn combinatorial_reference_expansion_is_bounded() {
    let mut defs = serde_json::Map::new();
    defs.insert("leaf".to_string(), serde_json::json!({"type":"string"}));
    let mut previous = "leaf".to_string();
    for i in 0..10 {
        let name = format!("n{i}");
        let target = format!("#/$defs/{previous}");
        defs.insert(
            name.clone(),
            serde_json::json!({"anyOf":[{"$ref":target},{"$ref":target}]}),
        );
        previous = name;
    }
    let tool = schema(
        serde_json::json!({"type":"object","$defs":defs,"properties":{"x":{"$ref":format!("#/$defs/{previous}")}}}),
    );
    assert!(tool.validate().is_err());
}

#[test]
fn ecma_patterns_are_enforced_without_backtracking_extensions() {
    for (pattern, valid, invalid) in [
        (r"^\d+$", "0123", "١٢٣"),
        (r"^\w+$", "hello_1", "中文"),
        (r"^a.b$", "axb", "a\u{2028}b"),
        ("[a-z]+", "---abc---", "123"),
    ] {
        let tool = schema(
            serde_json::json!({"type":"object","properties":{"x":{"type":"string","pattern":pattern}}}),
        );
        tool.validate().unwrap();
        validate_tool_value(&tool.parameters, &serde_json::json!({"x":valid})).unwrap();
        assert!(
            validate_tool_value(&tool.parameters, &serde_json::json!({"x":invalid})).is_err(),
            "{pattern}"
        );
    }
    for pattern in [r"(a)\1", "(?=a)a", "[", "a{999999999}"] {
        assert!(
            schema(serde_json::json!({"type":"object","properties":{"x":{"pattern":pattern}}}))
                .validate()
                .is_err(),
            "{pattern}"
        );
    }
}

#[test]
fn implicit_types_boolean_schemas_and_schema_valued_properties_work() {
    let tool = schema(
        serde_json::json!({"type":"object", "allOf":[{"required":["x"]}], "properties":{"x":{"allOf":[{"minLength":2},{"type":"string"}]},"forbidden":false}, "additionalProperties":{"type":"integer"}}),
    );
    tool.validate().unwrap();
    validate_tool_value(&tool.parameters, &serde_json::json!({"x":"ok","extra":2.0})).unwrap();
    for value in [
        serde_json::json!({}),
        serde_json::json!({"x":"a"}),
        serde_json::json!({"x":22}),
        serde_json::json!({"x":"ok","forbidden":null}),
        serde_json::json!({"x":"ok","extra":"2"}),
    ] {
        assert!(
            validate_tool_value(&tool.parameters, &value).is_err(),
            "{value}"
        );
    }
}

#[test]
fn unknown_dialects_and_assertions_fail_closed() {
    for dialect in [
        "https://attacker.example/schema",
        "http://json-schema.org/draft-04/schema#",
    ] {
        assert!(
            schema(serde_json::json!({"type":"object","$schema":dialect}))
                .validate()
                .is_err()
        );
    }
    assert!(schema(serde_json::json!({"type":"object","properties":{"x":{"$schema":"http://json-schema.org/draft-07/schema#"}}})).validate().is_err());
    assert!(
        schema(serde_json::json!({"type":"object","properties":{"x":{"format":"uri"}}}))
            .validate()
            .is_err()
    );
}

#[test]
fn instance_evaluation_budget_and_safe_diagnostics_are_enforced() {
    let tool = schema(serde_json::json!({"type":"object","properties":{"x":{"pattern":"^ok$"}}}));
    let secret = "private-instance-marker";
    let error =
        validate_tool_value(&tool.parameters, &serde_json::json!({"x":secret})).unwrap_err();
    assert!(!error.reason.contains(secret));
    assert!(error.reason.contains("x") && error.reason.contains("pattern"));
    let value = serde_json::json!({"x":"x".repeat(crate::MAX_TOOL_ARGUMENT_BYTES)});
    assert!(
        validate_tool_value(&tool.parameters, &value)
            .unwrap_err()
            .reason
            .contains("budget")
    );
}

#[test]
fn branch_error_trees_are_bounded_before_materialization() {
    let tool = schema(
        serde_json::json!({"type":"object","properties":{"x":{"anyOf":(0..128).map(|_| serde_json::json!({"items":{"type":"boolean"}})).collect::<Vec<_>>()}}}),
    );
    tool.validate().unwrap();
    let value = serde_json::json!({"x":vec![0;32_000]});
    assert!(
        validate_tool_value(&tool.parameters, &value)
            .unwrap_err()
            .reason
            .contains("budget")
    );
    let value = serde_json::json!({"x":vec![0;64]});
    assert!(
        validate_tool_value(&tool.parameters, &value)
            .unwrap_err()
            .reason
            .contains("detailed diagnostics")
    );
}

#[test]
fn patterns_with_different_native_semantics_are_rejected() {
    for pattern in [
        r"\-",
        r"^\bé$",
        r"^\Bé$",
        r"\b中文\b",
        "(?i)a",
        "(?u)a",
        "(?P<x>a)",
        r"\Afoo",
        r"\z",
        r"\p{Greek}",
        r"\p{letter}",
        r"\p{alpha}",
        r"\x{41}",
        "a++",
        "a**",
        "[[:alpha:]]",
        "[a[b]]",
    ] {
        let tool =
            schema(serde_json::json!({"type":"object","properties":{"x":{"pattern":pattern}}}));
        assert!(tool.validate().is_err(), "{pattern}");
        assert!(validate_tool_value(&tool.parameters, &serde_json::json!({"x":"é"})).is_err());
    }
    for pattern in [
        r"^(?:[a-z]+|\d+)$",
        r"^[\w.-]+$",
        r"^\u4e2d\x41$",
        r"^\[x\]$",
        r"^\\b$",
    ] {
        schema(serde_json::json!({"type":"object","properties":{"x":{"pattern":pattern}}}))
            .validate()
            .unwrap();
    }
}
