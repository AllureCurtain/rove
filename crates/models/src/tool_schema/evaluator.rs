//! One evaluator for registry arguments and MCP structured output.

use jsonschema::error::{TypeKind, ValidationError, ValidationErrorKind};
use jsonschema::{Draft, PatternOptions, Validator};
use serde_json::Value;

use super::{ToolSchemaValidationError, guard};
use crate::MAX_TOOL_ARGUMENT_BYTES;

/// An owned diagnostic without a dependency-specific error or instance payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolValueValidationError {
    pub instance_pointer: String,
    pub path: String,
    pub expected_type: Option<String>,
    pub reason: String,
}

pub(super) fn compile(
    name: &str,
    schema: &Value,
    draft: Draft,
) -> Result<Validator, ToolSchemaValidationError> {
    jsonschema::options()
        .with_draft(draft)
        .offline()
        .with_pattern_options(
            PatternOptions::regex()
                .size_limit(256 * 1024)
                .dfa_size_limit(256 * 1024),
        )
        .build(schema)
        .map_err(|error| {
            // Never format dependency errors with untrusted schema/instance data.
            ToolSchemaValidationError::InvalidKeyword {
                name: name.to_string(),
                path: format!("parameters{}", error.instance_path()),
                keyword: "schema",
                reason: "invalid schema or unsupported regular expression".to_string(),
            }
        })
}

/// Validate using exactly the bounded dialect accepted at tool registration.
/// This also checks schemas supplied directly by embedded callers, so there is
/// no path which silently skips a constraint or retrieves an external schema.
pub fn validate_tool_value(schema: &Value, value: &Value) -> Result<(), ToolValueValidationError> {
    let shape = guard::validate("tool", schema)
        .map_err(|_| failure("tool schema is invalid or unsupported"))?;
    let mut instance_nodes = 0;
    let bytes = serde_json::to_vec(value).map_err(|_| failure("tool value cannot be encoded"))?;
    // Bound both traversal and repeated instance copies in composition errors.
    if bytes.len() > MAX_TOOL_ARGUMENT_BYTES
        || bytes.len().saturating_mul(shape.expanded_nodes) > 16 * 1024 * 1024
        || !bounded_value(value, 1, &mut instance_nodes)
        || instance_nodes.saturating_mul(shape.expanded_nodes) > 262_144
    {
        return Err(failure("tool value exceeds the schema evaluation budget"));
    }
    if !value.is_object() {
        return Err(ToolValueValidationError {
            instance_pointer: String::new(),
            path: "arguments".to_string(),
            expected_type: Some("object".to_string()),
            reason: "tool arguments must be a JSON object".to_string(),
        });
    }
    let validator = compile("tool", schema, shape.draft)
        .map_err(|_| failure("tool schema is invalid or unsupported"))?;
    // Boolean validation short-circuits without constructing branch-error
    // trees. Only ask for detailed diagnostics on a tightly bounded input.
    if validator.is_valid(value) {
        return Ok(());
    }
    if instance_nodes.saturating_mul(shape.expanded_nodes) > 4_096 {
        return Err(failure(
            "tool value violates its schema; detailed diagnostics exceed the budget",
        ));
    }
    validator
        .validate(value)
        .map_err(|error| diagnostic(&error, value))
}

fn bounded_value(value: &Value, depth: usize, nodes: &mut usize) -> bool {
    *nodes += 1;
    if depth > 64 || *nodes > 65_536 {
        return false;
    }
    match value {
        Value::Object(values) => values.values().all(|v| bounded_value(v, depth + 1, nodes)),
        Value::Array(values) => values.iter().all(|v| bounded_value(v, depth + 1, nodes)),
        _ => true,
    }
}

fn failure(reason: &str) -> ToolValueValidationError {
    ToolValueValidationError {
        instance_pointer: String::new(),
        path: "arguments".to_string(),
        expected_type: None,
        reason: reason.to_string(),
    }
}

fn diagnostic(error: &ValidationError<'_>, instance: &Value) -> ToolValueValidationError {
    let pointer = error.instance_path().to_string();
    let path = display_path(&pointer, instance);
    let mut expected_type = None;
    let reason = match error.kind() {
        ValidationErrorKind::Type {
            kind: TypeKind::Single(kind),
        } => {
            expected_type = Some(kind.to_string());
            format!("Argument {path} must be {kind}")
        }
        ValidationErrorKind::Required { property } => format!(
            "Missing required argument: {}",
            child(&path, property.as_str().unwrap_or("unknown"))
        ),
        ValidationErrorKind::AdditionalProperties { unexpected } => format!(
            "Argument {} is not allowed by additionalProperties=false",
            child(&path, unexpected.first().map_or("unknown", String::as_str))
        ),
        ValidationErrorKind::Enum { .. } => {
            format!("Argument {path} must match one of the enum values")
        }
        ValidationErrorKind::MinLength { limit } => {
            format!("Argument {path} must have at least {limit} characters")
        }
        ValidationErrorKind::MaxLength { limit } => {
            format!("Argument {path} must have at most {limit} characters")
        }
        ValidationErrorKind::MinItems { limit } => {
            format!("Argument {path} must have at least {limit} items")
        }
        ValidationErrorKind::MaxItems { limit } => {
            format!("Argument {path} must have at most {limit} items")
        }
        ValidationErrorKind::Minimum { limit } => {
            format!("Argument {path} must be greater than or equal to minimum {limit}")
        }
        ValidationErrorKind::Maximum { limit } => {
            format!("Argument {path} must be less than or equal to maximum {limit}")
        }
        ValidationErrorKind::AnyOf { .. } => {
            format!("Argument {path} must match at least one anyOf branch")
        }
        ValidationErrorKind::OneOfNotValid { .. }
        | ValidationErrorKind::OneOfMultipleValid { .. } => {
            format!("Argument {path} must match exactly one oneOf branch")
        }
        ValidationErrorKind::Constant { .. } => format!("Argument {path} must match const"),
        ValidationErrorKind::Pattern { .. } => format!("Argument {path} must match pattern"),
        other => format!("Argument {path} violates {}", other.keyword()),
    };
    ToolValueValidationError {
        instance_pointer: pointer,
        path,
        expected_type,
        reason,
    }
}

fn display_path(pointer: &str, instance: &Value) -> String {
    let mut path = String::new();
    let mut current = instance;
    for part in pointer.split('/').skip(1) {
        let part = part.replace("~1", "/").replace("~0", "~");
        if current.is_array() {
            path.push_str(&format!("[{part}]"));
            current = part
                .parse::<usize>()
                .ok()
                .and_then(|i| current.get(i))
                .unwrap_or(&Value::Null);
        } else {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(&part);
            current = current.get(&part).unwrap_or(&Value::Null);
        }
    }
    if path.is_empty() {
        "arguments".to_string()
    } else {
        path
    }
}

fn child(path: &str, field: &str) -> String {
    if path == "arguments" {
        field.to_string()
    } else {
        format!("{path}.{field}")
    }
}
