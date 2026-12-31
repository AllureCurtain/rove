//! Main-agent tools for durable multi-task collaboration.
//!
//! The API supplies a host backed by independent child product sessions. These
//! tools only define the model-facing contract; they never run a second agent
//! loop themselves.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};

use tokio::sync::Mutex as AsyncMutex;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use rove_core::{CallId, Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollaborationParent {
    pub product_session_id: String,
    pub job_id: String,
    pub run_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCollaborationTask {
    pub role: String,
    pub title: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCollaborationGroup {
    pub parent: CollaborationParent,
    pub parent_call_id: CallId,
    pub title: String,
    pub tasks: Vec<CreateCollaborationTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitCollaborationGroup {
    pub parent: CollaborationParent,
    pub group_id: String,
    pub task_ids: Vec<String>,
    pub timeout_seconds: u64,
}

// async_trait already marks the generated future as must_use.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait CollaborationHost: Send + Sync {
    async fn create_group(&self, request: CreateCollaborationGroup) -> Result<Value, String>;

    async fn wait_group(&self, request: WaitCollaborationGroup) -> Result<Value, String>;

    async fn get_task(
        &self,
        parent: &CollaborationParent,
        task_id: String,
    ) -> Result<Value, String>;
}

/// Per-call extension installed by the engine only for a product-session main
/// agent. Child runs do not receive it, preventing recursive task groups.
pub struct CollaborationInvocation {
    pub host: Arc<dyn CollaborationHost>,
    pub parent: CollaborationParent,
}

/// Present for an independent child task. Write tools use it to require
/// version-aware overwrites and to attribute conflict feedback.
pub struct CollaborationTaskContext {
    pub task_id: String,
}

/// Process-wide serialization for destructive tools in one workspace. It is
/// intentionally coarse: model calls and reads stay concurrent, while writes
/// cannot interleave. Version observations still detect stale read/modify
/// cycles and return a conflict instead of silently overwriting.
pub struct WorkspaceWriteLock(pub Arc<AsyncMutex<()>>);

static WORKSPACE_WRITE_LOCKS: LazyLock<StdMutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> =
    LazyLock::new(|| StdMutex::new(HashMap::new()));

pub fn workspace_write_lock(root: &Path) -> Arc<AsyncMutex<()>> {
    let mut locks = WORKSPACE_WRITE_LOCKS
        .lock()
        .expect("the workspace write locks lock is poisoned");
    locks
        .entry(root.to_path_buf())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

pub struct CreateSubtaskGroupTool;

impl CreateSubtaskGroupTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CreateSubtaskGroupTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for CreateSubtaskGroupTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "create_subtask_group".to_string(),
            description: "Create a durable group of independent subtasks and assign each to a configured role. Subtasks start concurrently. Returns stable group/task ids; use wait_subtasks to collect their results. Give each task a complete, self-contained prompt including paths, required output and verification.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {"type": "string", "maxLength": 160},
                    "tasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "required": ["role", "prompt"],
                            "properties": {
                                "role": {"type": "string", "description": "Configured role id or exact name"},
                                "title": {"type": "string", "maxLength": 160},
                                "prompt": {"type": "string", "minLength": 1, "maxLength": 32000}
                            }
                        }
                    }
                },
                "required": ["tasks"]
            }),
            capability_id: Some("agent.collaborate.create".to_string()),
            capability: None,
            destructive: false,
            parallel_safe: false,
            interactive: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let invocation = ctx.extension::<CollaborationInvocation>().ok_or_else(|| {
            ToolError::PreconditionRequired {
                reason: "collaboration is only available in product sessions".to_string(),
            }
        })?;
        let tasks_value =
            args.get("tasks")
                .and_then(Value::as_array)
                .ok_or_else(|| ToolError::InvalidArgs {
                    reason: "tasks must be an array".to_string(),
                })?;
        if tasks_value.is_empty() || tasks_value.len() > 8 {
            return Err(ToolError::InvalidArgs {
                reason: "tasks must contain between 1 and 8 items".to_string(),
            });
        }
        let mut tasks = Vec::new();
        for value in tasks_value {
            let role = required_string(value, "role")?;
            let prompt = required_string(value, "prompt")?;
            let title = value
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| prompt.lines().next().unwrap_or("Subtask"))
                .chars()
                .take(160)
                .collect();
            tasks.push(CreateCollaborationTask {
                role: role.to_string(),
                title,
                prompt: prompt.to_string(),
            });
        }
        let title = args
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("协作任务")
            .chars()
            .take(160)
            .collect();
        let result = invocation
            .host
            .create_group(CreateCollaborationGroup {
                parent: invocation.parent.clone(),
                parent_call_id: ctx.call_id,
                title,
                tasks,
            })
            .await
            .map_err(|reason| ToolError::ExecutionFailed { reason })?;
        Ok(ToolOutput::text(
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
        ))
    }
}

pub struct WaitSubtasksTool;

impl WaitSubtasksTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WaitSubtasksTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for WaitSubtasksTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "wait_subtasks".to_string(),
            description: "Wait for subtasks in a collaboration group to reach a terminal state and return their statuses, results, errors, changed files and usage. Waiting does not rerun successful tasks. If a task is waiting for user approval, its status remains waiting_approval; report that to the user.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["group_id"],
                "properties": {
                    "group_id": {"type": "string"},
                    "task_ids": {"type": "array", "items": {"type": "string"}, "maxItems": 8},
                    "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 300, "default": 120}
                }
            }),
            capability_id: Some("agent.collaborate.wait".to_string()),
            capability: None,
            destructive: false,
            parallel_safe: false,
            interactive: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let invocation = ctx.extension::<CollaborationInvocation>().ok_or_else(|| {
            ToolError::PreconditionRequired {
                reason: "collaboration is only available in product sessions".to_string(),
            }
        })?;
        let group_id = required_string(&args, "group_id")?.to_string();
        let task_ids = args
            .get("task_ids")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let timeout_seconds = args
            .get("timeout_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(1, 300);
        let result = invocation
            .host
            .wait_group(WaitCollaborationGroup {
                parent: invocation.parent.clone(),
                group_id,
                task_ids,
                timeout_seconds,
            })
            .await
            .map_err(|reason| ToolError::ExecutionFailed { reason })?;
        Ok(ToolOutput::text(
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
        ))
    }
}

pub struct GetSubtaskTool;

impl GetSubtaskTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GetSubtaskTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for GetSubtaskTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "get_subtask".to_string(),
            description: "Read one subtask's current status, latest result, error, attempts and changed files.".to_string(),
            parameters: json!({
                "type": "object",
                "required": ["task_id"],
                "properties": {"task_id": {"type": "string"}}
            }),
            capability_id: Some("agent.collaborate.read".to_string()),
            capability: None,
            destructive: false,
            parallel_safe: true,
            interactive: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let invocation = ctx.extension::<CollaborationInvocation>().ok_or_else(|| {
            ToolError::PreconditionRequired {
                reason: "collaboration is only available in product sessions".to_string(),
            }
        })?;
        let task_id = required_string(&args, "task_id")?.to_string();
        let result = invocation
            .host
            .get_task(&invocation.parent, task_id)
            .await
            .map_err(|reason| ToolError::ExecutionFailed { reason })?;
        Ok(ToolOutput::text(
            serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()),
        ))
    }
}

fn required_string<'a>(value: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::InvalidArgs {
            reason: format!("`{key}` must be a non-empty string"),
        })
}
