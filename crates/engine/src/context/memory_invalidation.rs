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
//! Compaction and session summaries are operational state re-injected every
//! turn, so they project through the same lens at prompt assembly: verbatim
//! copies of deleted memory redact out of what the model sees while the
//! stored bytes — trace event, checkpoint, task state — are never mutated.
//! Re-derivation after crash or resume replays the same originals to the
//! same redactions.
//!
//! Deliberate limits, documented in `docs/memory-subsystem.md`: session
//! notes and assistant prose are free-text derivations covered by the
//! erasure scan and the withdrawal notice rather than this projection;
//! probe or snapshot failure degrades to best effort for that turn rather
//! than dropping memory on a transient error; and replacing prompt content
//! necessarily ends prefix-cache reuse for the suffix of that turn —
//! erasure wins over cache warmth because deletion is the operator's
//! erasure primitive.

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
/// Every notice this subsystem writes carries exactly this framing prefix;
/// the reconcile strips by it, which rewrites a truncation remnant of our own
/// notice but can never touch an agent instruction that merely mentions
/// memory corrections — the full framing sentence is this subsystem's
/// namespace.
const CORRECTION_NOTICE_PREFIX: &str = "Memory correction (operator decision, not an error):";

/// Per-run invalidation state. Construct once per run (or subrun) and poll in
/// the model-turn safe point; cheap enough that the poll is a few syscalls
/// when nothing changed.
pub struct ActiveMemoryGuard {
    memory_dir: PathBuf,
    /// The run's original user message: recall is query-dependent, so a
    /// refresh must recompute it with the same input the run started with.
    query: String,
    recall_limit: usize,
    /// The run's scope visibility — fixed for the run's lifetime because the
    /// session and agent identities it derives from are.
    visibility: rove_state::memory::durable::ScopeVisibility,
    /// The user-level store this host composes, when one resolved. Probe and
    /// capture cover it exactly like the workspace store: user-memory
    /// revocation reaches in-flight prompts through the same machinery.
    user_memory_dir: Option<PathBuf>,
    token: Option<MemoryProbeToken>,
    /// `None` until the first successful capture; a capture failure retries
    /// at the next probe change instead of disabling enforcement.
    snapshot: Option<MemorySnapshot>,
    /// Set once any memory content visible earlier in this run was withdrawn
    /// or superseded. Assistant prose quoting that content stays in the
    /// visible conversation for the rest of the run — nothing can redact it
    /// — so the correction notice's standing caveat persists exactly as long
    /// as the risk it describes: the run. Unlike the retired repair latch,
    /// this latch never gates enforcement, only narration, and it latches in
    /// the conservative direction (keep warning).
    withdrawal_latched: bool,
    /// Observability state for the event gate. The repair is unconditional —
    /// a planned step clones the plan loop's original working memory — so the
    /// mutation of one copy says nothing about what the model has SEEN. The
    /// event compares the converged visible state (the section the repair
    /// converges toward, the correction notice, the redaction fingerprint)
    /// against what was visible after the last turn; `None` seeds itself from
    /// the pre-repair copy on the first apply, which is exactly what the
    /// model would have seen had no repair run.
    last_visible: Option<VisibleState>,
    last_redaction_fingerprint: u64,
    /// Monotonic counter of successful snapshot captures. Shingle state
    /// changes only with captures (deletion bumps the content epoch), so
    /// (generation, summary-hash) is a sound cache key for summary
    /// projection: a stale generation means re-scan, never reuse.
    capture_generation: u64,
    /// Cache of projected summaries: (generation, summary-hash) → redacted
    /// text. A run projects at most two distinct texts per turn — the
    /// compaction summary and the session summary — so the cache is bounded
    /// and reset when full rather than evicting a live entry. In steady
    /// state the keys are stable and the byte-scan costs nothing per turn.
    projected_summary_cache: std::collections::HashMap<(u64, u64), String>,
}

/// The memory-invalidatable state a prompt converges to: what the repair
/// leaves behind regardless of what the working-memory copy started as.
/// Comparing this across turns — rather than the per-copy mutation — is what
/// keeps step boundaries quiet: every step clones the original unrepaired
/// working memory, so the repair re-converges every step's first turn while
/// nothing the model can see has actually changed.
#[derive(PartialEq, Eq)]
struct VisibleState {
    section: Option<String>,
    notice: Option<String>,
    redaction_fingerprint: u64,
}

/// What one invalidation event changed, for observability.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct InvalidationReport {
    pub recall_updated: bool,
    pub recall_removed: bool,
    pub recall_revoked: bool,
    pub retrieval_revoked: bool,
    pub redacted_tool_results: usize,
    /// The compaction summary carried verbatim copies of deleted memory and
    /// redacts at injection. Counted separately from tool results: the
    /// summary is operational state the scan can never rewrite, so the
    /// projection is its only erasure surface.
    pub summary_redacted: bool,
}

impl ActiveMemoryGuard {
    /// Snapshot the backend eagerly: cross-run deletions must repair the very
    /// first turn of this run, which a change-only poll would never see. A
    /// capture failure leaves the guard probing — enforcement retries instead
    /// of disabling.
    pub fn new(
        memory_dir: PathBuf,
        query: &str,
        recall_limit: usize,
        visibility: rove_state::memory::durable::ScopeVisibility,
        user_memory_dir: Option<PathBuf>,
    ) -> Self {
        let mut guard = Self {
            memory_dir,
            query: query.to_string(),
            recall_limit,
            visibility,
            user_memory_dir,
            token: None,
            snapshot: None,
            withdrawal_latched: false,
            last_visible: None,
            last_redaction_fingerprint: 0,
            capture_generation: 0,
            projected_summary_cache: std::collections::HashMap::new(),
        };
        guard.capture();
        guard
    }

    fn capture(&mut self) {
        let token = match probe_memory_backend(&self.memory_dir, self.user_memory_dir.as_deref()) {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(error = %error, "memory invalidation probe failed");
                return;
            }
        };
        match capture_memory_snapshot(
            &self.memory_dir,
            &self.query,
            self.recall_limit,
            &self.visibility,
            self.user_memory_dir.as_deref(),
        ) {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.capture_generation += 1;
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
        match probe_memory_backend(&self.memory_dir, self.user_memory_dir.as_deref()) {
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

    /// Project an operational-state text — compaction or session summary,
    /// or one compaction-input message — through the erasure-shingle lens:
    /// verbatim copies of deleted memory redact out of the text a model is
    /// about to see, while the stored summary — trace event, checkpoint or
    /// task state alike — is never mutated. This is the same
    /// content-recognition mechanism the erasure scan applies to session
    /// notes, projected rather than written because summaries are
    /// operational state re-injected every turn: rewriting the checkpoint
    /// copy would be undone by any trace-driven recovery, and rewriting the
    /// trace violates the immutability doctrine the rest of this subsystem
    /// stands on. Re-derivation after crash or resume replays the same
    /// original summary and re-derives the same redactions, exactly like
    /// the history projection. Cost is zero in steady state: the cache key
    /// (capture generation, content hash) is stable, and shingles change
    /// only with captures — deletion bumps the content epoch, which the
    /// probe already watches.
    pub fn project_erasure_text(&mut self, summary: &str) -> String {
        let generation = self.capture_generation;
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        summary.hash(&mut hasher);
        let summary_hash = hasher.finish();
        if let Some(cached) = self
            .projected_summary_cache
            .get(&(generation, summary_hash))
        {
            return cached.clone();
        }
        let projected = match self.snapshot.as_ref() {
            Some(snapshot) if !snapshot.erasure_shingles.is_empty() => {
                let spans = rove_state::memory::erasure::find_redaction_spans(
                    summary,
                    &snapshot.erasure_shingles,
                );
                rove_state::memory::erasure::apply_redactions(summary, &spans)
            }
            _ => summary.to_string(),
        };
        if self.projected_summary_cache.len() >= 8 {
            self.projected_summary_cache.clear();
        }
        self.projected_summary_cache
            .insert((generation, summary_hash), projected.clone());
        projected
    }

    /// The verbatim fragments of `summary` the current shingle set would
    /// redact, sorted for order independence. This is the observability
    /// identity of a summary redaction: what was withdrawn, not what the
    /// summary happens to say around it — so a compaction that rewords the
    /// surviving prose while redacting the same spans is no event, while one
    /// that stops quoting (or starts quoting something else deleted) is the
    /// visible change it genuinely is.
    pub fn summary_redacted_fragments(&self, summary: &str) -> Vec<String> {
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        if snapshot.erasure_shingles.is_empty() {
            return Vec::new();
        }
        let spans =
            rove_state::memory::erasure::find_redaction_spans(summary, &snapshot.erasure_shingles);
        let mut fragments: Vec<String> = spans
            .iter()
            .filter_map(|(start, end)| summary.get(*start..*end).map(str::to_string))
            .collect();
        fragments.sort();
        fragments.dedup();
        fragments
    }

    /// Project the compaction input — the transcript the summary model is
    /// about to read — through the erasure-shingle lens, message by message.
    /// The invalidation projection already withdraws memory tool results
    /// structurally, but assistant and operator prose quoting deleted memory
    /// is plain text nothing structural recognizes: projecting only the
    /// re-injected summary while feeding the summary model the verbatim
    /// copies would let it re-copy them into fresh prose every time the
    /// prefix drops. This is not the live-context rewriting the correction
    /// notice defers: nothing here changes what the conversation model saw
    /// or sees — the compaction transcript is a one-shot serialization to a
    /// separate summarizer, and the erased content must never reach any
    /// model. Content blocks projected alongside `content` are the text
    /// blocks; opaque payloads leave with the pruning budget unchanged.
    pub fn project_compaction_input(
        &mut self,
        messages: &[rove_models::Message],
    ) -> Vec<rove_models::Message> {
        let shingles_present = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.erasure_shingles.is_empty());
        if !shingles_present {
            return messages.to_vec();
        }
        messages
            .iter()
            .map(|message| {
                let mut projected = message.clone();
                projected.content = self.project_erasure_text(&message.content);
                for block in &mut projected.content_blocks {
                    if let rove_models::ContentBlock::Text { text } = block {
                        *text = self.project_erasure_text(text);
                    }
                }
                projected
            })
            .collect()
    }

    pub fn snapshot(&self) -> Option<&MemorySnapshot> {
        self.snapshot.as_ref()
    }

    /// Record this turn's projected redaction fingerprint; returns true when
    /// it changed. Redaction is re-derived from pristine history every turn,
    /// so a constant fingerprint is steady state — the observability event
    /// fires on the change edge, not on every turn a redaction exists.
    pub fn record_redaction_fingerprint(&mut self, fingerprint: u64) -> bool {
        let changed = fingerprint != self.last_redaction_fingerprint;
        self.last_redaction_fingerprint = fingerprint;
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

/// True when every line of `before` survives in `after` at least as many
/// times as it appeared — the refresh added or reordered but withdrew
/// nothing. Line-granular because the recall index is a line-oriented
/// document: one hit is one block of lines, so a disappeared hit or a
/// rewritten snippet is exactly a line the model saw that is gone. The
/// shared header line cancels itself out.
fn lines_are_multisubset(before: &str, after: &str) -> bool {
    let mut remaining: Vec<&str> = after.lines().collect();
    for line in before.lines() {
        match remaining.iter().position(|candidate| *candidate == line) {
            Some(position) => {
                remaining.remove(position);
            }
            None => return false,
        }
    }
    true
}

/// Compose the correction notice from what is true right now plus the one
/// thing the present cannot express: whether earlier content was withdrawn.
/// Recomputing — rather than accumulating and superseding — is what makes a
/// stale notice impossible: when the operator re-grants a purpose or recreates
/// a topic, the fact that warranted the notice is gone, so the notice is gone,
/// and the prompt never asserts a withdrawal next to the very content it
/// describes. Redaction and revocation facts persist exactly as long as they
/// are true. The withdrawal caveat is different: it is a HISTORICAL fact —
/// assistant prose quoting withdrawn memory stays visible for the rest of the
/// run — so it persists exactly as long as the risk it warns about rather than
/// expiring after one turn. A one-turn expiry was the earlier design; it
/// oscillated the notice in and out at every planned-step boundary (each step
/// clones the original unrepaired working memory) and left standing prose
/// quotations unexplained from the second turn on.
fn correction_notice(
    recall_allowed: bool,
    retrieval_allowed: bool,
    withdrawal_latched: bool,
    redacted_tool_results: usize,
    summary_redacted: bool,
) -> Option<String> {
    let mut facts = Vec::new();
    if !recall_allowed {
        facts.push("automatic memory recall is revoked; no memory content is part of this prompt");
    }
    if withdrawal_latched {
        facts.push("memory content quoted or shown earlier in this conversation was withdrawn or superseded since; treat it as unreliable unless it matches the current memory state");
    }
    if !retrieval_allowed && redacted_tool_results > 0 {
        facts.push("memory retrieval is revoked; memory content quoted in earlier tool results is redacted and must not be used");
    } else if redacted_tool_results > 0 {
        facts.push("some memory content quoted in earlier tool results is redacted because its source was deleted or changed; it must not be used");
    }
    if summary_redacted {
        facts.push("a session or compaction summary carries redacted spans of deleted memory; that content was withdrawn and must not be used");
    }
    if facts.is_empty() {
        return None;
    }
    Some(format!(
        "Memory correction (operator decision, not an error): {}.",
        facts.join("; ")
    ))
}

/// Fingerprint one redacted tool result by its ORIGINAL content. The event
/// gate compares fingerprints rather than counts so that a same-count change
/// in composition — one topic recreated while another is deleted inside a
/// single probe window — still registers as a visible change. Hashing the
/// original content (not the position) keeps the fingerprint stable across
/// history appends; compaction reshaping the history legitimately re-edges
/// the fingerprint, which costs one extra observability event per compaction.
fn redaction_fingerprint_mix(fingerprint: u64, content: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    fingerprint ^ hasher.finish().wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Project history through the invalidation lens. Returns `None` when nothing
/// in this history needs redaction — the caller then uses the original
/// without copying. Memory tool results are identified structurally:
/// `tool_name` on the result plus the paired assistant call's arguments,
/// which `normalize_memory_topic_name` maps back to the exact slug.
pub fn project_history_through_invalidation(
    history: &[Message],
    snapshot: &MemorySnapshot,
) -> Option<(Vec<Message>, usize, u64)> {
    let retrieval_allowed = snapshot.tool_retrieval_allowed();
    let mut redacted = 0usize;
    let mut fingerprint = 0u64;
    let mut projected: Option<Vec<Message>> = None;
    for (index, message) in history.iter().enumerate() {
        let replacement = scrub_tool_message(history, index, message, snapshot, retrieval_allowed);
        if let Some(replacement) = replacement {
            redacted += 1;
            fingerprint = redaction_fingerprint_mix(fingerprint, &message.content);
            let projected = projected.get_or_insert_with(|| history.to_vec());
            projected[index] = replacement;
        }
    }
    projected.map(|messages| (messages, redacted, fingerprint))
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
                // Require the exact current document, including its stored identity.
                // A call that errored carries no memory content; a result
                // that errored is never a document body, but redacting an
                // error message is harmless and simpler than distinguishing.
                slug.is_none_or(|slug| !snapshot.attests_read(&slug, &message.content))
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
    if message.content == "No matching durable memory topics." {
        return None;
    }
    if !message.content.starts_with(SEARCH_HEADER) {
        let mut redacted = message.clone();
        redacted.content = REDACTED_TOPIC_RESULT.to_string();
        redacted.content_blocks.clear();
        return Some(redacted);
    }
    let mut changed = false;
    let mut kept = Vec::new();
    for line in message.content.lines() {
        if line != SEARCH_HEADER && !snapshot.attests_search(line) {
            changed = true;
            continue;
        }
        kept.push(line);
    }
    if !changed {
        return None;
    }
    let mut redacted = message.clone();
    redacted.content = kept.join("\n");
    redacted.content_blocks.clear();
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
    /// The compaction summary projected through the erasure-shingle lens —
    /// verbatim copies of deleted memory redacted — when the caller supplied
    /// one. The projection never mutates the stored summary: trace events
    /// and checkpoints keep the original bytes, and re-derivation after a
    /// crash replays the same input to the same redactions, exactly like the
    /// history projection.
    pub projected_compact_summary: Option<String>,
    pub report: InvalidationReport,
    /// Fingerprint of the redacted set in this turn's projection, folded into
    /// the visible-state comparison — part of the event gate, not the report.
    pub redaction_fingerprint: u64,
    /// True when anything the model can see changed since the last turn of
    /// this run: the converged memory section, the correction notice, or the
    /// redaction fingerprint. The comparison is against the CONVERGED state,
    /// not the mutation of this turn's working-memory copy — a planned step
    /// re-converges a fresh clone every step, which changes nothing the model
    /// has seen and therefore reports false.
    pub repaired: bool,
}

pub fn apply_memory_invalidation(
    guard: &mut ActiveMemoryGuard,
    working_memory: &mut Vec<Message>,
    histories: &[&[Message]],
    compact_summary: Option<&str>,
    session_summary: Option<&str>,
) -> InvalidationApplication {
    guard.poll();
    // The summary projections run before the snapshot borrow below:
    // shingles move only with captures, so a projection taken at the top of
    // the turn describes the same state the histories project against.
    let projected_compact_summary =
        compact_summary.map(|summary| guard.project_erasure_text(summary));
    let projected_session_summary =
        session_summary.map(|summary| guard.project_erasure_text(summary));
    // The observability identity of a summary redaction is the set of
    // fragments withdrawn — not the summary text around them: a compaction
    // that rewords surviving prose while redacting the same spans is no
    // event, while one that starts or stops quoting deleted content is the
    // visible change it genuinely is. Surface tags mix in so the same
    // fragment redacted in both summaries cannot XOR-cancel against itself.
    let compact_fragments = compact_summary.map(|summary| {
        guard
            .summary_redacted_fragments(summary)
            .into_iter()
            .map(|fragment| format!("compact-summary:{fragment}"))
            .collect::<Vec<_>>()
    });
    let session_fragments = session_summary.map(|summary| {
        guard
            .summary_redacted_fragments(summary)
            .into_iter()
            .map(|fragment| format!("session-summary:{fragment}"))
            .collect::<Vec<_>>()
    });
    let mut application = InvalidationApplication {
        projected_histories: Vec::new(),
        projected_compact_summary,
        report: InvalidationReport::default(),
        redaction_fingerprint: 0,
        repaired: false,
    };
    let Some(snapshot) = guard.snapshot() else {
        for _ in histories {
            application.projected_histories.push(None);
        }
        return application;
    };
    project_histories(snapshot, histories, &mut application);
    if let Some(fragments) = compact_fragments.as_ref()
        && !fragments.is_empty()
    {
        application.report.summary_redacted = true;
        for fragment in fragments {
            application.redaction_fingerprint =
                redaction_fingerprint_mix(application.redaction_fingerprint, fragment);
        }
    }
    // The session summary is the one summary surface with no pristine copy
    // anywhere in the prompt pipeline: it enters working memory once at run
    // start (from the resumed task state or the session-notes file) and the
    // raw text sits in the system message from then on. The caller carries
    // the pristine text in run state and passes it every turn; the rewrite
    // projects THAT, never the already-written message, so the projection
    // re-derives exactly like the compaction path. Recognition is
    // deliberately conservative — exact pristine match, or the redaction
    // marker this subsystem itself writes — so an impostor instruction or an
    // operator-authored note that merely shares the prefix is never
    // rewritten in place of the real summary.
    if let (Some(pristine), Some(projected)) = (session_summary, projected_session_summary.as_ref())
    {
        let pristine_message = format!("Session summary: {pristine}");
        let projected_message = format!("Session summary: {projected}");
        if let Some(fragments) = session_fragments.as_ref()
            && !fragments.is_empty()
        {
            application.report.summary_redacted = true;
            for fragment in fragments {
                application.redaction_fingerprint =
                    redaction_fingerprint_mix(application.redaction_fingerprint, fragment);
            }
        }
        for message in working_memory.iter_mut() {
            if message.role != rove_models::Role::System {
                continue;
            }
            let recognized = message.content == pristine_message
                || (message.content.starts_with("Session summary: ")
                    && message
                        .content
                        .contains(rove_state::memory::erasure::REDACTION_MARKER));
            if recognized && message.content != projected_message {
                message.content = projected_message.clone();
            }
        }
    }
    // The repair is unconditional, not gated on probe state. Working memory
    // is the caller's copy — a planned step clones the plan loop's original,
    // which a mid-step repair never wrote back — so the snapshot converging
    // with the backend says nothing about the copy in front of us. The repair
    // is idempotent: in steady state it compares equal and reports Unchanged,
    // which is exactly what keeps the no-change steady state byte-identical.
    // The PRE-repair copy still matters for one thing: it is what the first
    // turn of a resumed session would have shown without enforcement, so it
    // seeds the visible-state baseline.
    let pre_repair_section = working_memory
        .iter()
        .find(|message| is_durable_memory_message(message))
        .map(|message| message.content.clone());
    let recall_allowed = snapshot.automatic_recall_allowed();
    let retrieval_allowed = snapshot.tool_retrieval_allowed();
    let recall_index = if recall_allowed {
        snapshot.recall_index()
    } else {
        None
    };
    let outcome = repair_working_memory(working_memory, snapshot);
    // First apply of the run: the visible-state baseline is what the
    // pre-repair copy would have shown — for a resumed session with a
    // cross-run deletion, that is the stale section, and the removal IS a
    // visible change.
    let baseline = guard.last_visible.take().unwrap_or(VisibleState {
        section: pre_repair_section,
        notice: None,
        redaction_fingerprint: 0,
    });
    // Withdrawals latch the standing caveat: prose quotations of the
    // withdrawn content stay visible for the rest of the run, so the warning
    // does too. The latch fires only when content the model actually SAW is
    // gone or changed — the baseline section loses a line to the refresh or
    // is removed outright. A purely additive refresh, a hit reordering, or
    // the loss of content that was never displayed withdraws nothing the
    // model could quote, so it does not latch. Revocation-driven removal does
    // not withdraw facts — the topics still exist, their display is merely
    // paused — and injection adds rather than withdraws.
    let withdrew_visible_content = match outcome {
        RepairOutcome::Removed => recall_allowed && baseline.section.is_some(),
        RepairOutcome::Refreshed => match (&baseline.section, &recall_index) {
            (Some(before), Some(after)) => {
                let after = format!("{DURABLE_MEMORY_PREFIX}{}", after.trim_end());
                !lines_are_multisubset(before, &after)
            }
            (Some(_), None) => true,
            (None, _) => false,
        },
        _ => false,
    };
    if withdrew_visible_content {
        guard.withdrawal_latched = true;
    }
    match outcome {
        RepairOutcome::Refreshed | RepairOutcome::Injected => {
            application.report.recall_updated = true;
        }
        RepairOutcome::Removed => {
            if recall_allowed {
                application.report.recall_removed = true;
            } else {
                application.report.recall_revoked = true;
            }
        }
        RepairOutcome::Unchanged => {}
    }
    // Reconcile the correction notice against current facts: at most one
    // notice exists, and it is exactly the notice those facts compose.
    // Byte-stability matters — the steady state must not churn — so when the
    // facts change nothing, the existing notice is left untouched rather than
    // cleared and re-appended.
    let desired = correction_notice(
        recall_allowed,
        retrieval_allowed,
        guard.withdrawal_latched,
        application.report.redacted_tool_results,
        application.report.summary_redacted,
    );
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
    // The observability event answers "did anything the model can see change
    // since the last turn", not "did this subsystem do work". The comparison
    // target is the state the prompt converges to, so a step boundary that
    // re-converges a fresh clone to the byte-identical state the previous
    // step ended on reports nothing — nothing visible changed.
    let desired_section =
        recall_index.map(|index| format!("{DURABLE_MEMORY_PREFIX}{}", index.trim_end()));
    let visible = VisibleState {
        section: desired_section,
        notice: desired,
        redaction_fingerprint: application.redaction_fingerprint,
    };
    application.repaired = visible != baseline;
    if application.repaired && visible.notice != baseline.notice && !recall_allowed {
        // The revocation fact appearing or disappearing is itself the visible
        // change even when no memory section existed to remove.
        application.report.recall_revoked = true;
    }
    guard.last_visible = Some(visible);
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
            Some((projected, count, fingerprint)) => {
                application.report.redacted_tool_results += count;
                application.redaction_fingerprint ^= fingerprint;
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
        // Delegated subruns never compact — no compaction surface exists to
        // project — so the field stays empty on this path.
        projected_compact_summary: None,
        report: InvalidationReport::default(),
        redaction_fingerprint: 0,
        repaired: false,
    };
    let Some(snapshot) = guard.snapshot() else {
        for _ in histories {
            application.projected_histories.push(None);
        }
        return application;
    };
    project_histories(snapshot, histories, &mut application);
    // The projection-only path has no working-memory surface, so the
    // redaction fingerprint IS the whole converged visible state.
    application.repaired = guard.record_redaction_fingerprint(application.redaction_fingerprint);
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
            user_permissions: None,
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
            erasure_shingles: HashSet::new(),
            tool_results: Default::default(),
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
        let mut live = snapshot(&["database-rules"], true, true);
        live.tool_results
            .insert_read("database-rules", "Use Aurora database");
        assert!(
            project_history_through_invalidation(&history, &live).is_none(),
            "live topics keep their content"
        );
        let dead = snapshot(&[], true, true);
        let (projected, count, _) =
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
        let (projected, count, _) =
            project_history_through_invalidation(&history, &dead).expect("must redact");
        assert_eq!(count, 1);
        assert!(!projected[2].content.contains("use tabs"));
    }

    #[test]
    fn retrieval_revocation_redacts_every_memory_tool_result() {
        let history = read_memory_round("Database Rules", "Use Aurora database");
        let revoked = snapshot(&["database-rules"], true, false);
        let (projected, count, _) =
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
        let mut partial = snapshot(&["style"], true, true);
        partial.tool_results.insert_search("- [style] Style — project project memory; status=confirmed, source=user_directive (confidence 80%)");
        let (projected, count, _) =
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
        let (projected, _, _) =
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
    fn same_slug_sources_are_attested_by_exact_content_in_both_directions() {
        use rove_state::memory::durable::{
            MemoryScope, MemoryType, RecallOptions, ScopeVisibility,
        };
        use rove_state::memory::invalidation::capture_memory_snapshot;
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;
        use rove_state::memory::store::{MemoryStore, migrate_memory};
        for delete_user in [false, true] {
            let temp = tempfile::TempDir::new().unwrap();
            let workspace = temp.path().join("workspace");
            let user = temp.path().join("user");
            let mut history = Vec::new();
            for (path, body) in [(&workspace, "Old DB"), (&user, "New DB")] {
                migrate_memory(path, true).unwrap();
                permissions::set_permissions(path, 0, true, true, false, None, None).unwrap();
                let mut store = MemoryStore::open(path).unwrap();
                store
                    .write_user(
                        ManagedMemoryTopicWrite {
                            slug: "db".into(),
                            title: "Database".into(),
                            memory_type: MemoryType::Project,
                            scope: MemoryScope::Global,
                            confidence: 1.0,
                            description: String::new(),
                            content: body.into(),
                            supersedes: None,
                            valid_from: None,
                            valid_until: None,
                            scope_session: None,
                            scope_agent: None,
                        },
                        true,
                        None,
                    )
                    .unwrap();
                history.extend(read_memory_round(
                    "db",
                    &store.read("db").unwrap().unwrap().document(),
                ));
                let hits = store
                    .search("Database", RecallOptions::default(), true)
                    .unwrap();
                let mut search = Message::tool(
                    format!("{SEARCH_HEADER}\n{}\n", hits[0].search_line()),
                    None,
                );
                search.tool_name = Some("memory_search".into());
                history.push(search);
            }
            let before = capture_memory_snapshot(
                &workspace,
                "Database",
                8,
                &ScopeVisibility::anonymous(),
                Some(&user),
            )
            .unwrap();
            assert!(project_history_through_invalidation(&history, &before).is_none());
            MemoryStore::open(if delete_user { &user } else { &workspace })
                .unwrap()
                .delete("db")
                .unwrap();
            let after = capture_memory_snapshot(
                &workspace,
                "Database",
                8,
                &ScopeVisibility::anonymous(),
                Some(&user),
            )
            .unwrap();
            let (projected, count, _) =
                project_history_through_invalidation(&history, &after).unwrap();
            assert_eq!(count, 2, "the deleted read and search both withdraw");
            let (gone, retained) = if delete_user {
                ("New DB", "Old DB")
            } else {
                ("Old DB", "New DB")
            };
            assert!(
                !projected
                    .iter()
                    .any(|message| message.content.contains(gone))
            );
            assert!(
                projected
                    .iter()
                    .any(|message| message.content.contains(retained))
            );
            assert!(
                history.iter().any(|message| message.content.contains(gone)),
                "persisted history stays immutable"
            );
        }
    }

    #[test]
    fn malformed_legacy_neighbor_cannot_prevent_deletion_projection() {
        use rove_state::memory::durable::{self, RecallOptions, ScopeVisibility};
        use rove_state::memory::invalidation::capture_memory_snapshot;
        let temp = tempfile::TempDir::new().unwrap();
        let dir = temp.path();
        std::fs::create_dir(dir.join("topics")).unwrap();
        let document = "---\ntitle: Database [rules]\n---\nUse local DB";
        std::fs::write(dir.join("topics/db.md"), document).unwrap();
        // Index text, not frontmatter text, is what legacy search displays.
        std::fs::write(
            dir.join("MEMORY.md"),
            "# rove Memory\n\n- [Database  rules ](topics/db.md) — reference memory\n",
        )
        .unwrap();
        let hits = durable::recall_with_candidates_from_dir_sync(
            dir,
            "Database",
            RecallOptions::default(),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        let line = hits[0].search_line();
        let before =
            capture_memory_snapshot(dir, "Database", 8, &ScopeVisibility::anonymous(), None)
                .unwrap();
        assert!(before.attests_read("db", document));
        assert!(before.attests_search(&line));
        let mut guard =
            ActiveMemoryGuard::new(dir.to_path_buf(), "Database", 8, Default::default(), None);
        let history = read_memory_round("db", document);
        let mut working = Vec::new();
        assert_eq!(
            apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None)
                .report
                .redacted_tool_results,
            0
        );
        std::fs::write(
            dir.join("topics/broken.md"),
            b"---\ntitle: Broken\n---\n\xff",
        )
        .unwrap();
        std::fs::remove_file(dir.join("topics/db.md")).unwrap();
        let application =
            apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
        assert_eq!(application.report.redacted_tool_results, 1);
        assert!(
            !application.projected_histories[0]
                .as_ref()
                .unwrap()
                .iter()
                .any(|message| message.content.contains("Use local DB"))
        );
    }

    #[test]
    fn truncated_search_results_cannot_carry_unattested_fragments() {
        for text in [
            "Memory search res old secret",
            "Memory search results (inspect status before relying on a result):\n- [db old secret",
        ] {
            let mut message = Message::tool(text, None);
            message.tool_name = Some("memory_search".into());
            let (projected, count, _) =
                project_history_through_invalidation(&[message], &snapshot(&["db"], true, true))
                    .unwrap();
            assert_eq!(count, 1);
            assert!(!projected[0].content.contains("old secret"));
        }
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
    fn correction_notice_combines_current_facts_and_the_withdrawal_latch() {
        // Revoked recall is a current fact: it persists exactly as long as
        // the grant is off.
        let notice =
            correction_notice(false, true, false, 0, false).expect("a withdrawal explains itself");
        assert!(notice.contains("recall is revoked"), "{notice}");
        assert!(notice.starts_with(CORRECTION_NOTICE_PREFIX));

        // The latched withdrawal caveat is a standing fact: it composes
        // identically on every turn after the withdrawal, which is exactly
        // what keeps the notice stable across step boundaries.
        let notice = correction_notice(true, true, true, 0, false).unwrap();
        assert!(notice.contains("withdrawn or superseded"), "{notice}");
        assert_eq!(
            notice,
            correction_notice(true, true, true, 0, false).unwrap(),
            "the standing caveat is byte-stable turn over turn"
        );

        // Redactions persist exactly as long as they exist in the projection.
        let notice = correction_notice(true, true, false, 2, false).unwrap();
        assert!(notice.contains("redacted"), "{notice}");
        assert!(notice.contains("deleted"), "{notice}");

        // Revoked retrieval with visible redactions names both facts.
        let notice = correction_notice(true, false, false, 1, false).unwrap();
        assert!(notice.contains("retrieval is revoked"), "{notice}");
        // Revoked retrieval with nothing redacted narrates nothing: there is
        // no quoted content to warn about.
        assert!(correction_notice(true, false, false, 0, false).is_none());

        // A healthy snapshot in steady state produces no notice.
        assert!(correction_notice(true, true, false, 0, false).is_none());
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
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();

        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        // First turn: recall is granted, the section injects, no notice.
        let application = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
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
        let application = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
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
        let application = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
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
        let application = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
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
    fn user_grants_compose_with_both_legacy_and_sqlite_workspace_prompts() {
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;
        use rove_state::memory::store::{MemoryStore, migrate_memory};

        for sqlite_workspace in [false, true] {
            let temp = tempfile::TempDir::new().unwrap();
            let workspace_dir = temp.path().join("workspace-memory");
            let user_dir = temp.path().join("user-memory");
            if sqlite_workspace {
                migrate_memory(&workspace_dir, true).unwrap();
                permissions::set_permissions(&workspace_dir, 0, false, true, false, None, None)
                    .unwrap();
            } else {
                std::fs::create_dir_all(&workspace_dir).unwrap();
            }
            migrate_memory(&user_dir, true).unwrap();
            {
                let mut store = MemoryStore::open(&user_dir).unwrap();
                store
                    .write_user(
                        ManagedMemoryTopicWrite {
                            slug: "database-rules".into(),
                            title: "Database rules".into(),
                            memory_type: MemoryType::Project,
                            scope: MemoryScope::Global,
                            confidence: 0.95,
                            description: String::new(),
                            content: "Use Aurora database".into(),
                            supersedes: None,
                            valid_from: None,
                            valid_until: None,
                            scope_session: None,
                            scope_agent: None,
                        },
                        true,
                        None,
                    )
                    .unwrap();
            }
            permissions::set_permissions(&user_dir, 0, true, true, false, None, None).unwrap();
            let mut guard = ActiveMemoryGuard::new(
                workspace_dir,
                "database",
                8,
                Default::default(),
                Some(user_dir.clone()),
            );
            let document = MemoryStore::open(&user_dir)
                .unwrap()
                .read("database-rules")
                .unwrap()
                .unwrap()
                .document();
            let history = read_memory_round("database-rules", &document);
            let mut working = Vec::new();
            let first =
                apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
            assert_eq!(first.report.redacted_tool_results, 0);
            assert!(
                working
                    .iter()
                    .any(|message| message.content.contains("Aurora")),
                "granted user recall survives workspace recall disabled: {working:?}"
            );
            permissions::set_permissions(&user_dir, 1, false, false, false, None, None).unwrap();
            let revoked =
                apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
            assert_eq!(
                revoked.report.redacted_tool_results, 1,
                "user retrieval revocation applies to legacy too"
            );
            assert!(
                !working
                    .iter()
                    .any(|message| message.content.contains("Aurora"))
            );
            let projected =
                project_history_through_invalidation(&history, guard.snapshot.as_ref().unwrap())
                    .unwrap()
                    .0;
            assert!(
                !projected
                    .iter()
                    .any(|message| message.content.contains("Aurora"))
            );
            assert!(
                history
                    .iter()
                    .any(|message| message.content.contains("Aurora")),
                "canonical history stays immutable"
            );
        }
    }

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
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();

        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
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
                    MemoryStore::open(&memory_dir)
                        .unwrap()
                        .read("database-rules")
                        .unwrap()
                        .unwrap()
                        .document(),
                    Some("call-1".to_string()),
                );
                message.tool_name = Some("read_memory".to_string());
                message
            },
        ];
        let first = apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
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
        let revoked = apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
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
        let application =
            apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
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
        let application =
            apply_memory_invalidation(&mut guard, &mut working, &[&history], None, None);
        assert_eq!(application.report.redacted_tool_results, 0);
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)),
            "the notice dies with its facts: {working:?}"
        );
        assert!(application.repaired, "the lifting of redaction IS news");
    }

    /// The planned-step flap regression: steps clone the plan loop's original
    /// working memory, so every step's first turn re-converges a copy that
    /// was never repaired. The repair must still run (the copy is genuinely
    /// stale), but the correction notice must be byte-stable across the
    /// boundary and the observability event must stay quiet — nothing the
    /// model can see changed between one step's last turn and the next step's
    /// first. Driven through the real store with a deletion mid-flight.
    #[test]
    fn step_boundary_reconvergence_is_byte_stable_and_silent() {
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
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();

        // The plan loop's original working memory: repaired once at run start
        // (injection), then never again — the mid-step repair writes into the
        // step's clone, not into this original.
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut plan_loop_original: Vec<Message> = Vec::new();
        apply_memory_invalidation(&mut guard, &mut plan_loop_original, &[], None, None);
        assert!(
            plan_loop_original
                .iter()
                .any(|m| m.content.contains("Aurora")),
            "run start injects the section: {plan_loop_original:?}"
        );

        // Step 1 clones the original. Mid-step, the operator deletes the
        // topic; the deletion turn fires exactly one event.
        let mut step1 = plan_loop_original.clone();
        let application = apply_memory_invalidation(&mut guard, &mut step1, &[], None, None);
        assert!(!application.repaired, "steady state before the deletion");
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            assert!(store.delete("database-rules").unwrap());
        }
        let deletion_turn = apply_memory_invalidation(&mut guard, &mut step1, &[], None, None);
        assert!(deletion_turn.repaired, "the deletion IS visible news");
        assert!(deletion_turn.report.recall_removed);
        assert!(
            !step1.iter().any(|m| m.content.contains("Aurora")),
            "the section leaves the copy"
        );
        let notices: Vec<String> = step1
            .iter()
            .filter(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
            .map(|m| m.content.clone())
            .collect();
        assert_eq!(notices.len(), 1, "exactly one notice: {step1:?}");
        assert!(
            notices[0].contains("withdrawn or superseded"),
            "the standing caveat names the withdrawal: {}",
            notices[0]
        );

        // Later turns of step 1: the caveat persists unchanged — it no
        // longer expires after one turn, because prose quotations of the
        // withdrawn content stay visible for the rest of the run.
        let steady = apply_memory_invalidation(&mut guard, &mut step1, &[], None, None);
        assert!(!steady.repaired, "no flap inside the step");
        assert!(
            step1.iter().any(|m| m.content == notices[0]),
            "the same notice bytes survive: {step1:?}"
        );

        // Step 2 clones the ORIGINAL — the stale pre-deletion copy, section
        // included. The repair must strip it again, but since the converged
        // state matches what the model has seen since the deletion turn, no
        // event fires and the notice is byte-identical.
        let mut step2 = plan_loop_original.clone();
        assert!(
            step2.iter().any(|m| m.content.contains("Aurora")),
            "the clone really is unrepaired"
        );
        let boundary = apply_memory_invalidation(&mut guard, &mut step2, &[], None, None);
        assert!(
            !boundary.repaired,
            "re-converging a fresh clone is not visible news"
        );
        assert!(
            !step2.iter().any(|m| m.content.contains("Aurora")),
            "the stale section is still repaired away: {step2:?}"
        );
        let notices2: Vec<String> = step2
            .iter()
            .filter(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
            .map(|m| m.content.clone())
            .collect();
        assert_eq!(notices2.len(), 1, "exactly one notice in step 2: {step2:?}");
        assert_eq!(
            notices2[0], notices[0],
            "the caveat is byte-stable across the step boundary"
        );
        // And it stays quiet for the rest of step 2 — the old design
        // re-fired the notice in every step for the rest of the run.
        let quiet = apply_memory_invalidation(&mut guard, &mut step2, &[], None, None);
        assert!(!quiet.repaired, "no oscillation inside step 2 either");
    }

    /// A same-count composition change inside one probe window must still
    /// register: topic X is recreated (un-redacting its old quote) while
    /// topic Y is deleted (redacting its quote). Counts compare equal, so
    /// only the content fingerprint sees the edge.
    #[test]
    fn redaction_fingerprint_catches_same_count_composition_changes() {
        let x_round = read_memory_round("Topic X", "content of topic x is long enough");
        let y_round = read_memory_round("Topic Y", "content of topic y is long enough");
        let mut history = x_round.clone();
        history.extend(y_round.clone());

        // Both dead: two redactions.
        let dead = snapshot(&[], true, true);
        let (_, count_xy, fingerprint_xy) =
            project_history_through_invalidation(&history, &dead).expect("both redact");
        assert_eq!(count_xy, 2);

        // X alive again, Y still dead: one redaction of DIFFERENT content
        // than Y-alive-X-dead would produce.
        let mut x_live = snapshot(&["topic-x"], true, true);
        x_live
            .tool_results
            .insert_read("topic-x", "content of topic x is long enough");
        let (_, count_x, fingerprint_x) =
            project_history_through_invalidation(&history, &x_live).expect("y redacts");
        let mut y_live = snapshot(&["topic-y"], true, true);
        y_live
            .tool_results
            .insert_read("topic-y", "content of topic y is long enough");
        let (_, count_y, fingerprint_y) =
            project_history_through_invalidation(&history, &y_live).expect("x redacts");
        assert_eq!(count_x, 1);
        assert_eq!(count_y, 1);
        assert_ne!(
            fingerprint_x, fingerprint_y,
            "same count, different composition: the fingerprint must differ"
        );
        assert_ne!(
            fingerprint_xy, fingerprint_x,
            "the fingerprint tracks the redacted set, not just its size"
        );
    }

    /// The withdrawal latch is precise about what the model SAW: a purely
    /// additive refresh or a hit reordering withdraws nothing quotable, so no
    /// caveat appears — while a refresh that drops or rewrites a visible hit
    /// latches the caveat for the rest of the run.
    #[test]
    fn withdrawal_latch_distinguishes_additive_from_destructive_refreshes() {
        // Multiset subset semantics directly.
        let before = "Durable memory:\n# rove Memory\n\n- [a] alpha\n- [b] beta";
        assert!(lines_are_multisubset(before, before));
        assert!(lines_are_multisubset(
            before,
            "Durable memory:\n# rove Memory\n\n- [b] beta\n- [a] alpha\n- [c] gamma"
        ));
        assert!(!lines_are_multisubset(
            before,
            "Durable memory:\n# rove Memory\n\n- [a] alpha"
        ));
        assert!(!lines_are_multisubset(
            before,
            "Durable memory:\n# rove Memory\n\n- [a] alpha\n- [b] beta rewritten"
        ));

        // End to end through a real store: an additive refresh latches
        // nothing, a destructive one latches the caveat permanently.
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;
        use rove_state::memory::store::{MemoryStore, migrate_memory};

        fn topic(slug: &str, content: &str) -> ManagedMemoryTopicWrite {
            ManagedMemoryTopicWrite {
                slug: slug.into(),
                title: slug.into(),
                memory_type: MemoryType::Project,
                scope: MemoryScope::Project,
                confidence: 0.9,
                description: String::new(),
                content: content.into(),
                supersedes: None,
                valid_from: None,
                valid_until: None,
                scope_session: None,
                scope_agent: None,
            }
        }
        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        migrate_memory(&memory_dir, true).unwrap();
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    topic("database-rules", "use the aurora database everywhere"),
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
        assert!(working.iter().any(|m| m.content.contains("aurora")));

        // Additive: a second matching topic joins the recall — the section
        // visibly changes (an event is fine) but nothing the model saw is
        // gone, so no caveat may appear.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    topic("database-backup", "snapshot the database nightly"),
                    true,
                    None,
                )
                .unwrap();
        }
        let additive = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
        assert!(
            additive.report.recall_updated,
            "the additive join is a refresh"
        );
        assert!(
            !working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)),
            "an additive refresh withdraws nothing: {working:?}"
        );

        // Destructive: rewriting the first topic's body removes lines the
        // model saw — the caveat latches and persists byte-stable.
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            let current = store.read("database-rules").unwrap().unwrap();
            store
                .write_user(
                    topic("database-rules", "use the cassandra database everywhere"),
                    false,
                    Some(&current.updated_at),
                )
                .unwrap();
        }
        apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
        let caveats: Vec<String> = working
            .iter()
            .filter(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX))
            .map(|m| m.content.clone())
            .collect();
        assert_eq!(caveats.len(), 1, "exactly one caveat: {working:?}");
        assert!(
            caveats[0].contains("withdrawn or superseded"),
            "the destructive refresh is a withdrawal: {}",
            caveats[0]
        );
        let steady = apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
        assert!(!steady.repaired, "the latched caveat is steady state");
        assert!(
            working.iter().any(|m| m.content == caveats[0]),
            "the same caveat bytes persist: {working:?}"
        );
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

    /// Shared fixture for summary-projection tests: one confirmed memory
    /// whose content is long enough to shingle, in a real SQLite store.
    fn provisioned_memory_store() -> (tempfile::TempDir, std::path::PathBuf) {
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;
        use rove_state::memory::permissions;

        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        rove_state::memory::store::migrate_memory(&memory_dir, true).unwrap();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "database-rules".into(),
                        title: "Database rules".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 0.95,
                        description: String::new(),
                        content: "Use the Aurora database for every service in this workspace because it scales horizontally across regions".into(),
                        supersedes: None,
                        valid_from: None,
                        valid_until: None,
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();
        (temp, memory_dir)
    }

    const MEMORY_COPY: &str = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";

    fn quoting_summary() -> String {
        format!(
            "Earlier the run established conventions. {MEMORY_COPY}. The operator also asked for terse output."
        )
    }

    #[test]
    fn summary_compacted_pre_deletion_redacts_at_the_next_turn() {
        // The core guarantee: a summary written while the memory was alive
        // carries the verbatim copy; deletion stages the shingles, and the
        // next turn's projection redacts the copy out of what the model sees
        // — while the stored summary (what the caller passes in) is never
        // mutated. The same summary string is passed on both turns, so the
        // redaction also proves the projection cache keys on the capture
        // generation correctly: a stale cache would return the unredacted
        // text from the pre-deletion turn.
        let (_temp, memory_dir) = provisioned_memory_store();
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let summary = quoting_summary();
        // Turn before the deletion: nothing redacts — the memory is alive.
        let before = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&summary), None);
        assert_eq!(
            before.projected_compact_summary.as_deref(),
            Some(summary.as_str()),
            "a live memory's copies are never redacted"
        );
        assert!(!before.report.summary_redacted);
        // Delete: the tombstone transaction stages the erasure shingles and
        // bumps the content epoch, so the probe moves and the next capture
        // carries the shingles.
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let after = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&summary), None);
        let projected = after
            .projected_compact_summary
            .expect("the summary projects every turn");
        assert!(
            projected.contains(rove_state::memory::erasure::REDACTION_MARKER),
            "the copy redacts out of the injected summary: {projected}"
        );
        assert!(
            !projected.contains("scales horizontally"),
            "no copied span survives: {projected}"
        );
        assert!(
            projected.contains("terse output"),
            "unrelated summary prose survives: {projected}"
        );
        assert!(after.report.summary_redacted);
        // The observability gate fires exactly on this change edge: the
        // visible-state fingerprint now includes the summary redaction.
        assert!(
            after.repaired,
            "the deletion reaching the summary is visible"
        );
        // The stored input is untouched — projection never mutates.
        assert_eq!(summary, quoting_summary());
    }

    #[test]
    fn summary_projection_is_byte_stable_in_steady_state() {
        // Steady state: same generation, same summary — the projection cache
        // returns byte-identical output and the event gate stays quiet after
        // the change edge.
        let (_temp, memory_dir) = provisioned_memory_store();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let summary = quoting_summary();
        let first = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&summary), None);
        let second = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&summary), None);
        assert_eq!(
            first.projected_compact_summary, second.projected_compact_summary,
            "steady-state projection is byte-identical"
        );
        assert!(
            !second.repaired,
            "no second event: the converged state did not change again"
        );
    }

    #[test]
    fn summary_projection_re_derives_identically_across_guard_instances() {
        // Resume re-derivation: a fresh guard over the same store reproduces
        // the exact projection, because shingles are durable state and the
        // projection is a pure function of snapshot plus input.
        let (_temp, memory_dir) = provisioned_memory_store();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let summary = quoting_summary();
        let mut first_guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let first =
            apply_memory_invalidation(&mut first_guard, &mut working, &[], Some(&summary), None);
        drop(first_guard);
        let mut resumed_guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working_resumed: Vec<Message> = Vec::new();
        let resumed = apply_memory_invalidation(
            &mut resumed_guard,
            &mut working_resumed,
            &[],
            Some(&summary),
            None,
        );
        assert_eq!(
            first.projected_compact_summary, resumed.projected_compact_summary,
            "a fresh guard re-derives the identical redaction"
        );
    }

    #[test]
    fn summary_projection_degrades_to_identity_without_shingles() {
        // Legacy captures carry no shingles — and stores without deletions
        // carry none either — so the projection is the identity: zero cost,
        // zero behavior change on every pre-erasure conversation.
        let (_temp, memory_dir) = provisioned_memory_store();
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let summary = quoting_summary();
        let application =
            apply_memory_invalidation(&mut guard, &mut working, &[], Some(&summary), None);
        assert_eq!(
            application.projected_compact_summary.as_deref(),
            Some(summary.as_str()),
            "no shingles means no projection"
        );
        assert!(!application.report.summary_redacted);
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

    /// The resumed-session channel: the compaction summary bytes persisted
    /// into `TaskState.summary` re-enter working memory as a `Session
    /// summary:` system message. Deletion must redact the verbatim copy out
    /// of that message in place — this is the channel the compaction-summary
    /// injection alone cannot reach, because the injected copy inside
    /// working memory is the only thing the model ever sees.
    #[test]
    fn session_summary_redacts_in_place_and_explains_itself() {
        let (_temp, memory_dir) = provisioned_memory_store();
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let summary = quoting_summary();
        let mut working = vec![
            Message::system("agent instructions"),
            Message::system(format!("Session summary: {summary}")),
        ];
        // Before the deletion: nothing changes, nothing fires.
        let before = apply_memory_invalidation(&mut guard, &mut working, &[], None, Some(&summary));
        assert!(!before.report.summary_redacted);
        assert!(
            working[1].content.contains("scales horizontally"),
            "a live memory's copies are never redacted: {:?}",
            working[1].content
        );
        // Delete: the next turn redacts the copy inside the session-summary
        // message in place, and the correction notice explains it — the
        // deleted topic is gone from recall, so the notice is the only
        // explanation the model receives.
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let after = apply_memory_invalidation(&mut guard, &mut working, &[], None, Some(&summary));
        assert!(after.report.summary_redacted);
        assert!(
            !working[1].content.contains("scales horizontally"),
            "the verbatim copy is gone from the message: {:?}",
            working[1].content
        );
        assert!(
            working[1]
                .content
                .contains(rove_state::memory::erasure::REDACTION_MARKER),
            "the redaction marker sits where the copy was: {:?}",
            working[1].content
        );
        assert!(
            working[1].content.contains("terse output"),
            "unrelated summary prose survives: {:?}",
            working[1].content
        );
        assert!(
            working
                .iter()
                .any(|m| m.content.starts_with(CORRECTION_NOTICE_PREFIX)
                    && m.content.contains("summary carries redacted spans")),
            "the notice explains the redacted summary: {working:?}"
        );
        // Steady state: the redacted shape converges byte-identically and
        // the observability gate stays quiet.
        let steady = apply_memory_invalidation(&mut guard, &mut working, &[], None, Some(&summary));
        assert!(!steady.repaired, "steady redaction is not news");
        // Operator re-attestation: the recreated fact's live coverage
        // shelters the shingles its windows state, and the very next turn
        // restores the live copy — permanent shingles must never permanently
        // censor what the operator restated.
        {
            use rove_state::memory::durable::{MemoryScope, MemoryType};
            use rove_state::memory::management::ManagedMemoryTopicWrite;
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "database-rules-restated".into(),
                        title: "Database rules".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 0.95,
                        description: String::new(),
                        content: format!("{MEMORY_COPY}, restated after review"),
                        supersedes: None,
                        valid_from: None,
                        valid_until: None,
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        let restored =
            apply_memory_invalidation(&mut guard, &mut working, &[], None, Some(&summary));
        assert!(
            working[1].content.contains("scales horizontally"),
            "re-attestation lifts the redaction of the now-live copy: {:?}",
            working[1].content
        );
        assert!(
            restored.repaired,
            "the restoration is visible news exactly once"
        );
    }

    /// The compaction input — the transcript the summary model reads — must
    /// project through the same lens: prose copies of deleted memory inside
    /// assistant or operator text are invisible to structural projection, and
    /// without this the summary model re-copies them into fresh summaries
    /// every time the prefix drops.
    #[test]
    fn compaction_input_projection_redacts_prose_copies_the_summary_model_would_see() {
        let (_temp, memory_dir) = provisioned_memory_store();
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let transcript = vec![
            Message::user("which database do we use?"),
            Message::assistant(format!(
                "I decided we follow the rule: {MEMORY_COPY} — noted"
            )),
            Message::user("thanks, keep it terse"),
        ];
        // Before deletion the input passes through unchanged.
        let projected = guard.project_compaction_input(&transcript);
        assert_eq!(projected, transcript);
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        // The guard refreshes its capture through the per-turn invalidation
        // probe, exactly like production: compaction runs later in the same
        // turn assembly, after the probe already recaptured the epoch bump.
        let mut working = Vec::new();
        apply_memory_invalidation(&mut guard, &mut working, &[], None, None);
        let projected = guard.project_compaction_input(&transcript);
        assert_eq!(
            projected[0], transcript[0],
            "unrelated messages pass through byte-identically"
        );
        assert_eq!(projected[2], transcript[2]);
        assert!(
            !projected[1].content.contains("scales horizontally"),
            "the prose copy never reaches the summary model: {:?}",
            projected[1].content
        );
        assert!(
            projected[1]
                .content
                .contains(rove_state::memory::erasure::REDACTION_MARKER),
            "the marker marks the withdrawn span: {:?}",
            projected[1].content
        );
        assert!(
            projected[1].content.contains("noted"),
            "surrounding prose survives: {:?}",
            projected[1].content
        );
        // The original transcript is immutable — projection is a copy.
        assert!(
            transcript[1].content.contains("scales horizontally"),
            "the stored history is never mutated"
        );
    }

    /// A system message that merely shares the session-summary prefix — an
    /// agent instruction, an operator note — must never be rewritten: the
    /// rewrite recognizes only the exact pristine injection or the redaction
    /// marker this subsystem itself writes.
    #[test]
    fn session_summary_rewrite_never_touches_impostor_messages() {
        let (_temp, memory_dir) = provisioned_memory_store();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let summary = quoting_summary();
        let impostor = "Session summary: always prefer terse output in this workspace".to_string();
        let mut working = vec![
            Message::system(impostor.clone()),
            Message::system(format!("Session summary: {summary}")),
        ];
        apply_memory_invalidation(&mut guard, &mut working, &[], None, Some(&summary));
        assert_eq!(
            working[0].content, impostor,
            "the impostor survives byte-identically"
        );
        assert!(
            !working[1].content.contains("scales horizontally"),
            "the real summary is redacted in place: {:?}",
            working[1].content
        );
        // A redacted-shape message NOT derived from this pristine text —
        // recognized by the marker, rewritten to this run's projection. That
        // is deliberate: the marker is this subsystem's namespace, and a
        // foreign redacted summary in working memory is exactly the resumed-
        // copy case the rewrite exists for.
    }

    /// The observability identity of a summary redaction is the withdrawn
    /// fragment set: a compaction that rewords the prose AROUND the same
    /// redacted spans is not news, while one that stops quoting lifts the
    /// redaction and is. This is what keeps post-deletion compactions from
    /// refiring the event on every turnover for the rest of the session.
    #[test]
    fn summary_redaction_fingerprint_tracks_withdrawn_fragments_not_prose() {
        let (_temp, memory_dir) = provisioned_memory_store();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let first_summary = quoting_summary();
        let first =
            apply_memory_invalidation(&mut guard, &mut working, &[], Some(&first_summary), None);
        assert!(first.report.summary_redacted);
        assert!(first.repaired, "the first redaction is news");
        // A compaction rewrites the summary: same redacted memory, different
        // surrounding prose. The withdrawn fragment set is unchanged, so the
        // converged visible state is unchanged — no refire.
        let reworded = format!(
            "Differently phrased recap of the same session. {MEMORY_COPY}. Terse output remains requested."
        );
        let turnover =
            apply_memory_invalidation(&mut guard, &mut working, &[], Some(&reworded), None);
        assert!(
            turnover.report.summary_redacted,
            "the redaction itself persists"
        );
        assert!(
            !turnover.repaired,
            "same fragments withdrawn: turnover alone is not news"
        );
        let quiet = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&reworded), None);
        assert!(!quiet.repaired, "steady state stays quiet");
        // A compaction that stops quoting lifts the redaction: the fragment
        // set empties, which IS a visible change exactly once.
        let clean = "A summary with no memory copies at all.".to_string();
        let lifted = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&clean), None);
        assert!(!lifted.report.summary_redacted);
        assert!(lifted.repaired, "the lifting is visible news exactly once");
        let settled = apply_memory_invalidation(&mut guard, &mut working, &[], Some(&clean), None);
        assert!(!settled.repaired, "and then quiet again");
    }

    /// The compaction summary fingerprinted by fragments still mixes per
    /// surface: the same fragment redacted in the session summary and the
    /// compaction summary cannot cancel itself out of the fingerprint.
    #[test]
    fn summary_fingerprints_are_namespaced_per_surface() {
        let (_temp, memory_dir) = provisioned_memory_store();
        {
            let mut store = rove_state::memory::store::MemoryStore::open(&memory_dir).unwrap();
            store.delete("database-rules").unwrap();
        }
        let mut guard =
            ActiveMemoryGuard::new(memory_dir.clone(), "database", 8, Default::default(), None);
        let mut working: Vec<Message> = Vec::new();
        let summary = quoting_summary();
        let both = apply_memory_invalidation(
            &mut guard,
            &mut working,
            &[],
            Some(&summary),
            Some(&summary),
        );
        assert!(both.report.summary_redacted);
        assert_ne!(
            both.redaction_fingerprint, 0,
            "identical fragments on two surfaces must not cancel"
        );
    }
}
