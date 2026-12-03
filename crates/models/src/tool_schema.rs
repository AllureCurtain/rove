//! Bounded, provider-neutral executable tool schema contracts.

mod evaluator;
mod guard;
mod pattern;
mod schema;
#[cfg(test)]
mod tests;

pub use evaluator::{ToolValueValidationError, validate_tool_value};
pub use schema::{
    MAX_MODEL_TOOLS, MAX_TOOL_DESCRIPTION_BYTES, MAX_TOOL_SCHEMA_BYTES, MAX_TOOL_SCHEMA_DEPTH,
    MAX_TOOL_SCHEMA_ENUM_VALUES, MAX_TOOL_SCHEMA_NODES, MAX_TOOL_SCHEMA_PROPERTIES,
    MAX_TOOL_SCHEMA_PROPERTY_NAME_BYTES, MAX_TOOL_SCHEMA_REQUIRED_FIELDS,
    ToolSchemaValidationError, validate_model_tools,
};
