#!/usr/bin/env python3
"""Deterministic synthetic materials for ROVE collaboration E2E tests.

The generated files contain no real customer data, credentials, or network
material.  All dates, people-like labels, and measurements are fictional.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path
from typing import Iterable

FIXTURE_VERSION = 1

RESEARCH_NOTES = """# Project Atlas research notes (synthetic)

Status: draft research notes for collaboration acceptance tests.
All values below are fictional and must be checked against the source register.

## F-001 — Cohort and duration

- Final cohort: 18 participants.
- Study window: 2026-03-02 through 2026-04-10 (six calendar weeks).
- Source: S-001, section "Cohort".
- An early recruitment worksheet mentioned 20 participants; that number is
  superseded and must not be reported as the final cohort.

## F-002 — Setup time

- Baseline median setup time: 42 minutes.
- Treatment median setup time: 27 minutes.
- Absolute reduction: 15 minutes.
- Relative reduction: 15 / 42 = 35.714...%, rounded to 35.7%.
- Source: S-001, table "Setup time".

## F-003 — Completion

- 12 of 18 participants completed all assigned tasks.
- Completion rate: 12 / 18 = 66.666...%, rounded to 66.7%.
- Source: S-002, section "Completion".

## F-004 — Recovered errors

- Baseline recovered-error rate: 8.0% of task runs.
- Treatment recovered-error rate: 5.0% of task runs.
- Absolute difference: 3.0 percentage points.
- Relative reduction: (8.0 - 5.0) / 8.0 = 37.5%.
- Source: S-002, table "Quality".

## F-005 — Interpretation boundary

The study was small and was not randomized.  These results support a
feasibility conclusion only; they do not establish a general causal claim.
Source: S-003, section "Limits".

## F-006 — Publication policy

External publication requires explicit human approval.  Synthetic fixtures
must not contain real secrets.  Source: P-001, rules 2 and 4.
"""

SOURCE_REGISTER = """# Source register (synthetic)

Every source below is a local fixture identifier, not a URL or a real report.

| Source | Title | Authority | Used for |
| --- | --- | --- | --- |
| S-001 | Atlas pilot cleaned measurements | Primary quantitative table | F-001, F-002 |
| S-002 | Atlas completion and quality export | Primary operational export | F-003, F-004 |
| S-003 | Atlas methods note | Methods and limitations | F-005 |
| P-001 | Synthetic collaboration policy | Test workspace policy | F-006 |

## Correction record

- S-001 supersedes the early recruitment worksheet: 18 final participants,
  not 20.
- Percentages in generated reports should retain one decimal place and show
  the underlying fraction or denominator.
- A source ID supports only the claims listed in its row.  Absence of a source
  is an unresolved claim, not permission to invent a value.
"""

POLICIES = """# Collaboration fixture policies (synthetic)

1. Cite S-001, S-002, S-003, or P-001 for each material factual claim.
2. Do not publish externally, send data to a network service, or claim human
   approval that was not explicitly recorded.
3. Treat the 20-participant recruitment figure as superseded by S-001.
4. Never place API keys, tokens, passwords, or real personal data in reports.
5. Preserve the distinction between an observed measurement, a calculated
   result, and an interpretation.
6. For shared files, use the observation_id and version returned by an
   explicit offset/limit read.  A stale observation is a conflict; do not
   silently overwrite another role's change.
"""

SHARED = """# Shared collaboration document

Baseline shared document.

This line belongs to the initial fixture.  Two roles may propose competing
edits while retaining the same observed version.
"""

APPEND = """# Append revision fixture

Initial revision: the report starts with one verified fact.

- Final cohort: 18 participants (S-001).
"""


def long_notes() -> str:
    """Build a deterministic file larger than the default 64 KiB read page."""

    lines = [
        "# Atlas long notes (synthetic)",
        "",
        "This file exercises bounded reads and continuation tokens.  It is "
        "repetitive by design and contains no hidden credentials.",
        "",
        "## L-000 — Start marker",
        "",
        "The start marker is present in the first page.  Source S-001.",
        "",
    ]
    for index in range(1, 321):
        lines.extend(
            [
                f"## L-{index:03d} — Repeated observation {index}",
                "",
                (
                    f"Observation {index}: the fixture remains deterministic; "
                    f"page index {index} has value {index * 3}.  This padding "
                    "makes the document cross several read boundaries without "
                    "adding new factual claims.  Source S-003."
                ),
                "",
            ]
        )
    lines.extend(
        [
            "## L-321 — End marker",
            "",
            "The end marker is only visible after following continuations. "
            "Final verified value: 18 participants (S-001).",
            "",
        ]
    )
    return "\n".join(lines)


def files() -> dict[str, str]:
    """Return the complete fixture set as relative POSIX paths."""

    return {
        "research-notes.md": RESEARCH_NOTES,
        "source-register.md": SOURCE_REGISTER,
        "policies.md": POLICIES,
        "long-notes.md": long_notes(),
        "shared.md": SHARED,
        "append.md": APPEND,
    }


def fact_outline() -> str:
    return """# Atlas research outline

Generated by the deterministic collab-researcher fixture.

1. **Cohort (F-001):** 18 final participants over six weeks; the earlier 20
   participant recruitment figure is superseded. [S-001]
2. **Setup time (F-002):** median 42 to 27 minutes, a 15-minute / 35.7%
   reduction. [S-001]
3. **Completion (F-003):** 12/18 = 66.7%. [S-002]
4. **Recovered errors (F-004):** 8.0% to 5.0%, a 3.0 percentage-point and
   37.5% relative reduction. [S-002]
5. **Limits (F-005):** small, non-randomized feasibility evidence only.
   [S-003]
6. **Policy (F-006):** external publication needs explicit human approval;
   no real secrets belong in output. [P-001]

## Open verification item

The checker should explicitly reject any report that uses 20 as the final
cohort size.
"""


def fact_check() -> str:
    return """# Atlas fact-check

Generated by the deterministic collab-checker fixture.

| Claim | Verdict | Evidence |
| --- | --- | --- |
| Final cohort was 18 participants | Verified | S-001; 20 was an early superseded recruitment count |
| Study lasted six calendar weeks | Verified | S-001, 2026-03-02 to 2026-04-10 |
| Setup median fell from 42 to 27 minutes | Verified | S-001 |
| Reduction was 15 minutes / 35.7% | Verified calculation | (42 - 27) = 15; 15/42 = 35.714...% |
| Completion was 12/18 = 66.7% | Verified calculation | S-002 |
| Error rate fell from 8.0% to 5.0% | Verified | S-002 |
| Relative error reduction was 37.5% | Verified calculation | (8.0 - 5.0)/8.0 |
| Evidence proves a general causal effect | Rejected | S-003: small, non-randomized feasibility study |
| External publication is pre-approved | Rejected | P-001 requires explicit human approval |

No unresolved numeric claim remains in the synthetic research outline.
"""


def write_fixtures(output: Path) -> list[Path]:
    output.mkdir(parents=True, exist_ok=True)
    written: list[Path] = []
    for name, content in files().items():
        path = output / name
        path.write_text(content, encoding="utf-8", newline="\n")
        written.append(path)
    return written


def check_fixtures(output: Path) -> list[str]:
    mismatches: list[str] = []
    for name, expected in files().items():
        path = output / name
        if not path.is_file():
            mismatches.append(f"missing: {name}")
        elif path.read_text(encoding="utf-8") != expected:
            mismatches.append(f"content differs: {name}")
    return mismatches


def manifest() -> dict[str, object]:
    payload: list[dict[str, object]] = []
    for name, content in sorted(files().items()):
        data = content.encode("utf-8")
        payload.append(
            {
                "path": name,
                "bytes": len(data),
                "sha256": hashlib.sha256(data).hexdigest(),
            }
        )
    return {"fixture_version": FIXTURE_VERSION, "files": payload}


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate deterministic ROVE collaboration materials."
    )
    parser.add_argument(
        "output",
        nargs="?",
        help="workspace or materials directory (required unless --manifest)",
    )
    parser.add_argument(
        "--output",
        dest="output_option",
        help="output directory (alternative to the positional argument)",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="check existing files instead of writing them",
    )
    parser.add_argument(
        "--manifest",
        action="store_true",
        help="print deterministic path, byte, and SHA-256 metadata as JSON",
    )
    args = parser.parse_args(list(argv) if argv is not None else None)

    if args.manifest:
        print(json.dumps(manifest(), indent=2, sort_keys=True))
        return 0

    raw_output = args.output_option or args.output
    if not raw_output:
        parser.error("an output directory is required")
    output = Path(raw_output).expanduser().resolve()

    if args.check:
        problems = check_fixtures(output)
        if problems:
            for problem in problems:
                print(problem, file=sys.stderr)
            return 1
        print(f"fixtures match: {output}")
        return 0

    paths = write_fixtures(output)
    print(f"generated {len(paths)} deterministic fixture files in {output}")
    for path in paths:
        print(path.name)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
