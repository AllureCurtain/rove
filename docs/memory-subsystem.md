# Memory subsystem: admission foundation and research plan

Updated: 2026-11-30. Experimental branch: `feature/memory-subsystem`.
Keep this work isolated; it has not been approved for merging into `main`.

## Implemented boundary

The source brief is the article by @meow2149, “如果自己开发一款 Agent，长期记忆系统应该怎么设计？”, supplied as a local clipping. Its nine sections are a target architecture, not a description of current rove. This first deliverable closes the file-memory admission loop without changing storage authority or introducing another agent loop.

Model `save_memory` writes `status: candidate`, `source_kind: model_inference`, and a runtime-generated `source_ref: tool_call:<ULID>`. Models cannot supply their own confirmation or evidence category. Automatic prompt recall accepts only confirmed topics. `memory_search` explicitly searches confirmed, candidate and disputed entries with state labels; `read_memory` returns bounded topic documents including metadata for inspection. These tools pass through ToolRegistry, capability filtering and the Executor.

In Settings → Memory, open a candidate and select **确认这条记忆 / Confirm this memory**. The existing PUT endpoint checks `expected_updated_at`, records `source: product_settings`, `source_kind: user_explicit`, and `status: confirmed`, and preserves a valid original tool-call reference. This records the user's confirmation of the displayed content, not independent evidence for the original inference. Editing in Settings also confirms the content. Failed/stale confirmation leaves the candidate unchanged. Requests that say “remember this” still produce candidates in this phase.

Legacy files without status retain confirmed behavior; unknown statuses are disputed. LF and CRLF frontmatter obey the same policy. Models may update candidates, but cannot overwrite legacy, confirmed, disputed, or deleted topics. Tombstones reserve their slugs; neither ordinary product create nor model save can silently recreate that identity. A new slug is a new identity: evidence-level exclusion and duplicate-fact detection remain future work.

Delete replaces the topic with a minimal tombstone containing no old title, body or source, then removes its navigation entry. Direct reads, automatic recall, explicit search, product/debug listing, and reindexing consult current topic state and exclude tombstones. Stale navigation entries cannot restore deleted content. Deletion works on oversized, malformed and invalid-UTF-8 bodies. Topic replacement uses the existing temporary/ready/backup protocol and process memory guard; interrupted replacements recover before access. This is not a cross-process database transaction.

## Coverage of the nine sections

| Article section | Implemented or reused | Work still required |
| --- | --- | --- |
| 1. Admission | Model proposals, four lifecycle states, source categories, validated invocation reference, existing secret/transient rejection | Authorized structured extraction; separate retention/purpose consent; independent evidence and quality rules |
| 2. Hierarchy | Existing working/session/durable layers, bounded navigation/recall, full-topic reads | Explicit L0/L1/L2 contracts and token budgets, evidence links and progressive L2 loading |
| 3. Dual-path writing | Synchronous user CRUD/confirmation, timestamp CAS, guarded recoverable topic writes | Async extraction, transactional idempotency, conflict relations, frozen snapshots and correction stream |
| 4. Active retrieval | Bounded `memory_search`, existing `read_memory`, CJK lexical ranking and current-state filtering | `session_search`, structured lookup, FTS5/BM25, optional embedding evaluation and RRF; relevance/trust separation |
| 5. Dreaming | Existing deterministic session summary hook | Persistent outbox/worker/cursors, consolidation/reflection/promotion/demotion, derivation graph and feedback-loop prevention |
| 6. Temporal/forgetting | Existing timestamps and recency ranking; content-free tombstones and slug-reuse denial | Bitemporal versions, supersedes/validity/invalidation, source-fragment exclusion, derivative cleanup and worker race protection |
| 7. Governance | Workspace boundary, Project Trust, tool capabilities/approvals; candidates excluded from automatic recall | Enforced User/Agent/Project/Team and session identities, purpose revocation, removal from already loaded messages/summaries/tool results before the next model call |
| 8. Procedures | Existing Procedure Catalog, trust/risk controls and run snapshots | Evidence-backed skill extraction/review/promotion, SQLite effective-version authority linked to Git |
| 9. Storage | Local Markdown topics and rebuildable bounded navigation | Approved SQLite authority migration; derived Markdown; FTS5/vector/outbox storage |

No embedding backend, sqlite-vec dependency, new worker, or schema migration is introduced. The decision that semantic retrieval must be an optional external capability remains in force. Moving memory authority to SQLite requires a separate explicit decision and migration design.

## Limits

- `memory_search`: query 1–4,096 bytes without controls; integer limit 1–20, default 8; snippets at most 1,200 bytes. Automatic recall uses the configured count and a 200-line/25,000-byte prompt payload.
- Tool/product writes accept at most 64 KiB of content. Full tool reads allow at most 72 KiB including metadata and explicitly reject larger documents. Product content reads cap at 64 KiB and report truncation.
- At most 4,096 ordinary topic-directory entries, including tombstones; creates refuse before exceeding capacity. Recovery reserves extra slots for eight sets of temporary/ready/backup files. Navigation remains capped at 200 lines/25,000 bytes, so a larger directory is not fully searchable; a hierarchical catalog is future work.
- `global`, `project` and `session` remain descriptive classifications inside a workspace store. They do not implement global sharing or enforce session isolation.
- Deletion affects new memory API/tool/recall reads. It does not purge prior messages, traces, summaries, tool artifacts, provider caches or already assembled prompts. Purpose revocation and in-flight context invalidation remain unimplemented.
- Source references identify the saving invocation; they are not history search or a derivation graph. Product responses expose validated tool-call ULIDs, never arbitrary provenance paths.
- Process guards serialize local operations. Atomic topic replacement and timestamp CAS do not establish a transaction with external editors or other hosts.

## Next implementation stages

1. Specify identifiers, immutable revisions, evidence fragments, scope identities, purpose grants and revocation epoch. Design legacy Markdown upgrade/rollback before changing storage. Keep StateIndex and ProductStore responsibilities explicit.
2. Build authorized evidence retrieval, including session search. Add quality/latency/cost fixtures before choosing optional semantic retrieval.
3. Add an outbox and worker using the existing Engine for model work. Commit memory changes/jobs together; test idempotency, crash windows, deletion races and feedback loops.
4. Add temporal facts, derivation-aware erasure and active-context invalidation before claiming immediate revocation across all surfaces.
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

Completed checks, browser observations and review fixes are recorded in `evidence/pilot/2026-11-30-memory/VALIDATION.md`. Foundation acceptance requires proposal → review → confirmation → automatic recall → deletion → inaccessible, with negative tests for state, sources, revisions, paths and budgets.
