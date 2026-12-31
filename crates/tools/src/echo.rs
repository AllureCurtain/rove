use async_trait::async_trait;
use serde_json::Value;

use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};

/// A minimal echo tool for testing.
///
/// Takes a "message" argument and returns it as output.
pub struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "echo".to_string(),
            description: "Echoes back the given message. Useful for testing.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "description": "The message to echo back"
                    }
                },
                "required": ["message"]
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("testing.echo.text".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidArgs {
                reason: "Missing required argument: message".to_string(),
            })?;

        Ok(ToolOutput::text(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_core::{CallId, ToolContext};
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn echo_tool_returns_message() {
        let tool = EchoTool;
        let args = serde_json::json!({"message": "hello world"});
        let ctx = ToolContext::new(CallId::new(), CancellationToken::new());
        let result = tool.execute(args, &ctx).await.unwrap();
        assert_eq!(result.content, "hello world");
    }

    #[tokio::test]
    async fn echo_tool_missing_message() {
        let tool = EchoTool;
        let args = serde_json::json!({});
        let ctx = ToolContext::new(CallId::new(), CancellationToken::new());
        let result = tool.execute(args, &ctx).await;
        assert!(result.is_err());
    }
}
