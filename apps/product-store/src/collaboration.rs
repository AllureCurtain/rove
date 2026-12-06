//! Durable collaboration roles, task groups, subtasks, and attempts.
//!
//! This store deliberately keeps canonical agent events in the existing child
//! product sessions. It stores only attribution, immutable role snapshots,
//! control state, and retry/idempotency facts.

use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{ProductErrorCode, ProductStoreError};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentRole {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub skill_refs: Vec<String>,
    pub max_steps: u32,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AgentRoleInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub skill_refs: Vec<String>,
    #[serde(default = "default_role_max_steps")]
    pub max_steps: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

fn default_role_max_steps() -> u32 {
    32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubtaskStatus {
    Queued,
    Running,
    WaitingApproval,
    Completed,
    Failed,
    Stopping,
    Stopped,
    Interrupted,
    NeedsAttention,
}

impl SubtaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
            Self::NeedsAttention => "needs_attention",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "running" => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "stopping" => Self::Stopping,
            "stopped" => Self::Stopped,
            "interrupted" => Self::Interrupted,
            "needs_attention" => Self::NeedsAttention,
            _ => Self::Queued,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::Stopped
                | Self::Interrupted
                | Self::NeedsAttention
        )
    }

    pub fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct CollaborationUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub tool_calls: u64,
    pub tool_failures: u64,
}

impl CollaborationUsage {
    fn add(&mut self, other: &Self) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        self.tool_calls += other.tool_calls;
        self.tool_failures += other.tool_failures;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubtaskAttempt {
    pub id: String,
    pub task_id: String,
    pub attempt_no: u32,
    /// initial / append / retry / continuation.
    pub kind: String,
    pub child_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub status: SubtaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_text: Option<String>,
    pub usage: CollaborationUsage,
    pub files: Vec<String>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Subtask {
    pub id: String,
    pub group_id: String,
    pub child_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
    pub role_name: String,
    pub role_version: u32,
    /// Immutable role settings captured when this task was created.
    pub role: AgentRole,
    pub title: String,
    pub prompt: String,
    pub status: SubtaskStatus,
    pub desired_stop: bool,
    pub current_attempt_no: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub files: Vec<String>,
    pub usage: CollaborationUsage,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskGroup {
    pub id: String,
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub parent_call_id: String,
    pub title: String,
    /// queued / running / waiting_approval / completed / partial / failed /
    /// stopped / interrupted.
    pub status: String,
    pub revision: u64,
    pub tasks: Vec<Subtask>,
    pub usage: CollaborationUsage,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SubtaskDetail {
    pub task: Subtask,
    pub group_id: String,
    pub parent_session_id: String,
    pub attempts: Vec<SubtaskAttempt>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AppendSubtaskRequest {
    pub content: String,
    /// Required client key, 1..=114 bytes. The retry path reserves the shared message-key prefix.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, Default, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RetrySubtaskRequest {
    /// Required client key, 1..=114 bytes including only the client-supplied portion.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// At most 24000 UTF-8 bytes; prior task/result excerpts reserve the remaining message budget.
    #[serde(default)]
    pub instructions: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AgentRolesResponse {
    pub roles: Vec<AgentRole>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TaskGroupsResponse {
    pub groups: Vec<TaskGroup>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SubtaskMutationResponse {
    pub replayed: bool,
    pub attempt: SubtaskAttempt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<Subtask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<SubtaskDetail>,
}

#[derive(Debug, Clone)]
pub struct NewTaskGroup {
    pub id: String,
    pub parent_session_id: String,
    pub parent_job_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub parent_call_id: String,
    pub title: String,
    pub idempotency_key: String,
}

#[derive(Debug, Clone)]
pub struct NewSubtask {
    pub id: String,
    pub group_id: String,
    pub child_session_id: String,
    pub role: AgentRole,
    pub title: String,
    pub prompt: String,
    pub attempt_id: String,
    pub attempt_kind: String,
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AttemptCompletion {
    pub run_id: String,
    pub status: SubtaskStatus,
    pub result_text: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub usage: CollaborationUsage,
    pub files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NewAttempt {
    pub id: String,
    pub task_id: String,
    pub kind: String,
    pub child_session_id: String,
    pub idempotency_key: Option<String>,
}

#[derive(Clone)]
pub struct CollaborationStore {
    path: PathBuf,
    lifetime_guard: Option<std::sync::Arc<dyn std::fmt::Debug + Send + Sync>>,
}

impl CollaborationStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lifetime_guard: None,
        }
    }

    pub fn with_lifetime_guard(
        mut self,
        guard: std::sync::Arc<dyn std::fmt::Debug + Send + Sync>,
    ) -> Self {
        self.lifetime_guard = Some(guard);
        self
    }

    pub async fn mark_child_session(
        &self,
        child_session_id: String,
    ) -> Result<(), ProductStoreError> {
        self.with_connection(move |conn| {
            conn.execute(
                "INSERT OR IGNORE INTO product_collaboration_sessions(child_session_id) VALUES (?1)",
                [child_session_id],
            )
            .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn is_child_session(
        &self,
        child_session_id: String,
    ) -> Result<bool, ProductStoreError> {
        self.with_connection(move |conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM product_collaboration_sessions WHERE child_session_id=?1)",
                [child_session_id],
                |row| row.get(0),
            ).map_err(storage_error)
        }).await
    }

    async fn with_connection<T, F>(&self, operation: F) -> Result<T, ProductStoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ProductStoreError> + Send + 'static,
    {
        let path = self.path.clone();
        let guard = self.lifetime_guard.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let mut connection = Connection::open(path).map_err(storage_error)?;
            connection
                .busy_timeout(Duration::from_millis(30_000))
                .map_err(storage_error)?;
            connection
                .pragma_update(None, "foreign_keys", "ON")
                .map_err(storage_error)?;
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(storage_error)?;
            operation(&mut connection)
        })
        .await
        .map_err(|_| {
            ProductStoreError::new(
                ProductErrorCode::ProductStorageFailure,
                "collaboration database task failed",
            )
        })?
    }

    pub async fn list_roles(&self) -> Result<Vec<AgentRole>, ProductStoreError> {
        self.with_connection(|conn| {
            let mut statement = conn
                .prepare("SELECT role_json FROM product_agent_roles ORDER BY created_at ASC, role_id ASC")
                .map_err(storage_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(storage_error)?;
            let mut roles = Vec::new();
            for row in rows {
                let json = row.map_err(storage_error)?;
                roles.push(serde_json::from_str(&rove_foundation::secrets::registry().redact_json_text(&json)).map_err(storage_error)?);
            }
            Ok(roles)
        })
        .await
    }

    pub async fn get_role(
        &self,
        id_or_name: String,
    ) -> Result<Option<AgentRole>, ProductStoreError> {
        self.with_connection(move |conn| {
            let json = conn
                .query_row(
                    "SELECT role_json FROM product_agent_roles WHERE role_id = ?1 OR name = ?1 ORDER BY CASE WHEN role_id = ?1 THEN 0 ELSE 1 END LIMIT 1",
                    [id_or_name],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            json.map(|value| serde_json::from_str(&rove_foundation::secrets::registry().redact_json_text(&value)).map_err(storage_error))
                .transpose()
        })
        .await
    }

    pub async fn create_role(&self, input: AgentRoleInput) -> Result<AgentRole, ProductStoreError> {
        let role = validate_new_role(input)?;
        self.with_connection(move |conn| {
            let json = serde_json::to_string(&role).map_err(storage_error)?;
            conn.execute(
                r#"INSERT INTO product_agent_roles(
                    role_id, role_json, name, description, instructions, profile_id, model,
                    capabilities_json, max_steps, revision, created_at, updated_at
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)"#,
                params![
                    role.id,
                    json,
                    role.name,
                    role.description,
                    role.instructions,
                    role.profile_id,
                    role.model,
                    serde_json::to_string(&role.capabilities).map_err(storage_error)?,
                    role.max_steps,
                    role.revision,
                    role.created_at,
                    role.updated_at,
                ],
            )
            .map_err(storage_error)?;
            let _ = json;
            Ok(role)
        })
        .await
    }

    pub async fn update_role(
        &self,
        role_id: String,
        input: AgentRoleInput,
    ) -> Result<AgentRole, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let current_json = tx
                .query_row(
                    "SELECT role_json FROM product_agent_roles WHERE role_id = ?1",
                    [&role_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?
                .ok_or_else(not_found)?;
            let current: AgentRole = serde_json::from_str(&current_json).map_err(storage_error)?;
            if let Some(expected) = input.expected_revision
                && expected != current.revision
            {
                return Err(ProductStoreError::new(
                    ProductErrorCode::ProductRevisionConflict,
                    "role revision changed; reload before saving",
                ));
            }
            let mut updated = validate_new_role(input)?;
            updated.id = current.id;
            updated.created_at = current.created_at;
            updated.revision = current.revision.saturating_add(1);
            updated.updated_at = now();
            tx.execute(
                r#"UPDATE product_agent_roles SET
                    role_json=?2, name=?3, description=?4, instructions=?5, profile_id=?6, model=?7,
                    capabilities_json=?8, max_steps=?9, revision=?10, updated_at=?11
                   WHERE role_id=?1"#,
                params![
                    updated.id,
                    serde_json::to_string(&updated).map_err(storage_error)?,
                    updated.name,
                    updated.description,
                    updated.instructions,
                    updated.profile_id,
                    updated.model,
                    serde_json::to_string(&updated.capabilities).map_err(storage_error)?,
                    updated.max_steps,
                    updated.revision,
                    updated.updated_at,
                ],
            )
            .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    pub async fn get_group_by_idempotency(
        &self,
        parent_session_id: String,
        idempotency_key: String,
    ) -> Result<Option<TaskGroup>, ProductStoreError> {
        let group_id = self
            .with_connection(move |conn| {
                conn.query_row(
                    "SELECT group_id FROM product_task_groups WHERE parent_session_id=?1 AND idempotency_key=?2",
                    params![parent_session_id, idempotency_key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)
            })
            .await?;
        match group_id {
            Some(id) => self.get_group(id).await,
            None => Ok(None),
        }
    }

    pub async fn insert_group(
        &self,
        group: NewTaskGroup,
        tasks: Vec<NewSubtask>,
    ) -> Result<TaskGroup, ProductStoreError> {
        let group_id = group.id.clone();
        self.with_connection(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let now = now();
            tx.execute(
                r#"INSERT INTO product_task_groups(
                    group_id, parent_session_id, parent_job_id, parent_run_id,
                    parent_call_id, title, status, idempotency_key, revision,
                    created_at, updated_at
                ) VALUES (?1,?2,?3,?4,?5,?6,'queued',?7,0,?8,?8)"#,
                params![
                    group.id,
                    group.parent_session_id,
                    group.parent_job_id,
                    group.parent_run_id,
                    group.parent_call_id,
                    safe_text(&group.title),
                    group.idempotency_key,
                    now,
                ],
            )
            .map_err(storage_error)?;
            for task in tasks {
                insert_task(&tx, &task, &now)?;
            }
            tx.commit().map_err(storage_error)?;
            Ok(())
        })
        .await?;
        self.get_group(group_id).await?.ok_or_else(|| {
            ProductStoreError::new(
                ProductErrorCode::ProductStorageFailure,
                "inserted group missing",
            )
        })
    }

    pub async fn list_groups(
        &self,
        parent_session_id: String,
    ) -> Result<Vec<TaskGroup>, ProductStoreError> {
        let ids = self
            .with_connection(move |conn| {
                let mut statement = conn
                    .prepare("SELECT group_id FROM product_task_groups WHERE parent_session_id=?1 ORDER BY created_at ASC")
                    .map_err(storage_error)?;
                let rows = statement
                    .query_map([parent_session_id], |row| row.get::<_, String>(0))
                    .map_err(storage_error)?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row.map_err(storage_error)?);
                }
                Ok(ids)
            })
            .await?;
        let mut groups = Vec::new();
        for id in ids {
            if let Some(group) = self.get_group(id).await? {
                groups.push(group);
            }
        }
        Ok(groups)
    }

    pub async fn get_group(
        &self,
        group_id: String,
    ) -> Result<Option<TaskGroup>, ProductStoreError> {
        let query_id = group_id.clone();
        let Some((
            parent_session_id,
            parent_job_id,
            parent_run_id,
            parent_call_id,
            title,
            created_at,
        )) = self
            .with_connection(move |conn| {
                conn.query_row(
                    r#"SELECT parent_session_id, parent_job_id, parent_run_id,
                              parent_call_id, title, created_at
                       FROM product_task_groups WHERE group_id=?1"#,
                    [query_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()
                .map_err(storage_error)
            })
            .await?
        else {
            return Ok(None);
        };
        let tasks = self.list_tasks(group_id.clone()).await?;
        let mut usage = CollaborationUsage::default();
        for task in &tasks {
            usage.add(&task.usage);
        }
        let status = group_status(&tasks);
        let updated_at = tasks
            .iter()
            .map(|task| task.updated_at.as_str())
            .max()
            .unwrap_or(created_at.as_str())
            .to_string();
        let revision = tasks
            .iter()
            .map(|task| task.role_version as u64)
            .sum::<u64>()
            + tasks.iter().filter(|task| task.status.is_active()).count() as u64;
        Ok(Some(TaskGroup {
            id: group_id,
            parent_session_id,
            parent_job_id,
            parent_run_id,
            parent_call_id,
            title: safe_text(&title),
            status,
            revision,
            tasks,
            usage,
            created_at,
            updated_at,
        }))
    }

    pub async fn list_tasks(&self, group_id: String) -> Result<Vec<Subtask>, ProductStoreError> {
        let ids = self
            .with_connection(move |conn| {
                let mut statement = conn
                    .prepare("SELECT task_id FROM product_subtasks WHERE group_id=?1 ORDER BY created_at ASC, task_id ASC")
                    .map_err(storage_error)?;
                let rows = statement
                    .query_map([group_id], |row| row.get::<_, String>(0))
                    .map_err(storage_error)?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row.map_err(storage_error)?);
                }
                Ok(ids)
            })
            .await?;
        let mut tasks = Vec::new();
        for id in ids {
            if let Some(task) = self.get_task(id).await? {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }

    pub async fn get_task(&self, task_id: String) -> Result<Option<Subtask>, ProductStoreError> {
        self.get_task_with_usage(task_id).await
    }

    pub async fn task_detail(
        &self,
        task_id: String,
    ) -> Result<Option<SubtaskDetail>, ProductStoreError> {
        let Some(task) = self.get_task_with_usage(task_id.clone()).await? else {
            return Ok(None);
        };
        let attempts = self.list_attempts(task_id.clone()).await?;
        let query_id = task_id;
        let parent_session_id = self
            .with_connection(move |conn| {
                conn.query_row(
                    "SELECT g.parent_session_id FROM product_task_groups g JOIN product_subtasks t ON t.group_id=g.group_id WHERE t.task_id=?1",
                    [query_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)
            })
            .await?
            .ok_or_else(not_found)?;
        Ok(Some(SubtaskDetail {
            group_id: task.group_id.clone(),
            parent_session_id,
            task,
            attempts,
        }))
    }

    async fn get_task_with_usage(
        &self,
        task_id: String,
    ) -> Result<Option<Subtask>, ProductStoreError> {
        let task = self
            .with_connection(move |conn| {
                conn.query_row(
                    r#"SELECT task_id, group_id, child_session_id, role_id, role_name,
                              role_version, role_snapshot_json, title, prompt, status,
                              desired_stop, current_attempt_no, result_text, error_code,
                              error_message, files_json, created_at, updated_at
                       FROM product_subtasks WHERE task_id=?1"#,
                    [task_id.clone()],
                    task_from_row,
                )
                .optional()
                .map_err(storage_error)
            })
            .await?;
        let Some(mut task) = task else {
            return Ok(None);
        };
        let attempts = self.list_attempts(task.id.clone()).await?;
        let mut files = std::collections::BTreeSet::new();
        for attempt in attempts {
            task.usage.add(&attempt.usage);
            files.extend(attempt.files);
        }
        // The task-level file list is the union across every attempt, so a
        // retry cannot hide artifacts produced by an earlier append/retry.
        task.files = files.into_iter().collect();
        Ok(Some(task))
    }

    pub async fn get_task_by_child_session(
        &self,
        child_session_id: String,
    ) -> Result<Option<Subtask>, ProductStoreError> {
        let task_id = self
            .with_connection(move |conn| {
                conn.query_row(
                    "SELECT task_id FROM product_subtask_attempts WHERE child_session_id=?1 ORDER BY attempt_no DESC LIMIT 1",
                    [child_session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)
            })
            .await?;
        match task_id {
            Some(id) => self.get_task_with_usage(id).await,
            None => Ok(None),
        }
    }

    pub async fn list_attempts(
        &self,
        task_id: String,
    ) -> Result<Vec<SubtaskAttempt>, ProductStoreError> {
        self.with_connection(move |conn| {
            let task_id = task_id;
            let mut statement = conn
                .prepare(
                    r#"SELECT id, task_id, attempt_no, kind, child_session_id, job_id,
                              run_id, status, error_code, error_message, result_text,
                              usage_json, files_json, created_at, started_at, finished_at,
                              idempotency_key
                       FROM product_subtask_attempts WHERE task_id=?1 ORDER BY attempt_no ASC"#,
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([task_id], attempt_from_row)
                .map_err(storage_error)?;
            let mut attempts = Vec::new();
            for row in rows {
                attempts.push(row.map_err(storage_error)?);
            }
            Ok(attempts)
        })
        .await
    }

    pub async fn find_attempt_by_idempotency(
        &self,
        task_id: String,
        key: String,
    ) -> Result<Option<SubtaskAttempt>, ProductStoreError> {
        self.with_connection(move |conn| {
            conn.query_row(
                r#"SELECT id, task_id, attempt_no, kind, child_session_id, job_id,
                          run_id, status, error_code, error_message, result_text,
                          usage_json, files_json, created_at, started_at, finished_at,
                          idempotency_key
                   FROM product_subtask_attempts WHERE task_id=?1 AND idempotency_key=?2"#,
                params![task_id, key],
                attempt_from_row,
            )
            .optional()
            .map_err(storage_error)
        })
        .await
    }

    pub async fn create_attempt(
        &self,
        attempt: NewAttempt,
    ) -> Result<SubtaskAttempt, ProductStoreError> {
        let task_id = attempt.task_id.clone();
        let attempt_id = self.with_connection(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            if let Some(key) = attempt.idempotency_key.as_deref()
                && let Some(id) = tx.query_row(
                    "SELECT id FROM product_subtask_attempts WHERE task_id=?1 AND idempotency_key=?2",
                    params![attempt.task_id, key], |row| row.get::<_, String>(0),
                ).optional().map_err(storage_error)?
            {
                tx.commit().map_err(storage_error)?;
                return Ok(id);
            }
            let status: String = tx.query_row("SELECT status FROM product_subtasks WHERE task_id=?1", [&attempt.task_id], |row| row.get(0)).optional().map_err(storage_error)?.ok_or_else(not_found)?;
            let allowed = match attempt.kind.as_str() {
                "retry" => matches!(status.as_str(), "failed" | "stopped" | "interrupted" | "needs_attention"),
                "append" => matches!(status.as_str(), "queued" | "running" | "waiting_approval" | "completed" | "stopped"),
                _ => false,
            };
            if !allowed {
                return Err(ProductStoreError::new(ProductErrorCode::ProductRevisionConflict, "subtask state changed; reload before continuing"));
            }
            let attempt_no: u32 = tx
                .query_row(
                    "SELECT COALESCE(MAX(attempt_no), 0) + 1 FROM product_subtask_attempts WHERE task_id=?1",
                    [&attempt.task_id],
                    |row| row.get::<_, u32>(0),
                )
                .map_err(storage_error)?;
            let now = now();
            tx.execute(
                r#"INSERT INTO product_subtask_attempts(
                    id, task_id, attempt_no, kind, child_session_id, status,
                    idempotency_key, files_json, created_at
                ) VALUES (?1,?2,?3,?4,?5,'queued',?6,'[]',?7)"#,
                params![
                    attempt.id,
                    attempt.task_id,
                    attempt_no,
                    attempt.kind,
                    attempt.child_session_id,
                    attempt.idempotency_key,
                    now,
                ],
            )
            .map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtasks SET child_session_id=?2, current_attempt_no=?3, desired_stop=0, result_text=NULL, error_code=NULL, error_message=NULL, updated_at=?4 WHERE task_id=?1",
                params![attempt.task_id, attempt.child_session_id, attempt_no, now],
            )
            .map_err(storage_error)?;
            reconcile_task(&tx, &attempt.task_id, &now)?;
            tx.commit().map_err(storage_error)?;
            Ok(attempt.id)
        })
        .await?;
        let attempts = self.list_attempts(task_id).await?;
        attempts
            .into_iter()
            .find(|item| item.id == attempt_id)
            .ok_or_else(|| {
                ProductStoreError::new(
                    ProductErrorCode::ProductStorageFailure,
                    "inserted attempt missing",
                )
            })
    }

    pub async fn bind_attempt_to_run(
        &self,
        child_session_id: String,
        job_id: String,
        run_id: String,
    ) -> Result<bool, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let attempt_id = tx
                .query_row(
                    r#"SELECT id FROM product_subtask_attempts
                       WHERE child_session_id=?1 AND job_id IS NULL AND status='queued'
                         AND task_id IN (SELECT task_id FROM product_subtasks WHERE desired_stop=0)
                       ORDER BY attempt_no ASC LIMIT 1"#,
                    [&child_session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            let Some(attempt_id) = attempt_id else {
                tx.commit().map_err(storage_error)?;
                return Ok(false);
            };
            let now = now();
            tx.execute(
                "UPDATE product_subtask_attempts SET job_id=?2, run_id=?3, status='running', started_at=COALESCE(started_at,?4) WHERE id=?1",
                params![attempt_id, job_id, run_id, now],
            )
            .map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtasks SET status='running', updated_at=?2 WHERE task_id=(SELECT task_id FROM product_subtask_attempts WHERE id=?1)",
                params![attempt_id, now],
            )
            .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    pub async fn set_waiting_approval(
        &self,
        job_id: String,
        waiting: bool,
    ) -> Result<(), ProductStoreError> {
        self.with_connection(move |conn| {
            let status = if waiting { "waiting_approval" } else { "running" };
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtask_attempts SET status=?2 WHERE job_id=?1 AND status IN ('running','waiting_approval')",
                params![job_id, status],
            )
            .map_err(storage_error)?;
            tx.execute(
                r#"UPDATE product_subtasks SET status=?2, updated_at=?3
                   WHERE task_id=(SELECT task_id FROM product_subtask_attempts WHERE job_id=?1 ORDER BY attempt_no DESC LIMIT 1)
                     AND desired_stop=0
                     AND status IN ('queued','running','waiting_approval')"#,
                params![job_id, status, now()],
            )
            .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn request_stop(
        &self,
        task_id: String,
    ) -> Result<Option<Subtask>, ProductStoreError> {
        let update_id = task_id.clone();
        self.with_connection(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtasks SET desired_stop=1, status=CASE WHEN status IN ('completed','failed','stopped','interrupted','needs_attention') THEN status ELSE 'stopping' END, updated_at=?2 WHERE task_id=?1",
                params![update_id, now()],
            )
            .map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtask_attempts SET status='stopped', error_code='stopped', error_message='Stopped before execution', finished_at=?2 WHERE task_id=?1 AND job_id IS NULL AND status='queued'",
                params![update_id, now()],
            ).map_err(storage_error)?;
            tx.execute(
                "UPDATE product_subtasks SET status='stopped' WHERE task_id=?1 AND status='stopping' AND NOT EXISTS(SELECT 1 FROM product_subtask_attempts WHERE task_id=?1 AND status IN ('queued','running','waiting_approval','stopping'))",
                [&update_id],
            ).map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(())
        })
        .await?;
        self.get_task_with_usage(task_id).await
    }

    pub async fn finish_attempt(
        &self,
        completion: AttemptCompletion,
    ) -> Result<(), ProductStoreError> {
        let usage_json = serde_json::to_string(&completion.usage).map_err(storage_error)?;
        let files_json = rove_foundation::secrets::registry()
            .redact_json_text(&serde_json::to_string(&completion.files).map_err(storage_error)?);
        let run_id = completion.run_id;
        let status = completion.status;
        let result_text = completion.result_text.as_deref().map(safe_text);
        let error_code = completion.error_code.as_deref().map(safe_text);
        let error_message = completion.error_message.as_deref().map(safe_text);
        self.with_connection(move |conn| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;
            let now = now();
            let task_id = tx
                .query_row(
                    "SELECT task_id FROM product_subtask_attempts WHERE run_id=?1",
                    [&run_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            let Some(task_id) = task_id else {
                tx.commit().map_err(storage_error)?;
                return Ok(());
            };
            let desired_stop: bool = tx.query_row(
                "SELECT desired_stop FROM product_subtasks WHERE task_id=?1", [&task_id], |row| row.get(0),
            ).map_err(storage_error)?;
            let final_status = if desired_stop { SubtaskStatus::Stopped } else { status };
            let changed = tx.execute(
                r#"UPDATE product_subtask_attempts SET status=?2, result_text=?3,
                    error_code=?4, error_message=?5, usage_json=?6, files_json=?7,
                    finished_at=?8 WHERE run_id=?1 AND status IN ('running','waiting_approval','stopping')"#,
                params![
                    run_id,
                    final_status.as_str(),
                    result_text,
                    error_code,
                    error_message,
                    usage_json,
                    files_json,
                    now,
                ],
            )
            .map_err(storage_error)?;
            if changed == 0 {
                tx.commit().map_err(storage_error)?;
                return Ok(());
            }
            if final_status != SubtaskStatus::Completed {
                tx.execute(
                    r#"UPDATE product_subtask_attempts
                       SET status='needs_attention', error_code='predecessor_not_completed',
                           error_message='前一次运行未完成；已保留追加内容，请核对已有结果后显式重试。', finished_at=?2
                       WHERE task_id=?1 AND status='queued' AND job_id IS NULL
                         AND child_session_id=(SELECT child_session_id FROM product_subtask_attempts WHERE run_id=?3)
                         AND attempt_no>(SELECT attempt_no FROM product_subtask_attempts WHERE run_id=?3)"#,
                    params![task_id, now, run_id],
                ).map_err(storage_error)?;
            }
            tx.execute(
                r#"UPDATE product_subtask_attempts AS a
                   SET status='needs_attention', error_code='message_needs_attention',
                       error_message='追加消息未执行；请核对已有结果后显式重试。', finished_at=?2
                   WHERE a.task_id=?1 AND a.status='queued' AND a.job_id IS NULL
                     AND EXISTS(SELECT 1 FROM product_session_controls m
                       WHERE m.product_session_id=a.child_session_id AND m.status='abandoned'
                         AND m.idempotency_key=substr(a.idempotency_key,8)
                         AND a.kind='append')"#,
                params![task_id, now],
            ).map_err(storage_error)?;
            reconcile_task(&tx, &task_id, &now)?;
            tx.commit().map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    pub async fn fail_delivery(&self, attempt_id: String) -> Result<(), ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage_error)?;
            let task_id: String = tx.query_row("SELECT task_id FROM product_subtask_attempts WHERE id=?1", [&attempt_id], |row| row.get(0)).map_err(storage_error)?;
            let now = now();
            tx.execute(
                "UPDATE product_subtask_attempts SET status='needs_attention', error_code='message_delivery_failed', error_message='消息未能启动；请检查已有操作后显式重试。', finished_at=?2 WHERE id=?1 AND job_id IS NULL AND status='queued'",
                params![attempt_id, now],
            ).map_err(storage_error)?;
            reconcile_task(&tx, &task_id, &now)?;
            tx.commit().map_err(storage_error)
        }).await
    }

    pub async fn reconcile_unstarted_messages(
        &self,
        child_session_id: String,
    ) -> Result<(), ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(storage_error)?;
            let now = now();
            let task_id: Option<String> = tx.query_row(
                "SELECT task_id FROM product_subtask_attempts WHERE child_session_id=?1 LIMIT 1",
                [&child_session_id], |row| row.get(0),
            ).optional().map_err(storage_error)?;
            tx.execute(
                r#"UPDATE product_subtask_attempts AS a SET status='needs_attention',
                   error_code='message_start_failed', error_message='消息启动失败；请检查服务配置和已有操作后显式重试。', finished_at=?2
                   WHERE a.child_session_id=?1 AND a.job_id IS NULL AND a.status='queued'
                     AND EXISTS(SELECT 1 FROM product_session_controls m
                       WHERE m.product_session_id=?1 AND m.status='abandoned'
                       AND m.idempotency_key=CASE a.kind
                         WHEN 'initial' THEN 'initial-message:' || a.task_id
                         WHEN 'append' THEN substr(a.idempotency_key,8)
                         WHEN 'retry' THEN 'retry-message:' || substr(a.idempotency_key,7) END)"#,
                params![child_session_id, now],
            ).map_err(storage_error)?;
            if let Some(task_id) = task_id {
                reconcile_task(&tx, &task_id, &now)?;
            }
            tx.commit().map_err(storage_error)
        }).await
    }

    pub async fn fail_launch(
        &self,
        task_id: &str,
        code: &str,
        message: &str,
    ) -> Result<(), ProductStoreError> {
        let task_id = task_id.to_string();
        let code = code.to_string();
        let message = safe_text(message);
        self.with_connection(move |conn| {
            let now = now();
            conn.execute(
                r#"UPDATE product_subtask_attempts SET status='failed', error_code=?2,
                    error_message=?3, finished_at=?4
                   WHERE task_id=?1 AND attempt_no=(SELECT current_attempt_no FROM product_subtasks WHERE task_id=?1)"#,
                params![task_id, code, message, now],
            )
            .map_err(storage_error)?;
            conn.execute(
                r#"UPDATE product_subtasks SET status='failed', error_code=?2,
                    error_message=?3, updated_at=?4 WHERE task_id=?1"#,
                params![task_id, code, message, now],
            )
            .map_err(storage_error)?;
            Ok(())
        })
        .await
    }

    /// Synchronous startup variant for the API's non-async constructor.
    pub fn recover_interrupted_blocking(&self) -> Result<usize, ProductStoreError> {
        let mut conn = Connection::open(&self.path).map_err(storage_error)?;
        conn.busy_timeout(Duration::from_millis(30_000))
            .map_err(storage_error)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(storage_error)?;
        if !table_exists(&conn, "product_subtask_attempts")? {
            return Ok(0);
        }
        recover_interrupted_conn(&mut conn)
    }

    /// Startup reconciliation: no process-local execution survives a restart.
    /// Completed rows are untouched; active rows become explicitly
    /// interrupted/needs_attention and require an explicit safe retry.
    pub async fn recover_interrupted(&self) -> Result<usize, ProductStoreError> {
        self.with_connection(|conn| {
            if !table_exists(conn, "product_subtask_attempts")? {
                return Ok(0);
            }
            recover_interrupted_conn(conn)
        })
        .await
    }
}

fn reconcile_task(
    conn: &Connection,
    task_id: &str,
    timestamp: &str,
) -> Result<(), ProductStoreError> {
    conn.execute(
        r#"UPDATE product_subtasks SET
           status=CASE
             WHEN EXISTS(SELECT 1 FROM product_subtask_attempts a WHERE a.task_id=?1
               AND a.job_id IS NOT NULL AND a.status IN ('running','waiting_approval','stopping'))
             THEN CASE WHEN desired_stop=1 THEN 'stopping' ELSE
               (SELECT a.status FROM product_subtask_attempts a WHERE a.task_id=?1
                AND a.job_id IS NOT NULL AND a.status IN ('running','waiting_approval','stopping')
                ORDER BY attempt_no DESC LIMIT 1) END
             WHEN desired_stop=1 THEN 'stopped'
             ELSE (SELECT a.status FROM product_subtask_attempts a
               WHERE a.task_id=?1 AND a.attempt_no=current_attempt_no) END,
           result_text=(SELECT a.result_text FROM product_subtask_attempts a WHERE a.task_id=?1 AND a.attempt_no=current_attempt_no),
           error_code=(SELECT a.error_code FROM product_subtask_attempts a WHERE a.task_id=?1 AND a.attempt_no=current_attempt_no),
           error_message=(SELECT a.error_message FROM product_subtask_attempts a WHERE a.task_id=?1 AND a.attempt_no=current_attempt_no),
           files_json=(SELECT a.files_json FROM product_subtask_attempts a WHERE a.task_id=?1 AND a.attempt_no=current_attempt_no),
           updated_at=?2 WHERE task_id=?1"#,
        params![task_id, timestamp],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn recover_interrupted_conn(conn: &mut Connection) -> Result<usize, ProductStoreError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let now = now();
    tx.execute(
        "UPDATE product_session_controls SET status='abandoned', abandoned_reason='collaboration interrupted by runtime restart' WHERE status IN ('pending','accepted') AND product_session_id IN (SELECT child_session_id FROM product_subtask_attempts WHERE status IN ('queued','running','waiting_approval','stopping'))",
        [],
    ).map_err(storage_error)?;
    let changed = tx
        .execute(
            r#"UPDATE product_subtask_attempts
               SET status='interrupted', finished_at=COALESCE(finished_at,?1)
               WHERE status IN ('queued','running','waiting_approval','stopping')"#,
            [&now],
        )
        .map_err(storage_error)?;
    tx.execute(
        r#"UPDATE product_subtasks
           SET status=CASE WHEN desired_stop=1 THEN 'stopped' ELSE 'interrupted' END,
               error_code=CASE WHEN desired_stop=1 THEN error_code ELSE 'runtime_restarted' END,
               error_message=CASE WHEN desired_stop=1 THEN error_message ELSE '服务重启中断了执行；已保留记录和文件，请检查后显式重试。' END,
               updated_at=?1
           WHERE status IN ('queued','running','waiting_approval','stopping')"#,
        [&now],
    )
    .map_err(storage_error)?;
    tx.execute(
        "UPDATE product_task_groups SET status='interrupted', updated_at=?1 WHERE status IN ('queued','running','waiting_approval')",
        [&now],
    )
    .map_err(storage_error)?;
    tx.commit().map_err(storage_error)?;
    Ok(changed)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, ProductStoreError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

fn insert_task(tx: &Connection, task: &NewSubtask, now: &str) -> Result<(), ProductStoreError> {
    let role_json = rove_foundation::secrets::registry()
        .redact_json_text(&serde_json::to_string(&task.role).map_err(storage_error)?);
    tx.execute(
        r#"INSERT INTO product_subtasks(
            task_id, group_id, child_session_id, role_id, role_name, role_version,
            role_snapshot_json, title, prompt, status, desired_stop,
            current_attempt_no, files_json, created_at, updated_at
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'queued',0,1,'[]',?10,?10)"#,
        params![
            task.id,
            task.group_id,
            task.child_session_id,
            task.role.id,
            safe_text(&task.role.name),
            task.role.revision,
            role_json,
            safe_text(&task.title),
            safe_text(&task.prompt),
            now,
        ],
    )
    .map_err(storage_error)?;
    tx.execute(
        r#"INSERT INTO product_subtask_attempts(
            id, task_id, attempt_no, kind, child_session_id, status,
            idempotency_key, files_json, created_at
        ) VALUES (?1,?2,1,?3,?4,'queued',?5,'[]',?6)"#,
        params![
            task.attempt_id,
            task.id,
            task.attempt_kind,
            task.child_session_id,
            task.idempotency_key,
            now,
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn task_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Subtask> {
    let role_json: String = row.get(6)?;
    let role: AgentRole = serde_json::from_str(&role_json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let files_json: String = row.get(15)?;
    let files = serde_json::from_str(&files_json).unwrap_or_default();
    redact_record(Subtask {
        id: row.get(0)?,
        group_id: row.get(1)?,
        child_session_id: row.get(2)?,
        role_id: row.get(3)?,
        role_name: row.get(4)?,
        role_version: row.get(5)?,
        role,
        title: row.get(7)?,
        prompt: row.get(8)?,
        status: SubtaskStatus::parse(&row.get::<_, String>(9)?),
        desired_stop: row.get::<_, i64>(10)? != 0,
        current_attempt_no: row.get::<_, u32>(11)?,
        result_text: row.get(12)?,
        error_code: row.get(13)?,
        error_message: row.get(14)?,
        files,
        usage: CollaborationUsage::default(),
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
    .map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

fn attempt_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SubtaskAttempt> {
    let usage_json: Option<String> = row.get(11)?;
    let usage = usage_json
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    let files_json: String = row.get(12)?;
    let files = serde_json::from_str(&files_json).unwrap_or_default();
    redact_record(SubtaskAttempt {
        id: row.get(0)?,
        task_id: row.get(1)?,
        attempt_no: row.get(2)?,
        kind: row.get(3)?,
        child_session_id: row.get(4)?,
        job_id: row.get(5)?,
        run_id: row.get(6)?,
        status: SubtaskStatus::parse(&row.get::<_, String>(7)?),
        idempotency_key: row.get(16)?,
        error_code: row.get(8)?,
        error_message: row.get(9)?,
        result_text: row.get(10)?,
        usage,
        files,
        created_at: row.get(13)?,
        started_at: row.get(14)?,
        finished_at: row.get(15)?,
    })
    .map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

fn group_status(tasks: &[Subtask]) -> String {
    if tasks.is_empty() {
        return "queued".to_string();
    }
    if tasks
        .iter()
        .any(|task| task.status == SubtaskStatus::Stopping)
    {
        return "stopping".to_string();
    }
    if tasks.iter().any(|task| {
        matches!(
            task.status,
            SubtaskStatus::Running | SubtaskStatus::Queued | SubtaskStatus::WaitingApproval
        )
    }) {
        if tasks
            .iter()
            .any(|task| task.status == SubtaskStatus::WaitingApproval)
        {
            return "waiting_approval".to_string();
        }
        return "running".to_string();
    }
    let completed = tasks
        .iter()
        .filter(|task| task.status == SubtaskStatus::Completed)
        .count();
    let stopped = tasks
        .iter()
        .filter(|task| task.status == SubtaskStatus::Stopped)
        .count();
    let failed = tasks.len() - completed - stopped;
    if completed == tasks.len() {
        "completed".to_string()
    } else if stopped == tasks.len() {
        "stopped".to_string()
    } else if completed > 0 {
        "partial".to_string()
    } else if failed > 0 {
        "failed".to_string()
    } else {
        "interrupted".to_string()
    }
}

fn validate_new_role(input: AgentRoleInput) -> Result<AgentRole, ProductStoreError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.len() > 80 {
        return Err(invalid("role name must be 1..=80 bytes"));
    }
    if input.description.len() > 2_000 || input.instructions.len() > 32_000 {
        return Err(invalid("role description or instructions are too long"));
    }
    if !(1..=256).contains(&input.max_steps) {
        return Err(invalid("max_steps must be between 1 and 256"));
    }
    let mut capabilities = input.capabilities;
    capabilities.sort();
    capabilities.dedup();
    let skill_refs = crate::normalize_skill_refs(input.skill_refs)?;
    if capabilities.len() > 64
        || capabilities
            .iter()
            .any(|capability| capability.is_empty() || capability.len() > 128)
    {
        return Err(invalid("invalid role capability list"));
    }
    let timestamp = now();
    redact_record(AgentRole {
        id: ulid::Ulid::new().to_string(),
        name,
        description: input.description.trim().to_string(),
        instructions: input.instructions.trim().to_string(),
        profile_id: input.profile_id.filter(|value| !value.trim().is_empty()),
        model: input.model.filter(|value| !value.trim().is_empty()),
        capabilities,
        skill_refs,
        max_steps: input.max_steps,
        revision: 1,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    })
    .map_err(storage_error)
}

fn safe_text(text: &str) -> String {
    rove_foundation::secrets::registry().redact_text(text)
}

fn redact_record<T: Serialize + serde::de::DeserializeOwned>(
    record: T,
) -> Result<T, serde_json::Error> {
    let json = serde_json::to_string(&record)?;
    serde_json::from_str(&rove_foundation::secrets::registry().redact_json_text(&json))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn invalid(message: &str) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductInvalidInput, message)
}

fn not_found() -> ProductStoreError {
    ProductStoreError::new(
        ProductErrorCode::ProductNotFound,
        "collaboration record not found",
    )
}

fn storage_error(error: impl std::fmt::Display) -> ProductStoreError {
    tracing::warn!("collaboration store database error: {error}");
    ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "collaboration store operation failed",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CreateProductMessageRequest, CreateProductSessionRequest, CreateProductWorkspaceRequest,
        ProductSessionId, ProductStore, ProductWorkspaceKind,
    };
    use rusqlite::Connection;

    #[test]
    fn cancelled_database_waiter_retains_its_host_guard_until_worker_finishes() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            });
            entered_rx.await.unwrap();
            let guard = std::sync::Arc::new(());
            let weak_guard = std::sync::Arc::downgrade(&guard);
            let collaboration = CollaborationStore::new(temp.path().join("product.sqlite"))
                .with_lifetime_guard(guard.clone());
            {
                let operation = collaboration.with_connection(|_| Ok(()));
                tokio::pin!(operation);
                assert!(
                    std::future::poll_fn(|cx| std::task::Poll::Ready(
                        operation.as_mut().poll(cx).is_pending()
                    ))
                    .await
                );
            }
            drop(collaboration);
            drop(guard);
            assert!(weak_guard.upgrade().is_some());
            release_tx.send(()).unwrap();
            blocker.await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while weak_guard.upgrade().is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        });
    }

    fn role_input(revision: Option<u64>) -> AgentRoleInput {
        AgentRoleInput {
            name: "Reviewer".to_string(),
            description: String::new(),
            instructions: String::new(),
            profile_id: None,
            model: None,
            capabilities: vec!["files.read".to_string()],
            skill_refs: Vec::new(),
            max_steps: 16,
            expected_revision: revision,
        }
    }

    async fn fixture() -> (
        tempfile::TempDir,
        std::sync::Arc<dyn ProductStore>,
        CollaborationStore,
        ProductSessionId,
    ) {
        let temp = tempfile::TempDir::new().unwrap();
        let store =
            crate::store::open_product_store(temp.path().join("product.sqlite"), 5_000).unwrap();
        let workspace = store
            .create_workspace(CreateProductWorkspaceRequest {
                root: std::fs::canonicalize(temp.path()).unwrap(),
                kind: ProductWorkspaceKind::Folder,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let parent = store
            .create_session(CreateProductSessionRequest {
                workspace_id: workspace.id.clone(),
                title: None,
            })
            .await
            .unwrap();
        let child = store
            .create_session(CreateProductSessionRequest {
                workspace_id: workspace.id,
                title: None,
            })
            .await
            .unwrap();
        let collaboration = CollaborationStore::new(temp.path().join("product.sqlite"));
        let role = collaboration.create_role(role_input(None)).await.unwrap();
        collaboration
            .mark_child_session(child.id.to_string())
            .await
            .unwrap();
        collaboration
            .insert_group(
                NewTaskGroup {
                    id: "group".to_string(),
                    parent_session_id: parent.id.to_string(),
                    parent_job_id: None,
                    parent_run_id: None,
                    parent_call_id: "call".to_string(),
                    title: "Test".to_string(),
                    idempotency_key: "group-key".to_string(),
                },
                vec![NewSubtask {
                    id: "task".to_string(),
                    group_id: "group".to_string(),
                    child_session_id: child.id.to_string(),
                    role,
                    title: "Review".to_string(),
                    prompt: "Read the file".to_string(),
                    attempt_id: "initial".to_string(),
                    attempt_kind: "initial".to_string(),
                    idempotency_key: Some("initial".to_string()),
                }],
            )
            .await
            .unwrap();
        (temp, store, collaboration, child.id)
    }

    fn next_attempt(child: &ProductSessionId, kind: &str, key: &str) -> NewAttempt {
        NewAttempt {
            id: key.to_string(),
            task_id: "task".to_string(),
            kind: kind.to_string(),
            child_session_id: child.to_string(),
            idempotency_key: Some(key.to_string()),
        }
    }

    fn completion(run: &str, status: SubtaskStatus) -> AttemptCompletion {
        AttemptCompletion {
            run_id: run.to_string(),
            status,
            result_text: Some(run.to_string()),
            error_code: None,
            error_message: None,
            usage: CollaborationUsage::default(),
            files: vec![format!("{run}.md")],
        }
    }

    #[tokio::test]
    async fn concurrent_role_edits_only_accept_one_expected_revision() {
        let (_temp, _store, collaboration, _child) = fixture().await;
        let role = collaboration.list_roles().await.unwrap().pop().unwrap();
        let (a, b) = tokio::join!(
            collaboration.update_role(role.id.clone(), role_input(Some(role.revision))),
            collaboration.update_role(role.id.clone(), role_input(Some(role.revision))),
        );
        assert_ne!(a.is_ok(), b.is_ok());
        assert_eq!(
            a.err().or_else(|| b.err()).unwrap().code,
            ProductErrorCode::ProductRevisionConflict
        );
        assert_eq!(
            collaboration.list_roles().await.unwrap()[0].revision,
            role.revision + 1
        );
    }

    #[tokio::test]
    async fn concurrent_retries_claim_one_attempt_and_same_key_replays() {
        let (_temp, _store, collaboration, child) = fixture().await;
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".to_string(), "run".to_string())
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("run", SubtaskStatus::Failed))
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            collaboration.create_attempt(next_attempt(&child, "retry", "retry-a")),
            collaboration.create_attempt(next_attempt(&child, "retry", "retry-b")),
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let accepted = a.ok().or_else(|| b.ok()).unwrap();
        let replay = collaboration
            .create_attempt(next_attempt(&child, "retry", &accepted.id))
            .await
            .unwrap();
        assert_eq!(replay.id, accepted.id);
        assert_eq!(
            collaboration
                .list_attempts("task".to_string())
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn stopping_with_a_queued_append_preserves_the_active_job_and_blocks_the_successor() {
        let (_temp, _store, collaboration, child) = fixture().await;
        collaboration
            .bind_attempt_to_run(
                child.to_string(),
                "active-job".to_string(),
                "active-run".to_string(),
            )
            .await
            .unwrap();
        collaboration
            .create_attempt(next_attempt(&child, "append", "append"))
            .await
            .unwrap();
        let task = collaboration
            .request_stop("task".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.status, SubtaskStatus::Stopping);
        let attempts = collaboration
            .list_attempts("task".to_string())
            .await
            .unwrap();
        assert_eq!(attempts[0].job_id.as_deref(), Some("active-job"));
        assert_eq!(attempts[1].status, SubtaskStatus::Stopped);
        assert!(
            !collaboration
                .bind_attempt_to_run(
                    child.to_string(),
                    "stray-job".to_string(),
                    "stray-run".to_string()
                )
                .await
                .unwrap()
        );
        collaboration
            .finish_attempt(completion("active-run", SubtaskStatus::Stopped))
            .await
            .unwrap();
        assert_eq!(
            collaboration
                .get_task("task".to_string())
                .await
                .unwrap()
                .unwrap()
                .status,
            SubtaskStatus::Stopped
        );
    }

    #[tokio::test]
    async fn late_completion_cannot_overwrite_a_newer_attempt() {
        let (_temp, _store, collaboration, child) = fixture().await;
        collaboration
            .bind_attempt_to_run(
                child.to_string(),
                "old-job".to_string(),
                "old-run".to_string(),
            )
            .await
            .unwrap();
        collaboration
            .create_attempt(next_attempt(&child, "append", "append"))
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("old-run", SubtaskStatus::Completed))
            .await
            .unwrap();
        assert_eq!(
            collaboration
                .get_task("task".to_string())
                .await
                .unwrap()
                .unwrap()
                .status,
            SubtaskStatus::Queued
        );
        collaboration
            .bind_attempt_to_run(
                child.to_string(),
                "new-job".to_string(),
                "new-run".to_string(),
            )
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("new-run", SubtaskStatus::Completed))
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("old-run", SubtaskStatus::Failed))
            .await
            .unwrap();
        let task = collaboration
            .get_task("task".to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.status, SubtaskStatus::Completed);
        assert_eq!(task.result_text.as_deref(), Some("new-run"));
    }

    #[tokio::test]
    async fn restart_freezes_a_child_message_persisted_before_run_reservation() {
        let (_temp, store, collaboration, child) = fixture().await;
        let (message, _) = store
            .create_message(
                &child,
                CreateProductMessageRequest {
                    content: "must not execute automatically".to_string(),
                    idempotency_key: Some("queued".to_string()),
                    attachments: Vec::new(),
                    workbench: None,
                },
            )
            .await
            .unwrap();
        assert!(
            store
                .list_idle_sessions_with_pending_followups()
                .await
                .unwrap()
                .contains(&child)
        );
        assert_eq!(collaboration.recover_interrupted().await.unwrap(), 1);
        assert!(
            !store
                .list_idle_sessions_with_pending_followups()
                .await
                .unwrap()
                .contains(&child)
        );
        assert_eq!(
            store.get_message(&child, &message.id).await.unwrap().status,
            crate::ProductMessageStatus::NeedsAttention
        );
        assert_eq!(
            collaboration
                .get_task("task".to_string())
                .await
                .unwrap()
                .unwrap()
                .status,
            SubtaskStatus::Interrupted
        );
        assert!(
            !collaboration
                .bind_attempt_to_run(child.to_string(), "stray".to_string(), "stray".to_string())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn append_preserves_active_approval_and_failed_predecessor_is_recoverable() {
        let (_temp, store, collaboration, child) = fixture().await;
        let claim = store.claim_session_turn(&child).await.unwrap();
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".into(), "run".into())
            .await
            .unwrap();
        collaboration
            .set_waiting_approval("job".into(), true)
            .await
            .unwrap();
        collaboration
            .create_attempt(next_attempt(&child, "append", "append:key"))
            .await
            .unwrap();
        assert_eq!(
            collaboration
                .get_task("task".into())
                .await
                .unwrap()
                .unwrap()
                .status,
            SubtaskStatus::WaitingApproval
        );
        let (message, _) = store
            .create_message(
                &child,
                CreateProductMessageRequest {
                    content: "Follow up after the current run".into(),
                    idempotency_key: Some("key".into()),
                    attachments: Vec::new(),
                    workbench: None,
                },
            )
            .await
            .unwrap();
        store
            .finish_session_turn_and_abandon_pending_controls(
                &claim.claim_id,
                None,
                crate::ProductSessionStatus::NeedsAttention,
                Some(crate::ProductSessionOutcome::Failed),
                "run failed",
            )
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("run", SubtaskStatus::Failed))
            .await
            .unwrap();
        let detail = collaboration
            .task_detail("task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.task.status, SubtaskStatus::NeedsAttention);
        assert_eq!(detail.attempts[0].status, SubtaskStatus::Failed);
        assert_eq!(detail.attempts[1].status, SubtaskStatus::NeedsAttention);
        assert_eq!(
            store.get_message(&child, &message.id).await.unwrap().status,
            crate::ProductMessageStatus::NeedsAttention
        );
        assert!(
            !collaboration
                .bind_attempt_to_run(child.to_string(), "stray".into(), "stray".into())
                .await
                .unwrap()
        );
        collaboration
            .create_attempt(next_attempt(&child, "retry", "explicit-retry"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn stop_wins_a_racing_successful_final_and_keeps_the_result() {
        let (_temp, _store, collaboration, child) = fixture().await;
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".into(), "run".into())
            .await
            .unwrap();
        collaboration.request_stop("task".into()).await.unwrap();
        collaboration
            .finish_attempt(completion("run", SubtaskStatus::Completed))
            .await
            .unwrap();
        let detail = collaboration
            .task_detail("task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.task.status, SubtaskStatus::Stopped);
        assert_eq!(detail.attempts[0].status, SubtaskStatus::Stopped);
        assert_eq!(detail.task.result_text.as_deref(), Some("run"));
    }

    #[tokio::test]
    async fn parent_deletion_requires_children_and_their_turn_claims_to_finish() {
        let (_temp, store, collaboration, child) = fixture().await;
        let parent: ProductSessionId = collaboration
            .get_group("group".into())
            .await
            .unwrap()
            .unwrap()
            .parent_session_id
            .parse()
            .unwrap();
        assert_eq!(
            store.delete_session(&parent).await.unwrap_err().code,
            ProductErrorCode::ProductSessionActive
        );
        let claim = store.claim_session_turn(&child).await.unwrap();
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".into(), "run".into())
            .await
            .unwrap();
        collaboration
            .finish_attempt(completion("run", SubtaskStatus::Completed))
            .await
            .unwrap();
        assert_eq!(
            store.delete_session(&parent).await.unwrap_err().code,
            ProductErrorCode::ProductSessionActive
        );
        store
            .finish_session_turn(&claim.claim_id, crate::ProductSessionStatus::Idle)
            .await
            .unwrap();
        store.delete_session(&parent).await.unwrap();
        assert!(
            collaboration
                .get_task_by_child_session(child.to_string())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            collaboration
                .is_child_session(child.to_string())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn failed_delivery_does_not_leave_a_phantom_queue_or_hide_the_running_attempt() {
        let (_temp, _store, collaboration, child) = fixture().await;
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".into(), "run".into())
            .await
            .unwrap();
        let append = collaboration
            .create_attempt(next_attempt(&child, "append", "append:key"))
            .await
            .unwrap();
        collaboration.fail_delivery(append.id).await.unwrap();
        assert_eq!(
            collaboration
                .get_task("task".into())
                .await
                .unwrap()
                .unwrap()
                .status,
            SubtaskStatus::Running
        );
        collaboration
            .finish_attempt(completion("run", SubtaskStatus::Completed))
            .await
            .unwrap();
        let task = collaboration
            .get_task("task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.status, SubtaskStatus::NeedsAttention);
        assert_eq!(task.error_code.as_deref(), Some("message_delivery_failed"));
        collaboration
            .create_attempt(next_attempt(&child, "retry", "explicit-retry"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn abandoned_start_without_a_supervisor_releases_the_attempt_for_explicit_retry() {
        let (_temp, store, collaboration, child) = fixture().await;
        let (message, _) = store
            .create_message(
                &child,
                CreateProductMessageRequest {
                    content: "Start this task".into(),
                    idempotency_key: Some("initial-message:task".into()),
                    attachments: Vec::new(),
                    workbench: None,
                },
            )
            .await
            .unwrap();
        let claim = store
            .claim_next_followup_turn(&child)
            .await
            .unwrap()
            .unwrap();
        store
            .abandon_followup_turn(&claim.turn.claim_id, &message.id, "provider unavailable")
            .await
            .unwrap();
        collaboration
            .reconcile_unstarted_messages(child.to_string())
            .await
            .unwrap();
        let detail = collaboration
            .task_detail("task".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.task.status, SubtaskStatus::NeedsAttention);
        assert_eq!(
            detail.attempts[0].error_code.as_deref(),
            Some("message_start_failed")
        );
        assert!(detail.attempts[0].job_id.is_none());
        assert!(
            !collaboration
                .bind_attempt_to_run(child.to_string(), "stray".into(), "stray".into())
                .await
                .unwrap()
        );
        collaboration
            .create_attempt(next_attempt(&child, "retry", "explicit-retry"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn registered_credentials_are_redacted_before_result_persistence_and_on_reads() {
        let (temp, _store, collaboration, child) = fixture().await;
        let canary = "collaboration-credential-canary-92aa6c4b";
        assert!(rove_foundation::secrets::registry().register_value(canary));
        let role = collaboration.list_roles().await.unwrap().pop().unwrap();
        let mut input = role_input(Some(role.revision));
        input.instructions = format!("Never echo {canary}");
        let updated = collaboration.update_role(role.id, input).await.unwrap();
        assert!(!updated.instructions.contains(canary));
        collaboration
            .bind_attempt_to_run(child.to_string(), "job".into(), "run".into())
            .await
            .unwrap();
        let mut result = completion("run", SubtaskStatus::Completed);
        result.result_text = Some(format!("Answer containing {canary}"));
        collaboration.finish_attempt(result).await.unwrap();
        let conn = Connection::open(temp.path().join("product.sqlite")).unwrap();
        let persisted: String = conn
            .query_row(
                "SELECT result_text FROM product_subtask_attempts WHERE run_id='run'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!persisted.contains(canary));
        assert!(persisted.contains(rove_foundation::secrets::KNOWN_SECRET_MARKER));
        conn.execute("UPDATE product_subtasks SET prompt=?1", [canary])
            .unwrap();
        conn.execute(
            "UPDATE product_subtask_attempts SET result_text=?1",
            [canary],
        )
        .unwrap();
        let detail = collaboration
            .task_detail("task".into())
            .await
            .unwrap()
            .unwrap();
        assert!(!serde_json::to_string(&detail).unwrap().contains(canary));
    }

    #[test]
    fn legacy_role_json_decodes_with_empty_skill_refs() {
        let role: AgentRole = serde_json::from_value(serde_json::json!({
            "id": "role-legacy",
            "name": "Legacy",
            "description": "",
            "instructions": "",
            "capabilities": ["files.read"],
            "max_steps": 16,
            "revision": 1,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(role.skill_refs.is_empty());
        let input: AgentRoleInput = serde_json::from_value(serde_json::json!({
            "name": "Legacy",
            "capabilities": [],
            "max_steps": 16
        }))
        .unwrap();
        assert!(input.skill_refs.is_empty());
    }

    #[tokio::test]
    async fn role_skill_refs_are_normalized_and_frozen_into_task_snapshots() {
        let (_temp, _store, collaboration, child) = fixture().await;
        let mut input = role_input(None);
        input.name = "Skill reviewer".to_string();
        input.skill_refs = vec![
            " workspace:review ".to_string(),
            "global:source-check".to_string(),
            "global:source-check".to_string(),
        ];
        let role = collaboration.create_role(input).await.unwrap();
        assert_eq!(
            role.skill_refs,
            vec!["global:source-check", "workspace:review"]
        );
        let parent_session_id = collaboration
            .task_detail("task".to_string())
            .await
            .unwrap()
            .unwrap()
            .parent_session_id;
        collaboration
            .insert_group(
                NewTaskGroup {
                    id: "skill-group".to_string(),
                    parent_session_id,
                    parent_job_id: None,
                    parent_run_id: None,
                    parent_call_id: "skill-call".to_string(),
                    title: "Skill snapshot".to_string(),
                    idempotency_key: "skill-group-key".to_string(),
                },
                vec![NewSubtask {
                    id: "skill-task".to_string(),
                    group_id: "skill-group".to_string(),
                    child_session_id: child.to_string(),
                    role: role.clone(),
                    title: "Review".to_string(),
                    prompt: "Read with Skills".to_string(),
                    attempt_id: "skill-initial".to_string(),
                    attempt_kind: "initial".to_string(),
                    idempotency_key: Some("skill-initial".to_string()),
                }],
            )
            .await
            .unwrap();
        let snapshot = collaboration
            .task_detail("skill-task".to_string())
            .await
            .unwrap()
            .unwrap()
            .task
            .role;
        assert_eq!(snapshot.skill_refs, role.skill_refs);
        let stored_json: String = Connection::open(_temp.path().join("product.sqlite"))
            .unwrap()
            .query_row(
                "SELECT role_snapshot_json FROM product_subtasks WHERE task_id='skill-task'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(stored_json.contains("global:source-check"));
    }

    #[test]
    fn startup_recovery_is_safe_before_collaboration_migration_exists() {
        let temp = tempfile::NamedTempFile::new().unwrap();
        Connection::open(temp.path()).unwrap();

        let store = super::CollaborationStore::new(temp.path());
        assert_eq!(store.recover_interrupted_blocking().unwrap(), 0);
    }
}
