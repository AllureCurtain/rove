# Validation: memory scope enforcement and the user-level store

Date: 2026-12-01
Branch: `feature/memory-scope-enforcement` (stacked on `feature/memory-temporal-erasure`; experimental, unmerged)
Stage analysis: `docs/proposal/stage4-scope-enforcement-analysis.md`

## Delta-review response (2026-12-01, second adversarial pass)

The delta review of the review-response commit (`edf4370`) ran five fresh
live reproductions against the fixed tree and confirmed the fix's targets
resolved — while surfacing five defects the fix itself introduced or left
standing, two of them HIGH and live-reproduced. All five are corrected in
the follow-up commit on the same branch; regression tests pin each one.

**Fixed in the delta-response commit:**

- **R1 (HIGH) — resolution errors redirected mutations into the other
  store.** `resolve_product_memory_slug` read a workspace-store listing
  error as absence; with the workspace store corrupted, DELETE of a slug
  live in both stores resolved into the user store and destroyed the
  operator's global copy with a 204. Resolution now propagates listing
  errors from both stores: the mutation fails loudly (the standard memory
  error mapping) and never touches either copy. Reproduction pinned in
  `product_memory_resolution_errors_never_redirect_mutations_into_the_other_store`.
- **R2 (HIGH) — erasure completed on zero or partial scan coverage.**
  Enumeration errors were skip-with-warning, so a corpus that could not be
  read completed the job with nothing scanned and the shingles consumed —
  verbatim copies finalized in place forever. Completion now requires
  coverage: invalid UTF-8 stays a documented permanent exclusion, while
  enumeration, metadata, read/write and contention failures are coverage
  gaps that fail the job AFTER the healthy files are redacted — retry
  heals transient gaps, permanent gaps dead-letter with the reason in
  `last_error`. The user-level drain asserts corpus completeness whenever
  the fleet is non-empty, so even a mid-tick-created job cannot complete
  against an empty corpus. Pinned by
  `unenumerable_scan_directories_fail_the_job_instead_of_completing_empty`,
  `repeated_coverage_gaps_dead_letter_with_the_scan_gap_recorded` and
  `require_nonempty_corpus_refuses_vacuous_completion`.
- **R3 — the user-store drain cost scaled with the whole fleet every
  tick.** Scan-corpus resolution ran for every workspace every 30 seconds —
  trust-database scans, config parses and agents-tree hash walks — on async
  executor threads, and the window pass re-resolved everything. The tick
  now probes for outstanding erasure first (correctness never depends on
  the probe: the scan itself refuses vacuous completion), resolves only
  what the tick needs, in parallel with bounded concurrency on blocking
  threads, and reuses each resolution for the window pass. A listing
  failure skips the user drain rather than completing against a corpus
  that was never assembled.
- **R4 — shadowed-copy updates were CAS-frozen with a misleading error.**
  A global-scoped update of a slug shadowed by the workspace copy targets
  the user copy whose revision token reads can never expose; the bare 409
  read as "changed since it was loaded" against a record that never
  changed. The conflict now names the shadowing and its remedy; the write
  path itself stays legitimate for correct tokens. Pinned by
  `product_memory_shadowed_copy_cas_conflict_names_the_shadowing`.
- **R5 — CJK fragment copies leaked up to one stride at each edge.**
  Making every spaceless-script glyph a snap boundary fixed the wholesale
  over-redaction defect but left fragment edges unrecovered: 11 of 32
  characters of a contiguous fragment survived verbatim in the live
  reproduction. Spans now extend through up to `SHINGLE_STRIDE-1`
  normalized bytes of CJK/kana/hangul glyphs — never through spaces,
  stopping at sentence punctuation rather than consuming it — which is
  exactly the recall-complete bound. Pinned by
  `cjk_fragment_copies_redact_through_the_boundary_margin`. The review's
  related Latin-fragment observation (multi-word edge pieces leak past the
  first interior space) is accepted as a documented limit: snapping already
  recovers the edge word, and wider margins would redact the operator's
  sentences around every quotation.
- **R6/R7 — validation seams.** The web console now validates required
  bindings locally before save or confirm and names the unbound-candidate
  dead end instead of advising refresh-and-retry; the e2e mock enforces
  the same narrow-scope invariant the server does. Binding length caps at
  the API boundary match the record layer (64-byte session, 256-byte
  agent) as 400 input errors rather than surfacing as storage-conflict
  409s.

**Accepted as documented limits:** composition-completeness beyond the
supplied corpus is the host's responsibility — the API host is the
authoritative fleet-wide completer, and TUI/CLI drains are documented as
partial-corpus; multi-word Latin fragment-edge leakage (see R5); the
binding-length layer mismatch is fixed, while the legacy renderer's
cosmetic frontmatter emission for mismatched scopes is a nitpick left
standing.

## Blind-review response (2026-12-01, post-review revision)

The independent adversarial review of this stage (19 purpose-built
reproductions, 8 of them breaking the implementation) confirmed the
enforcement spine — compositional filtering, runtime-bound identity, probe
coverage, revocation silence — but found defects concentrated at the seams,
plus eight documentation falsehoods. The body below is updated to post-fix
truth; the pre-review committed revision preserves the original claims.

**Fixed in the review-response commit:**

- **D1 — binding-only rewrites were silent no-ops.** The write equality
  checks in BOTH backends compared neither `scope_session` nor `scope_agent`,
  so the documented remediation for unbound fail-closed-invisible records —
  filling in the binding — reported success while storing nothing. Both
  equality checks now compare the bindings; regression tests cover the
  SQLite path and the legacy path.
- **D2 — mutation resolution redesigned.** The documented workspace-first
  resolution with tombstone shadowing was both unimplemented (listings
  exclude tombstones, so resolution fell through after deletion) and wrong
  as designed (a permanent workspace tombstone would shadow the user's
  global fact forever — denial of service with no security benefit, since
  cross-store reads are no confidentiality boundary). Resolution is now
  scope-explicit for updates, composition-following for reads and deletes;
  cross-store mutation leaks are impossible by construction. See
  `docs/decisions.md` for the reversal record. Updates of slugs existing
  nowhere now return 404 instead of a spurious crossing conflict.
- **D3 — legacy writes dropped bindings entirely.** The legacy renderer
  emitted no `scope_session`/`scope_agent` frontmatter, so narrow-scoped
  operator writes in Markdown workspaces were born invisible. Legacy now
  round-trips bindings exactly like temporal claims.
- **D4 — user-store erasure scanned nothing.** The derivation scan covered
  only the store's own sessions directory, which for the user store is
  always empty. The scan corpus is now host-supplied: the API host passes
  every product workspace's session-notes directory, TUI launch and the CLI
  worker pass the current workspace's.
- **D5 — composition never happened in empty legacy workspaces.** The
  legacy recall path early-returned before composition when the workspace
  had no entries of its own — the default state of every fresh workspace.
  Composition now runs on every path.
- **D6 — extraction minted unbindable records.** Candidates now admit as
  project scope whatever the extraction model declared: identityless
  extraction can never bind, and global memory is never the extraction
  model's to mint.
- **D7 — unknown scope strings failed open.** The tool input parse was
  total, turning typos into silent widening; input parsing is now strict.
- **D8 — empty bindings matched empty caller identities.** The visibility
  predicate and the SQL filter now treat empty and whitespace-only bindings
  as the nonsense identities they are.
- **D9 — operator paths minted unbound invisible records.** Bound-scope
  writes without bindings are now refused on every write path, matching the
  documented contract.

**Review observation accepted as design, now documented:** scope enforcement
governs what reaches model context through recall and memory tools; it is
not filesystem access control — a shell command reads derived topic files,
so session isolation is isolation from accidental context, never a boundary
against a motivated model.

## Report body (updated to post-fix truth)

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
   existence. Fail-closed semantics are total: NULL bindings and anonymous
   callers fail closed through SQL NULL comparison, and empty or whitespace
   bindings are nonsense identities that match nothing — write paths refuse
   them outright.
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
   store; list composes both stores. Mutation resolution is scope-explicit —
   an update targets exactly the store its declared scope implies, a record
   existing only in the other store is a refused cross-boundary move
   (delete-plus-recreate is the only honest one), and a record existing
   nowhere is plain not-found. Reads and deletes follow the recall
   composition: live workspace copy first, then the user copy — one copy
   per store is one fact per store, so workspace deletions never reach into
   the user store and workspace tombstones neither shadow nor shield the
   user copy.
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
| Binding-only rewrites land in both backends (never silent no-ops) | `rove-state` `memory::store_tests::binding_only_rewrite_is_never_a_silent_noop`; `memory_scope::legacy_product_writes_round_trip_scope_bindings_instead_of_destroying_them` |
| Narrow-scope writes without bindings refused; empty bindings never match | `rove-state` `memory::store_tests` (2 tests) |
| User-store erasure scans host-supplied workspace session dirs | `rove-state` `memory::worker_tests::user_store_erasure_scans_the_workspace_session_dirs_the_host_supplies` |
| Extraction admits project scope regardless of declared scope | `rove-state` `memory::extraction_tests::narrow_scope_declarations_admit_as_project_never_unbindable` |
| Composition reaches empty legacy workspaces | `memory_scope::user_store_recall_composes_even_in_a_workspace_without_entries` |
| Unknown scope strings fail loudly | `memory_scope::save_memory_rejects_unknown_scope_strings_instead_of_widening` |
| Cross-store mutation isolation, fall-through reads/deletes, 404-on-missing, unbound-write refusal | `api` `product_memory_cross_store_resolution_never_leaks_mutations` |

Suites run in the isolated worktree target after the review-response
commit: `rove-state` memory 130/130 (275/277 full-lib with the two
pre-existing macOS `external_commit_guard` `/var`-canonicalization flakes,
documented in TODO.md and CI-green), `rove-integration-tests` 342 (it,
including memory_scope 12/12) + 217 (api, including memory 15/15),
`rove-engine` 129, `rove-api` 263, `rove-cli` 197 isolated, web `pnpm test`
1265 passed + `pnpm typecheck` clean; `cargo clippy --workspace
--all-targets -- -D warnings` and `cargo fmt --all --check` clean.

## Known limits (deliberate)

- **User-store erasure convergence is host-driven**: the API host scans
  every product workspace's session notes for verbatim copies of deleted
  global memory; CLI/TUI-only operation scans the current workspace at
  launch or through `rove memory worker --user`. Copies in workspaces the
  operator never opens through the API converge only when the host runs —
  erasure is convergent maintenance, never synchronous deletion.
- **Pre-enforcement `global` records** in workspace stores do not migrate;
  they remain workspace-confined and — because their scope implies the user
  store — in-place edits are refused as cross-boundary moves. Delete and
  recreate is the remediation path.
- **Unbound records of bound scopes** (possible only in pre-enforcement
  data — writes without bindings are refused on every path now) are
  fail-closed invisible to all sessions; the operator surfaces display them
  as unbound, and rebinding is the working remediation — the review-response
  fixes are what made it work, since the equality checks previously
  swallowed binding-only writes as silent no-ops.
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
