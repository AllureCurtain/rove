# Memory evidence links validation

Date: 2026-11-30. Branch: `feature/memory-evidence-links`, stacked on
`feature/memory-session-search` / #144 at `ceedea4`.
Keep the experimental memory series isolated and in draft pending owner review.

## Delivered capability

Optional `save_memory.evidence` selects exact redacted current-session windows
using `{source_ref, offset, length, text_sha256}`. Session search/read return the
window hash for copying. Both model proposals and session retrieval must be
authorized, and the host-bound source retains the memory store barrier through
source verification and commit. No new purpose, dependency, provider adapter,
agent loop, lifecycle event or Product API field is added.

Limits are eight fragments, 4,096 UTF-8 bytes per fragment and 16,384 total,
with exact character boundaries, non-whitespace text and no duplicate fragments.
Proposal verification shares an 8,192-record budget and reads at most eight
existing bounded run windows. Current-session/header/source hashes are checked;
the redacted-window hash additionally prevents stale byte selection after a
redaction change. Source-less embeddings, mismatched memory stores, inline
delegates, other sessions, legacy stores and revoked grants refuse linked saves.

Candidates retain `model_inference` status/category; links prove source identity
at proposal time, not truth, semantic support, user confirmation or future
access. Only identities, ranges, role and hashes enter revision provenance.
Unchanged-body confirmation preserves links, while human body edits and new
unlinked model proposals clear the latest links. Invocation retries compare the
normalized link set and do not replace a newer revision.

Explicit schema v4 migration adds linked-message exclusion hashes. A v3 upgrade
preserves all purposes, permission revision, memory epoch and existing payload
bytes. Deletion clears links from every revision and excludes their whole source
messages in the same transaction as the existing body/invocation exclusions,
FTS cleanup, tombstone and view obligation. A new body, slug or source range
cannot bypass that linked-message exclusion.

The new operator command `memory provenance <topic> --limit 20` emits bounded
revision/link metadata only (default one, maximum 20), including without model
grants. It never follows a source or returns topic/source text. Deleted or
missing topics return no revisions. Existing `read_memory` and derived topic
Markdown include the link metadata. Settings continues to review topic content.

## Verification

Rust tests use `TMPDIR=/private/tmp` for this machine's canonical macOS temporary
root. CLI unit acceptance additionally uses disposable `ROVE_CONFIG_ROOT` and
`ROVE_PROJECT_TRUST_STORE` paths, with inherited `ROVE_*` variables removed.

| Check | Result |
| --- | --- |
| `cargo test -p rove-state -p rove-tools -p rove-engine -p rove-app-bootstrap -p rove-product-store -p rove-api --lib --quiet` | **1,005 passed**: 209 state, 124 tools, 116 engine, 105 bootstrap, 188 ProductStore, 263 API |
| `cargo test -p rove-engine --tests --quiet` | **44 integration tests passed**, plus the repeated 116 library tests |
| `cargo test -p rove-integration-tests --test it session_evidence:: --quiet` | **11 passed**, including six new linked-admission/Engine/Executor contracts |
| `cargo test -p rove-integration-tests --test it memory_ --quiet` | **37 passed**; this name filter overlaps four source-evidence contracts, so counts are not additive |
| `cargo test -p rove-integration-tests --test it tool_safety:: --quiet` | **16 passed** |
| `cargo test -p rove-integration-tests --test it workspace_architecture:: --quiet` | **4 passed** |
| `cargo test -p rove-integration-tests --test api product_memory --quiet` | **11 passed** |
| `cargo test -p rove-integration-tests --test api openapi_snapshot --quiet` | **1 passed**, unchanged snapshot |
| `cargo test -p rove-cli cli:: --quiet` with isolated configuration | **60 passed**, including provenance bounds, metadata-only projection, deleted/missing topics and path validation |
| `cargo build -p rove-cli`, then `python3 scripts/memory-sqlite-smoke.py /absolute/path/to/target/debug/rove` | **13 actual-process scenarios passed**; machine-readable `cli-smoke.json` records outcomes and fixture cleanup |
| Affected state/tools/engine/bootstrap/CLI/ProductStore/API/integration all-target Clippy with `-D warnings` | Passed |
| `cargo fmt --all --check`; working/staged whitespace checks | Passed |

After the final equivalent byte-slice lint correction, the 22 source-evidence
state tests and all 11 evidence contracts were rerun successfully.

New state regressions cover exact redacted UTF-8 hashes, assistant/user source
roles without confirmation, body edits and confirmation, replay with reordered
or changed links, all-fragment atomicity, count/byte bounds, cross-session/fork
isolation, changed/deleted sources, both revoked purposes, revocation while a
writer waits for the store barrier, and changed redaction with unchanged trace
bytes. Injected transaction failures prove that record/link state, exclusion
hashes, epoch and view obligations do not partially commit. Deletion tests use
links from earlier revisions even after the latest revision becomes unlinked,
then verify source/range/body/slug replay refusal and continued independent trace
availability.

Actual CLI scenarios include explicit v1/v2/v3 migration, read-only preview,
v3 grant/revision/epoch/payload preservation, independent grants and omitted-field
compatibility, concurrent migration and permission CAS, interrupted creation,
missing authority, trusted project configuration, normalized-path and symlink
boundaries, and metadata-only provenance inspection. No real memory was migrated.

## Independent review

A fresh blind session received the worktree, base, requirements and acceptance
criteria without an implementation outline. It edited no files and reported no
actionable findings. It independently ran **34 distinct tests**: ten source-link
state tests, eleven purpose/migration tests, eleven Engine/Executor evidence
contracts, one CLI provenance test and one corrupt/foreign/future-store test.
Its whitespace check also passed.

## Failed attempts and verification limits

- Initial compilation used an ordered map/derive for runtime ID types that do
  not implement `Ord`. The final code uses the existing hashable run identity
  and canonical validated session strings for deterministic link ordering.
- The first tool-schema run correctly refused unsupported JSON Schema
  `pattern`. The descriptor now uses supported length constraints, while the
  runtime still requires canonical lowercase hexadecimal and verifies the hash.
  No schema-validator rule or lint was relaxed.
- Two initial state fixtures violated existing protections: one used a query
  above 4,096 bytes, and one reused an exactly deleted memory body while testing
  an unrelated source. The fixtures now use a bounded search and an independent
  body. Production limits and deletion exclusions were preserved.
- An initial Executor assertion exposed the legacy memory error mapper's
  generic error for source-exclusion refusals. Linked saves now use the existing
  safe session-evidence error mapping; the new negative contract passes.
- The first broad CLI unit run inherited the machine's provider configuration
  and stalled in the native Keychain password lookup. A native sample identified
  that wait; only the test process was terminated. The same 60-test filter passed
  in 0.12 seconds with isolated configuration/trust paths. No Keychain or runtime
  behavior was changed for this stage, and no credential value is in evidence.
- Validation is local macOS deterministic acceptance. Windows/Linux, installed
  Desktop, external providers, the full workspace and the full TUI suite were
  not run. No Web or API contract fields changed, so no Web build/browser run or
  generated TypeScript change is claimed.
- A link is point-in-time provenance and can expire after tail eviction, trace
  changes or redaction changes. A retry still requires current grants and a
  matching source. It is not an independently verified claim or access token.
- Exclusions conservatively cover an entire linked message. They block fresh
  linked writes, but do not cascade existing sibling memories, detect unlinked
  paraphrases or rewritten/re-recorded sources, or erase independent traces,
  summaries, contexts, provider caches or backups. Derived Markdown cleanup can
  lag behind committed deletion after a publication error. Workers, full
  derivation graphs, cross-session consent, enforced scope identities and loaded
  context invalidation remain later stages.
- Purpose grants do not sandbox separately authorized filesystem, shell or HTTP
  tools. No real operator memory was read or migrated by the smoke fixture.

Stacked feature-base PRs do not trigger this repository's main-target-only CI;
an empty remote check list must not be reported as green CI.
