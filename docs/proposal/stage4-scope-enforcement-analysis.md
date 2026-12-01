# Stage 4 design analysis: enforced scope identities

Pre-implementation analysis. Positions reversed during implementation are
corrected in this document's header note and recorded in `docs/decisions.md`;
`docs/memory-subsystem.md` is the implemented-design authority.

Implementation-time correction: the checklist below predicted legacy file
mode would degrade to round-trip-only ("enforcement is SQLite-only"). That
prediction was reversed during implementation — access control cannot be
part of the legacy degradation, so the legacy recall corpus and reads apply
the same visibility predicate (bindings round-trip in frontmatter). Legacy
mode remains degraded only for what genuinely lives in the store layer:
temporal enforcement, grants, and provenance.

## Problem decomposition

The article (section 7) requires memory organized along User / Agent /
Project / Team dimensions with compositional access control: sharing and
isolation between scopes, enforced uniformly at write, retrieval, context
injection, background processing and derived-data access.

Current rove state:

- `MemoryScope { Global, Project, Session }` exists as a **descriptive
  label**. `docs/memory-subsystem.md` admits it plainly: "they do not
  implement global sharing or enforce session isolation."
- Recall (`MemoryStore::search`, legacy BM25 path) has **no scope predicate
  at all** — every confirmed record in the workspace store is recallable
  from every session, every agent, every run.
- Records carry **no binding identities**: there is no `session_id` or
  `agent_id` on a record, so even if recall wanted to filter, the data to
  filter by does not exist.
- Memory stores are **per-workspace** (`<state_dir>/memory/memory.sqlite`).
  `Global` scope today is a lie of omission: the record is confined to the
  workspace it was written in, silently contradicting the operator's
  reasonable reading of "global".
- `Team` scope is out of scope for a local-first single-user tool by
  definition — documented, not implemented.

Enforcement must be **compositional at candidate selection**: the article
explicitly demands that scope constraints participate in Top-K candidate
selection (a SQL `WHERE` clause / corpus construction), not post-filtering
after retrieval — post-filtering both leaks candidates into ranking and can
starve the result window.

### Part A — session scope enforcement

Data model: records gain a payload field binding them to the session that
created them, e.g. `scope_session: SessionId`. Write-time binding rules:

- The **runtime binds** the identity, never the model — the same authority
  posture as session evidence (`session_search` refuses model-supplied
  session ids). `save_memory` accepts `scope: "session"` but the session id
  comes from the run context, not from tool arguments.
- Interactive extraction candidates: extraction is a background,
  cross-session process. A candidate extracted from session S's run is
  session-bound **only if the extracted fact claims session scope** — in
  practice extraction produces project-scoped candidates by default; scope
  elevation or narrowing is a human decision at confirmation time.

Recall-time rules:

- Project-scope records: visible to all sessions in the workspace.
- Session-scope records: visible only when the current run's `SessionId`
  matches the record's binding. **Subruns see nothing extra**: delegated
  subruns receive no automatic recall today, and when they read memory
  through tools their session binding is the subrun's own — consistent with
  the evidence stage's refusal of source-less embeddings.
- **Forks do not inherit**: a forked session is a new `SessionId` and does
  not see the parent session's session-scoped memory. Rejected alternative:
  inheritance along the fork chain — the evidence stage already refuses
  resume/fork-parent traversal for authority reasons, and memory visibility
  follows the same rule for consistency. This is the conservative direction:
  widening later is a relaxation, narrowing later is a breaking change.
- **Resume keeps identity**: resuming a session continues the same
  `SessionId` (verify in implementation — `req.session_id` threading), so
  session memory survives interruption, which is the entire point of
  durable session memory.

Revocation interaction: changing a record's scope is a revision, bumps the
memory epoch, and the active-context invalidation machinery already projects
the narrowing out of in-flight prompts before the next model turn — scope
revocation inherits the stage-2 guarantee for free, provided recall repair
recomputes with the current session binding (it does, because the guard
recomputes recall through the same path).

Lifecycle: session-scoped memories are **not auto-deleted** when their
session ends — deletion is always operator-owned in this subsystem. They
stop being visible to every other session immediately. Settings surfaces
them under their owning session label; a `memory gc` style cleanup for
sessions whose state has been entirely purged is a documented follow-up,
not part of this stage.

### Part B — agent scope enforcement

With durable multi-agent collaboration landed on main, different agent
profiles within one workspace genuinely diverge in what they should recall:
a review agent's observations about diff style are not facts for the
implementer agent.

Data model: `scope: "agent"` (new scope value) plus `scope_agent: String`
binding the agent profile identity (`AgentProfileIdentity` as resolved at
write time — the same identity the run resolves through
`AgentRuntimeProfile`).

Open design tension — **what counts as "the same agent"**: profile identity
in rove is a package/builtin selector, not a versioned immutable id. A
workspace package edited in place keeps its identity. Options: (a) bind the
selector string — simple, matches how operators think; (b) bind a content
hash — precise but makes every prompt edit a new agent, orphaning memory.
Recommendation: **(a) selector string**, documented as identity-by-name;
versioned agent identity belongs to the skill-promotion stage (article
section 8), which introduces effective-version tracking anyway.

Recall-time: agent-scope records visible only when the current run's
resolved profile identity matches the binding. ~~Subruns resolve their own
profiles, so a delegate agent never sees its parent's agent-scoped memory
unless they share the profile — which is correct semantics, since the scope
means "this kind of agent", not "this run's agent chain".~~ *(Reversed
during implementation, recorded here because this analysis otherwise
misleads: subruns in rove run without resolving their own agent profile —
they execute the delegate turn-driver inside the parent's run — so they
inherit the parent's visibility wholesale, sharing its session and agent
identity. The implemented semantic is coherent with what subruns ARE; the
"this kind of agent" isolation the original text predicts would require
per-subrun profile resolution the runtime does not have.)*

### Part C — user scope: the cross-workspace store

This is the architecturally significant piece. `Global` is renamed in
meaning to `User` (the article's term; the `global` slug spelling is
retained for compatibility) and gains actual semantics: visible across all
of the operator's workspaces.

Options:

1. **User-level store at the config root** (`<config_root>/memory.sqlite`),
   same schema, independent migrations. Recall composes both stores.
2. Single store per workspace plus cross-workspace replication — rejected:
   replication of memory across trust boundaries multiplies the erasure
   surface catastrophically (deleting a user fact would require reaching
   every workspace it ever replicated into; the shingle scan cannot even
   enumerate them).
3. Defer user scope — rejected for this stage: the article's scope model is
   the stage's entire deliverable, and enforcement that relabels `global`
   as project-confined is admission of defeat, not enforcement.

Recommendation: **option 1**. Design details:

- **Recall composition**: workspace hits first, then user hits, within the
  shared recall limit — no score interleaving. Rejected alternative:
  BM25-merge across stores. Scores from two independent corpora are not
  comparable (different IDF distributions), and scope should dominate
  relevance anyway: a project fact about this workspace's build is more
  actionable than a user-level generalization at equal textual relevance.
  The ordering is documented as a deliberate precision decision, not a
  ranking quality claim.
- **Grants**: both stores' grants must allow the operation — the
  workspace's because the operator controls what the workspace's runs may
  do, the user store's because it is the global revocation point (one switch
  retracts user memory from every workspace at once). Both stores' epochs
  feed the invalidation probe: the probe token becomes a pair, capture
  re-reads whichever advanced.
- **Write routing**: `scope: user` writes go to the user store, everything
  else to the workspace store. Tombstones therefore live in the store that
  owns the scope — moving a record's scope across the boundary is not a
  revision but a delete-plus-recreate (documented; scope migration within
  the same store remains a normal revision).
- **Erasure asymmetry (documented limit)**: the derivation-erasure worker
  scans the workspace it runs in. Deleting a user-scope memory redacts
  verbatim derivations in the deleting workspace only; copies quoted into
  other workspaces' session notes are outside scan reach. This is inherent
  to scope widening: wider sharing weakens erasure completeness. The user
  guide states it plainly.
- **ProductStore boundary**: product memory topics remain workspace-scoped
  rows; the user store is a memory-subsystem authority and does not enter
  the product schema. `docs/memory-subsystem.md` already requires keeping
  StateIndex and ProductStore responsibilities explicit.

### Part D — derivation-aware revocation epochs

The nine-part plan names this alongside scope enforcement. Current state:
the memory epoch already covers content, grants and deletion — scope
changes are revisions and ride the same epoch. What remains genuinely open
is whether *derived artifacts* (session notes already written, extraction
candidates in flight) carry an epoch stamp that lets revocation invalidate
them by comparison rather than by content. Assessment during implementation;
the expected outcome is documentation that existing mechanisms cover it
(epoch-bumped invalidation for prompts, content-echo cascade for
candidates), because epoch-stamping derivations is precisely the
derivations-table design already rejected in stage 3 — completeness cannot
be verified for prose.

## Enforcement surface checklist

Every read path must filter through the same predicate set (workspace
session id, resolved agent identity, user-store reachability):

- automatic prompt recall (run-start + per-turn invalidation recompute)
- `memory_search` / `read_memory` tool results
- extraction (candidates inherit visibility rules; extraction never reads
  session-scoped memory of other sessions)
- Settings/API listing — operator surfaces are exempt from scope filtering
  for *inspection* (the operator owns all scopes) but display the binding
  identities; the model-facing product paths (if any) are not exempt
- legacy file backend: degradation documented — scope frontmatter
  round-trips, enforcement is SQLite-only, same posture as temporal fields

## Test plan sketch

- session-scope invisible to a second session, visible after resume of the
  owning session, invisible to a fork
- agent-scope invisible to a different profile, visible to the same profile
  across sessions
- user-scope recall composition: project hits outrank user hits, shared
  limit, both-stores grant revocation retracts user memory in-flight
  (stage-2 machinery, epoch pair probe)
- scope narrowing mid-run projects out at the next model turn
- model cannot supply `scope_session`/`scope_agent` in tool arguments —
  runtime binds, foreign input rejected or ignored per the existing
  model-input posture
- cascade/shingles unchanged across scope boundaries (erasure is
  content-recognition, scope-blind by design — the scan must not skip files
  because the source memory was another scope's)
- migration: v7 → v8 adds binding columns, preserves all data, existing
  records default to project scope unbound
