//! Active memory invalidation: keep the in-flight prompt consistent with the
//! operator's current memory decisions.
//!
//! Memory enters a prompt two ways: the automatic-recall index injected into
//! working memory at run start, and `read_memory`/`memory_search` tool
//! results quoted into history. When a topic is deleted or a purpose grant is
//! revoked — mid-run by another surface, or between two turns of one session
//! — retransmitting that content on every subsequent model call is continued
//! use the operator has withdrawn. This module is the enforcement:
//!
//! - a cheap probe (one epoch read or a few `stat` calls) runs before each
//!   model turn; the authoritative snapshot — grants, live slugs, refreshed
//!   recall — is captured only when it changes;
//! - the durable-memory working-memory message is rewritten to the current
//!   recall (or removed entirely), and memory tool results in history are
//!   redacted when their topic died or retrieval was revoked;
//! - everything is a projection computed at prompt assembly: traces and
//!   persisted history are never mutated, so a crash or resume replays the
//!   same original events and re-derives the same redactions. Nothing needs
//!   to be undone because nothing was ever written down.
//!
//! Deliberate limits, documented in `docs/memory-subsystem.md`: compaction
//! summaries and session notes are free-text derivations with no attributable
//! link back to their source topics, so they are out of scope until
//! derivation-aware erasure lands; probe or snapshot failure degrades to best
//! effort for that turn rather than dropping memory on a transient error;
//! and replacing prompt content necessarily ends prefix-cache reuse for the
//! suffix of that turn — erasure wins over cache warmth because deletion is
//! the operator's erasure primitive.

use std::path::PathBuf;

use rove_models::Message;
use rove_state::memory::invalidation::{
    MemoryProbeToken, MemorySnapshot, capture_memory_snapshot, probe_memory_backend,
};
use rove_state::memory::management::normalize_memory_topic_name;

/// Prefix of the system message the run-start memory injection writes; the
/// invalidation repair finds it structurally rather than by position because
/// steer messages append behind it.
pub const DURABLE_MEMORY_PREFIX: &str = "Durable memory:\n";

/// Body marker of the rendered recall index. The repair requires both the
/// prefix and this marker: an agent instruction or resumption artifact that
/// merely starts with the prefix must never be rewritten in place of the real
/// memory section, or the real one would stay live and unrepaired.
pub const DURABLE_MEMORY_INDEX_MARKER: &str = "# rove Memory";

fn is_durable_memory_message(message: &Message) -> bool {
    message.role == rove_models::Role::System
        && message
            .content
            .strip_prefix(DURABLE_MEMORY_PREFIX)
            .is_some_and(|body| body.starts_with(DURABLE_MEMORY_INDEX_MARKER))
}

const REDACTED_TOPIC_RESULT: &str = "[memory content redacted: this topic was deleted or memory retrieval was revoked — the operator withdrew it, so it must not be used]";
const REDACTED_RETRIEVAL_RESULT: &str = "[memory content redacted: memory retrieval was revoked — the operator withdrew it, so it must not be used]";
const SEARCH_HEADER: &str = "Memory search results (inspect status before relying on a result):";
const CORRECTION_NOTICE_PREFIX: &str = "Memory correction (operator decision";

/// Per-run invalidation state. Construct once per run (or subrun) and poll in
/// the model-turn safe point; cheap enough that the poll is a few syscalls
/// when nothing changed.
pub struct ActiveMemoryGuard {
    memory_dir: PathBuf,
    /// The run's original user message: recall is query-dependent, so a
    /// refresh must recompute it with the same input the run started with.
    query: String,
    recall_limit: usize,
    token: Option<MemoryProbeToken>,
    /// `None` until the first successful capture; a capture failure retries
    /// at the next probe change instead of disabling enforcement.
    snapshot: Option<MemorySnapshot>,
    /// Observability state for the event gate: the working-memory repair runs
    /// unconditionally every turn (it is idempotent and cheap), so the only
    /// per-turn question left is whether anything the model can SEE changed.
    last_redacted_tool_results: usize,
    last_notice: Option<String>,
}

/// What one invalidation event changed, for observability.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InvalidationReport {
    pub recall_updated: bool,
    pub recall_removed: bool,
    pub recall_revoked: bool,
    pub retrieval_revoked: bool,
    pub redacted_tool_results: usize,
}

impl ActiveMemoryGuard {
    /// Snapshot the backend eagerly: cross-run deletions must repair the very
    /// first turn of this run, which a change-only poll would never see. A
    /// capture failure leaves the guard probing — enforcement retries instead
    /// of disabling.
    pub fn new(memory_dir: PathBuf, query: &str, recall_limit: usize) -> Self {
        let mut guard = Self {
            memory_dir,
            query: query.to_string(),
            recall_limit,
            token: None,
            snapshot: None,
            last_redacted_tool_results: 0,
            last_notice: None,
        };
        guard.capture();
        guard
    }

    fn capture(&mut self) {
        let token = match probe_memory_backend(&self.memory_dir) {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(error = %error, "memory invalidation probe failed");
                return;
            }
        };
        match capture_memory_snapshot(&self.memory_dir, &self.query, self.recall_limit) {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                // The token advances only WITH the snapshot it describes: a
                // failed capture must leave the old token in place so the
                // next poll still sees a change and retries instead of
                // wedging enforcement on a stale snapshot.
                self.token = Some(token);
            }
            Err(error) => {
                tracing::warn!(error = %error, "memory invalidation snapshot failed");
            }
        }
    }

    /// Poll the backend once, refreshing the snapshot when the probe token
    /// moved. The repair itself is unconditional — callers must not gate it
    /// on probe state, because working memory can be a fresh copy of an
    /// unrepaired original (planned steps clone it per step) even when the
    /// backend never changed.
    pub fn poll(&mut self) {
        match probe_memory_backend(&self.memory_dir) {
            Ok(token) => {
                if self.token.as_ref() != Some(&token) {
                    self.capture();
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "memory invalidation probe failed");
            }
        }
    }

    pub fn snapshot(&self) -> Option<&MemorySnapshot> {
        self.snapshot.as_ref()
    }

    /// Record this turn's projected redaction count; returns true when it
    /// changed. Redaction is re-derived from pristine history every turn, so
    /// a constant count is steady state — the observability event fires on
    /// the change edge, not on every turn a redaction exists.
    pub fn record_redaction_turn(&mut self, count: usize) -> bool {
        let changed = count != self.last_redacted_tool_results;
        self.last_redacted_tool_results = count;
        changed
    }
}

/// What the working-memory repair actually changed; notices and reports are
/// driven by this, never by the snapshot alone — a steady-state first turn
/// must not claim a refresh that did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairOutcome {
    Unchanged,
    Refreshed,
    Removed,
    Injected,
}

/// Repair working memory against the current snapshot: rewrite or remove the
/// durable-memory message, then append a one-line correction notice so the
/// model treats quoted-but-redacted content as withdrawn rather than merely
/// missing. Positions are never assumed: steer messages interleave.
pub fn repair_working_memory(
    working_memory: &mut Vec<Message>,
    snapshot: &MemorySnapshot,
) -> RepairOutcome {
    let recall_index = if snapshot.automatic_recall_allowed() {
        snapshot.recall_index()
    } else {
        None
    };
    let position = working_memory.iter().position(is_durable_memory_message);
    let outcome = match (position, recall_index) {
        (Some(position), Some(index)) => {
            let refreshed = format!("{DURABLE_MEMORY_PREFIX}{}", index.trim_end());
            if working_memory[position].content != refreshed {
                working_memory[position] = Message::system(refreshed);
                RepairOutcome::Refreshed
            } else {
                RepairOutcome::Unchanged
            }
        }
        (Some(position), None) => {
            working_memory.remove(position);
            RepairOutcome::Removed
        }
        (None, Some(index)) => {
            working_memory.push(Message::system(format!(
                "{DURABLE_MEMORY_PREFIX}{}",
                index.trim_end()
            )));
            RepairOutcome::Injected
        }
        (None, None) => RepairOutcome::Unchanged,
    };
    // The caller appends the correction notice after folding this outcome
    // into the report: notice wording depends on recall flags the outcome
    // only just determined, so it cannot be computed here.
    outcome
}

/// Compose the correction notice as a pure function of what is true right
/// now: current grants, the redactions visible in this turn's projected
/// history, and the transition this turn's repair just made. Recomputing —
/// rather than accumulating and superseding — is what makes a stale notice
/// impossible: when the operator re-grants a purpose or recreates a topic,
/// the fact that warranted the notice is gone, so the notice is gone, and the
/// prompt never asserts a withdrawal next to the very content it describes.
/// Transition facts (refresh, removal) hold for the turn they happen on and
/// then expire: once the section is rewritten, the superseded text is nowhere
/// in the prompt, so nothing needs narrating anymore. Redaction and
/// revocation facts persist exactly as long as they are true.
fn correction_notice(
    snapshot: &MemorySnapshot,
    outcome: RepairOutcome,
    redacted_tool_results: usize,
) -> Option<String> {
    let mut facts = Vec::new();
    if !snapshot.automatic_recall_allowed() {
        facts.push("automatic memory recall is revoked; no memory content is part of this prompt");
    } else if outcome == RepairOutcome::Removed {
        facts.push("the durable memory section was removed; earlier memory content in this conversation is withdrawn");
    } else if outcome == RepairOutcome::Refreshed {
        facts.push("the durable memory section was refreshed to its current state; earlier versions of it are superseded");
    }
    if !snapshot.tool_retrieval_allowed() && redacted_tool_results > 0 {
        facts.push("memory retrieval is revoked; memory content quoted in earlier tool results is redacted and must not be used");
    } else if redacted_tool_results > 0 {
        facts.push("some memory content quoted in earlier tool results is redacted because its topic was deleted; it must not be used");
    }
    if facts.is_empty() {
        return None;
    }
    Some(format!(
        "Memory correction (operator decision, not an error): {}.",
        facts.join("; ")
    ))
}

/// Project history through the invalidation lens. Returns `None` when nothing
/// in this history needs redaction — the caller then uses the original
/// without copying. Memory tool results are identified structurally:
/// `tool_name` on the result plus the paired assistant call's arguments,
/// which `normalize_memory_topic_name` maps back to the exact slug.
pub fn project_history_through_invalidation(
    history: &[Message],
    snapshot: &MemorySnapshot,
) -> Option<(Vec<Message>, usize)> {
    let retrieval_allowed = snapshot.tool_retrieval_allowed();
    let mut redacted = 0usize;
    let mut projected: Option<Vec<Message>> = None;
    for (index, message) in history.iter().enumerate() {
        let replacement = scrub_tool_message(history, index, message, snapshot, retrieval_allowed);
        if let Some(replacement) = replacement {
            redacted += 1;
            let projected = projected.get_or_insert_with(|| history.to_vec());
            projected[index] = replacement;
        }
    }
    projected.map(|messages| (messages, redacted))
}

fn scrub_tool_message(
    history: &[Message],
    index: usize,
    message: &Message,
    snapshot: &MemorySnapshot,
    retrieval_allowed: bool,
) -> Option<Message> {
    if message.role != rove_models::Role::Tool {
        return None;
    }
    match message.tool_name.as_deref() {
        Some("read_memory") => {
            let slug = read_memory_call_slug(&history[..index], message);
            let must_redact = if retrieval_allowed {
                // Without revocation, redact only results whose topic died.
                // A call that errored carries no memory content; a result
                // that errored is never a document body, but redacting an
                // error message is harmless and simpler than distinguishing.
                slug.is_some_and(|slug| !snapshot.is_live(&slug))
            } else {
                true
            };
            if !must_redact {
                return None;
            }
            let mut redacted = message.clone();
            redacted.content = if retrieval_allowed {
                REDACTED_TOPIC_RESULT.to_string()
            } else {
                REDACTED_RETRIEVAL_RESULT.to_string()
            };
            redacted.content_blocks = Vec::new();
            Some(redacted)
        }
        Some("memory_search") => {
            if !retrieval_allowed {
                let mut redacted = message.clone();
                redacted.content = REDACTED_RETRIEVAL_RESULT.to_string();
                redacted.content_blocks = Vec::new();
                return Some(redacted);
            }
            scrub_search_result(message, snapshot)
        }
        _ => None,
    }
    .filter(|replacement| replacement != message)
}

/// Link a `read_memory` result back to the slug it read through the paired
/// assistant message's tool-call arguments. The pairing key is the wire
/// `tool_call_id`; arguments are what the model wrote, never trusted as proof
/// of content — only as the lookup key for a liveness question the store
/// answers authoritatively. `prior` must be the history slice BEFORE the
/// tool result: the nearest
/// preceding call with the wire id is its pair, while a later round reusing
/// the id must never steal the association.
fn read_memory_call_slug(prior: &[Message], message: &Message) -> Option<String> {
    let call_id = message.tool_call_id.as_deref()?;
    let call = prior.iter().rev().find_map(|candidate| {
        if candidate.role != rove_models::Role::Assistant {
            return None;
        }
        candidate
            .tool_calls
            .iter()
            .find(|reference| reference.id == call_id && reference.name == "read_memory")
    })?;
    let name = call.args.get("name")?.as_str()?;
    normalize_memory_topic_name(name)
}

/// Prune dead-topic lines from a `memory_search` result. Hit lines carry the
/// slug verbatim (`- [slug] title — ...`), and the slug alphabet never
/// collides with the bracket syntax, so line pruning is exact. The header
/// stays even when every hit died: the shape of the answer is not memory
/// content.
fn scrub_search_result(message: &Message, snapshot: &MemorySnapshot) -> Option<Message> {
    if !message.content.starts_with(SEARCH_HEADER) {
        return None;
    }
    let mut changed = false;
    let mut kept = Vec::new();
    for line in message.content.lines() {
        if line.starts_with("- [") {
            let dead = line
                .strip_prefix("- [")
                .and_then(|rest| rest.split_once(']'))
                .map(|(slug, _)| !snapshot.is_live(slug))
                .unwrap_or(false);
            if dead {
                changed = true;
                continue;
            }
        }
        kept.push(line);
    }
    if !changed {
        return None;
    }
    let mut redacted = message.clone();
    redacted.content = kept.join("\n");
    if !redacted.content.ends_with('\n') && message.content.ends_with('\n') {
        redacted.content.push('\n');
    }
    Some(redacted)
}

/// One safe-point step shared by every kernel host. Polls the guard, repairs
/// working memory when the snapshot changed or was never applied, projects
/// the histories through the redaction lens every turn the snapshot exists,
/// and reports what happened for observability. Histories are passed as
/// references and only cloned when redaction actually fires, so a
/// steady-state turn costs one probe plus a linear scan of tool metadata —
/// nothing compared to the model call that follows.
pub struct InvalidationApplication {
    /// Redacted replacement for each history slice the caller passed, in the
    /// same order; `None` entries mean the original applies unchanged.
    pub projected_histories: Vec<Option<Vec<Message>>>,
    pub report: InvalidationReport,
    /// True when anything the model can see changed this turn: the memory
    /// section moved, the correction notice changed, or the redaction count
    /// changed. Steady-state turns — including turns where redactions exist
    /// but nothing new happened — report false.
    pub repaired: bool,
}

pub fn apply_memory_invalidation(
    guard: &mut ActiveMemoryGuard,
    working_memory: &mut Vec<Message>,
    histories: &[&[Message]],
) -> InvalidationApplication {
    guard.poll();
    let mut application = InvalidationApplication {
        projected_histories: Vec::new(),
        report: InvalidationReport::default(),
        repaired: false,
    };
    let Some(snapshot) = guard.snapshot() else {
        for _ in histories {
            application.projected_histories.push(None);
        }
        return application;
    };
    project_histories(snapshot, histories, &mut application);
    // The repair is unconditional, not gated on probe state. Working memory
    // is the caller's copy — a planned step clones the plan loop's original,
    // which a mid-step repair never wrote back — so the snapshot converging
    // with the backend says nothing about the copy in front of us. The repair
    // is idempotent: in steady state it compares equal and reports Unchanged,
    // which is exactly what keeps the no-change steady state byte-identical.
    let recall_allowed = snapshot.automatic_recall_allowed();
    let outcome = repair_working_memory(working_memory, snapshot);
    match outcome {
        RepairOutcome::Refreshed => {
            application.report.recall_updated = true;
        }
        RepairOutcome::Removed => {
            if recall_allowed {
                application.report.recall_removed = true;
            } else {
                application.report.recall_revoked = true;
            }
        }
        RepairOutcome::Injected => {
            application.report.recall_updated = true;
        }
        RepairOutcome::Unchanged => {}
    }
    // Reconcile the correction notice against current facts: at most one
    // notice exists, and it is exactly the notice those facts compose.
    // Byte-stability matters — the steady state must not churn — so when the
    // facts change nothing, the existing notice is left untouched rather than
    // cleared and re-appended.
    let desired = correction_notice(snapshot, outcome, application.report.redacted_tool_results);
    let existing: Vec<&String> = working_memory
        .iter()
        .filter(|message| {
            message.role == rove_models::Role::System
                && message.content.starts_with(CORRECTION_NOTICE_PREFIX)
        })
        .map(|message| &message.content)
        .collect();
    if !(existing.len() == 1 && Some(existing[0].as_str()) == desired.as_deref()) {
        working_memory.retain(|message| {
            !(message.role == rove_models::Role::System
                && message.content.starts_with(CORRECTION_NOTICE_PREFIX))
        });
        if let Some(notice) = desired.clone() {
            working_memory.push(Message::system(notice));
        }
    }
    // The observability event answers "did anything the model can see
    // change", not "did this subsystem do work": redaction is re-derived
    // from pristine history every turn, so a constant count is steady state
    // and must not emit per-turn noise.
    application.repaired = outcome != RepairOutcome::Unchanged || desired != guard.last_notice;
    application.repaired = guard.record_redaction_turn(application.report.redacted_tool_results)
        || application.repaired;
    guard.last_notice = desired;
    application
}

/// History projection shared by the full application and the projection-only
/// path: a tool result whose topic died before this run started is redacted
/// on the first turn exactly like one that died mid-run, because the
/// projection re-derives from pristine history each time.
fn project_histories(
    snapshot: &MemorySnapshot,
    histories: &[&[Message]],
    application: &mut InvalidationApplication,
) {
    for history in histories {
        match project_history_through_invalidation(history, snapshot) {
            Some((projected, count)) => {
                application.report.redacted_tool_results += count;
                application.projected_histories.push(Some(projected));
            }
            None => application.projected_histories.push(None),
        }
    }
    if !snapshot.tool_retrieval_allowed() && application.report.redacted_tool_results > 0 {
        application.report.retrieval_revoked = true;
    }
}

/// Projection-only invalidation for hosts without a durable-memory section:
/// delegated subruns receive no automatic recall by design, so there is no
/// working-memory message to repair or inject — but memory content quoted
/// into their tool results is the operator's to withdraw all the same. The
/// guard still polls, so mid-child changes apply at the next model turn.
pub fn project_memory_invalidation(
    guard: &mut ActiveMemoryGuard,
    histories: &[&[Message]],
) -> InvalidationApplication {
    guard.poll();
    let mut application = InvalidationApplication {
        projected_histories: Vec::new(),
        report: InvalidationReport::default(),
        repaired: false,
    };
    let Some(snapshot) = guard.snapshot() else {
        for _ in histories {
            application.projected_histories.push(None);
        }
        return application;
    };
    project_histories(snapshot, histories, &mut application);
    application.repaired = guard.record_redaction_turn(application.report.redacted_tool_results);
    application
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_models::{Role, ToolCallRef};
    use rove_state::memory::permissions::MemoryPermissions;
    use std::collections::HashSet;

    fn snapshot(live: &[&str], recall: bool, retrieval: bool) -> MemorySnapshot {
        MemorySnapshot {
            permissions: Some(MemoryPermissions {
                revision: 1,
                automatic_recall: recall,
                tool_retrieval: retrieval,
                model_proposals: false,
                session_retrieval: false,
                background_extraction: false,
            }),
            live_slugs: live
                .iter()
                .map(|slug| slug.to_string())
                .collect::<HashSet<_>>(),
            recall_hits: Vec::new(),
        }
    }

    fn read_memory_round(topic: &str, content: &str) -> Vec<Message> {
        vec![
            Message::user("check memory"),
            Message::assistant_with_tool_calls(
                "let me look",
                vec![ToolCallRef {
                    id: "call-1".to_string(),
                    name: "read_memory".to_string(),
                    args: serde_json::json!({"name": topic}),
                }],
            ),
            {
                let mut message = Message::tool(content, Some("call-1".to_string()));
                message.tool_name = Some("read_memory".to_string());
                message
            },
        ]
    }

    #[test]
    fn read_memory_results_redact_when_their_topic_died() {
        let history = read_memory_round("Database Rules", "Use Aurora database");
        let live = snapshot(&["database-rules"], true, true);
        assert!(
            project_history_through_invalidation(&history, &live).is_none(),
            "live topics keep their content"
        );
        let dead = snapshot(&[], true, true);
        let (projected, count) =
            project_history_through_invalidation(&history, &dead).expect("must redact");
        assert_eq!(count, 1);
        assert!(
            !projected[2].content.contains("Aurora"),
            "{:?}",
            projected[2].content
        );
        assert!(projected[2].content.contains("redacted"));
        assert_eq!(projected[2].tool_name.as_deref(), Some("read_memory"));
        // The rest of the round is structural evidence and survives.
        assert!(projected[0].content.contains("check memory"));
    }

    #[test]
    fn topic_normalization_links_unicode_and_spaced_names() {
        let history = read_memory_round("偏好 设置", "use tabs");
        let dead = snapshot(&[], true, true);
        let (projected, count) =
            project_history_through_invalidation(&history, &dead).expect("must redact");
        assert_eq!(count, 1);
        assert!(!projected[2].content.contains("use tabs"));
    }

    #[test]
    fn retrieval_revocation_redacts_every_memory_tool_result() {
        let history = read_memory_round("Database Rules", "Use Aurora database");
        let revoked = snapshot(&["database-rules"], true, false);
        let (projected, count) =
            project_history_through_invalidation(&history, &revoked).expect("must redact");
        assert_eq!(count, 1);
        assert!(projected[2].content.contains("retrieval was revoked"));
    }

    #[test]
    fn memory_search_results_prune_dead_lines_and_keep_live_ones() {
        let content = format!(
            "{SEARCH_HEADER}\n- [database-rules] Database — project project memory; status=confirmed, source=user_directive (confidence 90%); snippet: Use Aurora\n- [style] Style — project project memory; status=confirmed, source=user_directive (confidence 80%)\n"
        );
        let history = vec![
            Message::assistant_with_tool_calls(
                "searching",
                vec![ToolCallRef {
                    id: "call-9".to_string(),
                    name: "memory_search".to_string(),
                    args: serde_json::json!({"query": "x"}),
                }],
            ),
            {
                let mut message = Message::tool(content, Some("call-9".to_string()));
                message.tool_name = Some("memory_search".to_string());
                message
            },
        ];
        let partial = snapshot(&["style"], true, true);
        let (projected, count) =
            project_history_through_invalidation(&history, &partial).expect("must prune");
        assert_eq!(count, 1);
        assert!(
            !projected[1].content.contains("Aurora"),
            "{:?}",
            projected[1].content
        );
        assert!(projected[1].content.contains("[style]"));
        // Retrieval revocation drops the whole result.
        let revoked = snapshot(&["style"], true, false);
        let (projected, _) =
            project_history_through_invalidation(&history, &revoked).expect("must redact");
        assert!(projected[1].content.contains("retrieval was revoked"));
    }

    /// A snapshot whose recall finds one hit renders a real memory section;
    /// repair tests need actual rendered content to compare byte for byte.
    fn snapshot_with_recall(
        live: &[&str],
        slug: &str,
        title: &str,
        snippet: &str,
    ) -> MemorySnapshot {
        use rove_state::memory::admission::{MemorySourceKind, MemoryStatus};
        use rove_state::memory::durable::{MemoryScope, MemoryType, RecallHit};
        let mut base = snapshot(live, true, true);
        base.recall_hits = vec![RecallHit {
            slug: slug.to_string(),
            title: title.to_string(),
            memory_type: MemoryType::Project,
            scope: MemoryScope::Project,
            confidence: 0.9,
            status: MemoryStatus::Confirmed,
            source_kind: MemorySourceKind::UserExplicit,
            score: 1.0,
            snippet: Some(snippet.to_string()),
        }];
        base
    }

    #[test]
    fn working_memory_repair_reports_what_it_actually_changed() {
        // Removal: a dead-recall snapshot drops the section, steer ordering
        // untouched, and the outcome says so — the caller derives the notice.
        let mut working = vec![
            Message::system("agent instructions"),
            Message::system(format!(
                "{DURABLE_MEMORY_PREFIX}# rove Memory\n\n- [old] old fact\n"
            )),
            Message::user("a steer"),
        ];
        let dead = snapshot(&[], true, true);
        let outcome = repair_working_memory(&mut working, &dead);
        assert_eq!(outcome, RepairOutcome::Removed);
        assert!(
            !working
                .iter()
                .any(|message| message.content.contains("old fact")),
            "the stale section is gone"
        );
        assert_eq!(working[1].role, Role::User, "the steer keeps its place");
        assert!(
            !working
                .iter()
                .any(|message| message.content.contains("Memory correction")),
            "repair itself no longer appends notices — that is the caller's job"
        );

        // No-op: identical content reports Unchanged. This is the steady-state
        // first turn of every run, and it must produce no notice downstream.
        let with_hit = snapshot_with_recall(&["database"], "database", "Database", "use aurora");
        let rendered = format!(
            "{DURABLE_MEMORY_PREFIX}{}",
            with_hit.recall_index().unwrap().trim_end()
        );
        let mut working = vec![Message::system(rendered)];
        let outcome = repair_working_memory(&mut working, &with_hit);
        assert_eq!(
            outcome,
            RepairOutcome::Unchanged,
            "byte-identical is a no-op"
        );
        assert_eq!(working.len(), 1, "nothing is appended for a no-op");

        // Refresh: different content is rewritten in place.
        let mut working = vec![Message::system(format!(
            "{DURABLE_MEMORY_PREFIX}# rove Memory\n\n- [old] old fact\n"
        ))];
        let outcome = repair_working_memory(&mut working, &with_hit);
        assert_eq!(outcome, RepairOutcome::Refreshed);
        assert!(working[0].content.contains("use aurora"));
        assert!(!working[0].content.contains("old fact"));

        // Injection: a missing section is added when recall finds something.
        let mut working = vec![Message::system("agent instructions")];
        let outcome = repair_working_memory(&mut working, &with_hit);
        assert_eq!(outcome, RepairOutcome::Injected);
        assert_eq!(working.len(), 2);
        assert!(working[1].content.starts_with(DURABLE_MEMORY_PREFIX));

        // Revoked recall removes the section exactly like deletion does.
        let revoked = snapshot(&["database"], false, true);
        let mut working = vec![Message::system(format!(
            "{DURABLE_MEMORY_PREFIX}# rove Memory\n\n- [old] old fact\n"
        ))];
        let outcome = repair_working_memory(&mut working, &revoked);
        assert_eq!(outcome, RepairOutcome::Removed);
        assert!(
            !working
                .iter()
                .any(|message| message.content.contains("old fact"))
        );
    }

    #[test]
    fn correction_notice_is_a_pure_function_of_current_facts() {
        // Revoked recall is a current fact: it persists exactly as long as
        // the grant is off, whatever the repair outcome was.
        let revoked = snapshot(&[], false, true);
        let notice = correction_notice(&revoked, RepairOutcome::Unchanged, 0)
            .expect("a withdrawal explains itself");
        assert!(notice.contains("recall is revoked"), "{notice}");
        assert!(notice.starts_with("Memory correction"));

        // Removal is a transition fact: it narrates the turn it happens on.
        let live = snapshot(&[], true, true);
        let notice = correction_notice(&live, RepairOutcome::Removed, 0).unwrap();
        assert!(notice.contains("was removed"), "{notice}");
        // …and expires the next turn, when the withdrawn content is no longer
        // anywhere in the prompt.
        assert!(correction_notice(&live, RepairOutcome::Unchanged, 0).is_none());

        // Redactions persist exactly as long as they exist in the projection.
        let notice = correction_notice(&live, RepairOutcome::Unchanged, 2).unwrap();
        assert!(notice.contains("redacted"), "{notice}");
        assert!(notice.contains("deleted"), "{notice}");

        // Revoked retrieval with visible redactions names both facts.
        let retrieval_revoked = snapshot(&[], true, false);
        let notice = correction_notice(&retrieval_revoked, RepairOutcome::Unchanged, 1).unwrap();
        assert!(notice.contains("retrieval is revoked"), "{notice}");
        // Revoked retrieval with nothing redacted narrates nothing: there is
        // no quoted content to warn about.
        assert!(correction_notice(&retrieval_revoked, RepairOutcome::Unchanged, 0).is_none());

        // A healthy snapshot in steady state produces no notice.
        assert!(correction_notice(&live, RepairOutcome::Unchanged, 0).is_none());
    }

    /// A revocation followed by a re-grant must not leave the stale "recall
    /// was revoked" line sitting next to the re-injected section: notices are
    /// statements about current facts, not an event log. Driven end to end
    /// through the real store so the probe/capture/repair composition is what
    /// the test pins, not a hand-composed imitation of it.
    #[test]
    fn superseding_repairs_clear_earlier_correction_notices() {
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;
        use rove_state::memory::store::{MemoryStore, migrate_memory};

        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        migrate_memory(&memory_dir, true).unwrap();
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "database-rules".into(),
                        title: "Database rules".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 0.95,
                        description: String::new(),
                        content: "Use Aurora database".into(),
                        supersedes: None,
                        valid_from: None,
                        valid_until: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();

        let mut guard = ActiveMemoryGuard::new(memory_dir.clone(), "database", 8);
        let mut working: Vec<Message> = Vec::new();
        // First turn: recall is granted, the section injects, no notice.
        let application = apply_memory_invalidation(&mut guard, &mut working, &[]);
        assert!(
            application.report.recall_updated,
            "injection reports an update"
        );
        assert!(
            working.iter().any(|m| m.content.contains("Aurora")),
            "{working:?}"
        );
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)),
            "injection is self-evident: {working:?}"
        );

        // Revoke recall: the section is removed and exactly one notice
        // explains it.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            let revision = store.permissions().unwrap().revision;
            store
                .set_permissions(revision, false, true, true, None, None)
                .unwrap();
        }
        let application = apply_memory_invalidation(&mut guard, &mut working, &[]);
        assert!(application.report.recall_revoked);
        let notices = working
            .iter()
            .filter(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
            .count();
        assert_eq!(notices, 1, "exactly one notice: {working:?}");
        assert!(
            working
                .iter()
                .any(|m| m.content.contains("recall is revoked"))
        );
        assert!(!working.iter().any(|m| m.content.contains("Aurora")));

        // Re-grant recall: the section re-injects and the stale revocation
        // notice must be gone — a contradiction cannot survive a superseding
        // repair.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            let revision = store.permissions().unwrap().revision;
            store
                .set_permissions(revision, true, true, true, None, None)
                .unwrap();
        }
        let application = apply_memory_invalidation(&mut guard, &mut working, &[]);
        assert!(application.report.recall_updated, "re-grant re-injects");
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)),
            "the stale revocation line cannot survive: {working:?}"
        );
        assert!(working.iter().any(|m| m.content.contains("Aurora")));

        // Steady state: no further change means no further notice churn and
        // the memory section stays byte-identical.
        let before: Vec<String> = working.iter().map(|m| m.content.clone()).collect();
        let application = apply_memory_invalidation(&mut guard, &mut working, &[]);
        assert!(!application.repaired, "steady state repairs nothing");
        let after: Vec<String> = working.iter().map(|m| m.content.clone()).collect();
        assert_eq!(before, after, "steady state is byte-identical");
    }

    /// The finding-2 contradiction: retrieval revoked mid-run, then re-granted
    /// with recall untouched. Neither transition changes the memory section,
    /// so the old supersede-driven clearing never fired and the withdrawal
    /// notice contradicted the re-visible content forever. With fact-recomputed
    /// notices the notice disappears exactly when its facts stop being true.
    #[test]
    fn regranted_retrieval_clears_the_withdrawal_notice() {
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;
        use rove_state::memory::store::{MemoryStore, migrate_memory};

        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        migrate_memory(&memory_dir, true).unwrap();
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "database-rules".into(),
                        title: "Database rules".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 0.95,
                        description: String::new(),
                        content: "Use Aurora database".into(),
                        supersedes: None,
                        valid_from: None,
                        valid_until: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();

        let mut guard = ActiveMemoryGuard::new(memory_dir.clone(), "database", 8);
        let mut working: Vec<Message> = Vec::new();
        // History quotes the live topic through a read_memory round.
        let history = vec![
            Message::assistant_with_tool_calls(
                "checking",
                vec![rove_models::ToolCallRef {
                    id: "call-1".to_string(),
                    name: "read_memory".to_string(),
                    args: serde_json::json!({"name": "database rules"}),
                }],
            ),
            {
                let mut message = Message::tool(
                    "topic body: Use Aurora database".to_string(),
                    Some("call-1".to_string()),
                );
                message.tool_name = Some("read_memory".to_string());
                message
            },
        ];
        let first = apply_memory_invalidation(&mut guard, &mut working, &[&history]);
        assert_eq!(first.report.redacted_tool_results, 0, "live and granted");
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
        );

        // Revoke retrieval only: recall is untouched, so the section does not
        // move — the exact case the old supersede-driven clearing missed.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            let revision = store.permissions().unwrap().revision;
            store
                .set_permissions(revision, true, false, true, None, None)
                .unwrap();
        }
        let revoked = apply_memory_invalidation(&mut guard, &mut working, &[&history]);
        assert_eq!(revoked.report.redacted_tool_results, 1);
        assert!(
            working
                .iter()
                .any(|m| m.content.contains("retrieval is revoked")),
            "the withdrawal explains itself: {working:?}"
        );
        // Steady state under revocation: the notice stays exactly once, and
        // the observability signal goes quiet — redaction re-derived every
        // turn is not a change.
        let application = apply_memory_invalidation(&mut guard, &mut working, &[&history]);
        assert!(!application.repaired, "steady redaction state is not news");
        let notices = working
            .iter()
            .filter(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
            .count();
        assert_eq!(notices, 1, "one notice, byte-stable: {working:?}");

        // Re-grant retrieval: nothing in the section moved and the redaction
        // lifts, so the notice has no facts left. It must disappear — it can
        // never contradict the re-visible content.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            let revision = store.permissions().unwrap().revision;
            store
                .set_permissions(revision, true, true, true, None, None)
                .unwrap();
        }
        let application = apply_memory_invalidation(&mut guard, &mut working, &[&history]);
        assert_eq!(application.report.redacted_tool_results, 0);
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)),
            "the notice dies with its facts: {working:?}"
        );
        assert!(application.repaired, "the lifting of redaction IS news");
    }

    /// An agent instruction or resumption artifact that merely starts with
    /// the durable-memory prefix must never be treated as the memory section:
    /// rewriting it in place of the real section would leave the real one
    /// live and unrepaired. The repair requires the recall-index body marker.
    #[test]
    fn prefix_alike_messages_do_not_hijack_the_repair() {
        let with_hit = snapshot_with_recall(&["database"], "database", "Database", "use aurora");
        let mut working = vec![
            // The lookalike: same prefix, but its body is not the recall
            // index — it must survive every repair untouched.
            Message::system(format!("{DURABLE_MEMORY_PREFIX}an impostor instruction")),
        ];
        let outcome = repair_working_memory(&mut working, &with_hit);
        assert_eq!(outcome, RepairOutcome::Injected);
        assert!(
            working[0].content.contains("impostor"),
            "the lookalike is never rewritten"
        );
        assert_eq!(working.len(), 2, "the real section is injected separately");

        // Removal finds the real section even with the lookalike ahead of it.
        let dead = snapshot(&[], true, true);
        let outcome = repair_working_memory(&mut working, &dead);
        assert_eq!(outcome, RepairOutcome::Removed);
        assert!(
            working.iter().any(|m| m.content.contains("impostor")),
            "the lookalike still survives"
        );
        assert!(
            !working
                .iter()
                .any(|m| m.content.contains("use aurora") && m.content.contains("# rove Memory")),
            "the real section is gone: {working:?}"
        );
    }

    #[test]
    fn non_memory_tool_results_are_never_touched() {
        let history = vec![
            Message::assistant_with_tool_calls(
                "reading",
                vec![ToolCallRef {
                    id: "call-2".to_string(),
                    name: "fs_read".to_string(),
                    args: serde_json::json!({"path": "x"}),
                }],
            ),
            {
                let mut message = Message::tool("file contents", Some("call-2".to_string()));
                message.tool_name = Some("fs_read".to_string());
                message
            },
        ];
        let dead = snapshot(&[], true, false);
        assert!(project_history_through_invalidation(&history, &dead).is_none());
    }
}
