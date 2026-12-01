# Memory active-context invalidation validation

Date: 2026-12-01. Branch: `feature/memory-context-invalidation`, stacked on
`feature/memory-extraction` at `e6dfeab`.
Keep the experimental memory series isolated and in draft pending owner review.

## Delivered capability

Deletion and revocation now reach runs already in flight. Before every model
turn, every kernel host — the unplanned loop, the planned step runner and
delegated subruns — enforces the operator's current memory decisions as a
projection computed at prompt assembly:

- **Cheap probe, expensive snapshot only on change.** The probe is one
  read-only SQLite epoch query (250 ms busy timeout, no cross-process memory
  barrier — a pure reader needs only page consistency) or a few `stat` calls
  in legacy file mode. Grants, the live slug set and recomputed recall are
  captured only when the probe reports a change. The probe token advances
  only WITH a successful capture: a transient capture failure retries on the
  next turn instead of wedging enforcement on stale state.
- **Recall repair is outcome-driven.** The durable-memory working-memory
  message is rewritten in place, removed on revocation/empty recall, or
  injected when recall newly finds topics. The correction notice — and the
  `memory_invalidation` observability event — exist only when something
  actually changed or something was redacted: a steady-state first turn is a
  byte-identical no-op and never narrates a correction. Byte equality holds
  because recall recomputation runs the original user message through exactly
  the same sanitization the run-start recall applies, rendered through the
  same shared rendering function.
- **Tool results redact in place.** `read_memory` results pair back to their
  topic through the wire `tool_call_id` and the shared Unicode-aware slug
  normalization (the pairing scan is bounded to preceding messages, so a
  later round reusing the call id cannot steal the association); dead topics
  and retrieval revocation replace content with a redaction placeholder.
  `memory_search` results lose dead-topic lines while live hits survive; full
  revocation redacts the whole result. Redaction replaces in place so slice
  indices stay aligned for compaction. Session-note extraction and compaction
  consume the projected history, so withdrawn content is not flushed into
  session notes either.
- **Projection, not mutation.** Traces, persisted history and working memory
  on disk are never rewritten: a crash or resume replays original events and
  re-derives identical redactions. Subruns receive no automatic recall by
  design, but memory they quoted through tools projects through the same
  lens. Enforcement degrades to best effort on probe/snapshot failure —
  consistent with run-start recall — except that an unreadable legacy topic
  file counts as dead, because deletion is the operator's erasure primitive
  and erasure beats availability.

## Design decisions recorded

- **Erasure wins over cache warmth.** Replacing prompt content ends
  prefix-cache reuse for the remainder of that turn; deletion is the
  operator's erasure primitive, so the trade is deliberate.
- **Correction over silent absence.** The model is told explicitly that
  withdrawn content must not be used, because assistant messages quoting
  memory are prose the projection cannot attribute; the notice is the
  mitigation there.
- **Per-turn cost is bounded**: one epoch read (microseconds hot) or a few
  stats, plus a linear scan of tool-result metadata; histories clone only
  when redaction actually fires.
- **Fail-open except per-file erasure.** Probe or snapshot failure skips
  enforcement for that turn and retries; only a wholly unreadable legacy
  topic file counts as dead, and only for liveness.

## Validation environment note: shared-target contamination

While validating this stage, cargo was caught silently linking stale crate
artifacts across worktrees: workspace path-dependencies hash identically in
every checkout while dep-info paths are package-relative, so a rebuild in one
checkout passes as fresh in another whose sources are older — producing
phantom `unresolved import` errors and, worse, validation that silently runs
against another branch's code. Every number below was produced after this
worktree was isolated into its own `target/`; `docs/development.md` now
records the correct protocol (sharing only for byte-identical Rust content).
The earlier memory stages were validated in the shared layout; their branches
are strictly stacked, but validation of the final series should re-run in
isolated targets before any merge decision.

A second environmental trap surfaced and was diagnosed to mechanism during
this stage: the `tui_launch_*` CLI tests hang on this machine with zero memory
frames in their stacks — they block inside `SecKeychainFindGenericPassword`
during `assemble_run`'s provider-profile resolution. Root cause: the operator's
real `~/.rove/config.toml` holds a profile whose API key lives in the macOS
keychain, and keychain ACL approval for a freshly rebuilt unsigned binary is
an interactive GUI prompt no headless test process can answer. `--model fake`
still resolves the configured active profile before the fake protocol is
special-cased, which is a pre-existing design weakness against the
no-network-deterministic rule, NOT a memory regression — verified by running
the exact pair green under `ROVE_CONFIG_ROOT` isolation. Earlier-stage reports
that attributed these tests to a pre-existing failure were right about the
outcome for the wrong reason; the correct invocation on this machine is the
isolated one above. The fake-should-bypass-profile-resolution defect is
recorded as follow-up evidence, unfixed here because it sits outside the
memory series.

## Verification

| Check | Result |
| --- | --- |
| `cargo test -p rove-state --lib` | 242 passed, 2 failed — the unchanged pre-existing `external_commit_guard_*` environment failures (`SQLITE_CANTOPEN_SYMLINK` through macOS `/var`→`/private/var`); same failure signature as unmodified main |
| `cargo test -p rove-engine` | 123 + 14 + 2 + 4 + 1 + 2 passed, 0 failed |
| `cargo test -p rove-app-bootstrap -p rove-api` | 105 + 23 + 263 passed, 0 failed — including `project_config_rejects_provider_options`, whose earlier failure in the shared target was itself a contamination symptom |
| `cargo test -p rove-integration-tests` | 216 + 323 + 1 passed, 0 failed — includes the three new invalidation end-to-end tests |
| `ROVE_CONFIG_ROOT=<isolated> cargo test -p rove-cli --lib` | 197 passed, 0 failed — including both `tui_launch_starts_a_successor_claim_*` and `tui_launch_drains_a_queued_successor_*` |
| `python3 scripts/memory-sqlite-smoke.py` (fresh isolated-target binary) | all checks pass, including the v6 content_hash backfill verification |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | clean |

## Independent review

A fresh adversarial review (blind brief: 17 invariants, instructed to doubt
every claim) ran against the stage diff. Verdicts and resolutions:

| Finding | Verdict | Resolution |
| --- | --- | --- |
| 1. Working-memory repairs never survive a planned-step boundary: each step receives a fresh clone of the plan loop's original working memory, so a mid-step repair never reaches later steps, and the probe-transition latch then suppresses re-repair forever — deleted memory re-leaks in every subsequent step's prompts | CONFIRMED — critical, release-blocking; the reviewer reproduced the leak end to end in a two-step planned run | FIXED: the repair now converges working memory unconditionally every turn (idempotent, byte-comparing in steady state), so convergence never depends on which copy a host assembles from; the latch is removed entirely. Regression test `planned_run_never_retransmits_deleted_memory_in_later_steps` covers the exact two-step scenario end to end |
| 2. Correction notices go stale on re-grant, contradicting visible content: retrieval revoke-then-regrant (or topic recreation) leaves the withdrawal notice next to the re-visible content it declares unusable, because clearing only fired on superseding repairs and those transitions change nothing in the section | CONFIRMED — medium | FIXED: the notice is recomputed as a pure function of current facts (grants, this turn's visible redactions, this turn's transition) and reconciled in place every turn — it cannot contradict facts because it is a function of facts. Regression test `regranted_retrieval_clears_the_withdrawal_notice` pins scenario A, including steady-state byte stability under revocation and the re-grant lift |
| 3. `memory_invalidation` observability event fires every turn while any redaction is active — identical noise per turn for the rest of the run | CONFIRMED — low | FIXED: the event now fires only when something the model can see changed — section movement, notice change, or redaction-count change — in all three kernel hosts |
| 4. Legacy capture swallowed `read_dir` failure into a successful empty-liveness snapshot, redacting every memory tool result until the backend next changed — fail-closed against the subsystem's contract | CONFIRMED — low | FIXED: non-`NotFound` `read_dir` errors now propagate as capture failure, which retries next turn; only a missing directory yields an empty snapshot |
| 5. Memory-section detection is prefix-hijackable by an agent instruction opening with the same prefix — the lookalike would be rewritten in place of the real section, which would stay live and unrepaired | PLAUSIBLE — low | FIXED: detection now requires the recall-index body marker (`# rove Memory`) after the prefix; regression test `prefix_alike_messages_do_not_hijack_the_repair` pins both injection and removal with a lookalike present |
| Note: capture takes the memory barrier briefly while its reads are pure queries that could use the probe's read-only connection | observation, not a defect | kept as the documented follow-up — unchanged from the blocking-bounds section |

The review verified invariants 1–17 as claimed apart from the findings
above, including the token-advances-only-with-capture ordering, byte-identical
steady-state composition, bounded pairing scan, exact line pruning,
compaction-aligned in-place redaction, probe barrier-freedom, fail-open
capture posture, provider-serialization reachability of redaction, and the
content-free shape of notices, events and placeholders.

Post-fix validation (same commands as the table above, isolated target):
state 242 + 2 environmental failures unchanged, engine 124+14+2+4+1+2
(including 10 invalidation unit tests), integration 216+325+1 including the
new cross-step regression test, CLI 197/197 under `ROVE_CONFIG_ROOT`
isolation, fmt/clippy clean.

## Delta review of the review fixes

A second independent adversarial review ran against the fix commit itself
(brief: verify every claimed fix, replicate behavior end to end in temporary
tests, hunt for defects the rewrite introduced). It confirmed all five fixes
— the cross-step leak closed with no planned execution path able to carry a
stale section, the re-grant contradiction gone, steady-state byte identity
verified empirically, `read_dir` propagation correct, the marker
truncation-proof — and produced four follow-up findings:

| Finding | Verdict | Resolution |
| --- | --- | --- |
| 1. The one-turn transition-fact expiry oscillates the correction notice in and out at every planned-step boundary: each step clones the original unrepaired working memory, so step N's first turn re-fires the transition and its second turn expires it — one deletion produced 2+ `memory_invalidation` events per step for the rest of the run, violating the event gate's own contract | CONFIRMED (replicated end to end in the reviewer's harness) | FIXED: the withdrawal caveat is now a run-scoped latch — a historical fact that persists exactly as long as the prose quotations it warns about — so the notice is byte-stable across step boundaries; the observability event compares the CONVERGED visible state (post-repair section, desired notice, redaction fingerprint) against what the model saw after the previous turn, so per-step re-convergence of a fresh clone is silent. The integration regression now also asserts exactly one event per deletion across the whole run and one stable notice in every later-step prompt; `step_boundary_reconvergence_is_byte_stable_and_silent` pins the mechanism |
| 2. The same one-turn expiry shortened the prose-quotation mitigation to a single turn although the quotations stay visible forever | CONFIRMED mechanism — design regression | FIXED by the same latch: the standing caveat persists for the rest of the run. This is a deliberate reversal of the "pure function of current facts" design for the withdrawal fact alone, recorded in `docs/decisions.md` — revocation and redaction facts remain pure functions of the present |
| 3. Redaction edges compare counts, so a same-count composition change inside one probe window (one topic recreated while another dies) fires no event | PLAUSIBLE — traced, not replicated | FIXED: the edge compares a fingerprint of the redacted ORIGINAL content rather than the count; `redaction_fingerprint_catches_same_count_composition_changes` pins the distinguishing case |
| 4. The notice reconcile strips any system message sharing the `Memory correction (operator decision` prefix, including foreign content the subsystem never wrote | PLAUSIBLE — low | MITIGATED: the strip prefix is narrowed to the full framing sentence every notice carries (`Memory correction (operator decision, not an error):`), which is this subsystem's namespace; an operator instruction reproducing the framing verbatim is indistinguishable by design |

The latch implementation is precise about visibility, not merely about
repair outcomes: it fires only when content the model actually SAW disappears
or changes — the baseline section (last turn's converged state, or the
pre-repair copy on a resumed first turn) loses a line to the refresh
(line-multiset comparison) or is removed outright. Purely additive refreshes,
hit reorderings, revocation-driven removal (display pause, not withdrawal)
and content lost before ever being displayed do not latch.
`withdrawal_latch_distinguishes_additive_from_destructive_refreshes` pins the
distinction end to end through a real store.

Post-fix validation: engine lib 129/129 including 13 invalidation unit tests,
integration suite green including the strengthened cross-step regression
(326-test binary), fmt/clippy clean.

## Known limits carried forward


- Compaction summaries, session notes and assistant-message quotations are
  unattributable prose derivations; the standing correction caveat mitigates
  rather than redacts them until derivation-aware erasure lands. Tool results
  quoting an EDITED (not deleted) topic are never redacted — quoting content
  is structurally indistinguishable from authoring it — so the caveat is the
  mitigation there as well.
- A revocation with no deletion does not latch the caveat: prose quotations
  of a topic deleted while recall was revoked carry no standing warning after
  re-grant (documented in `docs/decisions.md`).
- An operator action and its exact reversal inside one probe window produce
  no observability event — correct for the model (nothing visible changed
  across turns) but a trace gap for audit.
- In-place edits of legacy topic files touching neither the directory nor the
  index are outside the probe (the runtime never writes that way).
- Enforcement is per-turn: content already transmitted to a provider in
  earlier turns cannot be retracted; nothing here claims provider-side
  erasure.
- A capture concurrent with heavy write traffic may briefly wait on the
  memory barrier (bounded by the store's existing acquisition timeout); the
  probe itself never contends.
