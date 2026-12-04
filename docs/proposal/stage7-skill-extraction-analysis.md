# Stage 7 analysis: skill extraction as a worker-queue producer

Date: 2026-12-01. Branch: `feature/memory-skill-extraction`, stacked on
`feature/memory-compaction-erasure`. The stage-5 evaluation
(`docs/proposal/stage5-skill-promotion-analysis.md`) concluded the
Procedure Catalog already implements the article's procedural-memory
vision except for one thing: nothing produces candidates. This stage
builds that producer. This document is the design record; it fixes the
scope decisions the stage-5 analysis left open.

## The shape of the feature, decided against the open questions

The stage-5 analysis ended with open questions. The decisions:

**What counts as a procedure-shaped pattern?** The extraction model
decides within a fixed contract, exactly like memory facts: repeated
workflow sequences, explicit operator instructions of the form "next time
do X", and validated environment-fix recipes are all in scope; what makes
them skills rather than facts is that they are *methods* — ordered,
reusable steps with verification — and the prompt contract says so.
False-positive profile is handled the same way as memory extraction:
verbatim evidence or it does not exist, candidate-only admission, human
confirmation before any effect.

**Single-run jobs, cross-run validation.** Skill extraction rides the
EXISTING extraction scan and the existing extraction jobs — one run, one
job, one model call, cost-neutral in scan machinery and with zero new
consent surface. The output contract gains a `procedures` array beside
`candidates`; one call produces both because the transcript read that
makes facts visible makes methods visible too, and a second scan would
double provider cost for the same evidence. The validation requirement —
evidence spanning independent sessions — cannot be satisfied inside one
run's job, so it is satisfied structurally: model output lands as an
**observation**, not a candidate; observations with the same normalized
slug accumulate evidence across runs inside the admission transaction,
and an observation ripens into a **candidate** only when its evidence
spans at least two distinct runs. A single-session "procedure" is a
session note wearing a costume: it never ripens, which is the stage-5
success criterion enforced structurally rather than at confirmation time.

**Slug stability is the corroboration mechanism's known brittleness.**
Two runs producing the same procedure under different slugs never
corroborate. This is the paraphrase problem wearing a different coat, and
it inherits the same doctrine: exact matching keeps precision perfect,
recall loss is documented, and semantic corroboration belongs to the
optional-embedding evaluation, not this stage. The prompt contract
mitigates what it can — it instructs the model toward stable,
convention-style slugs — but the mechanism does not depend on the
instruction working.

**Storage.** A new table `memory_procedure_candidates` in the memory
store (schema version 8): the candidates are machine-written state
needing transactions, evidence links and lifecycle — exactly the
SQLite-authority case — while the *promoted* procedure is a file in a
trusted location, which is the stage-5 authority asymmetry applied.
Procedure candidates are NOT memory records: they never enter recall,
search, FTS or the memory catalog, and nothing in the fact pipeline
should ever confuse a method with a fact.

**Promotion is the operator act of publishing.** Confirmation writes the
procedure document — frontmatter `status: active` plus the distilled body —
into the workspace procedure root, where file authority takes over: the
location confers trust, activation snapshots pin it per run, Git versions
it from then on. The evidence links ride in the rendered document as a
review appendix inside an HTML-comment block the hydration never treats
as instructions, so what the operator confirms is exactly what lands in
Git — the stage-5 sanitization requirement made literal. Promotion is
idempotent on content: re-promoting an unchanged candidate is a no-op
write; promoting over a diverged operator-edited file refuses rather than
clobbering.

**Scope and consent.** Procedure extraction inherits the memory
extraction consent posture exactly: same grants (background extraction
plus model proposals), same forward-only watermark — procedures scan
nothing memory extraction did not already scan, so no new consent
question exists. Revocation cancels uncommitted jobs for both kinds in
the same transaction, unchanged. Workspace-scoped always: procedures are
workspace content, and cross-workspace promotion is the operator copying
a file, not a system feature.

**Sanitization.** The transcript projection is the same redacted window
memory extraction uses — secrets never reach the model in the first
place, which is stronger than reviewing them out afterwards. Deletion
exclusions apply at admission exactly as for memory candidates: content
that echoes an erased memory never becomes a procedure observation.
Evidence fragments are verbatim copies of the redacted transcript, so the
operator reviewing a candidate reviews exactly what the model saw.

## What this stage deliberately does not build

- **No multi-file skill format.** Companion scripts and reference
  resources stay deferred per the stage-5 recommendation; the single-file
  document covers the procedures a coding agent distills in practice.
- **No benchmark validation harness.** Whether promoted skills measurably
  help is a `rove-bench` A/B question, scheduled separately as the
  analysis recommends — extraction quality gates on operator confirmation,
  never on automatic metrics.
- **No automatic ripening overrides.** There is no waiver path in v1: a
  procedure the operator wants from one session is written by hand or
  confirmed from memory notes, because a waiver UI would be the majority
  path in practice and quietly undo the multi-session bar — the same
  argument as the rejection of promotion-by-popularity.
- **No web console panel in this increment.** The operator surface is the
  API endpoints and the CLI (`rove memory procedures`, `procedure-show`,
  `procedure-promote`); a settings-panel section is additive UI work
  tracked separately. The erasure scan already covers what procedures
  quote because candidates are redacted-transcript derivations — no scan
  extension is needed beyond admission-time exclusion.

## Implementation shape

In dependency order:

1. Schema v8: `memory_procedure_candidates` (slug-keyed rows with status
   observation/candidate/promoted/retired, distilled content, metadata,
   evidence links as JSON, distinct-run counting derived from the links).
2. Extraction contract: `procedures` array beside `candidates`, same
   verbatim-evidence discipline, parsed with the same strictness.
3. Admission: per-procedure observation admission inside the finish
   transaction — evidence verified verbatim against the same prompt,
   exact-content exclusion checks, corroboration by normalized slug,
   ripening at two distinct runs.
4. Promotion: render plus workspace-root publication with divergence
   refusal.
5. Surfaces: CLI commands and API endpoints for list/show/promote/retire.
6. Validation: unit and integration pins for admission, corroboration,
   ripening, exclusion, revocation, promotion idempotence and divergence
   refusal; validation report; blind review; draft PR.
