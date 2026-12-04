# Stage 5 analysis: skill promotion evaluated against the Procedure Catalog

Date: 2026-12-01. Branch: `feature/memory-skill-promotion`, stacked on
`feature/memory-scope-enforcement`. This is an evaluation, not an
implementation plan: the question is whether the memory program's final
article section — procedural memory distilled from validated experience —
should be built, and if so what of it is already built.

## The article's vision (section 8, procedural memory)

The source post's procedural-memory section has four claims:

1. **Reflection produces reviewable skills.** Task execution experience
   that was actually validated and has stable reuse value is distilled into
   reviewable Skills — a candidate artifact a human inspects before it ever
   acts.
2. **Skills follow the Agent Skills format.** `SKILL.md` with companion
   scripts and reference resources, declaring applicable environment,
   preconditions, procedure, verification method, and success criteria.
3. **Git versions the files; SQLite versions the effect.** Reviewed,
   sanitized skill files and their history live in Git, while SQLite holds
   the effective version, enablement state, scope, and authorization.
   Files changing in Git must not change what the agent currently uses.
4. **Progressive disclosure loading.** The harness loads skills on demand
   through progressive disclosure, keyed on the SQLite-recorded effective
   version.

## What already exists: the Procedure Catalog is most of this

The procedure pipeline (`crates/agents/src/procedure/`, design §11–§13)
already implements the article's core mechanisms — in several cases with
more rigor than the article specifies:

| Article claim | Existing mechanism | Verdict |
| --- | --- | --- |
| Progressive disclosure loading | Four-level hydration (`catalog_summary` → `planning_outline` → `step_hydration` → `audit_reference`); only a *selected* procedure hydrates its body, inside a 16 KiB prompt budget | **Implemented**, stricter than the article |
| Reviewable lifecycle | `draft`/`active`/`deprecated`/`retired` statuses; only `active` selects by default; `reviewed_at` and `valid_until` metadata | **Implemented** as document metadata |
| Applicability declaration | `agents`, `intents`, `tags`, `scope`, `workspace_kinds`, `platforms`, `required_capabilities` — eligibility is hard-filtered before ranking, and ranking never resurrects an ineligible document | **Implemented**, broader than the article's "environment and preconditions" |
| Risk and verification metadata | `mode` (diagnose/remediate/verify/general), `risk_level`, `side_effects`, `declared_parameters`; procedure bodies carry `AgentDefaults` authority — below user task, far below operator policy | **Implemented**; the article's "verification method and success criteria" live in the document body by convention rather than as typed fields |
| Version pinning per run | The activation snapshot pins procedures into the immutable run profile; a resume never reloads a newer package under the old identity | **Implemented** at run granularity — see the authority analysis below for what this does NOT cover |
| Trust never self-declared | Trust derives from source location alone (`BuiltinPackage` / `WorkspacePackage` / `WorkspaceRoot` / `OperatorInstalled` / `RuntimeSupplied`); a document cannot write `trust: builtin` in its frontmatter and be believed | **Implemented** — the exact posture memory admission took for facts |
| Git versioning | Workspace packages and procedure roots are ordinary workspace content, which operators already version in Git | **Implemented** trivially, because procedures are files in the operator's own tree |

## What does not exist: the four genuine gaps

### Gap 1 — nothing produces procedure candidates

`ProcedureOrigin::RuntimeSupplied` exists in the trust lattice precisely
for "uploaded, fetched, retrieved, or model-authored" documents — and no
producer uses it. Every procedure in every catalog today is human-authored.
The article's reflection step — distilling validated experience into a
candidate skill — has no implementation. The memory-extraction machinery is
directly reusable: a forward-only consent-bounded scan over terminal runs,
a host-injected model call with a fixed output contract, verbatim evidence
verification against redacted transcripts, candidate-only admission. A
procedure extraction producer would be a second job kind on the same worker
queue with the same consent posture.

### Gap 2 — "validated experience" is undefined, and it is the whole game

The article's central qualifier — 经过实际验证 (actually validated) — is
what separates a skill from a plausible-sounding writeup of something that
happened once. Nothing in the current system records whether a procedure
was followed, nor whether following it correlated with success. The honest
observation: **run outcomes in rove do not currently carry a success/failure
verdict strong enough to ground validation.** A run completes; whether the
user was satisfied is unrecorded. Extraction can find *repeated* patterns
(a procedure-shaped sequence that appears across several sessions) and can
require the operator's explicit confirmation — but claiming more validation
than that would be fabrication. This is the genuine research problem of the
section, and it is why the recommendation below starts conservative.

### Gap 3 — no multi-file skill format

The Agent Skills format the article cites pairs `SKILL.md` with companion
scripts and reference resources. A procedure document today is a single
bounded Markdown file (64 KiB total, 56 KiB body); there is no companion
resource mechanism. This gap is real but small compared to gaps 1 and 2,
and single-file documentation covers the large majority of procedures a
coding agent actually uses.

### Gap 4 — no cross-version effective-state authority

The article wants SQLite to pin the effective version so that editing the
Git file does not change what the agent uses. Today the file IS the
authority: editing a workspace procedure takes effect at the next
activation. Whether this is a gap or a correct design is the central
evaluation question, answered below.

## The authority question, decided

The article's Git-plus-SQLite split looks like a direct application of the
memory program's own storage doctrine (SQLite is the single source of
truth; everything else is a derived view). Applied naively to procedures it
would be a mistake, for three reasons.

**First, the doctrine's premise does not hold for procedures.** Memory
needed a database authority because memory is *machine-written* — the model
and background extraction write constantly, and files-as-authority gave no
transactions, no revision history, no exclusion indexes. Procedures in the
reviewed-and-trusted class are *operator-written* — edited deliberately, in
a tree the operator already versions. The operator's editor and Git already
are the correct authority for that class, and the location-derived trust
model depends on it: a document's trust comes from where it lives, so the
file's location must remain meaningful.

**Second, the run snapshot already pins what matters.** The thing the
article actually fears — a procedure changing underneath a run that is
using it — cannot happen: activation snapshots procedures into the
immutable run profile, and a resume validates against the saved snapshot
rather than reloading. What file-authority does NOT give is pinning
*across* runs: editing a file changes what the NEXT run sees. For
operator-authored procedures that is exactly what the operator wants — the
edit is the deployment. Requiring a second SQLite promotion step for the
operator's own edits would be ceremony without a threat model.

**Third, the machine-written class needs pinning — and already has it.**
What genuinely must not take effect by appearing on disk is a
*model-extracted candidate*. But the catalog already implements exactly
this gate through trust and status: a runtime-supplied document is
`ExternalUntrusted`, and a `draft` is not selectable. A candidate that
lands as runtime-supplied draft cannot hydrate into any prompt without an
operator act, whatever its content claims. The pinning the article wants
for extracted skills is the admission gate the memory program already
proved for facts — confirmation stays human, always.

So the authority answer is asymmetric, and it is the evaluation's central
conclusion:

- **Operator-authored procedures: file authority, Git history, unchanged.**
  The article's SQLite effective-version layer would add ceremony, not
  safety.
- **Machine-extracted candidates: no file authority at all.** They live in
  the memory store (or the product database) as candidate records with
  evidence links — exactly like memory candidates — and promotion is the
  operator act of *publishing the reviewed text into a trusted location*
  (a workspace procedure root or package). Promotion writes the file; the
  file's location confers trust; Git versions it from then on. The
  candidate lifecycle before promotion is database state, which is the
  only part of the article's SQLite claim that survives scrutiny.

## Scope interaction

Memory scope enforcement (stage 4) governs what reaches model context
through recall and memory tools. Extracted skill candidates inherit the
extraction consent posture automatically — they scan only post-consent
terminal runs of their own workspace. Published procedures are workspace
content like any other and need no scope system of their own: an operator
who does not want a procedure visible in a workspace does not publish it
there. The article's per-skill scope/authorization fields answer a
multi-operator question this single-operator product does not have — the
same reason Team scope is out of scope for memory.

## Sanitization: the one hard requirement the article gets right

"经过审查、不含私人记忆和敏感信息" — reviewed, free of private memory and
sensitive information. This is not a nicety: an extracted skill is distilled
from transcripts that contain exactly the material memory deletion erases,
and publishing it into a Git-tracked file makes erasure dramatically harder
(Git history is immutable by design). Therefore: extraction candidates must
pass the same redaction pipeline session evidence already uses, the
erasure scan must treat procedure candidate content as scannable prose, and
the promotion UI must show the operator exactly what will be committed —
including the evidence links, so the operator can judge whether the
procedure is truly general or secretly instance-specific. A procedure whose
only evidence is one session is a session note wearing a costume.

## Recommendation

Staged, in order of increasing commitment:

1. **Nothing to build for the format or the catalog.** The procedure
   pipeline already implements progressive disclosure, eligibility,
   lifecycle, trust, and risk metadata beyond the article's specification.
   Record this evaluation; do not rebuild.
2. **Skill extraction as a producer on the existing worker queue** is the
   first real implementation stage, when the program continues: a second
   extraction job kind emitting procedure-format draft candidates with
   verbatim evidence links, candidates-only, operator confirmation as the
   promotion act that writes the file into a trusted location. Success
   criteria: a candidate's evidence spans multiple independent sessions or
   the operator explicitly waives that bar at confirmation; single-session
   "procedures" are refused at admission as insufficiently validated.
3. **Validation measurement belongs to the benchmark harness, not the
   memory store.** Whether a promoted skill actually helps is a
   `rove-bench` question (A/B task suites with and without the procedure),
   evaluable deterministically — the article's "verified" claim becomes
   measurable instead of asserted. This is the honest version of "validated
   experience": operator-confirmed extraction first, measured effectiveness
   as the upgrade path.
4. **Defer** companion-resource skills (scripts/reference files),
   cross-run effective-version pinning for operator-authored procedures,
   and per-skill authorization — each answers a need the single-operator
   product does not currently have, and the first two can be added as
   additive catalog extensions if real usage demands them.

## Explicit rejections

- **SQLite as the content authority for procedures.** It inverts the
  location-derived trust model and solves a problem the activation snapshot
  already solves. The memory storage doctrine applies to machine-written
  state, not operator-authored method documents.
- **Machine-authored procedure content hydrating into prompts without
  operator promotion.** The trust lattice already forbids it; nothing in
  this program should ever weaken that gate. Persistent instruction
  poisoning is worse than persistent memory poisoning because instructions
  act.
- **Automatic promotion by reuse counting.** A procedure followed often is
  not a procedure that works; counting invocations measures popularity, and
  popularity of a bad procedure is how agents get worse over time while
  appearing to learn.

## Open questions for the implementation stage

- What exactly counts as a procedure-shaped pattern in a transcript —
  repeated tool sequences, explicit user instructions ("next time do X"),
  or model-discovered workflow? Each has a different false-positive
  profile, and the extraction prompt contract must choose.
- Should promotion target the workspace procedure root (workspace-trusted,
  per-project) or an operator-installed root (user-level, cross-workspace)?
  Both are legitimate scopes; the memory scope machinery suggests starting
  workspace-only.
- Does an extracted skill candidate participate in the derivation-erasure
  scan like a memory candidate (content-echo cascade), or is procedure
  content structurally distinct enough that memory deletion never echoes
  it? Probably the former is safer and cheaper to implement.
