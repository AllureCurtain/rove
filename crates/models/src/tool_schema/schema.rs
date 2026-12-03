use std::collections::BTreeSet;

use thiserror::Error;

use crate::{MAX_TOOL_NAME_BYTES, ModelToolSchema};

use super::{evaluator, guard};

pub const MAX_MODEL_TOOLS: usize = 128;
pub const MAX_TOOL_DESCRIPTION_BYTES: usize = 4 * 1024;
pub const MAX_TOOL_SCHEMA_BYTES: usize = 64 * 1024;
pub const MAX_TOOL_SCHEMA_DEPTH: usize = 16;
pub const MAX_TOOL_SCHEMA_NODES: usize = 1_024;
pub const MAX_TOOL_SCHEMA_PROPERTIES: usize = 256;
pub const MAX_TOOL_SCHEMA_REQUIRED_FIELDS: usize = 256;
pub const MAX_TOOL_SCHEMA_ENUM_VALUES: usize = 128;
pub const MAX_TOOL_SCHEMA_PROPERTY_NAME_BYTES: usize = 256;

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ToolSchemaValidationError {
    #[error("too many model tools; maximum is {max}")]
    TooManyTools { max: usize },
    #[error("tool name must not be empty")]
    EmptyName,
    #[error("tool name exceeds {max} bytes")]
    NameTooLarge { max: usize },
    #[error("tool name `{name}` contains unsupported characters")]
    InvalidName { name: String },
    #[error("duplicate tool name `{name}`")]
    DuplicateName { name: String },
    #[error("tool `{name}` description exceeds {max} bytes")]
    DescriptionTooLarge { name: String, max: usize },
    #[error("tool `{name}` schema exceeds {max} bytes")]
    SchemaTooLarge { name: String, max: usize },
    #[error("tool `{name}` schema root must be an object schema")]
    RootMustBeObject { name: String },
    #[error("tool `{name}` schema at {path} must be a JSON object or boolean")]
    SchemaNodeMustBeObject { name: String, path: String },
    #[error("tool `{name}` schema exceeds maximum depth {max} at {path}")]
    SchemaTooDeep {
        name: String,
        path: String,
        max: usize,
    },
    #[error("tool `{name}` schema exceeds maximum node count {max}")]
    TooManySchemaNodes { name: String, max: usize },
    #[error("tool `{name}` schema uses unsupported keyword `{keyword}` at {path}")]
    UnsupportedKeyword {
        name: String,
        path: String,
        keyword: String,
    },
    #[error("tool `{name}` schema has invalid `{keyword}` at {path}: {reason}")]
    InvalidKeyword {
        name: String,
        path: String,
        keyword: &'static str,
        reason: String,
    },
}

impl ModelToolSchema {
    pub fn validate(&self) -> Result<(), ToolSchemaValidationError> {
        validate_name(&self.name)?;
        if self.description.len() > MAX_TOOL_DESCRIPTION_BYTES {
            return Err(ToolSchemaValidationError::DescriptionTooLarge {
                name: self.name.clone(),
                max: MAX_TOOL_DESCRIPTION_BYTES,
            });
        }
        let shape = guard::validate(&self.name, &self.parameters)?;
        evaluator::compile(&self.name, &self.parameters, shape.draft)?;
        Ok(())
    }
}

pub fn validate_model_tools(tools: &[ModelToolSchema]) -> Result<(), ToolSchemaValidationError> {
    if tools.len() > MAX_MODEL_TOOLS {
        return Err(ToolSchemaValidationError::TooManyTools {
            max: MAX_MODEL_TOOLS,
        });
    }
    let mut names = BTreeSet::new();
    for tool in tools {
        tool.validate()?;
        if !names.insert(tool.name.as_str()) {
            return Err(ToolSchemaValidationError::DuplicateName {
                name: tool.name.clone(),
            });
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ToolSchemaValidationError> {
    if name.trim().is_empty() {
        return Err(ToolSchemaValidationError::EmptyName);
    }
    if name.len() > MAX_TOOL_NAME_BYTES {
        return Err(ToolSchemaValidationError::NameTooLarge {
            max: MAX_TOOL_NAME_BYTES,
        });
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(ToolSchemaValidationError::InvalidName {
            name: name.to_string(),
        });
    }
    Ok(())
}

pub(super) fn invalid_keyword<T>(
    name: &str,
    path: &str,
    keyword: &'static str,
    reason: impl Into<String>,
) -> Result<T, ToolSchemaValidationError> {
    Err(ToolSchemaValidationError::InvalidKeyword {
        name: name.to_string(),
        path: path.to_string(),
        keyword,
        reason: reason.into(),
    })
}
