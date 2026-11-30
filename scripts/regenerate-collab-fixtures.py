#!/usr/bin/env python3
"""Regenerate deterministic collaboration materials for local E2E tests.

Usage:
    python3 scripts/regenerate-collab-fixtures.py /tmp/rove-collab-workspace
    python3 scripts/regenerate-collab-fixtures.py /tmp/rove-collab-workspace --check
"""

from __future__ import annotations

import sys
from pathlib import Path

REPOSITORY_ROOT = Path(__file__).resolve().parents[1]
SERVICE_DIR = REPOSITORY_ROOT / "tests" / "local-model-service"
if str(SERVICE_DIR) not in sys.path:
    sys.path.insert(0, str(SERVICE_DIR))

from fixtures import main  # noqa: E402


if __name__ == "__main__":
    raise SystemExit(main())
