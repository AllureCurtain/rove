# ROVE 本地 OpenAI 兼容模型服务

这是仅供本地 E2E 使用的确定性模型 fixture，不是真实 LLM。它只依赖 Python 3.10+ 标准库，监听 `127.0.0.1`，不访问外部网络，也不校验或保存真实密钥。

## 文件

- `server.py`：OpenAI Chat Completions / Models API、SSE、控制 API、请求记录和场景状态机。
- `fixtures.py`：确定性合成材料生成器。
- `selftest.py`：进程内 HTTP/SSE、错误、并发和工具状态机自测。
- `../../scripts/regenerate-collab-fixtures.py`：材料生成命令入口。

## 启动

```bash
# 在仓库根目录执行
python3 tests/local-model-service/server.py --port 0
```

启动后 stdout 会输出实际地址，例如：

```text
ROVE_LOCAL_MODEL_BASE_URL=http://127.0.0.1:43127/v1
OPENAI_API_KEY=local-fixture-not-a-secret
```

固定端口或让测试读取端口文件：

```bash
python3 tests/local-model-service/server.py \
  --port 18080 \
  --port-file /tmp/rove-local-model.port
```

`--port 0` 时由操作系统选择空闲端口；服务退出时会删除端口文件。`--verbose` 可打开 HTTP access log。

给 ROVE 配置一个假的环境变量即可（不要使用真实密钥）：

```bash
export OPENAI_API_KEY=local-fixture-not-a-secret

rove provider add local-collab \
  --provider openai \
  --base-url http://127.0.0.1:18080/v1 \
  --model collab-main \
  --secret-env OPENAI_API_KEY
```

如果通过 API/UI 配置 provider，选择 OpenAI Chat Completions 兼容协议，base URL 同样包含 `/v1`。`GET /v1/models` 和 `GET /models` 均可用。

## 生成合成 workspace

```bash
python3 scripts/regenerate-collab-fixtures.py /tmp/rove-collab-workspace
# 重复生成并核对：
python3 scripts/regenerate-collab-fixtures.py /tmp/rove-collab-workspace --check
# 只查看确定性哈希清单：
python3 scripts/regenerate-collab-fixtures.py --manifest
```

输出目录可直接作为 ROVE workspace，也可以把生成的 `.md` 放到现有 workspace 的 `materials/`。Researcher/checker 会优先尝试任务提示中的路径，然后尝试 `materials/<file>`，再回退到 workspace 根目录；两种布局都支持。

生成文件：

- `research-notes.md`：F-001 至 F-006，含 18 人、12/18、42→27 分钟、8%→5% 等可核对事实。
- `source-register.md`：S-001/S-002/S-003/P-001 来源编号、修正记录和计算口径。
- `policies.md`：引用、审批、禁止密钥和共享文件版本规则。
- `long-notes.md`：超过 64 KiB，含首尾标记，用于 offset/limit/continuation。
- `shared.md`：冲突场景的共同基线。
- `append.md`：追加修订的初始材料。

生成内容不含时间戳、随机数或本机路径；同版本重复生成字节一致。临时 workspace 应放在 `/tmp` 或测试自己的临时目录，不要把运行时生成的 `output/`、数据库、trace 或端口文件提交到仓库。

## 模型与场景

`GET /v1/models` 当前返回 105 个模型，支持 `?q=researcher` / `?search=long` 过滤。每个模型带有 `context_window`、`max_output_tokens` 等元数据，并明确标记 `context_window_source=local-fixture-declared`。这些值只是 fixture 的声明值，不是真实模型 tokenizer 或供应商能力探测结果。

| model | 行为 |
| --- | --- |
| `local-normal`、`local-test`、`gpt-test`、`test-model` | 普通确定性 completion；`ping` 返回 `pong` |
| `collab-main` | 主协调 Agent：创建/委派研究与核查，等待结果，写 `output/final-report.md` |
| `collab-researcher` | 读取材料，写 `output/outline.md` |
| `collab-checker` | 独立核查计算、来源和政策，写 `output/fact-check.md` |
| `collab-writer` | 写 `output/writer-report.md` |
| `collab-failing` | 每个逻辑对话首次请求返回 500；相同消息重试成功，随后按角色/普通流程继续 |
| `collab-approval` | 调用 `write_file`；控制状态开启 `include_edit` 后继续显式读取并 `edit_file` |
| `collab-conflict-a` / `-b` | 对 `shared.md` 先做显式 offset/limit read，再携带 `observation_id`、`version` 调 `edit_file`；陈旧版本错误会作为 `CONFLICT_DETECTED` 结束，不静默覆盖 |
| `collab-append` | 首轮写报告；新 user 追加消息后读取旧报告，再把最新追加指令写入修订版 |
| `collab-stop` | 默认延迟 30 秒；也可通过控制 API 切换为多轮 `run_shell` |
| `collab-long-notes` | 分页读取 `long-notes.md`，跟随 continuation，最后写摘要 |
| `collab-long-output` | 生成长文本，用于 UI 滚动/渲染 |
| `collab-unauthorized` | 401 `invalid_api_key` |
| `collab-not-found` | 404 `model_not_found` |
| `collab-rate-limited` | 429 `rate_limit_exceeded`，默认 `Retry-After: 0` |
| `collab-server-error` | 500 `server_error` |
| `collab-timeout` | 延迟 30 秒后返回 504；更短的客户端超时可直接验证传输超时 |
| `collab-context-length` | 400 `context_length_exceeded`，消息含可解析的 used/max 数字 |
| `delay-<ms>` | 延迟指定毫秒后正常响应，例如 `delay-250` |

另有 `long-context-*`、`long-output-*`、`searchable-research-*`、`local-synthetic-*` 等可搜索模型。未知模型默认返回 404 `model_not_found`。

### 与 ROVE 工具契约的关系

已按 `crates/tools/src/collaboration.rs`、`delegate.rs`、`fs.rs`、`coding.rs`、`shell.rs` 和 OpenAI SSE decoder 核对：

- `read_file`：`path`、`offset`、`limit`、`continuation`。需要 observation/version 时始终发送显式 `offset: 0, limit: 65536`；后续页只发 `path` + `continuation`。
- `write_file`：`path`、`content`、`mode`，可选 `observation_id` / `version`。
- `edit_file`：必填 `path`、`old_text`、`new_text`、`observation_id`、`version`。
- `task`：必填 `prompt`，可选 `agent`、`max_turns`。
- `create_subtask_group`：`tasks` 每项为 `role`、`title`、`prompt`，可带顶层 `title`。
- `wait_subtasks`：必填 `group_id`，可选 `task_ids`、`timeout_seconds`（不是 `timeout_ms`）。
- `run_shell`：必填 `command`，可选 `background`、`paths`。

服务按实际暴露的工具选择路径：

1. 产品 session 暴露 `create_subtask_group` 时，主 Agent 发送两个任务，并优先从 system 的角色目录 `role="名称" (id=...)` 中选择 researcher/checker 的真实角色 ID；没有目录时使用 `collab-researcher` / `collab-checker`，若 schema 提供 enum 则按 enum 适配。随后从创建结果的 `id` / `group_id` 和 `tasks[].id` 提取 ID，调用 `wait_subtasks`，最后写报告。
2. 普通内嵌委派只暴露 `task` 时，依次委派 researcher 和 checker，再写同一份最终报告。
3. 如果两者都没有，返回明确的缺少工具文本，而不是发送 schema 外的工具调用。

新的独立协作子任务会在 system 中收到中文 `你是本次协作中的子任务角色「...」`，普通 `task` 子 Agent 则只有 delegated 标记。服务同时识别这两种角色提示、`Agent <role> role guidance`、显式 `role_id`，以及任务 user prompt 中的 `role_id=collab-researcher` / `collab-checker`。即使追加/恢复消息成为最后一条 user 消息，也会从较早任务提示和已有 outline/fact-check 工具记录恢复角色。状态推进依据完整 messages、assistant tool_calls、tool_call_id 对应结果、调用发生在最新 user 消息之前还是之后，而不是固定请求序号。

## 控制 API

### `GET /__control/requests`

返回：

```json
{
  "requests": [
    {
      "request_id": "req-000001-...",
      "model": "collab-researcher",
      "messages": [],
      "tools": [],
      "timestamp": "2026-...Z",
      "duration_ms": 12.3,
      "status": 200,
      "role": "researcher",
      "scenario": "researcher",
      "active": 2,
      "max_active": 2,
      "tool_names": ["read_file"]
    }
  ],
  "active": 0,
  "max_active": 2,
  "scenario": {"name": "auto"}
}
```

只记录 `auth_present`，不记录 Authorization 值。可用 `?limit=100`、`?summary=1` 限制输出。请求体中的 messages/tools 会完整保留，便于断言角色注入、工具参数、重试和追加历史；默认最多保留 1000 条（`--max-records`）。

### `POST /__control/reset`

```bash
curl -sS -X POST http://127.0.0.1:18080/__control/reset \
  -H 'Content-Type: application/json' -d '{}'
```

清空请求、并发峰值、失败预算和对话失败记录，并恢复 `scenario=auto`。请在两次独立 E2E 之间、没有活动请求时调用。也可在 reset body 中传 `{"scenario":{"name":"approval"}}`。

### `POST /__control/scenario`

```bash
# 所有匹配请求进入审批场景，并在 write 后继续 edit
curl -sS -X POST http://127.0.0.1:18080/__control/scenario \
  -H 'Content-Type: application/json' \
  -d '{"name":"approval","include_edit":true}'

# 首次失败返回 503，随后恢复；fail_times=-1 表示持续失败
curl -sS -X POST http://127.0.0.1:18080/__control/scenario \
  -H 'Content-Type: application/json' \
  -d '{"name":"failing","status":503,"code":"server_error","fail_times":1}'

# 只让 researcher 延迟 1 秒
curl -sS -X POST http://127.0.0.1:18080/__control/scenario \
  -H 'Content-Type: application/json' \
  -d '{"name":"delay","delay_ms":1000,"target":"researcher"}'

# 多轮工具型 stop 场景
curl -sS -X POST http://127.0.0.1:18080/__control/scenario \
  -H 'Content-Type: application/json' \
  -d '{"name":"stop","mode":"tools","turns":5}'

# 恢复按 model 自动选择
curl -sS -X POST http://127.0.0.1:18080/__control/scenario \
  -H 'Content-Type: application/json' -d '{"name":"auto"}'
```

`target` 可以是 role（`researcher`）、模型名或其子串，也可以是数组。未设置时全局生效。`GET /__control/scenario` 查看当前状态，`GET /__control/health` 查看模型数和活动请求。

## 基本验证

```bash
python3 -m py_compile \
  tests/local-model-service/server.py \
  tests/local-model-service/fixtures.py \
  tests/local-model-service/selftest.py \
  scripts/regenerate-collab-fixtures.py

python3 tests/local-model-service/selftest.py
```

自测在随机端口启动并关闭临时服务，使用临时目录生成材料，不会长期占用端口或写入仓库 workspace。

手动检查 SSE：

```bash
curl -N http://127.0.0.1:18080/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -H 'Authorization: Bearer local-fixture-not-a-secret' \
  -d '{
    "model":"local-normal",
    "messages":[{"role":"user","content":"ping"}],
    "stream":true
  }'
```

响应包含增量 `content` 或分片 `tool_calls`、最终 `finish_reason`、最终 `usage` 和 `data: [DONE]`。非流式请求省略 `stream` 或传 `false` 即可。

## 可以和不可以验证的结论

### 适合验证

- ROVE 的 `/v1/models` 拉取、搜索 UI、provider 配置和假密钥链路。
- OpenAI Chat Completions 请求构造、SSE 文本/工具参数分片、finish reason、usage 与 `[DONE]`。
- 401、404、429、500、context-length、延迟/断连等错误分类、重试和 `Retry-After` 行为。
- 真实 Rust Agent loop、ToolRegistry 参数校验、审批、文件 diff、observation/version 冲突、子 Agent 事件、停止、追加和用量聚合。
- 真实 API + Playwright UI 的会话、子任务/审批/文件面板、SSE 重连和并发展示。
- 通过 `/__control/requests` 将 UI 行为与实际 model 请求、角色、工具名、并发峰值关联起来。

### 不能证明

- 真实模型的回答质量、指令遵循、推理能力、tokenizer、真实上下文上限或供应商特定行为。
- 真实网络/TLS、供应商鉴权、公网限流、区域差异和计费。
- 并行工具调用一定并行执行。普通 `task` 在当前 runtime 标记为 `parallel_safe=false`，实际可能串行；新的持久化协作组是否同时运行还取决于产品 session supervisor、审批和角色模型配置。`max_active` 只反映到达此 HTTP 服务的并发。
- 顺序执行的两个 conflict 角色不一定得到同一个陈旧 version：后者可能读到新版本，随后因 baseline `old_text` 已变化而失败。要验证 stale-version 冲突，需要两个角色的 read 在任一 edit 前完成，或由测试并发屏障制造该时序。
- HTTP regression 的 conflict 场景会设置 `read_barrier_parties=2`：fixture 等到两个不同角色读到同一路径、同一版本才返回 edit 调用；15 秒内未凑齐会明确失败，避免把顺序读取误判为 stale-version 验收。
- 服务重启后的任务/请求持久化、崩溃恢复和 exactly-once 副作用；这些必须由 ROVE 自己的持久化与恢复测试验证。
