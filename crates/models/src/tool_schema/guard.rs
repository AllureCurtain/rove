//! Resource and authority limits applied before compiling an untrusted schema.

use std::collections::{BTreeMap, BTreeSet};

use jsonschema::Draft;
use serde_json::Value;

use super::{
    MAX_TOOL_DESCRIPTION_BYTES, MAX_TOOL_SCHEMA_BYTES, MAX_TOOL_SCHEMA_DEPTH,
    MAX_TOOL_SCHEMA_ENUM_VALUES, MAX_TOOL_SCHEMA_NODES, MAX_TOOL_SCHEMA_PROPERTIES,
    MAX_TOOL_SCHEMA_PROPERTY_NAME_BYTES, MAX_TOOL_SCHEMA_REQUIRED_FIELDS,
    ToolSchemaValidationError,
};

// Unknown assertions must never be silently ignored by the evaluator. IDs,
// anchors, external references and dynamic/recursive scope remain unsupported.
const KEYWORDS: &[&str] = &[
    "$schema",
    "$ref",
    "$defs",
    "definitions",
    "type",
    "title",
    "description",
    "default",
    "examples",
    "enum",
    "const",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minProperties",
    "maxProperties",
    "pattern",
    "allOf",
    "anyOf",
    "oneOf",
];
const MAX_PATTERN_BYTES: usize = 2_048;
const MAX_PATTERNS: usize = 32;
const MAX_BOUND: u64 = 1_048_576;

pub(super) struct Shape {
    pub draft: Draft,
    pub expanded_nodes: usize,
}

#[derive(Default)]
struct Budget {
    nodes: usize,
    properties: usize,
    required: usize,
    enum_values: usize,
    patterns: usize,
}

pub(super) fn validate(name: &str, schema: &Value) -> Result<Shape, ToolSchemaValidationError> {
    if serde_json::to_vec(schema).map_or(true, |bytes| bytes.len() > MAX_TOOL_SCHEMA_BYTES) {
        return Err(ToolSchemaValidationError::SchemaTooLarge {
            name: name.to_string(),
            max: MAX_TOOL_SCHEMA_BYTES,
        });
    }
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(ToolSchemaValidationError::RootMustBeObject {
            name: name.to_string(),
        });
    }
    let draft = dialect(name, schema, "parameters")?.unwrap_or(Draft::Draft202012);
    let mut walker = Walker {
        name,
        draft,
        budget: Budget::default(),
        nodes: BTreeMap::new(),
    };
    walker.walk(schema, "", 1)?;
    let nodes = walker.nodes;
    let mut costs = BTreeMap::new();
    // Inspect even unused definitions: a future reference must not activate a
    // cycle or expansion bomb that registration reported as valid.
    for pointer in nodes.keys() {
        expansion_cost(name, pointer, &nodes, &mut BTreeSet::new(), &mut costs, 1)?;
    }
    Ok(Shape {
        draft,
        expanded_nodes: costs[""],
    })
}

struct Node {
    children: Vec<String>,
    reference: Option<String>,
}

struct Walker<'a> {
    name: &'a str,
    draft: Draft,
    budget: Budget,
    nodes: BTreeMap<String, Node>,
}

impl Walker<'_> {
    fn walk(
        &mut self,
        schema: &Value,
        pointer: &str,
        depth: usize,
    ) -> Result<(), ToolSchemaValidationError> {
        let name = self.name;
        let draft = self.draft;
        let path = format!("parameters{pointer}");
        if depth > MAX_TOOL_SCHEMA_DEPTH {
            return Err(ToolSchemaValidationError::SchemaTooDeep {
                name: name.to_string(),
                path,
                max: MAX_TOOL_SCHEMA_DEPTH,
            });
        }
        self.budget.nodes += 1;
        if self.budget.nodes > MAX_TOOL_SCHEMA_NODES {
            return Err(ToolSchemaValidationError::TooManySchemaNodes {
                name: name.to_string(),
                max: MAX_TOOL_SCHEMA_NODES,
            });
        }
        let mut node = Node {
            children: Vec::new(),
            reference: None,
        };
        if schema.is_boolean() {
            self.nodes.insert(pointer.to_string(), node);
            return Ok(());
        }
        let object = schema.as_object().ok_or_else(|| {
            ToolSchemaValidationError::SchemaNodeMustBeObject {
                name: name.to_string(),
                path: path.clone(),
            }
        })?;
        for keyword in object.keys() {
            if !KEYWORDS.contains(&keyword.as_str()) {
                return Err(ToolSchemaValidationError::UnsupportedKeyword {
                    name: name.to_string(),
                    path: path.clone(),
                    keyword: keyword.clone(),
                });
            }
        }
        if dialect(name, schema, &path)?.is_some_and(|nested| nested != draft) {
            return super::schema::invalid_keyword(
                name,
                &path,
                "$schema",
                "nested dialect changes are unsupported",
            );
        }
        for keyword in ["description", "title"] {
            if let Some(value) = object.get(keyword)
                && !value
                    .as_str()
                    .is_some_and(|s| s.len() <= MAX_TOOL_DESCRIPTION_BYTES)
            {
                return super::schema::invalid_keyword(
                    name,
                    &path,
                    keyword,
                    "must be a bounded string",
                );
            }
        }
        if let Some(reference) = object.get("$ref") {
            let Some(reference) = reference.as_str() else {
                return super::schema::invalid_keyword(
                    name,
                    &path,
                    "$ref",
                    "must be a local JSON Pointer string",
                );
            };
            node.reference = Some(local_pointer(name, &path, reference)?);
        }
        if let Some(pattern) = object.get("pattern") {
            self.budget.patterns += 1;
            if self.budget.patterns > MAX_PATTERNS
                || !pattern.as_str().is_some_and(|s| {
                    s.len() <= MAX_PATTERN_BYTES && super::pattern::is_supported(s)
                })
            {
                return super::schema::invalid_keyword(
                    name,
                    &path,
                    "pattern",
                    "unsupported pattern syntax or pattern count/size limit exceeded",
                );
            }
        }
        for keyword in ["required", "enum"] {
            if let Some(value) = object.get(keyword) {
                let Some(values) = value.as_array() else {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "must be an array",
                    );
                };
                let (total, max) = if keyword == "required" {
                    (&mut self.budget.required, MAX_TOOL_SCHEMA_REQUIRED_FIELDS)
                } else {
                    (&mut self.budget.enum_values, MAX_TOOL_SCHEMA_ENUM_VALUES)
                };
                *total += values.len();
                if *total > max {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "exceeds the catalog limit",
                    );
                }
                if keyword == "required"
                    && values.iter().any(|v| {
                        !v.as_str()
                            .is_some_and(|s| s.len() <= MAX_TOOL_SCHEMA_PROPERTY_NAME_BYTES)
                    })
                {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "must contain bounded property names",
                    );
                }
            }
        }
        for (minimum, maximum) in [
            ("minLength", "maxLength"),
            ("minItems", "maxItems"),
            ("minProperties", "maxProperties"),
        ] {
            for keyword in [minimum, maximum] {
                if let Some(value) = object.get(keyword)
                    && !value.as_u64().is_some_and(|bound| bound <= MAX_BOUND)
                {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "must be a bounded non-negative integer",
                    );
                }
            }
            if object
                .get(minimum)
                .and_then(Value::as_u64)
                .zip(object.get(maximum).and_then(Value::as_u64))
                .is_some_and(|(min, max)| min > max)
            {
                return super::schema::invalid_keyword(
                    name,
                    &path,
                    minimum,
                    "must not exceed the maximum",
                );
            }
        }
        for keyword in ["properties", "$defs", "definitions"] {
            if let Some(value) = object.get(keyword) {
                let Some(children) = value.as_object() else {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "must be an object",
                    );
                };
                self.budget.properties += children.len();
                if self.budget.properties > MAX_TOOL_SCHEMA_PROPERTIES {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "exceeds the catalog property limit",
                    );
                }
                for (key, child) in children {
                    if key.len() > MAX_TOOL_SCHEMA_PROPERTY_NAME_BYTES {
                        return super::schema::invalid_keyword(
                            name,
                            &path,
                            keyword,
                            "contains an oversized property name",
                        );
                    }
                    let child_pointer = format!("{pointer}/{keyword}/{}", escape(key));
                    self.walk(child, &child_pointer, depth + 1)?;
                    if keyword == "properties" {
                        node.children.push(child_pointer);
                    }
                }
            }
        }
        for keyword in ["items", "additionalProperties"] {
            if let Some(child) = object.get(keyword) {
                let child_pointer = format!("{pointer}/{keyword}");
                self.walk(child, &child_pointer, depth + 1)?;
                node.children.push(child_pointer);
            }
        }
        for keyword in ["anyOf", "oneOf", "allOf"] {
            if let Some(value) = object.get(keyword) {
                let Some(children) = value.as_array().filter(|v| !v.is_empty()) else {
                    return super::schema::invalid_keyword(
                        name,
                        &path,
                        keyword,
                        "must be a non-empty array of schemas",
                    );
                };
                for (index, child) in children.iter().enumerate() {
                    let child_pointer = format!("{pointer}/{keyword}/{index}");
                    self.walk(child, &child_pointer, depth + 1)?;
                    node.children.push(child_pointer);
                }
            }
        }
        self.nodes.insert(pointer.to_string(), node);
        Ok(())
    }
}

fn dialect(
    name: &str,
    schema: &Value,
    path: &str,
) -> Result<Option<Draft>, ToolSchemaValidationError> {
    let Some(value) = schema.get("$schema") else {
        return Ok(None);
    };
    let draft = match value.as_str().map(|s| s.trim_end_matches('#')) {
        Some(
            "http://json-schema.org/draft-07/schema" | "https://json-schema.org/draft-07/schema",
        ) => Draft::Draft7,
        Some("https://json-schema.org/draft/2019-09/schema") => Draft::Draft201909,
        Some("https://json-schema.org/draft/2020-12/schema") => Draft::Draft202012,
        _ => {
            return super::schema::invalid_keyword(
                name,
                path,
                "$schema",
                "only draft-07, 2019-09 and 2020-12 are supported",
            );
        }
    };
    Ok(Some(draft))
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn local_pointer(
    name: &str,
    path: &str,
    reference: &str,
) -> Result<String, ToolSchemaValidationError> {
    let Some(fragment) = reference.strip_prefix('#') else {
        return super::schema::invalid_keyword(
            name,
            path,
            "$ref",
            "external references are forbidden",
        );
    };
    let mut bytes = fragment.bytes();
    let mut decoded = Vec::with_capacity(fragment.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let pair = bytes.next().zip(bytes.next()).and_then(|(a, b)| {
                (a as char)
                    .to_digit(16)
                    .zip((b as char).to_digit(16))
                    .map(|(a, b)| (a * 16 + b) as u8)
            });
            let Some(byte) = pair else {
                return super::schema::invalid_keyword(
                    name,
                    path,
                    "$ref",
                    "invalid percent escape",
                );
            };
            decoded.push(byte);
        } else {
            decoded.push(byte);
        }
    }
    let Ok(pointer) = String::from_utf8(decoded) else {
        return super::schema::invalid_keyword(name, path, "$ref", "pointer must be UTF-8");
    };
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return super::schema::invalid_keyword(
            name,
            path,
            "$ref",
            "anchors are unsupported; use a local JSON Pointer",
        );
    }
    // Canonicalize tilde escapes so lookup cannot disagree with the evaluator.
    for token in pointer.split('/').skip(1) {
        let mut chars = token.chars();
        while let Some(c) = chars.next() {
            if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
                return super::schema::invalid_keyword(
                    name,
                    path,
                    "$ref",
                    "invalid JSON Pointer escape",
                );
            }
        }
    }
    Ok(pointer)
}

fn expansion_cost(
    name: &str,
    pointer: &str,
    nodes: &BTreeMap<String, Node>,
    active: &mut BTreeSet<String>,
    costs: &mut BTreeMap<String, usize>,
    depth: usize,
) -> Result<usize, ToolSchemaValidationError> {
    let path = format!("parameters{pointer}");
    if depth > MAX_TOOL_SCHEMA_DEPTH || !active.insert(pointer.to_string()) {
        return super::schema::invalid_keyword(
            name,
            &path,
            "$ref",
            "cyclic or excessively deep reference expansion",
        );
    }
    // Walk each expansion, including repeated references, to charge its full
    // cost and depth. The node budget bounds each walk.
    let node = nodes
        .get(pointer)
        .ok_or_else(|| ToolSchemaValidationError::InvalidKeyword {
            name: name.to_string(),
            path: path.clone(),
            keyword: "$ref",
            reason: "target is not a declared schema node".to_string(),
        })?;
    let mut cost: usize = 1;
    for child in node.children.iter().chain(node.reference.iter()) {
        cost = cost.saturating_add(expansion_cost(
            name,
            child,
            nodes,
            active,
            costs,
            depth + 1,
        )?);
        if cost > MAX_TOOL_SCHEMA_NODES {
            return super::schema::invalid_keyword(
                name,
                &path,
                "$ref",
                "expanded schema exceeds the node limit",
            );
        }
    }
    active.remove(pointer);
    costs.insert(pointer.to_string(), cost);
    Ok(cost)
}
