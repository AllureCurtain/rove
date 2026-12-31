//! Multi-file text patches through the existing workspace and approval ports.

use async_trait::async_trait;
use rove_core::{
    Tool, ToolContext, ToolDescriptor, ToolError, ToolMutation, ToolMutationOperation, ToolOutput,
    ToolOutputEnvelope, ToolResultOutcome,
};
use rove_foundation::environment::{EnvironmentError, WorkspaceFileSystem};
use rove_tools_text::{FileChange, FileChangeKind, FileOperation};
use serde_json::Value;

use crate::coding;
use crate::patch_preflight::{self, PatchInput};

#[derive(Default)]
pub struct ApplyPatchTool;

#[async_trait]
impl Tool for ApplyPatchTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "apply_patch".into(),
            description: "Apply a bounded multi-file UTF-8 patch using *** Begin Patch, *** Add File: path (+ lines), *** Update File: path (@@ hunks), optional *** Move to: path, *** Delete File: path, and *** End Patch. Use read_file before modifying existing files and cover each hunk including context. Legacy full-file observations are optional. New destinations must not exist. All changes are validated before writing; a mid-write failure is explicitly partial or indeterminate, never automatically retried.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "patch": {"type": "string", "minLength": 1, "maxLength": 262144},
                    "observations": {"type": "array", "maxItems": 128, "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "minLength": 1, "maxLength": 4096},
                            "observation_id": {"type": "string", "minLength": 1, "maxLength": 256},
                            "version": {"type": "string", "minLength": 1, "maxLength": 128}
                        },
                        "required": ["path", "observation_id", "version"],
                        "additionalProperties": false
                    }}
                },
                "required": ["patch"],
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.fs.apply_patch".into()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let services = coding::writable_services(ctx)?;
        let input: PatchInput =
            serde_json::from_value(args).map_err(|e| patch_preflight::invalid(&e.to_string()))?;
        let (plan, mut coverage) =
            patch_preflight::prepare(services, input, ctx.extension()).await?;
        let filesystem = services.environment.filesystem();
        let mut mutations = Vec::new();
        let mut completed = Vec::new();
        let mut diff_budget = 64 * 1024;
        for change in &plan.changes {
            if ctx.cancel_token.is_cancelled() {
                return Ok(stopped(
                    ToolResultOutcome::Cancelled,
                    "cancelled before the next file operation",
                    change,
                    mutations,
                    &completed,
                ));
            }
            if let Err(error) = verify_current(filesystem, change).await {
                return Ok(stopped(
                    ToolResultOutcome::Partial,
                    &error.to_string(),
                    change,
                    mutations,
                    &completed,
                ));
            }
            if let Err(error) =
                apply_change(filesystem, change, &mut mutations, &mut diff_budget).await
            {
                // An adapter can fail after changing bytes. Keep confirmed
                // mutations and name the uncertain path without guessing.
                return Ok(stopped(
                    ToolResultOutcome::Indeterminate,
                    &error.to_string(),
                    change,
                    mutations,
                    &completed,
                ));
            }
            if let Some(after) = &change.after {
                let ranges = coverage
                    .remove(&change.path)
                    .unwrap_or_else(|| std::iter::once(0..after.len()).collect());
                crate::file_reads::publish(
                    ctx,
                    change.move_to.as_ref().unwrap_or(&change.path),
                    &coding::version_bytes(after.as_bytes()),
                    after.len(),
                    ranges,
                );
            }
            completed.push(change.path.clone());
        }
        let mut envelope = ToolOutputEnvelope::text(
            serde_json::json!({
                "applied": true, "completed_paths": completed, "warnings": plan.warnings
            })
            .to_string(),
        );
        envelope.mutations = mutations;
        Ok(ToolOutput::from_envelope(envelope))
    }
}

async fn verify_current(
    filesystem: &dyn WorkspaceFileSystem,
    change: &FileChange,
) -> Result<(), EnvironmentError> {
    filesystem.validate_write_path(&change.path).await?;
    match &change.before {
        Some(before) => {
            let current = filesystem.read_versioned(&change.path, 1024 * 1024).await?;
            if current.bytes != before.as_bytes() {
                return Err(EnvironmentError::StaleObservation);
            }
        }
        None if filesystem.path_kind(&change.path).await?.is_some() => {
            return Err(EnvironmentError::Conflict(
                "patch destination already exists".into(),
            ));
        }
        None => {}
    }
    if let Some(destination) = &change.move_to {
        filesystem.validate_write_path(destination).await?;
        if filesystem.path_kind(destination).await?.is_some() {
            return Err(EnvironmentError::Conflict(
                "patch move destination already exists".into(),
            ));
        }
    }
    Ok(())
}

async fn apply_change(
    filesystem: &dyn WorkspaceFileSystem,
    change: &FileChange,
    mutations: &mut Vec<ToolMutation>,
    diff_budget: &mut usize,
) -> Result<(), EnvironmentError> {
    match change.kind {
        FileChangeKind::Add => {
            let after = change.after.as_deref().expect("add change has a postimage");
            filesystem.create_utf8(&change.path, after).await?;
            mutations.push(mutation(&change.path, None, Some(after), diff_budget));
        }
        FileChangeKind::Delete => {
            filesystem.delete_path(&change.path, false).await?;
            mutations.push(mutation(
                &change.path,
                change.before.as_deref(),
                None,
                diff_budget,
            ));
        }
        FileChangeKind::Update => {
            let after = change
                .after
                .as_deref()
                .expect("update change has a postimage");
            if let Some(destination) = &change.move_to {
                let before = change
                    .before
                    .as_deref()
                    .expect("update change has a preimage");
                filesystem
                    .move_path(&change.path, destination, false)
                    .await?;
                mutations.push(mutation(
                    &change.path,
                    change.before.as_deref(),
                    None,
                    diff_budget,
                ));
                mutations.push(mutation(destination, None, Some(before), diff_budget));
                if before != after {
                    filesystem.write_utf8(destination, after).await?;
                    mutations.push(mutation(
                        destination,
                        Some(before),
                        Some(after),
                        diff_budget,
                    ));
                }
            } else {
                filesystem.write_utf8(&change.path, after).await?;
                mutations.push(mutation(
                    &change.path,
                    change.before.as_deref(),
                    Some(after),
                    diff_budget,
                ));
            }
        }
    }
    Ok(())
}

fn mutation(
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
    budget: &mut usize,
) -> ToolMutation {
    let diff = if *budget >= 128 {
        let value = rove_tools_text::render_unified_diff(
            path,
            before.unwrap_or_default(),
            after.unwrap_or_default(),
            3,
            *budget,
        );
        *budget = budget.saturating_sub(value.len());
        Some(value)
    } else {
        None
    };
    ToolMutation {
        path: path.to_string(),
        operation: match (before, after) {
            (None, _) => ToolMutationOperation::Create,
            (_, None) => ToolMutationOperation::Delete,
            _ => ToolMutationOperation::Update,
        },
        diff,
        before_version: before.map(|value| coding::version_bytes(value.as_bytes())),
        after_version: after.map(|value| coding::version_bytes(value.as_bytes())),
    }
}

fn stopped(
    outcome: ToolResultOutcome,
    reason: &str,
    change: &FileChange,
    mutations: Vec<ToolMutation>,
    completed: &[String],
) -> ToolOutput {
    let mut envelope = ToolOutputEnvelope::text(serde_json::json!({
        "applied": false, "completed_paths": completed, "stopped_path": change.path,
        "destination": change.move_to, "reason": reason,
        "recovery": "Inspect current files before retrying; completed changes were not rolled back."
    }).to_string());
    envelope.outcome = outcome;
    envelope.mutations = mutations;
    ToolOutput::from_envelope(envelope)
}

/// Bounded targets for the Engine's workspace-instruction routing. This does
/// not validate or authorize the eventual tool invocation.
pub fn target_paths(patch: &str) -> Vec<String> {
    patch_preflight::parse(patch)
        .map(|parsed| {
            parsed
                .operations
                .into_iter()
                .flat_map(|operation| match operation {
                    FileOperation::Update { path, move_to, .. } => {
                        std::iter::once(path).chain(move_to).collect()
                    }
                    FileOperation::Add { path, .. } | FileOperation::Delete { path } => vec![path],
                })
                .collect()
        })
        .unwrap_or_default()
}
