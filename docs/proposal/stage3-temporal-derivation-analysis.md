# Stage 3 design analysis: temporal facts + derivation-aware erasure

> **Superseded positions (2026-12-01)**: this document is the pre-implementation
> analysis. During implementation two positions were reversed and are recorded in
> `docs/decisions.md` ("Temporal facts live in the payload; supersession is
> orthogonal to status; erasure recognizes content, not provenance"):
>
> - the derivations table and graph cascade were REJECTED — prose derivations
>   have no attributable links, so erasure recognizes content overlap instead;
> - the fifth `superseded` lifecycle status was REJECTED — supersession is
>   orthogonal to admission status and lives in payload fields.
>
> What follows is preserved as the analysis record; read the decisions entry and
> `docs/memory-subsystem.md` for the implemented design.


## Problem decomposition

### Part A — temporal facts (bitemporal)

Current state: memory_records has stable ULIDs + monotonic revisions (transaction-time
only). A record's revision history exists but is deleted-purged; there is no valid-time,
no supersedes relation, no point-in-time query.

Article requirements (section 6):
- valid time interval on facts (when the fact is true in reality)
- transaction time interval per version (when the system knew it)
- supersedes chain for fact evolution
- queries: current fact, historical fact, system-knowledge-at-time-T
- decay (retrieval priority) + invalidation (fact validity)
- deletion: tombstone sync-blocks reads/injection, async cleanup of content+derivatives
- exclusion covers excluded evidence fragments AND their derivations
- workers re-validate deletion/authorization at extraction AND commit, final check in
  the same transaction as the write (already done in extraction stage)

rove fit:
- transaction-time: REVISIONS already exist (memory_record_revisions). Need:
  recorded_at + superseded_at markers? Actually revision ordering + timestamps suffice
  for transaction-time intervals: version N valid in system time [revisions[n].created_at,
  revisions[n+1].created_at).
- valid-time: NEW field `valid_from`/`valid_until` on records — operator or extractor
  supplied, mostly unknown. For rove's coding-agent domain, most facts are timeless
  preferences/architecture decisions; valid-time matters for environment facts
  ("the database is Aurora now", "main is broken"). Low-volume but high-value.
- supersedes: NEW relation — when a new record/revision replaces an old fact
  ("use Aurora" supersedes "use Postgres"). Detection: model-proposed at write time
  (save_memory/update with explicit supersedes?) or extraction-time conflict detection.
  Article says conflict detection by subject/attribute/conditions/valid-time with
  adjudication by source/evidence, dispute state when undecidable. rove already has
  `disputed` status.
- decay: retrieval priority weight decay. rove recall is BM25-only; adding time-decay
  weighting is a scoring change, moderately invasive.
- point-in-time queries: `memory_read` as-of date? product UI? debug CLI surface only.

Scope proposal for rove:
1. schema v7: add valid_from/valid_until (nullable) + supersedes_slug/revision fields
   on records; transaction-time already implicit in revisions — expose it via
   `rove memory provenance` extension and as-of query in read/search.
2. writes: update_memory/save_memory accept optional valid-time + supersedes links;
   superseded records become status=superseded (new status?) or stay confirmed but
   ranked below. Recall/search EXCLUDE superseded facts from "current fact" surfaces
   but keep them queryable as history.
3. extraction candidates: model can propose supersedes at extraction; verification
   burden — the supersedes link needs evidence too? Article is silent on evidence
   for the LINK itself; conservative: links are model claims, land as candidates,
   human confirms.
4. decay: simple last-accessed/age weighting in recall scoring. OPTIONAL — article
   says decay handles retrieval priority. Might defer to a later stage.
5. as-of queries: `memory_search --as-of` / debug surface only, not model tools
   (budget). Or keep model tool but bounded.

### Part B — derivation-aware erasure (the hard part)

Derivation channels in rove, enumerated:

1. **Verbatim copies** — recall index snippet lines in prompts (L0), read_memory/search
   tool results in history: ALREADY handled by stage 2 projection.
2. **Extraction candidates** — linked verbatim fragments: already have
   evidence_links + deletion exclusion of source messages. Reverse direction covered.
3. **Compaction summaries** — model-written prose condensing history that may contain
   memory quotes. Persisted in task_state + injected at resume. UNATTRIBUTABLE today.
4. **Session notes** — heuristic extraction of user/assistant messages into notes.md
   (per session). May copy memory-adjacent content. UNATTRIBUTABLE today.
5. **Session summaries** (hook-written at session end) — same prose problem.
6. **Assistant messages quoting memory** in live history — prose, stage 2 documented
   as correction-notice-only.
7. **Other memory records** — extraction candidates whose content derives from memory
   content itself (recall feedback). Exact-echo prevention exists for live content;
   deleted content exclusion hashes exist. Paraphrase-level: open.
8. **Provider-side retention** — out of scope forever.

Realistic options:

**Option 1 — memory_derivations table (full provenance)**: every derived artifact
carries derivation links. Cost: compaction/summary/notes paths must all emit links,
and attribution of prose is heuristic at best (the model doesn't tell you which
sentences came from memory). False confidence risk. High complexity.

**Option 2 — content-overlap erasure (pragmatic)**: deletion already computes
exclusion hashes of exact normalized content. Extend: at deletion, scan derivable
stores (session notes files, compaction summaries in task_state, session summaries)
for verbatim copies of the deleted content (or its distinctive n-gram shingles) and
redact/tombstone those spans. No attribution needed — content match IS the evidence.
Cost: shingle matching is fuzzy-boundaried; partial quotes need n-gram overlap with
threshold; false positives on generic phrases ("use tabs"). Needs a distinctiveness
threshold (min shingle length / count).

**Option 3 — bounded scope honesty**: declare prose derivations permanently out of
scope, erase only verbatim-copy channels (which stage 2 + exclusion hashes already
cover), and invest in prevention: (a) notes extraction already consumes projected
history (stage 2), so post-deletion compactions can't re-derive; (b) redact
pre-existing notes/summaries at deletion time through content scanning (option 2
restricted to exact substring match of full content or long fragments).

The article explicitly demands derivation coverage ("删除约束不仅关联记忆 ID，还需要
覆盖被排除的原始证据片段及其派生关系") — but "派生关系" there plausibly means the
derivation GRAPH (extraction → candidate → consolidated memory), not arbitrary prose.
The extraction chain IS a derivation graph rove can track exactly: extraction jobs
know their source run; candidates know their evidence links; consolidation (future)
would know its inputs. That graph is implementable honestly. Prose-in-transcripts is
not — the honest treatment is content-overlap scanning, which is approximate and
should be documented as such.

**Proposed hybrid**:
- memory_derivations table: exact derivation links for machine-generated derivations
  (extraction candidate ← transcript messages [already evidence_links], future
  consolidation ← input records). Deletion cascades through this graph exactly.
- content-overlap scan at deletion: verbatim/long-fragment redaction in notes.md +
  session summaries + compaction summaries, best-effort, documented approximate.
- prevention continues: notes/summaries generated post-deletion can't re-derive
  (stage 2 projection feeding compaction — already done).
- assistant quotes in live traces: permanently out (trace immutability), prompt-side
  mitigation already shipped in stage 2.

## Key design questions to resolve

Q1: valid-time — do extraction/save tools even surface it? Model-proposed valid-time
    is unreliable; operator-set valid-time is rare in practice. Minimum viable:
    schema + optional fields + recall exclusion of valid_until-passed facts,
    no model-facing write surface initially?
Q2: supersedes — write-time explicit (model/operator names the superseded record) vs
    detection-time automatic (conflict detection)? rove volume is low (≤4096 topics);
    explicit-first is honest, detection is research-grade.
Q3: schema migration v7 — additive columns + new derivation table; backfill trivial.
Q4: status vocabulary — does `superseded` join confirmed/candidate/disputed/tombstone?
    Recall exclusion semantics. Chevron: superseded facts must not return as current
    but must answer as-of queries.
Q5: what happens to supersedes chains on deletion — deleting the CURRENT fact leaves
    the superseded ancestor; does it revive? Article: no — outdated versions can't
    return as current facts. So superseded stays non-current even after the successor
    is deleted. Interesting: deletion of current should perhaps surface the dispute
    or leave absence. Absence is honest.


## Decisions (finalized 2026-12-01)

Q1 valid-time: schema v7 adds `valid_from`/`valid_until` (nullable RFC3339) to the
record payload. Write surfaces: `save_memory`/`update_memory` accept them as model
PROPOSALS (they land with the candidate and are human-confirmed like everything
else); Settings/API accept them directly. Recall/search exclude facts whose
valid_until passed and treat valid_from-future facts as not yet current. No automatic
valid-time inference — unreliable inference is worse than absence.

Q2 supersedes: explicit write-time links only. `save_memory`/`update_memory` accept
`supersedes` (a slug); the write marks the target record's status `superseded` in the
same transaction (the fifth status value). Model-proposed supersedes links are part of
the candidate: the supersession applies only when the candidate is CONFIRMED —
an unconfirmed inference must never silence a confirmed fact. Extraction candidates
carry the same field. Detection-grade automatic conflict adjudication is recorded as
research follow-up, not implementation.

Q3 schema v7: `ALTER TABLE memory_records` — no wait, records payload is JSON; the
status CHECK constraint on the table enumerates statuses, so adding 'superseded'
requires a table rebuild. SQLite table rebuild inside the migration transaction:
create new table with the extended CHECK, copy rows, drop old, rename, recreate
indexes. The memory_versions payloads carry full record JSON so status derivation
stays consistent. Plus `memory_derivations` table (see Q6) in the same migration.

Q4 superseded status semantics: `superseded` records never enter automatic recall or
default search results (they are not current facts), but remain readable by explicit
read and answer as-of queries honestly. Tombstone still trumps everything. A
superseded record whose successor is DELETED stays superseded — absence is honest,
outdated facts must not revive.

Q5 transaction-time: already implemented via memory_versions.recorded_at/replaced_at.
Stage 3 exposes it: `rove memory provenance` gains valid/transaction time display, and
`memory read --as-of` (operator CLI surface only) answers what the system knew at T.
Model tools do not gain as-of parameters — the model gets current facts only, by
design; history questions are evidence-tool work.

Q6 derivation graph: `memory_derivations` records machine-exact derivation edges:
  (derived_kind, derived_ref, source_memory_id, source_revision) where derived_kind
  covers extraction candidates (already keyed by evidence links — the table formalizes
  the reverse index), and future consolidation edges. Deletion cascades: any candidate
  whose derivation chain touches the deleted record is refused admission AND existing
  unconfirmed candidates derived from it are dropped to `disputed` with a derivation
  note — never silently confirmed later. Confirmed independent memories are never
  cascade-deleted (they carry their own human confirmation).

Q7 prose derivations (notes/summaries): content-overlap erasure, best-effort and
  documented approximate. At deletion, the erasure worker job scans session notes and
  session summaries for verbatim copies of the deleted content's distinctive fragments
  (whitespace-normalized, minimum 64-byte shingles to avoid false positives on generic
  phrases) and redacts those spans in place with a tombstone marker. Compaction
  summaries inside task_state are immutable run evidence — BUT the stage-2 projection
  already prevents re-derivation, and pre-existing compaction summaries quoting memory
  are the documented residual gap unless the operator deletes the run. Live-traces and
  assistant quotes remain out of scope permanently (trace immutability).

Q8 decay: deferred. Retrieval-priority decay is a scoring policy that needs evaluation
  fixtures; stage 3 ships temporal truth, not ranking policy. Recorded as follow-up.
