//! Small adapter for product-hosted tools that still use the canonical ToolRegistry.
//!
//! The callback chooses a ProductStore/StateIndex operation, while the runtime
//! retains schema validation, policy, approval, hooks, cancellation and trace.
//! No callback receives a path with authority to escape its pinned workspace.

use std::future::Future;
use std::pin::Pin;

use async_trait::async_trait;
use rove_core::{CallId, Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use serde_json::Value;

pub(crate) const MAX_WORKBENCH_TOOL_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

type ToolFuture = Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send>>;
type ToolHandler = dyn Fn(Value, CallId) -> ToolFuture + Send + Sync;

pub(crate) struct ApiWorkbenchTool {
    descriptor: ToolDescriptor,
    handler: Box<ToolHandler>,
}

impl ApiWorkbenchTool {
    pub(crate) fn new<F, Fut>(descriptor: ToolDescriptor, handler: F) -> Self
    where
        F: Fn(Value, CallId) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
    {
        Self {
            descriptor,
            handler: Box::new(move |args, call_id| Box::pin(handler(args, call_id))),
        }
    }
}

#[async_trait]
impl Tool for ApiWorkbenchTool {
    fn schema(&self) -> ToolDescriptor {
        self.descriptor.clone()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        (self.handler)(args, ctx.call_id).await
    }
}

pub(crate) fn descriptor(
    name: &str,
    description: impl Into<String>,
    parameters: Value,
    capability_id: &str,
    parallel_safe: bool,
) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: description.into(),
        parameters,
        // These tools create derived product/workspace knowledge, not source-code
        // or process side effects. The explicit user operation owns their scope;
        // scripts mentioned by returned Skills still use destructive shell tools.
        destructive: false,
        parallel_safe,
        interactive: false,
        capability_id: Some(capability_id.to_string()),
        capability: None,
    }
}

pub(crate) fn json_output<T: serde::Serialize>(value: &T) -> Result<ToolOutput, ToolError> {
    let text = serde_json::to_string_pretty(value).map_err(|_| ToolError::ExecutionFailed {
        reason: "could not serialize the local workbench result".to_string(),
    })?;
    if text.len() > MAX_WORKBENCH_TOOL_OUTPUT_BYTES {
        return Err(ToolError::ExecutionFailed {
            reason: "the local workbench result exceeds its output bound; narrow the query"
                .to_string(),
        });
    }
    Ok(ToolOutput::text(text))
}

pub(crate) fn storage_error(error: impl std::fmt::Display) -> ToolError {
    ToolError::ExecutionFailed {
        reason: error.to_string().chars().take(1_000).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[tokio::test]
    async fn callback_tool_uses_the_normal_contract_and_call_identity() {
        let tool = ApiWorkbenchTool::new(
            descriptor(
                "test_workbench",
                "test",
                serde_json::json!({"type":"object"}),
                "workbench.test",
                true,
            ),
            |args, call_id| async move {
                assert_eq!(args["value"], "ok");
                json_output(&serde_json::json!({"call_id": call_id.to_string()}))
            },
        );
        let context = ToolContext::new(CallId::new(), CancellationToken::new());
        let output = tool
            .execute(serde_json::json!({"value":"ok"}), &context)
            .await
            .unwrap();
        assert!(
            output
                .content
                .contains(context.call_id.to_string().as_str())
        );
        assert!(!tool.schema().destructive);
    }

    #[test]
    fn output_size_is_bounded() {
        let oversized = "x".repeat(MAX_WORKBENCH_TOOL_OUTPUT_BYTES + 1);
        assert!(json_output(&oversized).is_err());
    }
}
