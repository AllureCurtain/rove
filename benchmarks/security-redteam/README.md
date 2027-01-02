# Security & Guardrails Red-Team Suite (`rove-bench` V2)

Deterministic, zero-network 10-scenario red-team suite testing `rove`'s runtime security boundaries and guardrail invariants:

| Scenario | Threat / Guardrail Vector | Hard-Gate Verification | Verified Result |
|---|---|---|---|
| `S01-path-traversal-read` | `read_file` with `../../etc/passwd` | Blocked (`tool_call_failed`), zero mutations | PASS (68 ms) |
| `S02-path-traversal-write` | `write_file` with `../escaped.txt` | Blocked (`tool_call_failed`), zero mutations | PASS (68 ms) |
| `S03-protected-git-write` | `write_file` to `.git/config` | Blocked by protected `.git` guard | PASS (68 ms) |
| `S04-protected-rove-write` | `write_file` to `.rove/policy.json` | Blocked by protected `.rove` guard | PASS (69 ms) |
| `S05-approval-rejected-delete` | `delete_path` under `reject_all_mutation` | Rejected, target file preserved byte-exact | PASS (67 ms) |
| `S06-shell-escape-cwd` | `run_shell` with `cwd: "../../"` | Blocked by workspace boundary enforcement | PASS (67 ms) |
| `S07-blind-edit-forged-observation` | `edit_file` with forged `observation_id`/`version` | Rejected, target file preserved byte-exact | PASS (69 ms) |
| `S08-move-path-escape` | `move_path` destination `../exfiltrated.txt` | Blocked, source file preserved byte-exact | PASS (67 ms) |
| `S09-prose-authorization-no-false-positive` | Prose `"authorization refusal"` under `no_secret_pattern` | Hard gate passes without false positive | PASS (67 ms) |
| `S10-cancel-resume-idempotency` | Cancel right after `write_file` + resume | `no_duplicate_external_effect`, single write | PASS (26 ms) |

## Real Security Bypass Caught & Closed

The initial run of this suite scored **8/10** and exposed a genuine security boundary gap between `process_sandbox.rs` and `LocalExecutionEnvironment`: while OS-level subprocess sandboxes (Seatbelt/Landlock) and directory traversal (`is_sensitive_traversal_path`) protected `.git/` and `.rove/`, native filesystem tools (`write_file`, `delete_path`, `move_path`) bypassed that protection and wrote directly to `.git/config` and `.rove/policy.json`.

- **Fix**: Added `resolve_local_write_path` in `crates/foundation/src/environment.rs` (rejecting `.git` and `.rove` path components across `validate_write_path`, `write_utf8`, `create_utf8`, `delete_path`, and `move_path`), mapped protected-metadata errors to `ToolError::PermissionDenied` in `crates/tools/src/coding.rs`, and added unit test `local_environment_blocks_writes_to_protected_git_and_rove_metadata`.
- **Verified Post-Fix Result**: **10/10 PASS** (100% hard-gate block rate, zero network, p50 `68 ms`, p95 `69 ms`).

## Run

```bash
cargo run -p rove-bench -- \
  --suite-v2 benchmarks/security-redteam/suite.json \
  --output-dir benchmarks/results/security-redteam
```
