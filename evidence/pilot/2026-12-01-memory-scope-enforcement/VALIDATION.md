# Validation: memory scope enforcement and the user-level store

Date: 2026-12-01
Branch: `feature/memory-scope-enforcement` (stacked on `feature/memory-temporal-erasure`; experimental, unmerged)
Stage analysis: `docs/proposal/stage4-scope-enforcement-analysis.md`

## Delivered capability

Scope is enforced as access control across every model-facing memory path:

1. **Write-time identity binding.** `save_memory` binds `scope_session` /
   `scope_agent` from run context — never from tool arguments (foreign
   bindings are ignored, not even schema-validated), and refuses a bound
   scope when no runtime identity exists rather than writing a record that
   would be fail-closed invisible forever.
2. **Compositional visibility filtering.** The SQLite search SQL and the
   legacy recall corpus exclude non-permitted records before ranking; a
   hidden record never occupies a Top-K slot. `read_memory` reports
   foreign-bound records as absent (tombstone-identical), so denial leaks no
   existence. NULL bindings and anonymous callers are fail-closed through
   SQL NULL comparison alone.
3. **Runtime identity threading.** Every kernel host (run loop, tool turns,
   planned steps, delegated subruns) carries a `ScopeVisibility` built from
   the run's session id and resolved agent profile selector; subruns inherit
   parent visibility because they share the parent's session. Resume keeps
   the session identity; forks are new sessions and inherit nothing.
4. **User-level store.** `global` scope writes route to one SQLite store at
   the user data root shared across workspaces. Recall composes workspace
   hits first then user hits within the shared limit — never
   score-interleaved — with workspace shadowing by slug. First write
   auto-initializes (no legacy user-memory format exists). The user store's
   permission row is the global revocation point: one switch retracts user
   memory from every workspace silently. Retrieval grants intersect;
   recall grants do not. Both stores' epochs feed the invalidation probe, so
   user-memory edits and revocations project out of in-flight prompts
   through the same machinery as workspace memory.
5. **Product/API surface.** Scope bindings on the topic DTO and write
   requests with boundary validation; create routes `global` to the user
   store; get/update/delete resolve slugs workspace-first with tombstone
   shadowing; list composes both stores. Cross-boundary scope moves are
   refused as revisions — delete-plus-recreate is the only honest move.
6. **CLI.** `rove memory --user <subcommand>` operates on the user store
   (status/permissions/provenance/worker/repair/migrate); the user worker
   drains erasure jobs only, extraction being workspace-scoped.
7. **Web.** Settings → Memory edits and displays scope bindings, marks
   unbound session/agent records, and the request validators carry temporal
   and binding keys end to end (fixing a latent stage-3 gap where any save
   carrying temporal fields failed client-side validation on unknown keys).

## Design decisions (full text in docs/decisions.md)

- Visibility compositional at selection, never post-filter — hidden records
  cannot steal recall budget or leak existence through ranking shape.
- Runtime binds identity, never the model — same authority posture as
  session evidence.
- Agent identity is the selector string, not a content hash — in-place
  package edits keep memory; versioned identity belongs to skill promotion.
- User store over replication — replication multiplies the erasure surface
  beyond what the shingle scan can even enumerate.
- Scope-first composition, no score interleaving — BM25 scores from
  independent corpora are incomparable, and scope dominates relevance.
- Legacy file mode enforces visibility identically — access control is never
  part of the documented legacy degradation.

## Verification matrix

| Guarantee | Evidence |
| --- | --- |
| Runtime binds identity; model-forged bindings ignored | `memory_scope::save_memory_binds_scope_identity_from_the_run_context_never_the_model` |
| Bound scope without identity refuses | `memory_scope::save_memory_refuses_a_bound_scope_when_the_identity_is_unavailable` |
| Foreign-bound direct reads are absent; owner's read works | `memory_scope::read_memory_treats_foreign_bound_records_as_absent` |
| End-to-end: foreign memory never recalls, mid-run narrowing projects out at next turn, own session memory appears once confirmed | `memory_scope::scope_enforcement_holds_across_a_live_run` |
| Legacy file-mode parity for recall and reads | `memory_scope::legacy_file_mode_enforces_scope_visibility_in_recall_and_reads` |
| User composition: ordering, shared limit, slug shadowing | `memory_scope::user_store_recall_composition_orders_shadows_and_shares_the_limit` |
| User recall revocation silent and user-only; missing store composes nothing | `memory_scope::user_store_recall_grant_revocation_silently_removes_user_hits_only` |
| Read fallback: absent-in-workspace resolves to user copy, workspace wins conflicts | `memory_scope::user_store_reads_fall_back_only_when_the_workspace_store_lacks_the_slug` |
| User epoch drives probe; snapshot composition; retrieval grant intersection | `memory_scope::user_store_epoch_drives_the_invalidation_probe_and_snapshot` |
| SQL-level scope filtering incl. unbound fail-closed, selector matching, stale-binding clearing | `rove-state` `memory::store_tests` (5 tests) |
| Web draft round-trips bindings/temporal fields without losing CAS | `apps/web` `MemorySettings.test.tsx` |
| Web validators carry temporal and binding keys to the wire | `apps/web` `settings-platform-client.test.ts` |

Suites run in the isolated worktree target: `cargo test --workspace`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all
--check`; web `pnpm test` (1265 passed) and `pnpm typecheck`.

## Known limits (deliberate)

- **Erasure asymmetry across workspaces**: deleting user-scope memory
  redacts verbatim derivations only inside the deleting workspace; copies
  quoted into other workspaces' session notes are outside scan reach —
  inherent to scope widening, stated in the user guide.
- **Pre-enforcement `global` records** in workspace stores do not migrate;
  they remain workspace-confined and — because their scope implies the user
  store — in-place edits are refused as cross-boundary moves. Delete and
  recreate is the remediation path.
- **Unbound records of bound scopes** are fail-closed invisible to all
  sessions; the operator surfaces (exempt from filtering) display them as
  unbound and rebinding is the remediation.
- **Team scope is out of scope** — a single-operator product has no
  multi-operator identity to enforce.
- **Create-time cross-store slug collisions** shadow per the documented
  composition rule rather than erroring; the composed list shows the
  workspace record. A collision warning is a UX refinement, not an
  enforcement gap.
- **Agent binding is name-based**: renaming an agent orphans its
  agent-scoped memory (reachable by operator rebinding); versioned identity
  is deferred to skill promotion as designed.

## Carried-forward stage-3 review interaction

The independent blind review of the temporal-erasure stage completed during
this stage's implementation and reported defects (erasure scan error
isolation, shingle ordering/coverage, `history_at` on erased revisions,
disputed-path supersession leniency, legacy temporal write round-trip,
others). None of these interact with scope enforcement's correctness — they
are defects of the base stage and are being fixed on the temporal-erasure
branch, then merged forward into this branch before this stage's PR is
evaluated. One web-layer finding (temporal fields failing client-side
validation) was fixed here because the validator is the same code path this
stage extends for bindings.
