use serde_json::Value;

use crate::ToolError;

/// Validate through the same bounded evaluator used for tool registration and
/// MCP output. Keep actionable type corrections at the execution boundary.
pub fn validate_tool_args(schema: &Value, value: &Value) -> Result<(), ToolError> {
    rove_models::validate_tool_value(schema, value).map_err(|error| {
        let reason = if let Some(expected) = error.expected_type {
            let received = value.pointer(&error.instance_pointer).unwrap_or(value);
            format!(
                "field '{}' must be a JSON {expected}; received {} {}. Retry with {}.",
                error.path,
                json_type(received),
                bounded_json(received, 96),
                deterministic_correction(&error.path, &expected, received),
            )
        } else {
            error.reason
        };
        ToolError::InvalidArgs { reason }
    })
}

fn json_type(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

fn bounded_json(value: &serde_json::Value, max: usize) -> String {
    let encoded = serde_json::to_string(value).unwrap_or_else(|_| "<unserializable>".to_string());
    crate::truncate_utf8(&encoded, max).0
}

fn deterministic_correction(path: &str, expected_type: &str, value: &serde_json::Value) -> String {
    let corrected = match (expected_type, value) {
        ("boolean", serde_json::Value::String(text)) if text == "true" => serde_json::json!(true),
        ("boolean", serde_json::Value::String(text)) if text == "false" => serde_json::json!(false),
        ("integer", serde_json::Value::String(text)) => text
            .parse::<i64>()
            .map(serde_json::Value::from)
            .unwrap_or(serde_json::Value::from(0)),
        ("string", other) => serde_json::Value::String(other.to_string()),
        ("array", _) => serde_json::json!([]),
        ("object", _) => serde_json::json!({}),
        ("boolean", _) => serde_json::json!(false),
        ("integer", _) | ("number", _) => serde_json::json!(0),
        ("null", _) => serde_json::Value::Null,
        _ => serde_json::Value::Null,
    };
    if path == "arguments" {
        bounded_json(&corrected, 160)
    } else {
        bounded_json(&serde_json::json!({path: corrected}), 160)
    }
}

#[cfg(test)]
mod tests {
    use super::validate_tool_args;

    #[test]
    fn rejects_nested_invalid_arguments() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "options": {
                    "type": "object",
                    "properties": { "level": { "type": "number", "maximum": 3.0 } },
                    "required": ["level"],
                    "additionalProperties": false
                }
            },
            "required": ["options"],
            "additionalProperties": false
        });

        let error =
            validate_tool_args(&schema, &serde_json::json!({"options":{"level":4.0}})).unwrap_err();

        assert!(error.to_string().contains("options.level"));
    }
}
