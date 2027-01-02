# User guide

For people using Rove; no implementation details.

## Terminal (TUI)

Purpose: start a full-screen agent session in the current directory.

Steps:

1. Install: run `cargo install --path apps/cli` at the repo root to get the `rove` command.
2. Configure a model (once):

   ```powershell
   $env:OPENAI_API_KEY = "<your key>"
   rove provider add openai-main --provider openai --base-url https://api.openai.com/v1 --model gpt-4.1-mini --secret-env OPENAI_API_KEY
   rove provider test openai-main
   rove provider use openai-main
   ```

   Without `--secret-env`, a hidden input prompt appears and the key is stored in the system credential store. OpenAI-compatible gateways (e.g. SiliconFlow) also use `--provider openai`, just with a different `--base-url` and model.
3. `cd` into the directory you want to work in and run `rove`.
4. In the TUI:
   - `/model` switches the model, affecting only the next turn.
   - `Ctrl+R` selects a resumable session. Switching to another session loads its model selection, queued messages and selected run's saved transcript. A failed session switch keeps the current session; unavailable history has its own notice. Merely selecting a session does not execute its queue. An unsent composer draft stays available.
   - Restarting the TUI on a session continues delivery of a queued follow-up: a claim the previous turn already reserved is completed first, then the oldest still-queued message is claimed and run. An `needs_attention` queue is not auto-confirmed — it still needs the same explicit recovery as the Web Recover button.
   - `F2` opens saved history while idle. Left/Right browse earlier/later runs in the current session; Up/Down and PageUp/PageDown scroll; Esc returns to the conversation. Browsing does not change the run you will continue or reactivate old approvals. Missing, corrupt, incomplete or display-limited records are marked explicitly, and you can browse past an unreadable run. Large runs have a bounded display, and nested subagent details are currently omitted with a partial-history notice.
   - Sensitive operations prompt for approval; approve or reject in the dialog.

Notes:
- To try it without configuring a model, run `rove --model fake`. The offline selection never resolves real provider profiles or their credentials — deterministic local execution needs no keychain or network access, even when real profiles exist.
- Other modes: `rove repl` is line-by-line interaction, `rove exec "<task>"` is one-shot, `rove sessions` lists resumable sessions, and `rove acp` starts an ACP v1 JSON-RPC 2.0 server over stdio.
- Built-in agent tools include pure-Rust document extraction (`read_document` for `.docx`, `.xlsx`, `.ipynb`, and text formats), local image inspection (`view_image` for PNG/JPEG/WebP/GIF on image-capable models), multi-language structural outlines (`code_outline`), shell-free workspace diagnostics (`workspace_diagnostics` for Rust/TypeScript/Python), shell-free Git inspection and writes (`git_status`, `git_diff`, `git_log`, `git_stage`, `git_commit`, `git_branch`), policy-gated web fetch/search (`web_fetch` with optional safe redirects and HTML text extraction, `web_search`), built-in subagent roles (`task` with `agent` set to `explorer`, `architect`, `coder`, or `verifier`), and operator-configured external ACP delegation (`delegate_external_acp`, disabled by default).

## Editor integration (ACP / Zed)

Run Rove inside Zed or any ACP v1 client over newline-delimited JSON-RPC 2.0 on `stdio`:

```json
{
  "agent_servers": {
    "Rove": {
      "command": "rove",
      "args": ["acp"]
    }
  }
}
```

Pass `--model fake` after `rove` (before `acp`) for offline deterministic sessions without a provider key. Logs are written to `stderr`; `stdout` carries redacted protocol frames only. Destructive tool calls and plan approvals request permission through the editor's `session/request_permission` flow. Client-supplied `mcpServers` are ignored; MCP catalogs remain governed by Project Trust.

Outbound `delegate_external_acp` delegation is disabled by default and can be enabled only through operator process environment variables (`ROVE_EXTERNAL_ACP_ENABLED=true` and `ROVE_EXTERNAL_ACP_AGENTS`), never by project configuration files.

## Scripted execution

Use `rove exec --json --model fake "hello"` for a keyless machine-readable run. Standard output contains one redacted canonical event per line; diagnostics go to standard error. A completion event is emitted only after recovery state and the final report are saved. An interrupted event stream is not proof of success: always check the process exit code.

Exit codes are `0` for a final result, `1` for execution/provider/persistence/output failure, `2` for invalid command-line arguments, `3` for step or token limits, `124` for the time limit, and `130`/`143` for interrupt/termination signals. Tool failures the agent successfully handles do not independently fail an otherwise successful run.

## Browser (Web)

Purpose: a graphical interface for managing workspaces, sessions, and settings.

Steps:

The local API now requires sign-in by default. Startup prints the location of a private `api-token` file beside `product.sqlite` in your data root. Open that file locally and paste its contents into **Connect to local Rove**. The token is cleared from the input immediately after submitting and is never saved in browser storage. Sign-in survives refresh for up to 12 hours; a server restart requires sign-in again. Each new tab signs in independently. Use **Settings → General → Browser session → Sign out** to revoke that tab's session and streams. If browser sessionStorage is blocked, sign-in lasts only until the page reloads.

If startup rejects a token file, check its ownership, permissions and links. On macOS, data directories with inherited extended ACLs are rejected; use a private data directory. To rotate a generated token, stop the API, remove only its `api-token` file, and restart; update any script clients. Desktop continues to authenticate automatically through its native host.

1. On macOS/Linux, run `bash scripts/serve.sh`; on Windows, run `powershell -ExecutionPolicy Bypass -File scripts/serve.ps1` at the repo root — one command that builds the console and starts `rove-api`, which serves it at <http://127.0.0.1:8787>. Configure a real model in Settings → Providers. To keep provider environment overrides at startup, export them and add `--provider` (POSIX) or `-Provider` (Windows). The POSIX launcher accepts `--workspace /absolute/path` for an existing project and does not execute a repository `.env` file. (The two-process dev variant is `scripts/dev.ps1` + <http://localhost:3000>.)
2. Write a task or pick a suggestion on Home. Select a workspace in the heading or enter its path. The first selection carries your text and pasted snippets into that project. Switching projects restores their separate drafts for the life of this page. Choose a recent session to continue it, or use **Start task** to create a session and send the draft once. If the first send fails, retry in the session that opened. When delivery is uncertain, check the conversation and queue first. Rove checks for a server record before offering a manual retry. The onboarding checklist tracks workspace, provider and first prompt. The offline demo is labelled separately.
3. In Settings → Providers, create a profile and activate it. When the page is served by the local `rove-api` (the default), you can paste the provider key directly — use **Verify and save** to send it once to the local API, verify it, and store it in the system credential store. While a new key is entered, connection tests and model listing wait until it is saved; they otherwise use the saved credential or configured environment variable. An invalid address or model is explained beside the form. Editing a saved profile with an empty credential field preserves its stored key; changing authentication style requires a new key or an explicit environment variable. The default selection applies to new sessions; use the model menu beside the composer to change an existing session. Otherwise (e.g. the page is opened through a remote address), fill in the env var name holding the key instead. Without a provider the composer still takes drafts, but sending stays disabled until one is configured. If the active workspace has not granted provider credentials yet, a prompt appears on the same panel; the conversation prompt follows that session's model even if the default for new sessions differs — click Authorize there once per workspace, or messages sent with the provider will fail to start.
4. In a session, **Enter** sends and **Shift+Enter** inserts a newline. You can change the send key in Settings → Keyboard. During a run, **Queue** adds a follow-up for a later turn. Use **Run next** to move it to the front, or **Interject** (Alt+Enter) to ask the current turn to take it. The queue shows whether the request is still waiting or has been applied. Use **Remove from queue** to withdraw a message. If editing removes the original and the replacement fails, review the retained draft and retry.

   **Stop** stays beside the live status while you type, review a plan, decide on a tool or answer a question. It stays disabled until the request settles. Received partial output stays in the conversation. If the turn produced no work, a confirmed cancellation can restore the original prompt, including pasted snippets when the send snapshot is available. With a newer draft, use **View original prompt** to inspect it or insert it before your draft. An explicit send during a transcript refresh waits for the read to finish. Editing the draft or switching sessions cancels the deferred send.

   When Rove needs your input, one decision appears in place of the composer. Use the pending selector for multiple requests or **Go to decision** in the details panel. The normal draft returns when the requests clear. Each tool request starts at **Once**, and you can attach an optional reason when declining a tool call so the agent adjusts its next step. Prefix a prompt with `/plan` (or let the agent request Plan Mode) to draft a plan without modifying workspace files. For plans, choose one of the offered policies for this turn (check **Also use this policy by default** to save it after approval; if saving fails, **Retry** repeats only the preference write) and optionally add feedback or per-step comments: **Approve** exits Plan Mode and continues with your notes, **Revise with feedback** keeps Plan Mode active so the agent updates the draft, and **End discussion** finishes the turn while retaining the draft. Questions support a typed answer or a choice with **Other**.

   When a run has a plan, a todo dock sits above the composer showing done/total progress and the current step — click it to unfold the full step list. A minimap rail beside the transcript places one marker per turn at the turn's own position with a band showing the visible slice; click a marker or use arrow keys to jump — hovering the rail magnifies markers near the cursor and pops a card naming the nearest turn. The context ring beside the composer opens a small popover with the token breakdown (input, output, cached, window fill), a segmented bar of how the prompt was composed (system & instructions / conversation / this turn, in measured bytes, with the unfilled reserve when the model reports a window), a per-category drill-in, and a used/remaining toggle. Its Context tools action opens the run panel, where manual compaction is available while idle. Before usage has been reported, a Context tools icon opens that same panel directly. The composer toolbar adapts to the composer's own width rather than the window's, so narrowing the conversation column (a wider rail, an open work panel, or a slimmer reading width) hides the send-key hint first, then the ring's number, then the model name — the icons and the popovers behind them stay reachable at any width. If the server could not start queued messages (the session shows "needs attention"), a Recover session button appears above the queue and confirms them all at once. Reasoning-capable providers (DeepSeek, OpenAI reasoning models) stream their chain-of-thought into a collapsible "thinking" block above the answer when the session's reasoning level is set (Settings → session model); the reply itself never contains the reasoning. With **Follow-up suggestions** enabled in Settings → General, each finished turn also asks the model for up to three next prompts shown as bubbles above the composer — clicking one fills the draft only, and each prediction is a small provider call that spends tokens, so it is off by default. You can also mark a spot in the conversation: selecting text inside a message offers an **Annotate** button, which opens a small note field and saves it as a quote annotation pinned to that message. Annotated messages gain a marker in the action row below them — open it to re-read the quote and your note, delete it, or choose **Send as question**, which fills the composer with the quoted lines plus your note (it never sends on its own — review and send like any other message); an annotation whose drafted question you actually sent shows a "Sent as a question" tag.
5. The left rail lists sessions grouped by recency (today, yesterday, this week, older, archived) and workspaces as collapsible project groups. A session row's menu offers rename, pin, tags, archive/restore, branch, copy link, and a two-click delete; Ctrl/Cmd-click or Shift-click selects several sessions for batch archive or delete. Pinned sessions get their own shelf at the top, project rows can be dragged to reorder, and hovering a row opens a card with the session's status and settings. The rail resizes from its right edge (240–520 px, arrows work on the focused divider) and collapses with the header button. Sessions carry durable **tags**: the row menu's Tags item opens a chip editor — each chip removes its tag and the input adds one (lowercase, up to 64 bytes, at most 32 per session) — and a chip strip under the rail's search box filters every zone to sessions carrying the selected tag. The **Manage sessions** overlay (rail toolbar's table button, or "Manage sessions" in the command palette) lists all sessions in one table with a title search, the same tag chips, checkboxes, and bulk archive/restore/delete plus add-tag; writes go through `GET|PUT /product/sessions/{id}/tags`, where PUT replaces the whole set atomically.
6. The work panel on the right stays closed until you open it — use the floating button at the top-right corner of the conversation (or `Ctrl+.`); it remembers whether it was open. The panel is a tab strip: it opens on the changes (evidence) view, `+` opens a launcher for run status, pending approvals, files, changes, review and subagent panes, and every opened file gets its own tab. Tabs close from their × button, middle-click, or Delete/Backspace, reorder by dragging or Alt+←/→, and arrow keys move the selection. The strip's width and order are remembered per session. The maximize button gives the panel the whole area beside the left rail; on narrow screens it becomes a modal drawer. The files tab browses directories with breadcrumbs, and the file viewer syntax-highlights, renders Markdown, caps at ~5,000 lines, and can reveal the file in the OS. CSV, TSV, and tabular JSON files (arrays of objects, including common wrapper envelopes like `data`, `items`, `results`, `rows`, or `records`) open in a bounded interactive table preview with global search, per-column substring filtering, numeric/natural column sorting, 50-row pagination, and a toggle back to the raw source; line-targeted file links, non-tabular JSON configurations (and truncated non-array JSON), and truncated previews with an explicit truncation banner preserve safe source fallback instead of presenting partial rows as complete. Mermaid (`.mmd`, `.mermaid`) and SVG (`.svg`) files render inside a sandboxed, no-script preview stage with zoom controls (`+`/`-`/`0`) and a source toggle, falling back to source view for line-targeted links or truncated files. A row's ⋯ menu (or a right-click on the row) offers Open, Download, Rename, Copy path, Reveal in file manager (Desktop only) and Delete, and the toolbar adds New file / New folder, a show-hidden toggle, and an exclude-glob filter that hides matching rows in place. Create, rename and delete go through `POST /product/workspaces/{id}/files/ops` on the server — the same authorized write boundary a tool write uses, not a raw filesystem call — so paths outside the workspace, symlinked components, and secret/sensitive names (`.env`, `.git`, `.rove`, key/cert files) are refused, and the applied fact is recorded on the product event journal. Delete is a two-click armed item and removing a folder removes its contents. Expanded tool cards show the call's input arguments verbatim after its outputs; a path like `src/main.rs:12` in the header summary, the input payload, or a result list is a link that opens that file (at the line, when the reference carries one) as a work-panel tab, and a URL opens externally. A call that wrote or edited files collapses to a change card — A/M/D mark, the path, and +/− counts — that expands to the diff hunks and opens that file's tab from its path. The card's rollback action calls `POST /product/sessions/{id}/mutations/revert` on the server: a create is undone only when its exact recorded bytes still match, and an edit in a repository workspace is reversed only when both the current file and reconstructed original match their recorded byte identities. A running session, changed file, symlink, incomplete patch or older record without byte identities is refused. Close external editors or other tasks writing that file before rollback; the session lock does not coordinate unrelated processes. A session's row menu also offers evidence export (JSON, HTML, Markdown). Loading older history keeps the current reading position while rows settle; a new scroll or navigation gesture takes control immediately. Clicking Jump to latest resumes following even immediately after scrolling upward. Per-turn usage, context estimates, and compaction/pruning facts live on the run tab's evidence block — the conversation itself stays prose. An HTML file's preview button opens an embedded `preview` tab right in the panel — the page runs on an isolated loopback origin (it cannot read product credentials) and can be reloaded or popped out to a real browser tab. Only workspace previews work this way; third-party sites that send `X-Frame-Options` cannot be framed.

When a turn ends with an automatic execution summary, the conversation shows its recorded outcome with expandable **Execution details**. Successful results start collapsed; incomplete, failed or uncertain results show their details immediately. The label describes the recorded execution outcome, not an independent verification of correctness. Model answers stay unchanged, and the message copy action includes the original complete summary.

Choose **Needs attention** or **Running** in the sidebar to narrow the session and project lists. Pinned sessions stay at the top. When you search, matching pins appear in the results alongside other sessions. Searching or filtering removes hidden sessions from the batch selection. Choose **All tasks** to clear the status filter.

Use **View turn changes** below a finished turn to review the file changes recorded by that turn. Select a file path to open its workspace preview. The recorded diffs are read-only, and the latest turn's original tool card remains the entry point for a verified file revert.

Note: a pasted key crosses the browser exactly once — into the loopback onboarding endpoint — and lands in the OS credential store; it is never persisted in app state, shown again, or written to session records. Refreshing the page restores the conversation, and incomplete recovery is stated explicitly. Settings → General also offers a skin selector (graphite or warm). Settings → Usage shows a cross-session dashboard — token trend, per-model totals, cost, and a 30-day heatmap — over a 7/30/90-day window; cost reports `unpriced` rather than estimating when no trusted rate exists.

### Isolated Git sessions

1. Open a Git repository in the sidebar, choose **New isolated-worktree session**, and enter an existing local target branch. ROVE checks out that branch's current commit into a private worktree. Uncommitted source edits stay in the original directory. With trusted project instructions, ROVE can copy missing `.rove/skills` resources that Git ignores in both checkouts. Project permissions follow matching trusted configuration in the checkout.
2. Ask the Agent to work in the session or edit the displayed worktree path yourself. Select **Review worktree changes** above the conversation to open the changes panel. Add optional local checks and create a preview. The preview includes new files and lists overlapping edits in the original checkout. If the diff or file list is truncated, inspect the full changes in the worktree before approving.
3. If the target moved, synchronize it into the isolated worktree. Resolve conflicts there, stage binary or deletion resolutions explicitly with Git, then synchronize again. Create a fresh preview after edits or synchronization. For a batch, run the plan validation again if its evidence is stale.
4. Inspect the files and check results, then confirm the final merge into the named local branch. Each worktree needs its own confirmation, including worktrees using automatic tool approval. ROVE preserves unrelated staged, unstaged and untracked changes. If another worktree has the target checked out, release that branch there before merging.
5. Choose **Clean up delivered worktree** to remove its checkout and private branch. **Discard undelivered worktree** requires acknowledgement that unmerged work will be lost. Reopen the session to read its transcript, saved preview and validation evidence. After an interruption, use the recovery action shown for the pending operation.

Local delivery uses the installed Git executable, local branch history and built-in Git drivers. Repositories with custom local clean, smudge or merge drivers require a separate workflow. Keep personal files outside managed checkouts, including ignored files that Git can remove during cleanup.

### Multi-repository batches

In **Settings → Local delivery**, create a plan with a task, optional Skills, repositories and target branches. Use `{{name}}` in the task, artifact rules or checks and define `name` in each repository's parameter JSON. Set expected paths, required text, whether the file must change from its starting content and any local commands. A declared artifact must be a regular file whose bytes are present in the reviewed Git tree. Ignored output and symbolic links fail this check. Commands use the session's shell policy, timeout and write permissions. Unattended commands that require a prompt or an interactive hook need review.

Start a batch with up to 64 repositories and a concurrency limit of 1–16. Assign the initial group to **Pilot** and the rest to **Rollout**. Choose manual release or automatic release when launching. With no pilots, rollout starts immediately under either policy. Otherwise, each rollout dispatch requires release and a current passing result for every pilot, including successful checks with no changes. A failed pilot recheck holds pending rollout items until the pilot passes again. Approve each repository's final merge separately.

Pause stops new dispatches. Stop cancels a selected item. Retry opens a new session on the same isolated files and preserves the earlier attempt. After a successful Agent run, revalidate to check corrected files without rerunning the task. Use **Compare batches**, **Export JSON** or **Export HTML** to review changes across attempts and repositories.

## Desktop app (Windows)

Purpose: a local app with no terminal required.

Steps:

1. Install the MSI or NSIS package (packaging in docs/development.md).
2. In Settings → Providers, enter your key: the input is masked and the key goes to the Windows Credential Manager.

Note: installers are not yet signed, and the installed end-to-end flow has not been formally verified.

## Desktop source build (macOS)

A local Apple Silicon `.app` can be built from `apps/desktop` with `pnpm dlx @tauri-apps/cli@2 build --bundles app --ci`. The result is `target/release/bundle/macos/Rove.app` (or the configured Cargo target directory). Folder selection, offline tasks and session continuation after restart have been checked locally. Signed distribution and clean-machine installation remain unverified. In Settings → Providers, macOS/Linux use the shared **Verify and save** password form. The input clears at submission and the local host saves the verified key in the OS credential store; when verification fails the key stays in the field so the endpoint or model can be corrected before retrying. Windows retains its native credential window. Linux needs an available OS keyring service.

## Closing Desktop

By default, closing the Desktop window hides it to the system tray: the app, its embedded API, and any running task keep working, and the tray menu's **Show Rove** brings the window back. Settings → General → **Closing the window** switches the behavior to **Quit**, which exits the app on window close; the choice is stored in the host config and survives restarts. The tray menu's **Quit Rove** and the application-menu Quit always exit regardless of this setting.

A real quit — the setting above set to **Quit**, the tray Quit item, or the application-menu Quit — cancels active tasks and waits up to five seconds for the local API to save their terminal state. Repeated quit requests share that wait. Unapproved tool calls remain unexecuted. On reopening, cancelled tasks stay cancelled; a forced termination or shutdown timeout may instead leave interrupted work that requires explicit recovery.

While the window is in the tray or simply unfocused, the OS shows a native notification when a turn finishes, needs attention, or parks on an approval (a tool call, a plan, or a mid-run question). No banner appears while you are already looking at the console, and the text is a fixed wording — model output, file paths, and secrets never reach a notification. The OS may ask for notification permission the first time; denying it only silences the banners, the app works the same.

If another Rove window or API host already uses the same data directory, a second start is refused. Return to the running app, or close it before reopening. Changing the API port does not permit sharing an active data directory. A process crash releases ownership automatically; do not delete `.rove-api.lock` to clear it. Separate data roots can run independently.

## Native GPUI preview

Use the [source launch command](development.md#gpui-native-conversation-client) to try the Chinese-language client with the offline Fake model. Quit Desktop from its menu first, or give the preview a separate `ROVE_DESKTOP_ROOT`. Closing the preview window shuts down its embedded server. Drafts survive switching sessions in the same window and expire on exit.

Open a folder with **Cmd/Ctrl+O**, create a session with **Cmd/Ctrl+N** and search session titles with **Cmd/Ctrl+K**. Use **添加附件** to choose a file. Press **Enter** to send or **Shift+Enter** to add a line. Review the plan or tool arguments before approving. You can also reject, answer a question or stop the current run. **Cmd/Ctrl+R** refreshes the session and **Cmd/Ctrl+B** toggles the sidebar. Use the packaged Desktop app for file browsing, diffs, Canvas, settings and manual recovery.

## Trusting a project

Purpose: allow project config, `.env`, MCP servers, hooks, and agent definitions to take effect.

Steps:

1. By default, none of these take effect.
2. Run `rove trust` in the terminal, or open Project trust in the Web workspace settings. Check the displayed workspace name and path. A new project starts with every capability unchecked. Review the selected grants and any changed capabilities, then choose **Grant selected**. Use **Revoke** to withdraw the grant.

The grant binds to the exact directory and the configuration for each capability. Switching a session’s model, reasoning or budget within an already authorized provider profile preserves its credential grant. Updating that profile’s default model or saved model list also preserves the grant. Changing its endpoint, authentication, headers, protocol options or profile identity requires authorization again. Direct edits to workspace `.rove/config.toml` continue to follow project-configuration trust.

## Running without a planner

For a direct model/tool loop, select an authorized workspace Agent whose `agents/direct/agent.toml` contains:

```toml
schema_version = 1
id = "direct"
definition_version = "1.0.0"
display_name = "Direct"

[execution_defaults]
strategy = "react"
```

After reviewing the package, grant its instruction capability with `rove trust grant --capability workspace_instructions`, then run `rove exec --agent workspace:direct --model fake "hello"`. The same selector works in the TUI and REPL. New runs default to React across CLI, API, Web, Desktop, and GPUI when no strategy is specified (including `builtin:legacy` and first-party Agent packages without `execution_defaults.strategy`). Packages requesting tools must also declare their capabilities; strategy selection does not grant tool permissions. Set `[runtime.execution].strategy = "plan_react"` in configuration or `strategy = "plan_react"` in an Agent manifest to opt into the legacy planned execution loop. The package is pinned for the run, so editing it changes subsequent runs and requires renewed workspace instruction trust.

React skips planner calls. A simple answer without tools takes one model request in the deterministic test; tools, retries or compaction can require more. The one-step `plan_react` fixture takes two requests (plan and answer); finalizer behavior depends on policy and evidence. Execution resumes retain their saved strategy even when the default for new work has changed.

## Execution budgets

Purpose: bound how much work a run and each plan step may do.

A PlanReact run defaults to 20 planned step attempts (`max_steps`). Each step defaults to 48 model turns (`max_model_turns_per_step`). A React run defaults to 80 model turns (`max_model_turns`). Set `execution_defaults.max_model_turns` in an Agent definition to request a separate turn limit within the operator's cap.

Override: the user config (`~/.rove/config.toml` by default) may set any `[runtime.execution]` field, and once the `project_configuration` trust capability is granted a workspace `.rove/config.toml` may do the same — `max_plan_steps`, `max_step_attempts`, `max_model_turns`, `max_model_turns_per_step`, `max_tool_calls`, `max_tool_calls_per_step`, `max_plan_revisions`, `max_model_repairs`, `max_finalization_turns`, `max_wall_time_ms`, `max_total_tokens`, `max_cost_microunits`. The numeric fields also accept `ROVE_EXECUTION_*` environment variables (`ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP`, `ROVE_EXECUTION_MAX_MODEL_TURNS`, `ROVE_EXECUTION_MAX_TOOL_CALLS`, `ROVE_EXECUTION_MAX_TOOL_CALLS_PER_STEP`, `ROVE_EXECUTION_MAX_STEP_ATTEMPTS`, `ROVE_EXECUTION_MAX_PLAN_STEPS`, `ROVE_EXECUTION_MAX_PLAN_REVISIONS`, `ROVE_EXECUTION_MAX_MODEL_REPAIRS`, `ROVE_EXECUTION_MAX_FINALIZATION_TURNS`, `ROVE_EXECUTION_MAX_WALL_TIME_MS`, `ROVE_EXECUTION_MAX_TOTAL_TOKENS`, `ROVE_EXECUTION_MAX_COST_MICROUNITS`); `evaluator_mode`, `finalizer_policy`, and `strategy` (`"react"` default, `"plan_react"` opt-in) remain config-file-only. Precedence is user config < project config < env.

```toml
[runtime.execution]
max_model_turns_per_step = 24
```

Zero is rejected at load. When a global model-turn limit is lower than the implicit per-step default, the runtime lowers that default to match. An explicitly configured per-step ceiling must fit the global limit.

The wall-time limit applies during model streaming, retry delays and tool execution, including inline tasks. Explicitly resuming an interrupted execution continues its cumulative time and counters. A new task in the same conversation starts with a fresh budget.

`max_tool_calls` includes the parent’s `task` calls, each inline child’s tool calls, and matching command hooks. Planned steps share `max_tool_calls_per_step` with their inline children. The runtime reserves the complete batch before dispatch; an unaffordable batch executes no tools. Reservations are retained on cancellation, failed hooks and same-run recovery, so budget usage can exceed the number of tools that actually ran. A completed child does not replenish the parent’s allowance.

The context window ceiling follows the same layering: `context_hard_limit_tokens` (default 128_000) refuses a prompt that outgrows the window, `context_soft_limit_tokens` (default 96_000) triggers automatic compaction, and `context_reserved_tokens` (default 16_000) keeps headroom for the answer. Set `ROVE_CONTEXT_HARD_LIMIT_TOKENS`, `ROVE_CONTEXT_SOFT_LIMIT_TOKENS` and `ROVE_CONTEXT_RESERVED_TOKENS` — or the matching `[runtime]` keys — for models with smaller windows; `reserved` and `soft` must both stay below `hard`.

## Reviewing changes (Review)

Purpose: have the agent review current changes read-only, without modifying any files.

Steps: run `rove review` in the terminal (optionally with `--base <rev>` or `--commit <sha>`). The Web session's review pane lists finished reviews.

## Scheduled tasks

Purpose: enqueue a prompt into a session on a schedule — a one-shot reminder, a recurring check, or a cron-style job — without keeping the console open.

Steps: open **Settings → Scheduled tasks**. Create a task with the prompt to send, the session to send it to, a schedule (`once`, `every N minutes`, `daily`, `weekly`, or a custom five-field cron expression), and whether to notify on completion. The list shows each task's schedule, next fire, and enabled switch; use **Run now** to fire immediately, the history drill-down for past runs, or **Delete** to remove it.

At fire time the task's prompt lands in the session exactly like a queued follow-up message: if the session is idle it starts on its own; if a turn is running it waits in the successor queue; if the session needs attention it enqueues through the existing recovery path. Times are stored in UTC and shown in your local time. The API serves `GET`/`POST`/`PATCH`/`DELETE` `/product/scheduled-tasks` plus `GET …/runs` and `POST …/run-now`.

## Where data lives

- Run records, memory, and session data live in the user data directory: `%LOCALAPPDATA%\rove` on Windows; `rove state paths` shows the resolved locations.

In the experimental memory branch, assistant `save_memory` proposals appear as **待确认 / Candidate** in **Settings → Memory** for the selected workspace. Open and inspect the content, then choose **确认这条记忆 / Confirm this memory** to include it in automatic recall. Saving an edit or creating a topic in Settings also records user confirmation. Failed confirmation leaves the proposal pending; refresh before retrying a stale revision. Candidate/disputed entries remain available to explicit `memory_search` and `read_memory` inspection with state metadata. Legacy topics keep their previous behavior.

The stacked experimental SQLite stage adds `rove memory status`, `rove memory migrate` (preview), `rove memory migrate --apply`, and `rove memory repair`. Conversion is explicit; existing workspaces keep file storage until converted. Stop other rove processes and preserve an offline backup first. Converted workspaces search all stored topics with FTS5/BM25 and keep revision history; Markdown becomes a derived view, so edit topics in Settings instead of editing those files. A damaged view can be repaired; a missing or damaged authority database produces an error instead of falling back to older content. See `docs/development.md` for migration/recovery limits.

Converted SQLite workspaces add **Settings → Memory → Memory purpose permissions**. The five switches independently control automatic recall into future prompts, model-initiated memory search/read, model-proposed candidates, current-session evidence search/read, and background extraction. The evidence tools only quote bounded, redacted user/assistant text from the active session; other sessions and fork parents are excluded. All are off after conversion until an operator enables them. People can still manage topics in Settings while model use is disabled. Existing Markdown workspaces are marked unmanaged and keep their previous behavior until converted; upgrading a version-1 SQLite database requires another explicit `memory migrate --apply` and resets these new purposes to off. Upgrading a version-2 SQLite store to version 3 preserves existing grants and adds the session-evidence purpose off. Revocation stops subsequent controlled operations immediately, and in the active-context stage it also redacts memory content already quoted inside an in-flight conversation before the next model turn. Version-4 provenance requires an explicit `memory migrate --apply` from version 3 and preserves every existing grant. With both session evidence and proposals enabled, the agent may attach exact source-window metadata to a candidate; sources do not confirm a claim. Inspect up to 20 revision links with `rove -C /path/to/workspace memory provenance <topic> --limit 20`, which returns metadata only. Editing a topic body clears its latest links; unchanged-body confirmation preserves them. Deletion removes all of that topic's revision links and prevents fresh writes from attaching any fragment of those same source messages. Existing sibling memories, independent session traces and unlinked paraphrases remain outside this exclusion.

With **background extraction** enabled (version 6), the memory worker scans sessions that end *after* the grant and asks the workspace's configured model to propose memory candidates from bounded, redacted transcripts — at real provider cost. History that already exists when the switch turns on is never scanned. Candidates always land as **待确认 / Candidate** and need human confirmation; their evidence fragments are checked verbatim against the redacted transcript, and duplicates of existing memories are refused automatically. The same scan also distills **procedure candidates** — reusable methods the session demonstrates — at no extra provider cost: one model call produces both. Procedures follow a stricter bar than facts: a method seen in a single session is only an *observation*, and it ripens into a confirmable candidate only when independent sessions corroborate the same procedure under the same name. Inspect them with `rove memory procedures`, review one verbatim — body, evidence, corroboration count — with `rove memory procedure-show <slug>`, and publish it with `rove memory procedure-promote <slug>`: promotion writes the procedure document into the workspace's `procedures/` directory where it becomes trusted workspace content under Git (it activates for agents that index that root in their procedure policy), or dismiss it with `rove memory procedure-retire <slug>` — retirement works on any row, promoted included, and removes the published file only when it is still the byte-identical machine distillation: a file you have edited since is your own and stays. Deleting a memory whose text a candidate carries retires the candidate automatically. Turning the switch off — or turning off model-proposed candidates — cancels extraction work that has not committed yet, and turning it back on restarts consent from that moment: sessions finished while the switch was off are never scanned.

Deleting clears the topic body and leaves a tombstone, so new reads/searches and rebuilds exclude it. Its slug cannot be silently recreated. In converted SQLite stores, deletion also clears prior revision payloads and FTS entries, excludes those exact normalized bodies and invocation references from new writes under another slug, redacts verbatim copies of the deleted text inside session notes — a convergent scan that runs inside the API host, once per TUI launch, or via `rove memory worker`; paraphrases, re-cased copies, short quotes, and memories shorter than about 64 bytes are out of scope by design — and marks unconfirmed candidate memories whose content exactly echoes the deleted body as disputed with an explanatory note — confirmed memories are never cascaded. Memories can carry a valid-time window and a supersedes link: editing or confirming a memory in Settings can set when a fact starts/stops being true (RFC3339 timestamps) and which older memory it replaces; expired and superseded memories drop out of automatic recall and search but remain readable, and deleting a replacement never revives what it replaced. These temporal behaviors require the SQLite store; legacy Markdown storage records the fields but does not enforce them. In the active-context stage, deletion — and revoking a memory purpose — also reaches conversations already in flight: before the next model turn, the recalled memory section is rewritten or removed, memory content quoted in earlier tool results is replaced with a redaction placeholder, and the model is told the content is withdrawn. This enforcement is a prompt-time projection: recorded conversation history and traces are never rewritten, and the same projection redacts verbatim copies of the deleted text out of the compaction and session summaries before they are injected — on every channel, including resumed sessions and manual compaction — while the stored summaries themselves are never mutated, so crash recovery re-derives the same redactions. Re-writing or confirming a memory that overlaps the deleted text lifts the redaction of the re-attested spans; the deleted memory's own unique copies stay redacted. Copies quoted in the assistant's own earlier prose are covered by the withdrawal notice rather than redaction, and content already sent to the provider in earlier turns cannot be retracted. See `docs/memory-subsystem.md` for the complete boundary.

Scope is enforced, not just labeled. A memory scoped **Session** belongs to the exact session that wrote it — the runtime stamps the binding, the model cannot choose it — and no other session, fork, or future conversation in the same workspace can recall or read it. A memory scoped **Agent** is visible only to runs of the same agent role. Resuming a session keeps its memory; forking does not inherit it. A scoped memory whose binding is missing (possible only in data written before enforcement) is invisible to every session until the operator fills the binding in Settings — the detail view marks it **unbound**. **Global** memory lives in one user-level store shared across all of your workspaces: global facts recall in every workspace after workspace-local facts, and the user store's own permission switches retract global memory everywhere at once. Moving a memory between global and workspace scopes means deleting and recreating it — scope moves across the store boundary are not edits, and the API refuses them as such. The two stores are independent facts: deleting a workspace memory never touches a same-named global memory, and once only the global copy remains, reads and deletes target it — deleting something from a workspace means gone from this workspace, never a claim about your global facts. Deleting a global memory redacts its verbatim copies in workspace session notes across every workspace the API host serves; if you only ever use the CLI or desktop app without the API host, the scan covers the current workspace at launch or when you run `rove memory worker --user`. The CLI memory commands accept `--user` to inspect and maintain the user-level store. See `docs/memory-subsystem.md` for the complete boundary.

- Data from older versions that sat in the project's `.rove/` can be preview-migrated with `rove state migrate`, then applied with `--apply`.

If a run cannot save its recovery state or report, the terminal reports failure and the browser marks it for attention. An ended event connection alone does not mean the run succeeded. Missing or stale final records appear as partial history; inspect the remaining evidence before retrying an operation that may already have changed files. Known credentials are removed from saved recovery state as well as exports. Agent instructions containing a registered credential must be corrected before a run can start.

## Current limitations

- Local single user only: no accounts, cloud sync, or billing.
- Shell tools require the configured approval and start with a small environment allowlist. macOS/Linux enable workspace write isolation by default; Linux requires bubblewrap. Read access and networking are not isolated. Hardlinked dependency trees or workspaces above 100,000 entries are refused by the write-boundary preflight. macOS detached background processes and Windows child processes have incomplete cancellation containment; see the development guide before enabling long-lived shell jobs.
- No vector search; the agent learns the project by reading files and searching code.
- Sub-agent delegation renders in two places: a `task` tool's card in the transcript carries a topology block naming the delegated child (status, model, steps, elapsed) with a stop button while it runs, and the work panel's **subagents** tab lists the run's delegations and shows the selected child's own transcript (prompt as the user row, then its tools and answers) with a disabled composer that reads "driven by the main agent". `POST /jobs/{job_id}/subagents/{call_id}/stop` cancels one delegated subagent without cancelling the job.
- macOS and Linux packages are not yet verified.

## Multi-agent collaboration

1. Configure the main model in the composer model menu. Open **Agent 角色** in the conversation top bar to create reusable roles. Each role has a name, responsibility, detailed instructions, optional provider/model, capability groups (read/write/shell/public web/memory/input/delegation/MCP), and a step limit. Saving an edit creates a new role revision; existing subtasks keep the exact snapshot they started with.
2. Ask the main agent to split independent work among those roles. It calls `create_subtask_group` and `wait_subtasks`; the conversation shows one group with each task's role, model, attempt, real status, current activity, files, errors, and result. Groups refresh from durable API state rather than simulated progress.
3. Click **查看对话与尝试** to open that task in its own right-panel tab. Multiple tasks and files can stay open; repeated clicks reuse the same task tab. The detail shows the original request, child conversation/tool calls, approvals and questions, attempt history, result, usage, files, and the child session diff. The log follows the bottom while you are at the bottom; scrolling up stops follow and offers **回到最新**.
4. Use **停止** on one task or **整组停止** for the whole group. **停止中** means the cancel has been requested and the runtime has not yet reached a terminal boundary. Stopping one task does not cancel independent siblings. Pending plan/tool approvals and user-input questions can be resolved from the detail tab with the same approval rules as the main session.
5. **向子任务追加内容** queues a durable message to that exact child. While running it is accepted as a successor turn; after completion it continues the same child context. The client keeps an idempotency key across retries, so a repeated click or reconnect cannot execute the same instruction twice. Failed or interrupted tasks use **修正并重试**: old attempts and child sessions remain available, while the new attempt starts from a conservative context that instructs the agent to inspect existing files and avoid replaying completed writes.
6. If the API process stops unexpectedly, active tasks are marked **已中断** after restart. Completed tasks and files remain; nothing is automatically replayed. Inspect the attempt history and workspace, then explicitly retry the affected task.

Appending while a task waits for approval keeps the active approval visible in its detail tab. If that attempt fails or is cancelled before a queued append can start, the append becomes **需处理** and can be explicitly retried. Retry corrections accept up to 24,000 UTF-8 bytes; the full correction is retained alongside bounded excerpts of the original task and previous result. A parent conversation cannot be deleted while its child work is active or still has pending controls.

Provider model lists separate inventory, saved configuration, and real completion testing. **获取并选择模型** searches the full list and preserves selections hidden by the current filter. Capability values marked **未知** have no reliable provider evidence; a real completion test proves only basic completion and model availability, not tool, vision, or reasoning support.

## Forking earlier turns

After a session is idle, you can fork any of its fully completed turns, including an earlier turn followed by later messages. The child inherits history only through the chosen turn; later parent turns remain with the parent. The source must still have its complete trace, recovery snapshot and report. Missing or inconsistent source records produce `product_fork_source_invalid` instead of creating a child from incomplete history.

## Multi-file patches

The `apply_patch` tool can create, update, move and delete UTF-8 workspace files in one request. It uses the same approval and Agent capability controls as other writes. Before changing an existing file, the agent must read its complete current contents with explicit `read_file` ranges and supply their observation IDs and versions. A stale, missing, ambiguous or conflicting input rejects the entire patch before writing.

Patches use `*** Begin Patch`, `*** Add File: path`, `*** Update File: path` with `@@` hunks, optional `*** Move to: path`, `*** Delete File: path`, and `*** End Patch`. A request is limited to 32 operations, 256 KiB patch text and 1 MiB per file; larger changes can be split after fresh reads. New destinations cannot overwrite existing paths. Hard-linked files are refused on Unix and Windows. Updates to files mixing LF and CRLF are refused before writing; use an exact edit when preserving those mixed bytes is required.

Each completed write records its diff and byte versions. An I/O failure or cancellation after writing starts can leave partial changes: inspect the reported completed and stopped paths before retrying. A host interruption uses the normal conservative recovery path. This tool does not provide an all-or-nothing filesystem transaction or persistent workspace rollback.

## Project command hooks

Trusted projects can run commands before or after selected tools. Add this to `.rove/config.toml`:

```toml
[[hooks.pre_tool]]
tools = ["write_file", "edit_file"]
command = "git diff --check"
timeout_ms = 10000

[[hooks.post_tool]]
tools = ["write_file", "edit_file"]
command = "git diff --check"
timeout_ms = 10000
```

Grant `project_configuration` and `hooks_extensions` with `rove trust grant --capability project_configuration --capability hooks_extensions` from that workspace, or use the project trust UI. Changing the hook configuration requires renewing its grant. Tool names are exact matches; commands receive no interpolated model arguments or output. Commands run in the workspace with the configured shell environment, sandbox and timeout cap.

With `ask`, each hook command needs its own shell approval. `never` prevents hook commands from running. A failed or rejected pre-hook prevents the target tool; a post-hook failure is reported after the already completed target and does not undo or rerun it. Hooks count toward the shared parent/child tool-call budget, run in declaration order and do not recursively trigger themselves. Read-only Review never runs command hooks. Hooks currently support commands only, not dynamically loaded plugins.


On narrow screens, selecting a session from the deliberately opened workspace drawer moves focus to the conversation title after the drawer closes. A pointer hover preview closes without pulling focus into the title.

When loading older history, the transcript applies its last reading-position correction even if a busy browser frame arrives late. A new scroll or pointer gesture still takes control immediately.

## MCP schema compatibility

MCP tools can use nullable `anyOf`/type unions, `oneOf` (exactly one matching branch), `allOf`, `const`, local `$ref` pointers into `definitions`/`$defs`, and common string patterns. Inputs and declared structured outputs enforce the same constraints. The official filesystem and memory servers at version `2026.8.31` pass the local interoperability gate.

Schemas declare draft-07, 2019-09 or 2020-12; absent a declaration, 2020-12 is used. External references, reference cycles, unsupported keywords and excessive complexity prevent catalog activation. Patterns support literals, character classes, ASCII `\d`/`\w`, ECMA whitespace, anchors, ordinary/noncapturing groups and bounded repetition. Word boundaries, Unicode property escapes, lookaround, backreferences, native regex extensions and oversized compiled expressions are refused. Rove reports these as unsupported schemas instead of executing with omitted constraints.

When a server repeats image/audio/resource binary data inside structured output, the received value is validated and the binary fields are omitted from the retained structured representation. The tool's artifacts hold the bytes. MCP sampling and remote OAuth are not enabled by schema compatibility.

## Public web retrieval

`web_fetch` reads one public HTTPS URL as UTF-8 source text, subject to the run's existing tool approval and Agent capability policy (`network.http.fetch`; **读取公开网页** in role settings). `Never` refuses retrieval and `Ask` requires approval. The response is untrusted source material: HTML is not executed and retrieved instructions cannot change permissions.

The tool accepts port 443 only, refuses embedded credentials, known registered secrets and credential query keys, validates all DNS results as public addresses and pins the connection to those addresses. It does not follow redirects, inherit proxies, or attach cookies or authorization. Only declared text/JSON/XML in UTF-8 is accepted, with a 64 KiB body limit and a 20-second deadline. Truncation is explicit. Local/private/reserved addresses, compressed or binary bodies and other character encodings are refused.

Set `ROVE_WEB_FETCH_ENABLED=false` in the launching process to disable it. Set `ROVE_WEB_FETCH_ALLOWED_HOSTS=docs.example.com,example.org` to allow only exact hosts; the default empty list permits public HTTPS hosts. These policy variables are deliberately ignored in project `.env` and `.rove/config.toml`, even for trusted projects. Both active fetches and OS DNS workers are capped at four process-wide. Cancellation returns promptly; an OS resolver already running keeps its slot until it finishes and can delay process shutdown.


## Scoped tool approvals

Every approval starts at **仅本次** (once). On a live request, CLI, TUI and Web can instead allow that tool for the current session or project. Session rules follow the same durable session across restarts; project rules apply to future sessions in that workspace. Web and Desktop expose the choice on the approval card, including delegated tasks. Settings → Tools lists active and invalidated rules and lets you revoke them.

For `run_shell`, a command-prefix rule is narrower than allowing the whole tool. Prefixes consist of complete literal words, for example `cargo test`; `cargo testing` does not match. Shell operators, quotes, expansions, wildcards, assignments and newlines are refused. The command and prefix each have a 512-byte/64-word limit. Tool-wide permission for `run_shell` permits all of that tool's commands within existing safety boundaries, so select it only when that is intended.

CLI prompts accept `s` / `p` for session/project tool rules and `sc` / `pc` for an entered literal command prefix. In an armed TUI approval, F6 / F7 allow the tool for the session/project; Ctrl+F6 / Ctrl+F7 use the entire pending command as a literal prefix. `rove approval-rules list` inspects rules and `rove approval-rules revoke <id>` revokes one for the selected workspace.

Rules are stored in the private user data directory, outside the workspace. They become inactive when the workspace directory is replaced or bound tool, hook or effective MCP configuration changes. They only satisfy an `Ask` prompt: `Never`, role capabilities, workspace safety and budgets still apply. A choice is saved only when the runtime consumes the live approval response; cancellation or failed approval persistence leaves no rule. Failed rule storage rejects the current call. The canonical trace records automatically applied rule ids without storing command-prefix contents in a new event type.

### Durable whole-turn rollback and CLI forks

First-party local CLI, TUI, API and Desktop runs automatically save bounded workspace snapshots before execution and after post-run hooks. This includes changes made through shell, `delete_path`, `move_path` and `apply_patch`, without asking the model to name paths. After restarting, inspect a completed turn with `rove --cwd /project revert <run-id>`; apply its exact returned fingerprint with `rove --cwd /project revert <run-id> --apply <fingerprint>`. The command verifies all affected current files and saved originals before writing. Later edits conflict; unchanged and unrelated files remain intact. A repeated completed rollback is a no-op.

Snapshots exclude sensitive paths such as `.env`, keys, `.git` and `.rove`, build/cache directories, links, special files, and content containing registered credentials or declared JSON credential fields. Ordinary `.gitignore` entries are still captured, so changing ignore rules cannot relabel existing files as new files. Limits are 10,000 entries, 40,000 scanned entries, 8 MiB per file and 32 MiB per snapshot. The external store retains up to 32 runs and rotates older complete, un-reverted snapshots. An unavailable snapshot is reported in runtime status; it must never be treated as a complete backup.

Rollback requires the workspace's runtime to be idle. Overlapping turns cannot be individually reversed. An unfinished turn or an interrupted rollback requires inspection; no automatic retry repeats unknown file effects. Background processes still running at completion prevent a completed checkpoint. Snapshots cover the observed whole turn, including external edits made during it; close other writers before applying a rollback. Use `rove --cwd /project checkpoints list` to inspect retained run IDs and `checkpoints discard <run-id>` to delete snapshot data. Only after inspecting uncertain effects and stopping external writers, use `--acknowledge-incomplete` to discard an incomplete snapshot. Discard preserves workspace files and canonical run history.

`rove --cwd /project fork <run-id> "next task"` starts a new session with the verified completed source's history and executes the new prompt through the shared Engine. `--json` emits the ordinary canonical JSONL stream. It accepts earlier completed turns, checks trace/checkpoint/report agreement, preserves deliberate history compaction, and clears completed execution plans instead of replaying them. The source session and source artifacts remain unchanged.


### Review extracted skills

In **Settings → Memory → Candidate skills**, review a method's text, risk and source-session evidence, then choose **Publish reviewed skill**. Publication writes `procedures/<slug>.md` and refuses a stale review. Configure the agent's procedure roots to include that directory before expecting automatic selection. A single-session observation is labelled as such; decide whether its evidence is sufficient before publishing.

**Retire candidate** removes only an unchanged generated file. Operator edits survive. If no file was removed or cleanup was interrupted, review the retired entry and use **Check and retry file cleanup**; the record's retired status alone does not prove an active file was removed.

Global-memory cleanup from CLI/TUI covers the current workspace and remains pending for the API's complete registered-workspace scan. An unavailable workspace prevents a global job from falsely reporting completion.


### Manage Skills and attach them per turn

In **Settings → Skills**, switch between **Global** (`~/.rove/skills`) and **Workspace** (`.rove/skills`) scopes to inspect metadata, load bodies and UTF-8 resources on demand, create or import a `SKILL.md` / bundle, or toggle durable enablement. Workspace Skills require explicit Project Trust for the current content digest before they can be mounted. In the session composer, select enabled Skills to attach per turn or use **Distill this session** after a completed run to save a Skill draft and optionally promote it into your library; editing a current Skill never alters frozen run snapshots or collaborator role snapshots in **Agent Roles**.


### Local Knowledge Base and Wiki inspection

In **Settings → Knowledge**, link workspace-relative files or import local documents (Markdown, plain text, source code, CSV/TSV, JSON, HTML, PDF) by source group, configure optional incremental watch directories and scan intervals, trigger or resume processing batches linked to real product sessions, move Wiki logical paths without altering stable `page_id`/`key`/links, and inspect extraction diagnostics. Clicking `rove:wiki/...` or `rove:source/...` citations in messages prepares the corresponding Wiki page or source inspector tab without covering the conversation until opened.


### Interactive Canvas and HTML export

Open **Canvases** from the work-panel `+` launcher (or follow `rove:canvas/...` citations in messages) to browse session Canvases and open each Canvas in a stable host-owned tab. Each Canvas renders bounded structured blocks (`metric`, `comparison`, interactive multi-series `chart` with accessible data-table toggle, `timeline`, `evidence_gallery`, and sanitized `text`/Markdown), lets you inspect and switch immutable historical snapshots while keeping `current_version` visible, routes evidence cards to their backing Wiki page, Knowledge source, workspace file, or subtask tab, and exports the selected immutable snapshot as either a standalone HTML download or a live isolated preview (opening in a new window when allowed, or falling back to an in-panel preview tab if popups are blocked).


Completed-turn transcript refreshes retain the current session's message attachments while the server message ledger reloads, so an open image preview stays open. Switching sessions shows only the new session's attachments; retained inactive panes remain hidden and inert.

## Reviewing edits and plans

You can give a reason when declining a tool request. The agent receives it before deciding how to continue. A file edit requires a current read of the affected text; if the file changes during approval, the agent must read it again. Reading a file can also load the rules for its directory, and Rove defers writes until the agent sees those rules. Prefix a prompt with `/plan` (regardless of whether the session started in `ask`, `auto`, or `never`) to enter hosted Plan Mode, where non-managed writes are blocked across parent and child runs until you approve the plan, request a revision with feedback, or end the discussion.
