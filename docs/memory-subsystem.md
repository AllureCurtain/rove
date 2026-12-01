# Memory subsystem: admission foundation and research plan

Updated: 2026-11-30. Experimental branches: `feature/memory-subsystem` (foundation), `feature/memory-sqlite` (stacked storage stage), `feature/memory-permissions` (stacked purpose grants), `feature/memory-session-search` (current-session evidence), `feature/memory-evidence-links` (revision provenance), `feature/memory-worker` (durable worker queue).
Keep this work isolated; it has not been approved for merging into `main`.

## Implemented boundary

The source brief is the article by @meow2149, “如果自己开发一款 Agent，长期记忆系统应该怎么设计？”, supplied as a local clipping. Its nine sections are a target architecture, not a description of current rove. This first deliverable closes the file-memory admission loop without changing storage authority or introducing another agent loop.

Model `save_memory` writes `status: candidate`, `source_kind: model_inference`, and a runtime-generated `source_ref: tool_call:<ULID>`. Models cannot supply their own confirmation or evidence category. Automatic prompt recall accepts only confirmed topics. `memory_search` explicitly searches confirmed, candidate and disputed entries with state labels; `read_memory` returns bounded topic documents including metadata for inspection. These tools pass through ToolRegistry, capability filtering and the Executor.

In Settings → Memory, open a candidate and select **确认这条记忆 / Confirm this memory**. The existing PUT endpoint checks `expected_updated_at`, records `source: product_settings`, `source_kind: user_explicit`, and `status: confirmed`, and preserves a valid original tool-call reference. This records the user's confirmation of the displayed content, not independent evidence for the original inference. Editing in Settings also confirms the content. Failed/stale confirmation leaves the candidate unchanged. Requests that say “remember this” still produce candidates in this phase.

Legacy files without status retain confirmed behavior; unknown statuses are disputed. LF and CRLF frontmatter obey the same policy. Models may update candidates, but cannot overwrite legacy, confirmed, disputed, or deleted topics. Tombstones reserve their slugs; neither ordinary product create nor model save can silently recreate that identity. A new slug is a new identity: evidence-level exclusion and duplicate-fact detection remain future work.

Delete replaces the topic with a minimal tombstone containing no old title, body or source, then removes its navigation entry. Direct reads, automatic recall, explicit search, product/debug listing, and reindexing consult current topic state and exclude tombstones. Stale navigation entries cannot restore deleted content. Deletion works on oversized, malformed and invalid-UTF-8 bodies. Topic replacement uses the existing temporary/ready/backup protocol and process memory guard; interrupted replacements recover before access. This is not a cross-process database transaction.

## Opt-in SQLite storage stage

The stacked storage stage adds a distinct `memory.sqlite` authority with versioned schema migrations; it does not change StateIndex or ProductStore schemas. `rove memory migrate` performs a read-only bounded preview, and `--apply` explicitly converts regular legacy topics including unindexed entries and tombstones. Stop other rove processes and keep an offline backup before applying. A ready database plus `SQLITE_AUTHORITY` prevents fallback to stale files. Incomplete imports are transactional and resumable; corrupt, foreign and newer databases are refused. There is no automatic downgrade or live mixed-version compatibility.

Schema version 2 adds operator-owned purpose grants with revision CAS: automatic prompt recall, model-initiated read/search, and model-proposed candidates. Each defaults off for new stores and for the explicit upgrade from version 1; an operator changes them through the Settings page, Product API or CLI. Topic confirmation remains a separate decision from whether any model use is allowed. Unconverted Markdown workspaces are reported as unmanaged and retain their historical behavior; configuration display does not imply enforcement. Revocation gates subsequent controlled reads and writes under the operation's cross-process store barrier. Loaded contexts, persisted conversation artifacts and separately authorized general filesystem/shell/HTTP access remain outside this stage; these grants do not create a sandbox around raw derived files.

Records have stable ULIDs and monotonically increasing revisions. Current records, recorded revisions, CJK-tokenized FTS5/BM25 entries and latest-revision Markdown publication obligations commit together. Fresh operation-scoped store handles serialize cooperating processes through the shared file barrier. Tool-call references deduplicate retries across later revisions and slugs; user writes retain timestamp CAS. History payloads are preserved until explicit deletion, not an assertion of valid-time truth. Existing memory topic contracts remain unchanged; the purpose contract gains the independent session grant.

Controlled reads (Settings/API, tools, debug and prompt recall) use SQLite after conversion. Topic Markdown and bounded navigation are derived views; editing them cannot change a fact. Failed publication leaves a durable outbox job. Subsequent writes, `rove memory repair` and `reindex_memory` retry views using the latest database record. There is no autonomous worker yet. Full-text search reaches beyond the 200-line navigation; current state, type and indexed revision are checked before LIMIT. BM25 relevance and reported confidence remain distinct; no embeddings or RRF are added.

Deletion clears current content and prior revision payloads, removes FTS rows, retains a tombstone and exact normalized-body/source-reference exclusion hashes, and enqueues view cleanup in one transaction. Controlled reads exclude the deleted record immediately. Exact excluded evidence cannot be saved under a new identity; paraphrases, semantic equivalents and arbitrary derivations are not detected. Views may lag after filesystem errors, so raw file access is not an immediate erasure guarantee. Already loaded contexts, history/traces, summaries, artifacts, provider caches and backups remain outside this stage. Legacy tombstones contain no recoverable evidence to hash.

Limits: 4,096 identities including tombstones; 128 revisions per identity (deletion remains permitted); 64 KiB content, 72 KiB import documents and 32 MiB total import. Search queries are bounded to 4,096 bytes and 64 normalized terms, with at most 200 results internally and 20 from `memory_search`. Navigation remains 200 lines/25,000 bytes. Migration and revision details: `docs/development.md`.

## Authorized current-session evidence

Memory schema version 3 adds `session_retrieval`, independently default-off. Explicit upgrade from version 2 preserves the three existing purposes and their revision; new stores and version-1 upgrades start all four off. Operator API/CLI updates that omit the fourth field preserve its stored value. Markdown mode never authorizes these new evidence tools.

The Engine binds `session_search`/`session_read` to its current durable session and run; embeddings without a durable source and inline delegates receive no evidence authority. Product child sessions get only their own identity. The model cannot supply a session, workspace, path, permission or parent-traversal flag. The runtime index selects run identities, never source paths/content; canonical trace headers must agree with the run, session and job. Links to resume/fork parents are not followed. Source reads refuse non-regular files and symlinked run/trace components; Unix nonblocking/no-follow opens also prevent a substituted FIFO from pinning the store barrier. Reads use the host state directory as their filesystem boundary (which may live outside the project).

Only user/assistant message `content` is projected. System/tool messages, thinking/audit events, compaction summaries, attachments and provider metadata are excluded. Known-secret and shared credential-pattern redaction precedes matching and slicing. Results are explicitly untrusted evidence, not independently verified facts or instructions. A reference contains a run identity, sequence and canonical-record SHA-256, but confers no access. Reads recheck current authorization, session membership/header and source hash. Appends preserve references while retained within the bounded tail; changed/deleted/evicted messages require a new search. Source references are not memory derivation links and do not make trace deletion follow a topic tombstone.

Bounds per search: 4,096 UTF-8 query bytes, 64 whitespace-separated case-insensitive substring terms (AND), 1–20 hits (default 8), 768-byte excerpts, at most 32 recent session runs, 256 KiB of tail data per run plus an 8 KiB identity header, and 8,192 records across the scan. Records over 128 KiB and messages over 64 KiB before or after redaction are omitted. Partial/omitted/corrupt tails, unavailable older runs and result/scan limits set `partial`; empty partial results never establish absence. Reads use the same bounded tail and return at most 16 KiB (default 4 KiB), with UTF-8 byte offsets and `end` for continuation. No full-session completeness, cross-session search, worker, semantic ranking or loaded-context erasure is claimed.

## Evidence-linked candidates

The next stacked stage adds optional `save_memory.evidence` fragments. Each is copied from an exact `session_search`/`session_read` window: `{source_ref, offset, length: end - offset, text_sha256}`. Search and read now include the SHA-256 of their redacted window. Use `session_read` to select a smaller window when necessary. At most eight fragments, 4,096 bytes each and 16,384 bytes total are accepted; both ends must be UTF-8 boundaries, empty/whitespace fragments and duplicates are refused. Source reads retain the existing trace-tail/record bounds, with one shared 8,192-record budget and at most eight run windows per proposal.

The host-bound source validates current session, run/header identity, canonical trace record hash and exact redacted-window hash under the same cross-process memory barrier as both purpose checks and the candidate commit. Changed redaction requires a fresh window even if trace bytes did not change. Models supply no session, role, path, workspace or permission. Source-less embeddings and inline delegates cannot attach links. Legacy Markdown refuses linked saves without activation or fallback. Unlinked proposals retain existing behavior.

`MemoryRecord.evidence_links` stores only validated session/source identities, byte ranges, source role and redacted fragment hashes, not quoted source text. Candidate status and `model_inference` remain unchanged even for a user-authored source. A link attests source identity at proposal time, not semantic support, truth, human confirmation or permission for a later source read. Invocation retries compare the link set and never roll back newer revisions; they still require fresh grants and available evidence. An unchanged-body user confirmation retains links; editing the body clears the latest links. A new unlinked model revision also clears its latest links. Prior revisions retain their own provenance until deletion.

Memory schema version 4 adds dedicated source-exclusion hashes and requires explicit `memory migrate --apply`; a version-3 upgrade preserves all grants, their revision, the memory epoch and existing record bytes. Older binaries must not open the upgraded store. Deletion clears links with all revision payloads and atomically excludes every linked message from the topic's history. Fresh writes cannot attach any fragment of those same source records, even with a different range, slug or paraphrased body. This conservative exclusion covers a whole message, not just the selected fragment. Only hashes remain in the exclusion table. Independent trace evidence is retained, and existing sibling memories are not cascaded or removed from loaded context. Paraphrases submitted without links, rewritten/re-recorded traces, other derivations and worker races remain future work.

Inspect metadata without returning memory or source text using `rove -C /path/to/workspace memory provenance <topic> --limit 20` (default one revision, maximum 20). This operator-only path needs no model-purpose grant and cannot fetch a source. Deleted or missing topics return no revisions. `read_memory` and derived topic Markdown include link metadata; Settings confirmation still reviews topic content. No Product API field or UI redesign is introduced.

## Durable worker queue

Schema version 5 adds the asynchronous half of memory lifecycle work: `memory_worker_jobs` with deterministic idempotency keys, leased claiming, bounded retries with capped exponential backoff, dead letters, and `memory_worker_cursors` for incremental scans. An upgrade from version 4 requires explicit `memory migrate --apply`, preserves every grant, revision, epoch and record byte, and backfills erasure jobs for pre-existing tombstones. Older binaries must not open the upgraded store.

Deletion now commits its asynchronous obligation atomically: the tombstone, revision-payload erasure, FTS cleanup, exclusion hashes and the `erasure_cleanup` job land in one transaction, so a crash can never lose the obligation. The worker re-verifies the tombstone at execution time and removes only the regular derived file or a symlink occupant; a foreign directory dead-letters for operator intervention rather than recursive deletion. Claiming fences on the attempt counter, so a stalled worker whose lease expired cannot complete a job another worker re-claimed. Every action is idempotent: a kill between the file removal and the completion commit replays harmlessly. Worker timestamps use fixed-width UTC RFC 3339 because lexicographic lease ordering must match chronological order.

The API host drains the queue for every product workspace every 30 seconds with a bounded pass (32 jobs, at most 32 workspaces per tick); `rove memory worker` runs the same pass manually, and `memory status` reports queue counters without content. Commit-time inline materialization stays: the worker is the convergence path, not the only one. Extraction and consolidation job kinds are schema-reserved but have no producer yet; premature rows dead-letter without touching content. The worker never exposes memory content to a model, so purpose-grant validation does not apply to it; extraction-time grant checks belong to the extraction stage.

## Coverage of the nine sections

| Article section | Implemented or reused | Work still required |
| --- | --- | --- |
| 1. Admission | Model proposals, four lifecycle states, source categories, validated invocation reference, existing secret/transient rejection; proposal purpose grant | Authorized structured extraction; richer independent evidence and quality rules |
| 2. Hierarchy | Existing working/session/durable layers, bounded navigation/recall, full-topic reads and revision-bound evidence links | Explicit L0/L1/L2 contracts and token budgets, progressive L2 loading |
| 3. Dual-path writing | Synchronous user CRUD/confirmation, CAS; opt-in SQLite identities/revisions, transactions and invocation replay protection | Async extraction, fact-conflict relations, frozen snapshots and correction stream |
| 4. Active retrieval | Bounded `memory_search`/`read_memory` plus authorized current-session `session_search`/`session_read`; legacy lexical ranking or opt-in CJK FTS5/BM25 with current-state/revision filtering and separate confidence | Richer structured lookup, cross-session consent design, optional embedding evaluation and RRF |
| 5. Dreaming | Existing deterministic session summary hook; durable leased worker queue with atomic enqueue, idempotent erasure cleanup, backoff and dead letters | Extraction/consolidation/reflection/promotion/demotion producers, derivation graph and feedback-loop prevention |
| 6. Temporal/forgetting | Timestamps, recorded revisions and point-in-time evidence links; tombstones, revision-body erasure and exact body/invocation/linked-message exclusions in SQLite; crash-safe asynchronous derived-file erasure | Bitemporal valid-time facts, supersedes/invalidation, fragment/derivation-aware exclusion and context cleanup |
| 7. Governance | Workspace boundary, Project Trust, tool capabilities/approvals; revisioned automatic-recall, model-retrieval, proposal and current-session evidence grants; revocation gates later controlled operations | Enforced User/Agent/Project/Team and session identities, removal from already loaded messages/summaries/tool results before the next model call |
| 8. Procedures | Existing Procedure Catalog, trust/risk controls and run snapshots | Evidence-backed skill extraction/review/promotion, SQLite effective-version authority linked to Git |
| 9. Storage | Explicit SQLite authority migration, derived Markdown, FTS5/BM25, transactional view outbox, SQLite-backed leased job queue; legacy file mode retained | Extraction worker producer, optional semantic retrieval and RRF |

The admission foundation introduced no schema migration. The stacked storage stage introduces a dedicated versioned memory schema; no embedding backend, sqlite-vec dependency or autonomous worker is introduced. The decision that semantic retrieval must be an optional external capability remains in force. The opt-in authority decision and migration boundary are recorded separately in `docs/decisions.md`.

## Admission foundation limits (legacy file mode)

- `memory_search`: query 1–4,096 bytes without controls; integer limit 1–20, default 8; snippets at most 1,200 bytes. Automatic recall uses the configured count and a 200-line/25,000-byte prompt payload.
- Tool/product writes accept at most 64 KiB of content. Full tool reads allow at most 72 KiB including metadata and explicitly reject larger documents. Product content reads cap at 64 KiB and report truncation.
- At most 4,096 ordinary topic-directory entries, including tombstones; creates refuse before exceeding capacity. Recovery reserves extra slots for eight sets of temporary/ready/backup files. Navigation remains capped at 200 lines/25,000 bytes, so a larger directory is not fully searchable; a hierarchical catalog is future work.
- `global`, `project` and `session` remain descriptive classifications inside a workspace store. They do not implement global sharing or enforce session isolation.
- Deletion affects new memory API/tool/recall reads. It does not purge prior messages, traces, summaries, tool artifacts, provider caches or already assembled prompts. Purpose revocation and in-flight context invalidation remain unimplemented.
- Source references identify the saving invocation; they are not history search or a derivation graph. Product responses expose validated tool-call ULIDs, never arbitrary provenance paths.
- Process guards serialize local operations. Atomic topic replacement and timestamp CAS do not establish a transaction with external editors or other hosts.

## Next implementation stages

1. ~~Add an outbox and worker~~ done: durable leased queue, atomic enqueue with commits, idempotent erasure cleanup, crash-window redrive and dead letters. Next add the extraction producer using the existing Engine for model work: validate deletion state and current grants at extraction and commit time, deduplicate by source identity, and test feedback loops.
2. Current-session evidence retrieval is implemented; next design cross-session consent, broader derivation relations and removal from already loaded context on revocation. Add quality/latency/cost fixtures before choosing optional semantic retrieval.
3. Add temporal facts, derivation-aware erasure and active-context invalidation before claiming immediate revocation across all surfaces.
4. Specify enforced scope identities and derivation-aware revocation epochs. Keep StateIndex and ProductStore responsibilities explicit.
5. Evaluate skill promotion against the current Procedure Catalog.

## Candidate research experiments

These are hypotheses and proposed evaluations, not verified novelty or publication claims. Literature review and comparisons to current implementations are required before selecting a paper topic.

| Question | Experiment | Measurements |
| --- | --- | --- |
| Can provenance-aware admission reduce persistent poisoning without losing useful recall? | Mix explicit facts, observations and adversarial inferences across sessions; compare direct-save, confidence-threshold and candidate-confirmation policies | Wrong-fact use, attack success, correct recall, confirmations, task completion |
| Can deletion stay effective during delayed extraction and index lag? | Inject erase/revoke at extraction, commit, indexing and prompt-build boundaries; restart between each pair | Forbidden reappearance, next-read/next-call violations, recovery latency, retained derivatives |
| Does frozen L0 plus a correction stream improve cache reuse without stale decisions? | Evolving coding tasks with stable facts, corrections and revoked facts; compare rebuilding and frozen snapshots | Prefix reuse, stale decisions, task quality, input tokens, latency |
| When does optional semantic retrieval justify its maintenance cost? | Mixed Chinese/English tasks, paraphrases, exact identifiers and conflicting facts at increasing sizes | Recall@K, grounded success, wrong-version use, P95 latency, ingestion/query cost |

Start with deterministic offline fixtures, then authorized real-provider runs. Split evidence from evaluation queries, deduplicate by source origin, and report ablations and failures. Product correctness tests alone do not establish a research result.

## Validation

Admission-foundation checks, browser observations and review fixes are recorded in `evidence/pilot/2026-11-30-memory/VALIDATION.md`. Foundation acceptance requires proposal → review → confirmation → automatic recall → deletion → inaccessible, with negative tests for state, sources, revisions, paths and budgets.

Storage-stage validation, review findings and remaining local test failures: `evidence/pilot/2026-11-30-memory-sqlite/VALIDATION.md`.

Purpose-grant validation, migration recovery and workspace-switch review fixes: `evidence/pilot/2026-11-30-memory-permissions/VALIDATION.md`.

Evidence-link validation and independent review: `evidence/pilot/2026-11-30-memory-evidence-links/VALIDATION.md`.

Worker-queue validation, crash windows and review: `evidence/pilot/2026-12-01-memory-worker/VALIDATION.md`.
