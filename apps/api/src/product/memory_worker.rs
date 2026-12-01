//! Background memory worker tick: drains durable erasure jobs and executes
//! operator-authorized extraction for every product workspace that opted into
//! the SQLite memory authority.
//!
//! Same shape as the scheduled-task scheduler: fire-and-forget, bounded per
//! tick, cancelled by the state's shutdown token. Each tick scans a rotating
//! window of product workspaces — the rotation is what guarantees a fleet
//! larger than the per-tick bound drains everywhere rather than starving
//! workspaces ranked below it. One workspace's failure never stalls the rest.
//! The worker pass itself is bounded and idempotent, so overlapping with the
//! inline materialization that follows commits, the CLI `memory worker`
//! command or another rove process is safe: the queue leases and the
//! cross-process memory barrier serialize the work.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use rove_app_bootstrap::memory_extraction::run_extraction_cycle;
use rove_product_store::ProductStore;
use rove_state::memory::store::{self, MemoryStore};
use rove_state::state::index::StateIndex;

use crate::ApiState;

const MEMORY_WORKER_TICK_SECONDS: u64 = 30;
/// Bounded scan per tick; rotation over the fleet drains the rest on later
/// ticks instead of deterministically starving lower-ranked workspaces.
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
            // Rotation cursor: a fleet larger than the per-tick bound must
            // cycle through every workspace, not recheck the same window.
            let mut offset = 0usize;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                offset = run_memory_worker_tick(&state, &store, offset).await;
            }
        },
        &handle,
    );
}

async fn run_memory_worker_tick(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    offset: usize,
) -> usize {
    let workspaces = match store.list_workspaces().await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            tracing::warn!("memory worker workspace scan failed: {error}");
            return offset;
        }
    };
    // The user-level store belongs to no workspace, so no workspace scan ever
    // reaches it: drain its erasure jobs once per tick independent of the
    // fleet, with the union of every workspace's session-notes directory as
    // the scan corpus — copies of a global fact live in workspace session
    // notes, so scanning only the user store's own (empty) sessions
    // directory would redact nothing anywhere. Workspaces whose memory
    // directory cannot be resolved contribute nothing, never an error.
    // Extraction never targets the user store — extraction scans a
    // workspace's sessions into that workspace's candidates.
    let mut scan_dirs = Vec::new();
    for workspace in &workspaces {
        if let Ok(Some((_, directory, _))) =
            memory_context_for_workspace(state, store, &workspace.id).await
        {
            scan_dirs.push(directory.join("sessions"));
        }
    }
    drain_user_memory_store(state, scan_dirs).await;
    let len = workspaces.len();
    if len == 0 {
        return 0;
    }
    let start = offset % len;
    let window: Vec<_> = workspaces
        .iter()
        .cycle()
        .skip(start)
        .take(len.min(MAX_WORKSPACES_PER_TICK))
        .cloned()
        .collect();
    let next_offset = start + window.len();
    for workspace in window {
        let resolved = match memory_context_for_workspace(state, store, &workspace.id).await {
            Ok(Some(context)) => context,
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(workspace_id = %workspace.id, "memory worker skipped a workspace: {error}");
                continue;
            }
        };
        let result =
            tokio::task::spawn_blocking(move || -> std::io::Result<Option<(usize, usize)>> {
                let (workspace, directory, config) = resolved;
                if !store::sqlite_memory_enabled(&directory)? {
                    return Ok(None);
                }
                // The deterministic pass runs under one short-lived handle.
                // Extraction opens its own handles per phase so the
                // cross-process barrier never outlives a provider call —
                // otherwise one slow extraction would stall every interactive
                // memory operation and every revocation on this workspace.
                let report = MemoryStore::open(&directory)?.worker_pass()?;
                let index = StateIndex::new(&workspace.state_dir);
                let extraction = match run_extraction_cycle(&directory, &workspace, &index, &config)
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        tracing::warn!("memory extraction cycle failed: {error}");
                        return Ok(Some((
                            report.completed + report.retried + report.dead_lettered,
                            0,
                        )));
                    }
                };
                Ok(Some((
                    report.completed + report.retried + report.dead_lettered,
                    extraction.pass.completed
                        + extraction.pass.retried
                        + extraction.pass.dead_lettered
                        + extraction.scan.enqueued,
                )))
            })
            .await;
        match result {
            Ok(Ok(Some((processed, extracted)))) if processed + extracted > 0 => {
                tracing::info!(workspace_id = %workspace.id, processed, extracted, "memory worker pass processed jobs");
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
    next_offset
}

/// Drain one bounded worker pass from the operator's user-level memory store.
/// Failure is logged, never fatal to the workspace scan — one store's state
/// must not stall erasure everywhere else.
async fn drain_user_memory_store(state: &ApiState, scan_dirs: Vec<std::path::PathBuf>) {
    let Some(directory) = state.inner.config.user_memory_durable_dir() else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<Option<usize>> {
        if !store::sqlite_memory_enabled(&directory)? {
            return Ok(None);
        }
        let report = MemoryStore::open(&directory)?.worker_pass_scanning(&scan_dirs)?;
        Ok(Some(
            report.completed + report.retried + report.dead_lettered,
        ))
    })
    .await;
    match result {
        Ok(Ok(Some(processed))) if processed > 0 => {
            tracing::info!(processed, "user memory worker pass processed jobs");
        }
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!("user memory worker pass failed: {error}");
        }
        Err(error) => {
            tracing::warn!("user memory worker task failed: {error}");
        }
    }
}

/// Resolve the workspace, its bounded durable memory directory and its model
/// configuration without failing the tick on unmanaged or unbounded
/// workspaces.
#[allow(clippy::type_complexity)]
async fn memory_context_for_workspace(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    workspace_id: &rove_product_store::ProductWorkspaceId,
) -> Result<
    Option<(
        rove_foundation::root::Workspace,
        std::path::PathBuf,
        rove_app_bootstrap::AppConfig,
    )>,
    String,
> {
    let product_workspace = store
        .get_workspace(workspace_id)
        .await
        .map_err(|error| error.to_string())?;
    let workspace = crate::open_product_workspace(&product_workspace)
        .map_err(|_| "workspace could not be opened".to_string())?;
    let (_, config) = crate::rebased_workspace_config(state, workspace.clone())
        .map_err(|_| "workspace config could not be loaded".to_string())?;
    match config.workspace_bounded_durable_memory_dir() {
        Ok(directory) => Ok(Some((workspace, directory, config))),
        Err(_) => Ok(None),
    }
}
