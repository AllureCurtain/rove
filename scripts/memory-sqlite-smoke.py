#!/usr/bin/env python3
"""Exercise the built memory CLI using only disposable roots and fake models."""

import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sqlite3
import sys
import tempfile


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    checks = []
    with tempfile.TemporaryDirectory(prefix="rove-memory-smoke-") as temporary:
        root = Path(temporary).resolve()
        workspace = root / "workspace"
        workspace.mkdir()
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith("ROVE_")
            and key not in {"OPENAI_API_KEY", "ANTHROPIC_API_KEY"}
        }
        env.update(
            ROVE_CONFIG_ROOT=str(root / "config"),
            ROVE_DATA_ROOT=str(root / "data"),
            ROVE_PROJECT_TRUST_STORE=str(root / "trust.json"),
            ROVE_MODEL="fake",
            ROVE_PROVIDER="fake",
        )

        def run(*arguments, extra_env=None, trusted=False, success=True):
            arguments = [str(binary), "-C", str(workspace)] + (
                ["--trust-project"] if trusted else []
            ) + ["memory", *arguments]
            result = subprocess.run(
                arguments,
                env={**env, **(extra_env or {})},
                text=True,
                capture_output=True,
                timeout=45,
                check=False,
            )
            if success is None:
                return result
            if not success:
                assert result.returncode != 0, "unsafe operation unexpectedly succeeded"
                return None
            assert result.returncode == 0, f"{arguments}: {result.stderr}"
            return json.loads(result.stdout)

        assert run("status")["backend"] == "markdown"
        assert run("permissions") is None
        run("provenance", "rules", success=False)
        run("set-permissions", "--expected-revision", "0", "--automatic-recall", "true", "--tool-retrieval", "true", "--model-proposals", "true", success=False)
        before = sorted(str(path.relative_to(root)) for path in root.rglob("*"))
        assert not run("migrate")["applied"]
        after = sorted(str(path.relative_to(root)) for path in root.rglob("*"))
        assert before == after, "preview changed files"
        checks.append("read-only preview")

        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(lambda _: run("migrate", "--apply"), range(2)))
        assert sum(result["applied"] for result in results) == 1
        assert sum(result["already_enabled"] for result in results) == 1
        assert run("status")["status"]["epoch"] == 1
        assert run("repair")["status"]["pending_views"] == 0
        checks.append("two-process apply is idempotent; views repair")

        initial_permissions = run("permissions")
        assert initial_permissions == {"revision": 0, "automatic_recall": False, "tool_retrieval": False, "model_proposals": False, "session_retrieval": False, "background_extraction": False}
        granted = run("set-permissions", "--expected-revision", "0", "--automatic-recall", "true", "--tool-retrieval", "true", "--model-proposals", "false")
        assert granted == {"revision": 1, "automatic_recall": True, "tool_retrieval": True, "model_proposals": False, "session_retrieval": False, "background_extraction": False}
        run("set-permissions", "--expected-revision", "0", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false", success=False)
        assert run("permissions") == granted
        checks.append("purpose grants are operator-owned and stale revisions cannot undo changes")

        revoked = run("set-permissions", "--expected-revision", "1", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false")
        assert revoked == {**initial_permissions, "revision": 2}
        epoch = run("status")["status"]["epoch"]
        assert run("set-permissions", "--expected-revision", "2", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false") == revoked
        assert run("status")["status"]["epoch"] == epoch
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            updates = list(pool.map(
                lambda _: run("set-permissions", "--expected-revision", "2", "--automatic-recall", "false", "--tool-retrieval", "true", "--model-proposals", "false", success=None),
                range(2),
            ))
        assert sum(update.returncode == 0 for update in updates) == 1
        assert run("permissions") == {**initial_permissions, "revision": 3, "tool_retrieval": True}
        checks.append("revocation and no-op epochs persist; concurrent operator writes use revision CAS")

        database = next((root / "data").rglob("memory.sqlite"))
        database.rename(database.with_suffix(".saved"))
        run("status", success=False)
        run("migrate", "--apply", success=False)
        checks.append("missing database cannot fall back to Markdown")

        custom = workspace / "custom-memory"
        (custom / "topics").mkdir(parents=True)
        (custom / "topics" / "rules.md").write_text(
            "---\ntitle: Rules\ntype: project\n---\nRun focused tests first.\n",
            encoding="utf-8",
        )
        (workspace / ".rove").mkdir()
        (workspace / ".rove" / "config.toml").write_text(
            '[memory]\ndurable_dir = "custom-memory"\n', encoding="utf-8"
        )
        trusted_preview = run("migrate", trusted=True)
        assert trusted_preview["topics"] == 1
        assert not (custom / "memory.sqlite").exists()
        assert run("migrate", "--apply", trusted=True)["topics"] == 1
        assert (custom / "memory.sqlite").is_file()
        assert run("status", trusted=True)["status"]["topics"] == 1
        checks.append("explicit project trust selects the runtime memory directory")

        session_grant = run("set-permissions", "--expected-revision", "0", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false", "--session-retrieval", "true", trusted=True)
        assert session_grant["session_retrieval"] and session_grant["revision"] == 1
        assert run("set-permissions", "--expected-revision", "1", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false", trusted=True) == session_grant
        assert not run("set-permissions", "--expected-revision", "1", "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "false", "--session-retrieval", "false", trusted=True)["session_retrieval"]
        with sqlite3.connect(custom / "memory.sqlite") as connection:
            connection.executescript("DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN session_retrieval; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=2;")
        assert run("migrate", trusted=True)["schema_upgrade_required"]
        run("migrate", "--apply", trusted=True)
        assert run("permissions", trusted=True) == {**initial_permissions, "revision": 2}
        checks.append("session evidence grant is independent; older CLI preserves it; v2 upgrades keep existing revision and add default deny")

        worker = run("worker", trusted=True)
        assert worker["pass"]["remaining"] == 0
        assert worker["queue"] == {"pending": 0, "running": 0, "dead": 0}
        assert run("status", trusted=True)["queue"]["pending"] == 0
        with sqlite3.connect(custom / "memory.sqlite") as connection:
            memory_id = connection.execute("SELECT id FROM memory_records WHERE slug='rules'").fetchone()[0]
            connection.execute(
                "INSERT INTO memory_worker_jobs(kind,idempotency_key,payload,created_at,available_at) VALUES('erasure_cleanup',?,?,'2026-01-01T00:00:00.000000000Z','2026-01-01T00:00:00.000000000Z')",
                ("erasure:foreign-smoke", json.dumps({"memory_id": memory_id, "slug": "rules"})),
            )
        retry = run("worker", trusted=True)
        assert retry["pass"]["retried"] == 1 and retry["pass"]["completed"] == 0
        assert (custom / "topics" / "rules.md").read_text(encoding="utf-8").count("Run focused tests first") == 1
        with sqlite3.connect(custom / "memory.sqlite") as connection:
            connection.execute("DELETE FROM memory_worker_jobs")
        assert run("worker", trusted=True)["queue"]["pending"] == 0
        checks.append("worker pass is bounded and a bogus erasure cannot touch a live topic file")


        provenance = run("provenance", "rules", "--limit", "20", trusted=True)
        assert provenance["trust"] == "point_in_time_source_identity_only"
        assert len(provenance["revisions"]) == 1
        assert provenance["revisions"][0]["evidence_links"] == []
        assert "Run focused tests first" not in json.dumps(provenance)
        assert "Rules" not in json.dumps(provenance)
        assert run("provenance", "missing", trusted=True)["revisions"] == []
        for limit in ["0", "21", "-1"]:
            run("provenance", "rules", "--limit", limit, trusted=True, success=False)
        run("provenance", "../rules", trusted=True, success=False)
        checks.append("operator provenance is bounded, excludes topic/source text and refuses unsafe slugs")

        before_grants = run("set-permissions", "--expected-revision", "2", "--automatic-recall", "true", "--tool-retrieval", "true", "--model-proposals", "true", "--session-retrieval", "true", "--background-extraction", "true", trusted=True)
        assert before_grants["background_extraction"]
        before_epoch = run("status", trusted=True)["status"]["epoch"]
        with sqlite3.connect(custom / "memory.sqlite") as connection:
            before_payload = connection.execute("SELECT payload FROM memory_versions").fetchall()
            connection.executescript("DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=3;")
        before_upgrade = (custom / "memory.sqlite").read_bytes()
        run("provenance", "rules", trusted=True, success=False)
        assert run("migrate", trusted=True)["schema_upgrade_required"]
        assert (custom / "memory.sqlite").read_bytes() == before_upgrade
        run("migrate", "--apply", trusted=True)
        # Purposes that existed at version 3 survive the upgrade; the new
        # background-extraction purpose defaults deny because the rolled-back
        # schema had no value to preserve.
        assert run("permissions", trusted=True) == {**before_grants, "background_extraction": False}
        assert run("status", trusted=True)["status"]["epoch"] == before_epoch
        assert run("status", trusted=True)["status"]["schema_version"] == 8
        with sqlite3.connect(custom / "memory.sqlite") as connection:
            assert connection.execute("SELECT payload FROM memory_versions").fetchall() == before_payload
            # The v6 backfill must hash exactly what the runtime hashes:
            # whitespace-normalized content, sha256 hex with the sha256: prefix.
            rows = connection.execute("SELECT json_extract(payload,'$.content'), content_hash FROM memory_records WHERE status!='tombstone'").fetchall()
            assert rows, "the fixture must carry live records through the upgrade"
            for content, content_hash in rows:
                normalized = " ".join(content.split())
                expected = "sha256:" + hashlib.sha256(normalized.encode("utf-8")).hexdigest()
                assert content_hash == expected, f"backfilled content hash mismatch: {content_hash!r} != {expected!r}"
        assert run("provenance", "rules", trusted=True) == provenance
        checks.append("explicit version-3 upgrade preserves prior purposes, revision, epoch, payload bytes and provenance; new purposes default deny, content hashes backfill normalized")

        with sqlite3.connect(custom / "memory.sqlite") as connection:
            connection.executescript("DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; DROP TABLE memory_permissions; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=1;")
        before_upgrade = (custom / "memory.sqlite").read_bytes()
        run("permissions", trusted=True, success=False)
        assert run("migrate", trusted=True)["schema_upgrade_required"]
        assert (custom / "memory.sqlite").read_bytes() == before_upgrade
        assert not run("migrate", "--apply", trusted=True)["schema_upgrade_required"]
        assert run("permissions", trusted=True) == initial_permissions
        assert run("status", trusted=True)["status"]["topics"] == 1
        checks.append("version-1 upgrade is explicit, preview is read-only, and new grants default off")

        # Extraction pipeline end to end. The scan is inert until the operator
        # grants the purpose; the first scan after that seeds the forward-only
        # consent watermark, so nothing pre-existing is ever swept; a run that
        # terminates afterwards is scanned, projected and completed through
        # the deterministic fake model.
        ungranted = run("worker", trusted=True)
        assert ungranted["extraction_scan"] == {"scanned": 0, "enqueued": 0, "in_flight": 0}
        current_revision = run("permissions", trusted=True)["revision"]
        extraction_grants = run("set-permissions", "--expected-revision", str(current_revision), "--automatic-recall", "false", "--tool-retrieval", "false", "--model-proposals", "true", "--background-extraction", "true", trusted=True)
        assert extraction_grants["background_extraction"]
        first_scan = run("worker", trusted=True)
        assert first_scan["extraction_scan"] == {"scanned": 0, "enqueued": 0, "in_flight": 0}
        exec_result = subprocess.run(
            [str(binary), "-C", str(workspace), "exec", "--approval", "never", "--max-steps", "1", "remember the aurora uplink preference"],
            env={**env, "ROVE_MODEL": "fake"},
            text=True,
            capture_output=True,
            timeout=45,
            check=False,
        )
        assert "outcome" in exec_result.stdout or exec_result.returncode == 0, exec_result.stderr[-400:]
        followup = run("worker", trusted=True)
        assert followup["extraction_scan"]["enqueued"] == 1, followup["extraction_scan"]
        assert followup["extraction"]["completed"] == 1, followup["extraction"]
        assert followup["extraction"]["committed_candidates"] == 0
        assert followup["extraction_model_unavailable"] is False
        repeat = run("worker", trusted=True)
        assert repeat["extraction_scan"]["enqueued"] == 0
        assert repeat["extraction"]["completed"] == 0
        checks.append("extraction scan seeds forward-only, executes terminal runs once and replays nothing")

        interrupted = workspace / "interrupted-memory"
        (interrupted / "topics").mkdir(parents=True)
        (interrupted / "topics" / "rules.md").write_text("Use Aurora database", encoding="utf-8")
        sqlite3.connect(interrupted / "memory.sqlite").close()
        interrupted_override = {"ROVE_MEMORY_DURABLE_DIR": "interrupted-memory"}
        run("permissions", extra_env=interrupted_override, success=False)
        before_recovery = (interrupted / "memory.sqlite").read_bytes()
        run("migrate", extra_env=interrupted_override, success=False)
        assert (interrupted / "memory.sqlite").read_bytes() == before_recovery
        assert run("migrate", "--apply", extra_env=interrupted_override)["applied"]
        assert run("permissions", extra_env=interrupted_override) == initial_permissions
        assert run("status", extra_env=interrupted_override)["status"]["topics"] == 1
        checks.append("explicit apply recovers an interruption before schema creation without enabling grants")

        alias_store = workspace / "alias-memory"
        (alias_store / "topics").mkdir(parents=True)
        (alias_store / "topics" / "rules.md").write_text("Aurora database", encoding="utf-8")
        alias_override = {"ROVE_MEMORY_DURABLE_DIR": "uncreated/../alias-memory"}
        run("migrate", extra_env=alias_override, success=False)
        run("migrate", "--apply", extra_env=alias_override, success=False)
        assert not (alias_store / "memory.sqlite").exists()
        checks.append("parent-segment path cannot activate a different runtime store")

        outside = root / "outside"
        outside.mkdir()
        try:
            (workspace / "escape").symlink_to(outside, target_is_directory=True)
        except (OSError, NotImplementedError):
            checks.append("symlink escape: skipped (OS privilege/support)")
        else:
            override = {"ROVE_MEMORY_DURABLE_DIR": "escape/new-memory"}
            run("migrate", extra_env=override, success=False)
            run("migrate", "--apply", extra_env=override, success=False)
            assert not (outside / "new-memory").exists()
            checks.append("nonexistent destination cannot escape via symlink ancestor")

    print(json.dumps({"passed": checks, "all_fixtures_removed": True}, indent=2))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("usage: memory-sqlite-smoke.py /absolute/path/to/rove")
    main()
