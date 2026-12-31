use async_trait::async_trait;
use serde_json::Value;

use crate::runtime_context::runtime_tool_services;
use rove_core::ToolDescriptor;
use rove_core::{Tool, ToolContext, ToolError, ToolOutput};
use rove_foundation::types::UserInputOption;

/// Ask the user for input mid-task.
///
/// The tool surface is exposed now so models can learn the contract. Actual
/// interface-backed input routing will plug into this tool in a later slice.
pub struct RequestInputTool;

#[async_trait]
impl Tool for RequestInputTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "request_input".to_string(),
            description: "Ask the user for input mid-task.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Question or clarification to ask the user"
                    },
                    "options": {
                        "type": "array",
                        "description": "Optional single-choice options the user can pick from; an \"Other\" free-text path is always available, so omit this when the answer is open-ended",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {
                                    "type": "string",
                                    "description": "Stable machine handle for the option"
                                },
                                "label": {
                                    "type": "string",
                                    "description": "Short human-readable choice; picking it submits this text as the answer"
                                },
                                "description": {
                                    "type": "string",
                                    "description": "Optional extra detail shown with the choice"
                                }
                            },
                            "required": ["id", "label"]
                        }
                    }
                },
                "required": ["prompt"]
            }),
            destructive: false,
            parallel_safe: false,
            interactive: true,
            capability_id: Some("interaction.user.request-input".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let prompt = args
            .get("prompt")
            .and_then(|value| value.as_str())
            .ok_or_else(|| ToolError::InvalidArgs {
                reason: "Missing required argument: prompt".to_string(),
            })?;
        let prompt = validate_prompt(prompt)?;
        let options = validate_options(args.get("options"))?;

        if let Some(provider) = &runtime_tool_services(ctx)?.input_provider {
            let answer = rove_foundation::user_input::request_input_with_options(
                provider.as_ref(),
                prompt.clone(),
                options,
            )
            .await?;
            return Ok(ToolOutput::text(answer));
        }

        Ok(ToolOutput::text(format!(
            "request_input requires an interactive input provider. Prompt: {prompt}"
        )))
    }
}

fn validate_prompt(raw: &str) -> Result<String, ToolError> {
    let prompt = raw.trim();
    if prompt.is_empty() {
        return Err(ToolError::InvalidInput {
            reason: "request_input prompt must not be empty".to_string(),
        });
    }
    if prompt.contains('\0') {
        return Err(ToolError::InvalidInput {
            reason: "request_input prompt may not contain NUL bytes".to_string(),
        });
    }
    Ok(prompt.to_string())
}

fn validate_options(value: Option<&Value>) -> Result<Option<Vec<UserInputOption>>, ToolError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let items = value.as_array().ok_or_else(|| ToolError::InvalidArgs {
        reason: "request_input options must be an array".to_string(),
    })?;
    if items.is_empty() {
        return Ok(None);
    }
    if items.len() > MAX_INPUT_OPTIONS {
        return Err(ToolError::InvalidInput {
            reason: format!("request_input options may not exceed {MAX_INPUT_OPTIONS} entries"),
        });
    }
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    let mut options = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs {
                reason: "request_input option requires a non-empty id".to_string(),
            })?;
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs {
                reason: "request_input option requires a non-empty label".to_string(),
            })?;
        if !seen.insert(id.to_string()) {
            return Err(ToolError::InvalidInput {
                reason: format!("request_input option id '{id}' is duplicated"),
            });
        }
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map(str::to_string);
        options.push(UserInputOption {
            id: id.to_string(),
            label: label.to_string(),
            description,
        });
    }
    Ok(Some(options))
}

const MAX_INPUT_OPTIONS: usize = 16;
