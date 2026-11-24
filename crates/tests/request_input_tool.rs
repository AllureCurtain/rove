use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rove_core::Tool;
use rove_core::ToolError;
use rove_foundation::root::Workspace;
use rove_foundation::types::{
    ApprovalPolicy, CallId, PendingUserInput, ToolContext, UserInputOption, UserInputProvider,
    UserInputRequest,
};
use rove_state::memory::paths::MemoryPaths;
use rove_tools::request_input::RequestInputTool;
use rove_tools::runtime_context::runtime_tool_context;
use tokio_util::sync::CancellationToken;

struct StaticInputProvider {
    answer: &'static str,
    requests: Arc<Mutex<Vec<UserInputRequest>>>,
}

struct LegacyInputProvider;

fn tool_context<'a>(
    workspace: &Workspace,
    input_provider: Option<Arc<dyn UserInputProvider>>,
) -> ToolContext<'a> {
    runtime_tool_context(
        CallId::new(),
        workspace,
        MemoryPaths::from_workspace(workspace, 8),
        ApprovalPolicy::Auto,
        input_provider,
        CancellationToken::new(),
    )
}

#[async_trait]
impl UserInputProvider for LegacyInputProvider {
    async fn request_input(&self, request: UserInputRequest) -> Result<String, ToolError> {
        Ok(format!("legacy: {}", request.prompt))
    }
}

#[async_trait]
impl UserInputProvider for StaticInputProvider {
    async fn begin_input(
        &self,
        _input_id: CallId,
        request: UserInputRequest,
    ) -> Result<PendingUserInput, ToolError> {
        self.requests.lock().unwrap().push(request);
        let answer = self.answer.to_string();
        Ok(PendingUserInput::new(async move { Ok(answer) }))
    }
}

#[test]
fn request_input_tool_schema_exposes_prompt_input() {
    let schema = RequestInputTool.schema();

    assert_eq!(schema.name, "request_input");
    assert!(!schema.destructive);
    assert_eq!(schema.parameters["required"][0], "prompt");
    assert_eq!(schema.parameters["properties"]["prompt"]["type"], "string");
    assert_eq!(schema.parameters["properties"]["options"]["type"], "array");
    assert_eq!(
        schema.parameters["properties"]["options"]["items"]["required"],
        serde_json::json!(["id", "label"])
    );
}

#[tokio::test]
async fn legacy_one_phase_provider_implementations_remain_source_compatible() {
    let answer = LegacyInputProvider
        .request_input(UserInputRequest {
            prompt: "Which branch?".to_string(),
            options: None,
        })
        .await
        .unwrap();

    assert_eq!(answer, "legacy: Which branch?");
}

#[tokio::test]
async fn request_input_tool_requires_prompt_argument() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let ctx = tool_context(&workspace, None);
    let err = RequestInputTool
        .execute(serde_json::json!({}), &ctx)
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidArgs { reason } if reason.contains("prompt")
    ));
}

#[tokio::test]
async fn request_input_tool_explains_interactive_provider_requirement() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let ctx = tool_context(&workspace, None);
    let output = RequestInputTool
        .execute(
            serde_json::json!({"prompt": "Which branch should I use?"}),
            &ctx,
        )
        .await
        .unwrap();

    assert!(
        output
            .content
            .contains("requires an interactive input provider")
    );
    assert!(output.content.contains("Which branch should I use?"));
}

#[tokio::test]
async fn request_input_tool_returns_interactive_provider_answer() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(StaticInputProvider {
        answer: "Use main.",
        requests: requests.clone(),
    });
    let ctx = tool_context(&workspace, Some(provider));

    let output = RequestInputTool
        .execute(
            serde_json::json!({"prompt": "Which branch should I use?"}),
            &ctx,
        )
        .await
        .unwrap();

    assert_eq!(output.content, "Use main.");
    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].prompt, "Which branch should I use?");
    assert_eq!(captured[0].options, None);
}

#[tokio::test]
async fn request_input_tool_passes_options_to_provider() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(StaticInputProvider {
        answer: "Fast",
        requests: requests.clone(),
    });
    let ctx = tool_context(&workspace, Some(provider));

    let output = RequestInputTool
        .execute(
            serde_json::json!({
                "prompt": "Which mode?",
                "options": [
                    {"id": "fast", "label": "Fast"},
                    {"id": "safe", "label": "Safe", "description": "Review each step"}
                ]
            }),
            &ctx,
        )
        .await
        .unwrap();

    assert_eq!(output.content, "Fast");
    let captured = requests.lock().unwrap();
    assert_eq!(
        captured[0].options,
        Some(vec![
            UserInputOption {
                id: "fast".to_string(),
                label: "Fast".to_string(),
                description: None,
            },
            UserInputOption {
                id: "safe".to_string(),
                label: "Safe".to_string(),
                description: Some("Review each step".to_string()),
            },
        ])
    );
}

#[tokio::test]
async fn request_input_tool_rejects_malformed_options() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let ctx = tool_context(&workspace, None);

    for args in [
        serde_json::json!({"prompt": "p", "options": "not-an-array"}),
        serde_json::json!({"prompt": "p", "options": [{"label": "missing id"}]}),
        serde_json::json!({"prompt": "p", "options": [{"id": "a", "label": "A"}, {"id": "a", "label": "dup"}]}),
    ] {
        let err = RequestInputTool
            .execute(args.clone(), &ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                ToolError::InvalidArgs { .. } | ToolError::InvalidInput { .. }
            ),
            "unexpected error for {args}: {err:?}"
        );
    }
}
