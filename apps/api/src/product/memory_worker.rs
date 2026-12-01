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

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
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
    // The user-level store belongs to no workspace, so no workspace scan
    // ever reaches it, and copies of a global fact live in workspace
    // session notes — draining it needs the union of every workspace's
    // session-notes directory as the scan corpus. Resolving one workspace's
    // memory context costs a trust-database scan, config parsing and an
    // agents-tree hash walk, so the fleet-wide resolution runs ONLY when
    // erasure work is actually outstanding; a fleet idle on erasure pays
    // nothing beyond its own per-window pass. Extraction never targets the
    // user store — extraction scans a workspace's sessions into that
    // workspace's candidates.
    let erasure_pending = probe_user_erasure(state).await;
    let workspaces = match store.list_workspaces().await {
        Ok(workspaces) => workspaces,
        Err(error) => {
            // Without the fleet listing there is no scan corpus at all, so
            // the user drain must not run either: it would scan the empty
            // sessions directory it owns and complete nothing-covering jobs
            // vacuously. The workspace passes skip with it — there is no
            // window to walk.
            tracing::warn!("memory worker workspace scan failed: {error}");
            return offset;
        }
    };
    let len = workspaces.len();
    // The scan corpus is due exactly when erasure is outstanding AND the
    // fleet can add notes copies live in. An empty fleet makes the
    // user store's own (always missing) sessions directory the whole truth,
    // so vacuous completion is correct there and only there.
    let scan_corpus_due = erasure_pending && len > 0;
    // Resolve targets: the whole fleet when the scan corpus is due, only
    // this tick's rotating window otherwise. Resolutions are parallel with
    // bounded concurrency — a workspace on a hung mount stalls its own slot
    // instead of serially delaying global erasure — and the heavy
    // synchronous work runs on blocking threads, never async executor
    // threads. The same resolutions serve the window pass below, so a
    // workspace is never resolved twice in one tick.
    let start = if len > 0 { offset % len } else { 0 };
    let window_count = len.min(MAX_WORKSPACES_PER_TICK);
    let mut targets: Vec<rove_product_store::ProductWorkspace> = Vec::new();
    if scan_corpus_due {
        targets = workspaces.clone();
    } else if len > 0 {
        targets = workspaces
            .iter()
            .cycle()
            .skip(start)
            .take(window_count)
            .cloned()
            .collect();
    }
    let mut resolutions: HashMap<String, WorkspaceMemoryContext> = futures::stream::iter(
        targets.into_iter().map(|workspace| {
            let state = state.clone();
            let store = Arc::clone(store);
            async move {
                let id = workspace.id.to_string();
                let resolution = resolve_memory_context(&state, &store, workspace).await;
                (id, resolution)
            }
        }),
    )
    .buffer_unordered(8)
    .filter_map(|(id, resolution)| async move {
        match resolution {
            Ok(Some(context)) => Some((id, context)),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(workspace_id = %id, "memory worker skipped a workspace: {error}");
                None
            }
        }
    })
    .collect()
    .await;
    let scan_dirs: Vec<std::path::PathBuf> = if scan_corpus_due {
        resolutions
            .values()
            .map(|context| context.config.memory_session_dir())
            .collect()
    } else {
        Vec::new()
    };
    // The corpus requirement keys on the fleet, never on the probe: a
    // deletion can land between the probe and the pass, and even a
    // probe-false-negative tick must not let a freshly claimed job complete
    // against an empty corpus while real workspaces exist. The requirement
    // costs nothing when the store is idle — no job, no scan — and makes
    // the race-created job retry until a tick supplies the corpus instead
    // of finalizing an erasure that scanned nothing. Even when every
    // resolution failed the drain still runs: the scan itself refuses
    // vacuous completion, so jobs retry loudly instead of finalizing
    // without coverage. Dead-lettered retries are the honest signal that
    // the corpus is unresolvable; silence here is exactly the failure the
    // coverage doctrine exists to prevent.
    drain_user_memory_store(state, scan_dirs, len > 0).await;
    if len == 0 {
        return 0;
    }
    let window: Vec<String> = workspaces
        .iter()
        .cycle()
        .skip(start)
        .take(window_count)
        .map(|workspace| workspace.id.to_string())
        .collect();
    let next_offset = start + window.len();
    for workspace_id in window {
        let Some(resolved) = resolutions.remove(&workspace_id) else {
            continue;
        };
        let result =
            tokio::task::spawn_blocking(move || -> std::io::Result<Option<(usize, usize)>> {
                let context = resolved;
                if !store::sqlite_memory_enabled(&context.memory_dir)? {
                    return Ok(None);
                }
                // The deterministic pass runs under one short-lived handle.
                // Extraction opens its own handles per phase so the
                // cross-process barrier never outlives a provider call —
                // otherwise one slow extraction would stall every interactive
                // memory operation and every revocation on this workspace.
                // The scan corpus names the configured session-notes
                // directory explicitly: notes land where `memory.session_dir`
                // resolves, and a custom location outside the durable
                // directory would otherwise never be scanned — completing
                // erasures that erased nothing.
                let scan_dirs = vec![context.config.memory_session_dir()];
                let report =
                    MemoryStore::open(&context.memory_dir)?.worker_pass_scanning(&scan_dirs)?;
                let index = StateIndex::new(&context.workspace.state_dir);
                let extraction = match run_extraction_cycle(
                    &context.memory_dir,
                    &context.workspace,
                    &index,
                    &context.config,
                ) {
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
                tracing::info!(workspace_id = %workspace_id, processed, extracted, "memory worker pass processed jobs");
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(workspace_id = %workspace_id, "memory worker pass failed: {error}");
            }
            Err(error) => {
                tracing::warn!(workspace_id = %workspace_id, "memory worker task failed: {error}");
            }
        }
    }
    next_offset
}

/// Cheap probe for outstanding erasure work in the user-level store. Any
/// failure degrades to false: the probe only decides whether the expensive
/// fleet-wide corpus resolution is worth its cost this tick — correctness
/// never depends on it, because the scan itself refuses completion when the
/// host-asserted corpus is empty.
async fn probe_user_erasure(state: &ApiState) -> bool {
    let Some(directory) = state.inner.config.user_memory_durable_dir() else {
        return false;
    };
    tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        if !store::sqlite_memory_enabled(&directory)? {
            return Ok(false);
        }
        MemoryStore::open(&directory)?.erasure_jobs_outstanding()
    })
    .await
    .ok()
    .and_then(|result| result.ok())
    .unwrap_or(false)
}

/// Drain one bounded worker pass from the operator's user-level memory store.
/// Failure is logged, never fatal to the workspace scan — one store's state
/// must not stall erasure everywhere else. `require_nonempty_corpus` is the
/// host's assertion that copies can exist beyond the store's own sessions
/// directory: true whenever a workspace exists, because global facts quote
/// into workspace session notes. With the assertion set, an empty scan
/// corpus fails the outstanding jobs into retry instead of completing an
/// erasure that scanned nothing anywhere copies live.
async fn drain_user_memory_store(
    state: &ApiState,
    scan_dirs: Vec<std::path::PathBuf>,
    require_nonempty_corpus: bool,
) {
    let Some(directory) = state.inner.config.user_memory_durable_dir() else {
        return;
    };
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<Option<usize>> {
        if !store::sqlite_memory_enabled(&directory)? {
            return Ok(None);
        }
        let report = MemoryStore::open(&directory)?
            .worker_pass_scanning_complete(&scan_dirs, require_nonempty_corpus)?;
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

/// One workspace's memory context: everything the per-workspace pass needs,
/// resolved once per tick even when both the scan corpus and the window pass
/// consume it. The scan corpus is the configured session-notes directory —
/// notes land where `memory.session_dir` resolves, which is not always under
/// the durable directory — while the window pass runs the erasure and
/// extraction work.
pub(crate) struct WorkspaceMemoryContext {
    workspace: rove_foundation::root::Workspace,
    memory_dir: std::path::PathBuf,
    config: rove_app_bootstrap::AppConfig,
}

/// Resolve the workspace, its bounded durable memory directory and its model
/// configuration without failing the tick on unmanaged or unbounded
/// workspaces. The ProductStore read is the only async step; the workspace
/// open and config rebase — trust-database scan, config parsing, agents-tree
/// hashing — run on a blocking thread so a fleet of heavy workspaces never
/// stalls the async executor.
async fn resolve_memory_context(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    workspace: rove_product_store::ProductWorkspace,
) -> Result<Option<WorkspaceMemoryContext>, String> {
    let workspace_id = workspace.id.clone();
    let product_workspace = store
        .get_workspace(&workspace_id)
        .await
        .map_err(|error| error.to_string())?;
    let state = state.clone();
    tokio::task::spawn_blocking(move || -> Result<Option<WorkspaceMemoryContext>, String> {
        let workspace = crate::open_product_workspace(&product_workspace)
            .map_err(|_| "workspace could not be opened".to_string())?;
        let (_, config) = crate::rebased_workspace_config(&state, workspace.clone())
            .map_err(|_| "workspace config could not be loaded".to_string())?;
        match config.workspace_bounded_durable_memory_dir() {
            Ok(memory_dir) => Ok(Some(WorkspaceMemoryContext {
                workspace,
                memory_dir,
                config,
            })),
            Err(_) => Ok(None),
        }
    })
    .await
    .map_err(|error| error.to_string())?
}
