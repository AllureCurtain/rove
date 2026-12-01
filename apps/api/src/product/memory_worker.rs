//! Background memory worker tick: drains durable erasure and maintenance jobs
//! for every product workspace that opted into the SQLite memory authority.
//!
//! Same shape as the scheduled-task scheduler: fire-and-forget, bounded per
//! tick, cancelled by the state's shutdown token. Each tick is a bounded scan
//! of product workspaces; one workspace's failure never stalls the rest. The
//! worker pass itself is bounded and idempotent, so overlapping with the
//! inline materialization that follows commits, the CLI `memory worker`
//! command or another rove process is safe: the queue leases and the
//! cross-process memory barrier serialize the work.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use rove_product_store::ProductStore;
use rove_state::memory::store::{self, MemoryStore};

use crate::ApiState;

const MEMORY_WORKER_TICK_SECONDS: u64 = 30;
/// Bounded scan per tick; a larger workspace fleet drains over later ticks.
const MAX_WORKSPACES_PER_TICK: usize = 32;

pub(crate) fn spawn_memory_worker_scheduler(
    store: Arc<dyn ProductStore>,
    state: ApiState,
    shutdown: CancellationToken,
    supervisors: &TaskTracker,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("no async runtime at API construction; skipping memory worker");
        return;
    };
    supervisors.spawn_on(
        async move {
            let period = Duration::from_secs(MEMORY_WORKER_TICK_SECONDS);
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                run_memory_worker_tick(&state, &store).await;
            }
        },
        &handle,
    );
}

async fn run_memory_worker_tick(state: &ApiState, store: &Arc<dyn ProductStore>) {
    let workspaces = match store.list_workspaces().await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            tracing::warn!("memory worker workspace scan failed: {error}");
            return;
        }
    };
    for workspace in workspaces.into_iter().take(MAX_WORKSPACES_PER_TICK) {
        let directory = match memory_dir_for_workspace(state, store, &workspace.id).await {
            Ok(Some(directory)) => directory,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(workspace_id = %workspace.id, "memory worker skipped a workspace: {error}");
                continue;
            }
        };
        let result = tokio::task::spawn_blocking(move || -> std::io::Result<Option<usize>> {
            if !store::sqlite_memory_enabled(&directory)? {
                return Ok(None);
            }
            let mut store = MemoryStore::open(&directory)?;
            let report = store.worker_pass()?;
            Ok(Some(
                report.completed + report.retried + report.dead_lettered,
            ))
        })
        .await;
        match result {
            Ok(Ok(Some(processed))) if processed > 0 => {
                tracing::info!(workspace_id = %workspace.id, processed, "memory worker pass processed jobs");
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(workspace_id = %workspace.id, "memory worker pass failed: {error}");
            }
            Err(error) => {
                tracing::warn!(workspace_id = %workspace.id, "memory worker task failed: {error}");
            }
        }
    }
}

/// Resolve the workspace-bounded durable memory directory without failing the
/// tick on unmanaged or unbounded workspaces.
async fn memory_dir_for_workspace(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    workspace_id: &rove_product_store::ProductWorkspaceId,
) -> Result<Option<std::path::PathBuf>, String> {
    let product_workspace = store
        .get_workspace(workspace_id)
        .await
        .map_err(|error| error.to_string())?;
    let workspace = crate::open_product_workspace(&product_workspace)
        .map_err(|_| "workspace could not be opened".to_string())?;
    let (_, config) = crate::rebased_workspace_config(state, workspace)
        .map_err(|_| "workspace config could not be loaded".to_string())?;
    match config.workspace_bounded_durable_memory_dir() {
        Ok(directory) => Ok(Some(directory)),
        Err(_) => Ok(None),
    }
}
