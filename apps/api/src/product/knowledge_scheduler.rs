//! Bounded, cancellable automatic Knowledge processing.
//!
//! Only linked sources are read from the workspace. Managed imports already have
//! authoritative bytes in StateIndex. A scan/read failure never implies deletion;
//! unchanged failed/processed fingerprints do not create repeated model calls.

use std::collections::BTreeSet;
use std::time::Duration;

use rove_product_store::{ProductWorkspace, WorkbenchControlStore, WorkspaceKnowledgeSettings};
use rove_state::knowledge::{WikiJobDetail, WikiJobStatus, WikiSource, WikiSourceStatus};
use rove_state::knowledge_store::KnowledgeStore;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    KnowledgeScanIssue, MAX_KNOWLEDGE_SOURCES, ProcessKnowledgeRequest, fingerprint,
    process_knowledge_internal, read_workspace_source, wiki_api_error, workbench_control,
    workspace_knowledge_store,
};
use crate::ApiState;

const SCHEDULER_TICK_SECONDS: u64 = 5;
const MAX_WORKSPACES_PER_TICK: usize = 16;
const MAX_SOURCES_PER_AUTOMATIC_JOB: usize = 64;

/// Parent integration point. The TaskTracker owns the task lifetime and the
/// shutdown token cancels both interval waits and the current bounded scan.
pub(crate) fn spawn_knowledge_scheduler(
    state: ApiState,
    shutdown: CancellationToken,
    supervisors: &TaskTracker,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("no async runtime; Knowledge scheduler was not started");
        return;
    };
    supervisors.spawn_on(
        async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(SCHEDULER_TICK_SECONDS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                // Await accepted work to completion inside the TaskTracker. Dropping
                // this future at a wall-clock deadline would not stop SQLite's
                // spawn_blocking commit and could release the launch lock early.
                run_due_knowledge_scans(&state, &shutdown).await;
            }
        },
        &handle,
    );
}

pub(crate) async fn run_due_knowledge_scans(state: &ApiState, shutdown: &CancellationToken) {
    // Recovery is scoped inside scan_workspace_once for each due workspace; one
    // unhealthy workspace is logged and does not block any other due workspace.
    let control = workbench_control(state);
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let due = match control.list_due_knowledge_settings(&now).await {
        Ok(due) => due,
        Err(error) => {
            tracing::warn!(error = %error, "Knowledge due-settings scan failed");
            return;
        }
    };
    for settings in due.into_iter().take(MAX_WORKSPACES_PER_TICK) {
        if shutdown.is_cancelled() {
            return;
        }
        let workspace_id = settings.workspace_id.clone();
        match scan_workspace_once(state, &control, &settings, shutdown).await {
            Ok(()) => {}
            Err(error) => {
                // Logging IDs/counts only; workspace paths and file contents never
                // enter scheduler diagnostics.
                tracing::warn!(workspace_id = %workspace_id, code = error.code, "Knowledge workspace scan failed");
            }
        }
        let observed_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if let Err(error) = control
            .mark_knowledge_scanned(
                &workspace_id,
                settings.last_scan_at.as_deref(),
                &observed_at,
            )
            .await
        {
            tracing::warn!(workspace_id = %workspace_id, error = %error, "Knowledge scan timestamp was not advanced; current settings were preserved");
        }
    }
}

async fn scan_workspace_once(
    state: &ApiState,
    _control: &WorkbenchControlStore,
    settings: &WorkspaceKnowledgeSettings,
    shutdown: &CancellationToken,
) -> Result<(), crate::ApiError> {
    let (workspace, store) = workspace_knowledge_store(state, &settings.workspace_id).await?;
    let discovery = super::watch::discover_watched_sources(&workspace, &store, shutdown).await?;
    for issue in &discovery.diagnostics {
        tracing::warn!(
            source_id = issue.source_id.as_deref().unwrap_or(""),
            code = %issue.code,
            "watched Knowledge discovery issue was retained without an unsafe deletion"
        );
    }
    if !discovery.new_source_ids.is_empty()
        || !discovery.changed_source_ids.is_empty()
        || !discovery.deleted_source_ids.is_empty()
    {
        tracing::info!(
            workspace_id = %workspace.id,
            new_sources = discovery.new_source_ids.len(),
            changed_sources = discovery.changed_source_ids.len(),
            deleted_sources = discovery.deleted_source_ids.len(),
            "watched Knowledge discovery completed"
        );
    }
    let sources = store
        .list_sources(workspace.id.as_str(), None, false, MAX_KNOWLEDGE_SOURCES)
        .await
        .map_err(wiki_api_error)?;
    let scan_errors = refresh_linked_sources(&workspace, &store, &sources, shutdown).await;
    for issue in &scan_errors {
        tracing::warn!(
            source_id = %issue.source_id,
            code = %issue.code,
            "linked Knowledge source was retained after a scan failure"
        );
    }
    if shutdown.is_cancelled() {
        return Ok(());
    }

    let refreshed = store
        .list_sources(workspace.id.as_str(), None, false, MAX_KNOWLEDGE_SOURCES)
        .await
        .map_err(wiki_api_error)?;
    let jobs = store
        .list_processing_jobs(workspace.id.as_str(), MAX_KNOWLEDGE_SOURCES)
        .await
        .map_err(wiki_api_error)?;
    let selected = dirty_unclaimed_source_ids(&refreshed, &jobs);
    if selected.is_empty() {
        return Ok(());
    }
    let response = process_knowledge_internal(
        state,
        &workspace.id,
        ProcessKnowledgeRequest {
            source_ids: selected,
            group_name: None,
            limit: Some(MAX_SOURCES_PER_AUTOMATIC_JOB as u32),
        },
    )
    .await?;
    if let Some(session) = response.session {
        tracing::info!(
            workspace_id = %workspace.id,
            job_id = %response.job.job.job_id,
            session_id = %session.session_id,
            source_count = response.manifest.len(),
            "automatic Knowledge processing session accepted"
        );
    }
    Ok(())
}

/// Refresh only successfully read linked files. Missing files, permission
/// failures, symlink escapes, oversized files, and read races are retained as
/// linked sources for a later scan; none is a deletion decision.
pub(crate) async fn refresh_linked_sources(
    workspace: &ProductWorkspace,
    store: &KnowledgeStore,
    sources: &[WikiSource],
    shutdown: &CancellationToken,
) -> Vec<KnowledgeScanIssue> {
    let mut issues = Vec::new();
    for source in sources.iter().filter(|source| {
        source.storage_kind == rove_state::knowledge::WikiSourceStorageKind::Linked
            && source.status != WikiSourceStatus::Deleted
    }) {
        if shutdown.is_cancelled() {
            break;
        }
        let path = match store.read_linked_source_path(&source.source_id).await {
            Ok(Some(path)) => path,
            Ok(None) => continue,
            Err(error) => {
                issues.push(KnowledgeScanIssue {
                    source_id: source.source_id.clone(),
                    code: error.code,
                    reason: "linked source path metadata is invalid; the file was not deleted"
                        .to_string(),
                });
                continue;
            }
        };
        let bytes = match read_workspace_source(workspace, &path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                issues.push(KnowledgeScanIssue {
                    source_id: source.source_id.clone(),
                    code: error.code.to_string(),
                    reason: "linked source could not be read safely; the file was not deleted"
                        .to_string(),
                });
                continue;
            }
        };
        let fingerprint = fingerprint(&bytes);
        if fingerprint.current_hash == source.current_hash
            && fingerprint.sha256 == source.sha256
            && fingerprint.byte_size == source.byte_size
        {
            continue;
        }
        if let Err(error) = store
            .mark_source_fingerprint(&source.source_id, fingerprint)
            .await
        {
            issues.push(KnowledgeScanIssue {
                source_id: source.source_id.clone(),
                code: error.code,
                reason:
                    "linked source fingerprint could not be persisted; the file was not deleted"
                        .to_string(),
            });
        }
    }
    issues
}

/// Current dirty revisions minus any source with a queued/running item in an
/// active batch. Failed sources have processed fingerprints and therefore do not
/// retrigger a model call until their content changes or a user resumes a job.
fn dirty_unclaimed_source_ids(sources: &[WikiSource], jobs: &[WikiJobDetail]) -> Vec<String> {
    let mut active = BTreeSet::new();
    for job in jobs {
        if !matches!(
            job.job.status,
            WikiJobStatus::Queued | WikiJobStatus::Running
        ) {
            continue;
        }
        active.extend(
            job.items
                .iter()
                .filter(|item| {
                    matches!(item.status, WikiJobStatus::Queued | WikiJobStatus::Running)
                })
                .map(|item| item.source_id.as_str()),
        );
    }
    sources
        .iter()
        .filter(|source| {
            source.status != WikiSourceStatus::Deleted
                && (source.processed_hash.as_deref() != Some(source.current_hash.as_str())
                    || source.processed_revision != Some(source.current_revision))
                && !active.contains(source.source_id.as_str())
        })
        .map(|source| source.source_id.clone())
        .take(MAX_SOURCES_PER_AUTOMATIC_JOB)
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use rove_product_store::ProductWorkspaceKind;
    use rove_state::knowledge::{WikiSourceFormat, WikiSourceMediaKind};
    use rove_state::knowledge_store::{
        WikiApplyOutcome, WikiLinkedSourceImport, WikiProcessingJobRequest, WikiSourceDescription,
    };
    use rove_state::state::index::StateIndex;

    use super::*;

    fn source(id: &str, processed: bool) -> WikiSource {
        let now = Utc::now().to_rfc3339();
        serde_json::from_value(serde_json::json!({
            "source_id":id,
            "workspace_id":"workspace",
            "group_name":"default",
            "display_name":id,
            "storage_kind":"managed",
            "path":format!("imports/{id}.txt"),
            "format":"plain_text",
            "media_kind":"document",
            "sha256":format!("sha256:{id}"),
            "byte_size":1,
            "current_revision":1,
            "current_hash":format!("sha256:{id}"),
            "processed_revision":processed.then_some(1),
            "processed_hash":processed.then(|| format!("sha256:{id}")),
            "status":"pending",
            "parser":"",
            "created_at":now,
            "updated_at":now,
        }))
        .unwrap()
    }

    #[test]
    fn automatic_selection_is_incremental_and_excludes_active_items() {
        let sources = vec![
            source("ready", true),
            source("dirty", false),
            source("active", false),
        ];
        let now = Utc::now().to_rfc3339();
        let jobs: Vec<WikiJobDetail> = serde_json::from_value(serde_json::json!([{
            "job": {
                "job_id":"job",
                "workspace_id":"workspace",
                "status":"running",
                "total_items":1,
                "finished_items":0,
                "created_at":now,
                "updated_at":now,
            },
            "items":[{
                "item_id":"item",
                "job_id":"job",
                "source_id":"active",
                "source_revision":1,
                "source_hash":"sha256:active",
                "status":"running",
                "attempt_count":1,
                "created_at":now,
                "updated_at":now,
            }],
            "attempts":[],
        }]))
        .unwrap();
        assert_eq!(dirty_unclaimed_source_ids(&sources, &jobs), vec!["dirty"]);
        let failed = sources
            .iter()
            .map(|source| {
                let mut source = source.clone();
                source.processed_hash = Some(source.current_hash.clone());
                source.processed_revision = Some(source.current_revision);
                source.status = WikiSourceStatus::Failed;
                source
            })
            .collect::<Vec<_>>();
        assert!(dirty_unclaimed_source_ids(&failed, &[]).is_empty());
    }

    #[tokio::test]
    async fn manual_refresh_observes_linked_edit_and_read_failure_preserves_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/source.txt"), "first revision").unwrap();
        let index = StateIndex::new(&temp.path().join("state"));
        index.initialize().unwrap();
        let store = KnowledgeStore::from_state_index(&index);
        let workspace_id = rove_product_store::ProductWorkspaceId::new();
        let now = Utc::now().to_rfc3339();
        let workspace = ProductWorkspace {
            id: workspace_id.clone(),
            canonical_root: root.clone(),
            kind: ProductWorkspaceKind::Folder,
            display_name: "Test".to_string(),
            pinned: false,
            last_opened_at: now.clone(),
            created_at: now.clone(),
            updated_at: now,
        };
        store
            .upsert_source_group(workspace_id.as_str(), "default", "Default")
            .await
            .unwrap();
        let initial = std::fs::read(root.join("docs/source.txt")).unwrap();
        let linked = store
            .link_source(WikiLinkedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: workspace_id.to_string(),
                    group_name: "default".to_string(),
                    display_name: "Source".to_string(),
                    path: "docs/source.txt".to_string(),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                workspace_path: "docs/source.txt".to_string(),
                fingerprint: fingerprint(&initial),
            })
            .await
            .unwrap();
        let first_job = store
            .create_processing_job(WikiProcessingJobRequest::new(workspace_id.to_string()))
            .await
            .unwrap();
        store
            .start_processing_job(
                &first_job.job.job_id,
                "session-one".to_string(),
                Some("run-one".to_string()),
            )
            .await
            .unwrap();
        let item = &first_job.items[0];
        assert!(
            store
                .mark_job_item_running(
                    &first_job.job.job_id,
                    &item.item_id,
                    &store
                        .get_processing_job(&first_job.job.job_id)
                        .await
                        .unwrap()
                        .unwrap()
                        .attempts[0]
                        .attempt_id
                        .clone()
                )
                .await
                .unwrap()
        );
        assert!(
            store
                .mark_source_text_ready(
                    &linked.source_id,
                    &linked.current_hash,
                    linked.current_revision,
                    "first revision".to_string(),
                    "utf8_passthrough",
                )
                .await
                .unwrap()
        );
        let attempt_id = store
            .get_processing_job(&first_job.job.job_id)
            .await
            .unwrap()
            .unwrap()
            .attempts[0]
            .attempt_id
            .clone();
        assert_eq!(
            store
                .apply_source_pages(
                    &first_job.job.job_id,
                    &item.item_id,
                    &attempt_id,
                    Vec::new()
                )
                .await
                .unwrap(),
            WikiApplyOutcome::Applied
        );

        std::fs::write(root.join("docs/source.txt"), "second revision").unwrap();
        let sources = store
            .list_sources(workspace_id.as_str(), None, false, 10)
            .await
            .unwrap();
        let issues =
            refresh_linked_sources(&workspace, &store, &sources, &CancellationToken::new()).await;
        assert!(issues.is_empty());
        let updated = store.get_source(&linked.source_id).await.unwrap().unwrap();
        assert_eq!(updated.current_revision, linked.current_revision + 1);
        assert_ne!(updated.current_hash, linked.current_hash);
        let second_job = store
            .create_processing_job(WikiProcessingJobRequest::new(workspace_id.to_string()))
            .await
            .unwrap();
        assert_eq!(second_job.items.len(), 1);
        assert_eq!(
            second_job.items[0].source_revision,
            updated.current_revision
        );
        assert_eq!(second_job.items[0].source_hash, updated.current_hash);

        std::fs::remove_file(root.join("docs/source.txt")).unwrap();
        let issues = refresh_linked_sources(
            &workspace,
            &store,
            std::slice::from_ref(&updated),
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(issues.len(), 1);
        let retained = store.get_source(&linked.source_id).await.unwrap().unwrap();
        assert_ne!(retained.status, WikiSourceStatus::Deleted);
        assert_eq!(retained.current_hash, updated.current_hash);
    }
}
