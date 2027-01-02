# Rove 核心引擎重构设计

2026-12-31 · Rove `f56f973` · 对照参考：Claude Code `41c26fc` · Pi (`earendil-works/pi` `58ac65df`) · PI-Desktop (`agent-runtime` + Rust `host-core`) · OpenAI Codex (`codex-rs`)

**已达成的方向**：普通任务直接进入共享 ReAct 循环。用户可以主动进入规划模式，模型也可以在方案存在重要取舍时提议先规划。批准后由模型根据工具返回和用户反馈自主推进。运行时负责权限、预算、缓存稳定性、停滞收敛、取消、持久化和恢复。

本文档已完成 **6 轮专题源码对照 + 二次独立架构复审与多方案（Claude Code / Pi / PI-Desktop / Codex-rs）融合完善**，作为核心引擎重构的完整设计方案底稿。先看[主循环](#主循环)、[多架构取舍与 Rove 原生设计](#多架构取舍与-rove-原生设计)与[决策进展](#决策进展)。定稿已归档于 `93e5b18`。底层修复见 [Phase 1 实施记录](#phase-1-实施记录)，后续改动按[迁移与回退](#迁移与回退)推进。

## 主循环

```mermaid
flowchart TD
    A[用户任务与当前会话设置] --> T[内层循环：合并当前任务补充、检查预算、准备上下文]
    T --> B[按当前权限和请求元数据调用模型]
    B -->|提议进入规划并获准| P[启用规划只读门禁]
    P --> T
    B -->|提交托管方案| C{用户审阅方案}
    C -->|带反馈继续规划| T
    C -->|批准并可附批注| R[退出规划并带回方案与批注]
    R --> T
    C -->|只讨论或拒绝| F[结束并保留已有结果]
    B -->|请求工具批次| D[分级并发/串行调度 · TraceFence 落盘栅栏 · 执行或跳过]
    D -->|汇总完整配对结果| T
    B -->|给出最终结论| E{外层收口：检查补充、截断、空尾与 Stop Hook}
    E -->|有新要求或确定性门禁需继续| T
    E -->|全部放行并原子关闭通道| F
```

Rove 最初以“步骤”为单位记录尝试、预算、结论和计划修订，便于审查和中断恢复。直接执行和分步执行已经共用 `run_agent_kernel`。差异在外层：`plan_loop` 选中步骤，`StepRunner` 把它作为当前目标交给 Kernel，步骤结论再交给评估器决定继续、重排或结束。这让每个步骤都需要单独收尾，也让上下文准备和工具失败处理分散在两条路径。[原始决策](../decisions.md#2026-07-14-execution-lifecycle-rule-based-plan-execute-replan) · [调度与恢复](../../crates/engine/src/engine/plan_loop.rs#L663) · [单步执行](../../crates/engine/src/engine/step_runner.rs#L113) · [直接执行](../../crates/engine/src/engine/run_loop.rs#L739)

重构从现有 Kernel 入手。保留 `run_agent_kernel` 的模型和工具循环，逐步收拢 [Engine 按策略分流的位置](../../crates/engine/src/engine/facade.rs#L1400)。吸收 Pi 的**内外双层队列循环**结构：内层围绕工具结果与当前任务干预（Steer）推进，外层在 `after_final` 统一衔接确定性收敛门禁与后续排队消息（Follow-up）。模型可以边执行边调整清单，运行时只在有明确边界约束时干预。

| 归属 | 需要保留或调整的职责 |
| --- | --- |
| `rove-models` 和 `rove-core` | 适配各厂商与自建网关协议，下传单轮请求元数据（缓存锚点、静态系统块、输出上限），归一化跨协议 `Usage` 与动作。Kernel 负责循环顺序、取消、原子配额预留与结束钩子。[模型接口](../../crates/models/src/traits.rs#L155) · [动作类型](../../crates/core/src/types.rs#L12) · [Kernel 接口](../../crates/core/src/kernel.rs#L155) |
| `rove-engine` | 统一组装只追加上下文、执行模型回合和分级工具调度，管理 `FileReadState`、规划草稿、审阅、写盘栅栏、恢复与 `RunEvidenceLedger` 收尾。主任务与内联子任务复用同一批回合原语。 |
| `rove-tools` | 所有工具经 ToolRegistry 和 Executor 校验与执行。保留工作区边界、权限、审批、Hook、`WorkspaceWriteLock` 和产物留存，同时支持精确 `edit_file` 与多文件 Hunk `apply_patch`。[执行入口](../../crates/tools/src/executor.rs#L52) |
| `rove-foundation` 和 `rove-state` | 复用预算快照、计划版本、终态类型和 `StreamEvent`。按 `trace.jsonl` 与 `task_state.json` 检查点幂等恢复，`report.json` 仅作派生摘要。[状态快照](../../crates/state/src/task_state.rs#L41) |
| 各客户端和评测 | 共用 Engine，负责提交用户意图、呈现状态和回答交互。CLI、API、Web、Desktop 与离线 `Fake` 评测对同一记录给出一致结论。 |

新路径由模型拟定和修订方案，替代 Planner 和 Replanner 的独立请求。StepRunner 和 PlanEvaluator 的逐步派发与评估留给旧运行恢复。保留 Finalizer 的直接交付和异常兜底。现有 Procedure、项目指令和 Agent 能力限制随任务进入新路径，仍由运行时落实原有强制约束。

## 多架构取舍与 Rove 原生设计

Rove 是**单二进制 Rust 本地优先运行时**，需同时支撑多模型厂商/自建网关、Web/Desktop/TUI/API 多端交互、可证明的崩溃恢复与离线 `Fake` 确定性评测。因此不能机械照搬主要面向 Anthropic 单厂商 CLI 的 Claude Code，而应在各专题上博采 Pi、PI-Desktop、Codex-rs 与 Claude Code 的长处，做出契合 Rove 架构的设计：

| 设计维度 | Claude Code (`41c26fc`) 做法 | Pi / PI-Desktop / Codex-rs 做法 | Rove 采用的原生方案及原因 |
| --- | --- | --- | --- |
| **多厂商缓存与网关路由** | 深度绑定 Anthropic `cache_control` 语义 | **PI-Desktop** 区分官方厂商与自建网关亲和头（`x-session-affinity`），裁剪 64 字符 `prompt_cache_key`，摘要请求走同一路由与记账出口；**Codex-rs** 按会话锚定 `prompt_cache_key` | 通过协议无关的 `ModelTurnRequest` 统一驱动 Anthropic 断点、OpenAI 固定路由键与自建网关会话亲和；并在 `rove-models` 统一归一化跨厂商缓存 Token 口径。 |
| **Token 估算与中文校准** | 依赖粗略字符估算与 Anthropic 报错兜底 | **PI-Desktop**（`context-calibration.ts`）采用**非对称滚动尾部比率校准 + 无锚点固定开销分离**，专门解决中文（CJK）低估 2–4 倍与压缩后失真 | 采用「provider 实报基线 + 非对称滚动尾部比率校准 + 独立工具/系统固定开销」，既防中文/密集代码爆窗，又保证离线 `Fake` 可重现。 |
| **压缩与近期记忆保留** | 全量摘要整段对话后，从磁盘重读最近 5 个文件拼回上下文 | **PI-Desktop**（`compaction-tail.ts` / `context-plan.ts`）按完整事务单元（`Assistant + ToolResults`）切窗，**原样保留近期活跃事务尾部**，仅摘要更早前缀 | 折叠 `<= compacted_through_seq` 的旧前缀，**原样保留最近 $M$ 个原子事务回合组** + 结构化状态回注；避免重读磁盘浪费大量 Token 或因文件外部改动破坏确定性恢复。 |
| **文件编辑工具形态** | 以单文件字符串替换 `FileEditTool` 为主，基于文件 `mtime` 判脏 | **Codex-rs** 以多文件 Hunk 语法 `apply_patch` 为核心；**PI-Desktop** Rust `host-core` 做批次级文件资源冲突准入 | **双模并重**：运行时 `FileReadState`（基于内容 SHA256 + 字节覆盖区间 + 编辑后偏移平移）同时赋能零哈希手抄的 `edit_file` 与按 Hunk 校验覆盖范围的 `apply_patch`。 |
| **截断安全与工具调度** | `partitionToolCalls` 读写分段，支持实验性流式提前执行 | **Pi**（`agent-loop.ts`）在 `stopReason == length` 时**硬拦截整批可能残缺的工具调用**并回传错误让模型重发；**PI-Desktop** 按工具类别分级限流 | 首版坚持完整响应后派发 + Pi 的 **`MaxTokens` 工具截断硬拦截** + 类别分级并发；首次触达嵌套 `AGENTS.md` 时**只读直接放行并附带规则、写入才暂缓重决**。 |
| **Plan Mode 落地方式** | 允许通用文件工具往 `~/.claude/plans/*.md` 写白名单路径 | **Pi** 扩展在进出 `/plan` 时动态切换 `activeTools` 列表，并对模式提示做去重降噪 | **托管草稿工具 + 静态工具 Schema + 切换时单次尾部提醒**：既不打破 Rove 工作区写边界，也不因增删 `tools` 打穿 Prompt Cache，同时避免每轮重复刷模式提示。 |

## 决策进展

下表汇总全部核心架构议题的定稿结论（含二次复审修补项）：

| 问题 | 状态 | 定稿方案 |
| --- | --- | --- |
| [消息模型与上下文顺序](#上下文管理压缩与-prompt-cache) | ✅ 已定 | 重构 `ContextManager` 为前缀稳定的四层 **append-only 时间序对话流**，废弃每轮把 `user_message` 挪到末尾与把动态内容插在历史前的做法。 |
| [跨 crate 模型请求通道与 Usage 口径](#协议层-prompt-cache网关亲和与跨协议-usage-归一化) | ✅ 已定 | 在 `rove-models` → `rove-core` 引入协议无关 `ModelTurnRequest`（传递缓存锚点、静态系统块、单轮 `max_output_tokens` 与网关亲和）；统一 `Usage.prompt_tokens = uncached + cached_tokens + cache_creation_tokens`，并在 Anthropic 协议层合并连续 `Role::Tool` 消息。 |
| [规划草稿、工具集稳定与审阅挂载](#规划与权限) | ✅ 已定 | 规划草稿由运行时托管、经具名 `capability_id` 的专用工具读写（常驻普通 Agent Schema，不动态增删）；**所有交互会话（含 `Auto`/`Never`）均挂载 `PlanApprovalProvider`**；`plan_mode_active` 下沉执行层拦截父子任务一切非托管写入。 |
| [中途追加要求与工具审批带原因拒绝](#追加要求的边界与工具审批带原因拒绝) | ✅ 已定 | 待决工具审批不靠旁路补充隐式强拆；**为工具审批协议补齐可选 `feedback` 字段**支持「拒绝并附原因」直达下一轮；旁路补充在安全点注入并暂缓未进入审批/派发的后续写入；`after_final` 原子核对并关闭通道。 |
| [CJK 校准、三级压缩与保留近期尾部](#token-会计与非对称滚动校准) | ✅ 已定 | 引入非对称滚动尾部比率校准解决中文与无锚点估算偏差；区分冷/热缓存微压缩阈值；全量压缩推进 `compacted_through_seq` 并**原样保留近期原子事务尾部**；Cache-Sharing Fork 严禁篡改 `tool_choice` 且遇 `ToolUseStart` 立即降级。 |
| [默认轮次预算全链路解耦](#迁移与回退) | ✅ 已定 | 在 `AppConfig`、`ProductModelConfig`、`OperatorConstraints`、`AgentDefinition` 校验与 `execution_policy_for_agent` 全链路拆开旧 `max_steps`（20 步）与统一循环 `max_model_turns`（默认 80 轮），杜绝被静默钳制回 20 轮。 |
| [分级并发、未派发事件与双模编辑](#工具调用与文件编辑) | ✅ 已定 | `ToolDescriptor` 声明 `interactive` 解开并行只读；所有未进入执行器的调用（含审批拒绝、权限拦截、嵌套 `AGENTS.md` 写暂缓、`MaxTokens` 残缺调用）统一发携带 `tool_use_id` 与 `name` 的 `ToolCallSkipped` 且不扣已执行工具配额；`FileReadState` 同时驱动 `edit_file` 与 Hunk 级 `apply_patch`。 |
| [结束检查与自主收敛](#结束与交付) | ✅ 已定 | 确立「确定性停滞监测 + 预算逼近软提醒 + `after_final` 严格优先级链（含显式 `stop` Hook）+ `RunEvidenceLedger` 事实账本」四道防线，绝不重造隐形 `PlanEvaluator`。 |
| [预算体系与多 Agent 协作](#预算与子任务) | ✅ 已定 | 遵循 `rove-core` 不依赖 `rove-foundation` 的架构守卫，以底层原子额度 + 宿主统一账本实现父子实时共享预算与双轨时间（`active_execution_ms` / `user_wait_ms`）；内联子任务复用重试、控窗与规划期只读门禁。 |
| [派发前写盘栅栏与恢复契约](#中断与恢复) | ✅ 已定 | 下沉显式 `TraceFence` 确保有副作用工具在 `ToolCallStarted` 落盘并 flush 成功后才执行；`read_file` 在 `ToolExecutionMetadata` 记录 `(path, version, byte_range)` 供重启重建 `FileReadState`；反向恢复按 `compacted_through_seq` 保留近期尾部。 |

## 规划与权限

新任务统一走共享 Agent Loop。用户通过 `/plan` 或模型通过受控工具请求进入规划时，运行时记录进入前的 `ApprovalPolicy`，向本轮对话尾部注入简洁的规划模式切换提示，并在工具执行层开启 `plan_mode_active` 硬门禁。规划期只允许已授权的只读调研与**运行时托管的方案/清单工具**（如 `enter_plan_mode`、`update_plan_draft`、`submit_plan`、`update_plan_todos`），**规划期间彻底禁用通用文件写入与非白名单执行工具**，避免为计划文件开文件系统白名单而污染工作区或绕开工作区边界。

为保证 Prompt Cache 稳定且通过 Rove 的 Agent 能力校验，这里必须落实三项前置约束：
1. **规划工具常驻普通 Agent Schema**：[facade.rs](../../crates/engine/src/engine/facade.rs#L1545) 的 `descriptors_for_agent` 会过滤未出现在 `profile.effective_capabilities` 中的工具。托管规划与清单工具须定义正式 `capability_id`（如 `planning.draft`、`planning.todos`）并默认编入常规 Agent Profile，从第 1 轮起就固定在发送给模型的 `tools` 列表中；进入/退出 Plan Mode **绝不动态增删工具 Schema**。只读 `RunMode::Review` 在[装配期](../../apps/bootstrap/src/assembly.rs#L248)直接剔除规划工具。
2. **所有交互会话统一挂载 `PlanApprovalProvider`**：当前 [apps/api/src/assembly.rs](../../apps/api/src/assembly.rs#L47) 仅在 `approval_policy == ApprovalPolicy::Ask && product_session_id.is_some()` 时才挂接 `ApiPlanApprovalProvider`，导致以 `Auto`（自动编辑）或 `Never` 启动的交互会话切入 `/plan` 后无法弹出方案审阅卡。重构后改为**凡具备交互界面的会话（`product_session_id.is_some()` 或显式声明交互能力的客户端），不论初始 `ApprovalPolicy` 为 `Ask` / `Auto` / `Never`，一律挂载 `PlanApprovalProvider`**。
3. **执行层统一落实 `plan_mode_active` 与提示降噪**：`plan_mode_active` 存入会话运行态并随 `ToolTurnContext` 下传至 [Executor](../../crates/tools/src/executor.rs#L52) 与内联子任务，即便原会话处于 `ApprovalPolicy::Auto` 也会被执行层硬拦截一切非托管写操作。同时借鉴 Pi 计划模式的上下文去噪原则：**仅在进入/退出规划的切换当轮（及全量压缩后的状态回注中）注入模式说明**，不在规划期每一轮重复追加相同的 `[PLAN MODE]` 提示词。

退出规划时，运行时先按 Project Trust、Agent 能力与 Review 限制裁剪可选策略（`offered_modes`），采用用户明确选择的可用策略；未另选时沿用进入前仍有效的策略。交互会话中模型提议进入规划时先请用户确认，用户拒绝后通过工具结果通知模型直接按原要求推进。[现有执行策略](../../crates/foundation/src/execution.rs#L48) · [审批策略与运行模式](../../crates/protocol/src/lifecycle.rs#L24)

运行时保存托管方案草稿，前端按需展示或编辑。复用现有计划身份、修订链和 `approval_id`：用户编辑正文后产生新版本，过期回复无法批准新版。清单通过 `update_plan_todos` 更新并拥有稳定条目 ID，勾选仅代表模型自报进度，真实变更与验证以 `RunEvidenceLedger` 为准。若执行中发现需扩大已批准范围（如改动公共接口），模型须先说明影响并提交修订或请求确认。

### 审阅和上下文

沿用同一任务的调研上下文，在模型下一次决定动作前通过工具结果加入审阅决定，不回头改写既有前缀。触发压缩时由[压缩后状态回注](#三级上下文压力阶梯与近期事务尾部保留)保留生效约束和获批方案。审阅等待期间文件可能被外部修改，写入前仍按 `FileReadState` 版本守卫校验。

当前 Web 只在拒绝时提交批注，API 批准分支丢弃附带反馈，Engine 收到拒绝后直接终止运行（[Web](../../apps/web/chat/PlanApprovalBar.tsx#L191) · [API](../../apps/api/src/jobs.rs#L509) · [Engine](../../crates/engine/src/engine/plan_loop.rs#L248)）。重构后审阅支持三种明确动作：
- **带反馈继续规划（`revise`）**：保持 `plan_mode_active = true`，模型带着整体批注与条目批注修订方案后再次提交；
- **带批注批准（`approve`）**：退出规划、切换至选定 `ApprovalPolicy`，将获批方案版本与附加批注（如“批准修改解析器，但保持公共接口兼容”）一并交还模型推进；若批注与方案直接冲突且边界不清，模型先澄清再改文件；
- **结束讨论（`end_discussion`）**：保留方案草稿与已有调研记录，正常结束本次运行。

若模型在同一回合既调用 `submit_plan` 又请求写文件，运行时仅受理方案提交，同批写操作一律以 `ToolCallSkipped` 返回“等待方案审阅未执行”，待审阅通过后由模型重新发起。

### 无人值守入口

任务开始时根据是否挂载交互式 `PlanApprovalProvider` 明确入口能力：无人值守任务若用户提示词明确要求“先输出方案待确认、不要直接改代码”，则保存托管方案草稿并以待确认状态结束；普通非交互任务按已配置权限直接推进，遇到必须由用户拍板的破坏性分歧则诚实交付已完成部分与待决事项。

## 一轮模型调用

一轮从准备模型输入开始，到决定继续还是结束为止。第一轮遇到限流重发同一份请求算一次额外 HTTP 尝试（`model_attempts`），不增加逻辑轮次（`model_turns`）；模型收到工具或格式错误后重新生成则开启新逻辑轮次。

| 时点 | 当前 Kernel 的入口 | 确定的处理顺序 |
| --- | --- | --- |
| 准备请求 | [before_model_turn](../../crates/core/src/kernel.rs#L248) | 检查取消与剩余额度（含双轨时间截止点），取出本轮已达安全点的补充并按时间序追加，生成必要的单次尾部状态提醒，结合非对称校准值检查窗口并按需执行微压缩或前缀全量压缩，组装 `ModelTurnRequest`。 |
| 等待响应 | [model_turn](../../crates/core/src/kernel.rs#L294) | 固定本轮 `ModelTurnRequest`。先完成本地能力、图片模态与工具 Schema 校验，真正发出请求后再对包含该补充的逻辑轮次上报一次“已应用”。重试前重检取消与截止时间。 |
| 收齐响应 | [after_model_turn](../../crates/core/src/kernel.rs#L327) | 按归一化口径实时入账 `Usage` 并更新 Token 校准器。区分分流：`StopReason::MaxTokens` 优先走截断安全规则（见下表）；可修复格式错误走[修复额度](../../crates/core/src/kernel.rs#L407)；工具走批次预留；纯文本结论进入 `after_final`。 |
| 处理工具 | [tool_turn 与 after_tool_turn](../../crates/core/src/kernel.rs#L438) | 按连续安全只读段与独占串行段调度；真正派发前过最新权限、补充队列与 `TraceFence` 落盘栅栏；未派发调用生成 `ToolCallSkipped` 并退还预留工具额度。整批结果按原请求顺序写入历史。 |
| 收到结论 | [after_final](../../crates/core/src/kernel.rs#L364) | 按严格优先级链依次检查：未消费补充 → 纯文本 `MaxTokens` 续写 → 静默/工具后空尾恢复 → 未提交规划态 / 显式 `stop` Hook → 在同一受控临界区内复核队列并关闭接收通道。 |

### 响应、截断与故障

| 发生的事 | 处理动作 |
| --- | --- |
| 收到文本增量或部分工具参数 | 继续流式显示可见文本。等适配器确认流完整结束且参数可解析后再处理工具，沿用原生工具优先规则。 |
| 未显示输出时限流或瞬时失败 | 复用同一份 `ModelTurnRequest` 有界指数退避重试，睡眠期间响应取消与截止时间。每次尝试计入 `model_attempts`，同一补充消息不重复上报“已应用”。 |
| 已显示输出后断流 | 保留已确认的部分文本并标明中断；**严禁从断流残缺参数派发任何工具或静默重发整轮**。 |
| **响应因 `max_tokens` 截断且含工具调用** | 吸收 **Pi `failToolCallsFromTruncatedMessage` 安全守卫**：流式 JSON 修复器可能拼出表面合法但内容已被截断的残缺参数（如被腰斩的文件内容或命令），**本轮所有工具调用一律禁止执行**，全部生成 `ToolCallSkipped` 错误结果告知模型“输出触及 Token 上限导致参数可能残缺，请精简或拆分后重发”，同时在下一轮按模型上限升级 `max_output_tokens`。 |
| **响应因 `max_tokens` 截断且仅含纯文本** | 摆脱当前 Anthropic `4096` 硬编码（提升默认基线至 `16384`，受模型上限约束）；若纯文本回答被截断且预算允许，升级 `max_output_tokens` 并注入尾部续写提醒（最多 2 次），避免误送入格式修复分支。 |
| 完整响应中有可修复的动作格式错误 | 交回具体解析错误并消耗 `max_model_repairs` 修复额度。 |
| 用户中止流式输出 | 沿用现有[取消文本抢救逻辑](../../crates/engine/src/engine/model_turn.rs#L135)，即使随后收齐了工具调用也绝不派发。 |

[模型响应归一化](../../crates/core/src/model_turn.rs#L47) · [请求重试](../../crates/engine/src/engine/run_loop.rs#L1194) · [Anthropic 默认输出上限](../../crates/models/src/provider/protocols/anthropic.rs#L19)

### 追加要求的边界与工具审批带原因拒绝

用户把消息送入**当前任务**（`CurrentRun` / Steer）时，以运行时接收通道成功入队为界；普通后续排队消息（`Successor` / Follow-up）保持在队列中由下一轮任务领取。主任务接收用户补充，子任务只接收父级约束与发给自身的控制通知。[消息投递](../../apps/api/src/product/routes.rs#L1703) · [运行时接收](../../crates/engine/src/engine/control.rs#L199) · [现有结束检查](../../crates/engine/src/engine/run_loop.rs#L1084) · [运行关闭](../../crates/engine/src/engine/facade.rs#L919)

**补齐工具审批「拒绝并附原因」协议缺口**：现网只有方案审批支持带 `feedback`，而工具审批的 [`ApprovalDecision`](../../crates/protocol/src/lifecycle.rs#L45) 是无载荷 wire 枚举 `{ Approve, Reject }`，[`SubmitApprovalRequest`](../../apps/api/src/types.rs#L160)与 [`PendingToolApproval`](../../crates/foundation/src/types.rs#L168) 均无反馈字段。重构保持 `ApprovalDecision` 的 `"approve" | "reject"` wire 序列化不变，在 `SubmitApprovalRequest`、`ToolApprovalResolution`、`StateIndex` 审批记录以及 Web / Desktop / TUI / GPUI 审批卡片上统一新增可选 **`feedback: Option<String>`**。当用户点击拒绝并填写原因（如“先别改公共接口，只改内部解析”）时，该原因直接写入该调用的拒绝结果消息进入下一轮，无需靠旁路 Steer 强拆审批弹窗。

| 用户补充或干预到达时 | 确定的行为 | 验收时核对 |
| --- | --- | --- |
| 某写操作**已在等待审批** | **不靠旁路补充隐式撤回进行中的审批弹窗**（消除批准点击与旁路撤回的并发竞态，也避免“最后用中文总结”误打断编辑弹窗）。用户要拦截本次写入直接点审批的**「拒绝并附原因（`feedback`）」**；旁路补充留在安全点队列，在本工具结算后按时间序注入。 | 审批结果（含拒绝 `feedback`）与旁路补充各有清晰事件、无竞态覆盖，按时间序一并进入下一轮。 |
| 同批前序工具刚结束，**后续写操作尚未进入审批/派发** | 派发前检查补充队列。若存在未消费的当前任务补充，暂缓同批尚未进入审批/派发的写/执行操作，统一发出 `ToolCallSkipped`（返回“因收到用户新要求未执行”并退还预留工具额度）；已完成的只读结果继续保留。 | 目标文件保持原版本，读取与未执行调用均有配对 `Tool` 消息，未派发调用不污染已执行统计。 |
| 写入已经派发执行中 | 等待当前在途执行返回真实结果，暂缓同批后续尚未派发的写操作；若在途执行被强制中止导致结果未知，按副作用未知中断处理。 | 明确记录写入是否已发生；重启后能定位原调用与待核对路径。 |
| 正在流式输出最终结论期间收到补充 | 将已产出的回答保留为本轮历史（前端仅以 `RunCompleted` 为终态，不因无 tool_call 的 `LlmMessage` 提前锁死界面）。在 `after_final` 锁住 `steer_rx` 检出补充，确认预算允许后直接开启下一轮。 | 整个运行只有一个 `RunCompleted` 终态；用户补充走正常轮次，不消耗自动恢复次数。 |
| `after_final` 已关闭接收通道，或取消/预算耗尽阻止下一轮 | `steer_rx.close()` 后新投递立即返回未受理，保留为待用户确认的未消费消息或明确记录 `SteerDropped` / `MessageNeedsAttention`。 | 同一条消息只有一个确定投递结局，绝不静默丢失。 |

**“已应用”的精确定义**：当前 [run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L1252) 在流循环读到第一项就上报 `SteerApplied`，但第一项可能是本地 [validate_tools](../../crates/core/src/model_turn.rs#L54) 或 `validate_messages` 配置错误。改为**通过全部本地前置校验、实际发起模型请求后**，仅对包含该消息的逻辑轮次上报一次 `SteerApplied` / `MessageAppliedCurrentRun`；限流重试复用同一请求不重复上报。

## 上下文管理、压缩与 Prompt Cache

对照 Rove 现有实现与参考架构，上下文与协议层存在 **7 个系统性根因**，必须在重构中一次性理顺：

1. **消息顺序倒置且每轮漂移**：[ContextManager](../../crates/engine/src/context/manager.rs#L217) 每轮按 `[System, working_memory, compact_summary, retained_history, user(原始任务)]` 拼装——原始任务每轮都被硬挪到所有历史末尾，而 `steer`、`runtime_guidance` 与路径 `scoped.messages` 却插在历史前面（[run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L756)），既让旧指令盖过新补充，又每轮打爆缓存前缀。
2. **多模态附件事后打补丁导致路径分裂与丢图**：[run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L828) 首次组装后往最后一条用户消息挂图片，但[压缩重建后](../../crates/engine/src/engine/run_loop.rs#L920)漏调该函数；[step_runner.rs](../../crates/engine/src/engine/step_runner.rs#L316) 丢弃补充附件；[history_projection.rs](../../crates/engine/src/engine/history_projection.rs#L69) 恢复补充时只还原纯文本。
3. **常态回合原地回改旧工具输出打穿缓存**：[project_history_results](../../crates/engine/src/context/manager.rs#L365) 再次见到同一 `tool_artifact` 时原地改写更早的 `Role::Tool` 消息正文，为了省少量字节把整段历史前缀缓存全部作废。
4. **越过软上限后每轮重复触发全量 LLM 压缩**：[run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L845) 未推进历史压缩游标，超过 80k 软阈值后 `dropped_history_messages > 0` 恒成立，导致此后**每一轮都重跑一次摘要模型并改写前缀摘要**。
5. **协议层缓存缺失、反向分片与 Anthropic 并行工具/用量缺陷**：
   - [AnthropicMessagesProtocol](../../crates/models/src/provider/protocols/anthropic.rs#L58) 未写任何 `cache_control` 断点；其流式解码器（[L379](../../crates/models/src/provider/protocols/anthropic.rs#L379)）只读了未命中缓存的 `input_tokens`，完全丢弃了 `cache_read_input_tokens` 与 `cache_creation_input_tokens`；且 [format_anthropic_message](../../crates/models/src/provider/protocols/anthropic.rs#L147) 未合并连续 `Role::Tool` 消息，并行工具批次在真实 Anthropic API 下会直接触发 400 错误；
   - [OpenAiResponsesProtocol](../../crates/models/src/provider/protocols/openai_responses.rs#L309) 对整个 `(messages, tools)` 哈希生成 `prompt_cache_key`，导致路由键每轮变化，把同一会话打散到不同缓存分片。
6. **跨 crate 模型请求元数据通道缺失**：`Engine` 共享 `Arc<dyn ModelClient>`，但 [`ModelClient::stream`](../../crates/models/src/traits.rs#L155) 只接收 `(messages, tools)`，而架构守卫（[workspace_architecture.rs](../../crates/tests/workspace_architecture.rs#L53) · [L360](../../crates/tests/workspace_architecture.rs#L360)）规定 `rove-models` 零本地依赖且引擎不得绕过 `rove_core::model_turn::run_model_turn`（当前 [compaction.rs](../../crates/engine/src/context/compaction.rs#L921) 还在裸调 `model.stream`）。不补齐请求元数据载体，会话锚点、静态系统分块与单轮 `max_tokens` 升级就无法跨层下传。
7. **Token 估算对中文严重失真且脱离真实用量**：`bytes/4` 对中文散文/注释与紧凑符号往往偏差 2–4 倍，且未计入工具 Schema、图片块及压缩后无实报基线时的固定开销。

### 前缀稳定的 Append-Only 上下文布局

```mermaid
flowchart LR
    S["1. 静态可缓存前缀<br/>基础 System 块 + 固定排序工具 Schema + 会话静态事实"] --> B["2. 压缩边界（可选）<br/>compacted_through_seq 摘要块 + 状态回注"]
    B --> H["3. 只追加时间序对话流<br/>近期保留事务尾部 + 后续 User/Assistant/Tool（原生携带附件）"]
    H --> R["4. 当前回合尾部动态提醒<br/>模式切换单次提示 · 新激活路径 AGENTS.md · 预算/停滞提示"]
```

| 层级 | 内容与稳定规则 | 缓存影响 |
| --- | --- | --- |
| **1. 静态前缀** | 系统主提示、按名称稳定排序的完整工具 Schema 集合（进出 Plan Mode 不增删）、工作区根等运行期不变的静态事实、稳定排序的初始持久记忆索引。 | 整个运行期字节恒定，锁定顶层系统与工具缓存断点。 |
| **2. 压缩边界** | 仅在发生 Tier 2 全量压缩时推进一次 `compacted_through_seq`；以结构化上下文块（**不展开为中间 `Role::System`**）承载前缀摘要与关键状态回注。 | 压缩后立即冻结为新的稳定前缀，直至下一次越限前零变化。 |
| **3. 只追加对话流** | 紧接在 `compacted_through_seq` 之后的保留近期事务尾部与新回合消息；原始任务与用户补充同构携带 `message_id` 与 `content_blocks`。**常态回合绝不回头改写旧工具结果**。 | 每一轮请求严格以前一轮完整对话为字节前缀，最大化增量缓存命中。 |
| **4. 尾部动态提醒** | 仅在状态实际变化或触发阈值时在对话最末尾追加受控 user-role 提醒块（模式切换、首次触达的子目录 `AGENTS.md`、记忆撤回通告、预算/停滞提醒）。 | 变化永远只发生在请求最尾部，不破坏前序数万 Token 的已缓存前缀。 |

**附件与主动记忆擦除不变量**：
- 图片和附件随各自消息原生进入时间序历史，不再依赖事后往“最后一条用户消息”打补丁；模型不支持图片时沿用[附件省略说明](../../apps/api/src/product/attachments.rs#L1795)，崩溃恢复时从持久化附件引用确定性还原。
- 操作者删除或撤回持久记忆后，[ActiveMemoryGuard](../../crates/engine/src/engine/run_loop.rs#L785) 继续对工作记忆、历史投影、压缩摘要输入和 session notes 落盘执行擦除投影；这是唯一允许主动打破受影响历史前缀缓存的安全边界，并在 `PromptBuilt` / 状态事件中显式标明 `cache_break_reason = "memory_invalidation"`。

### 协议层 Prompt Cache、网关亲和与跨协议 `Usage` 归一化

在 `rove-models` 新增零本地依赖的 **`ModelTurnRequest`**（含 `messages`、`tools`、`system_blocks`、`cache_key_anchor`、`max_output_tokens`、`session_affinity`、`disable_continuation`），为 `ModelClient` 提供带默认兼容转发的 `stream_request(&self, request: &ModelTurnRequest)`，经 `rove_core::model_turn::run_model_turn` 统一驱动正常回合、子任务回合与压缩摘要回合：

- **跨协议 `Usage` 强不变量（修复 Anthropic 99% 漏记风险）**：
  - 在 [`rove_models::Usage`](../../crates/models/src/protocol.rs#L751)（及 `kernel::add_usage`）新增 `#[serde(default)] pub cache_creation_tokens: u32`，并规定跨所有协议的统一语义：**`prompt_tokens` 恒等于本轮处理的总输入 Token（`uncached_input + cached_tokens + cache_creation_tokens`）**；
  - OpenAI Chat / Responses 的 `input_tokens` 本身已包含 `cached_tokens`，保持不重复相加；
  - Anthropic 解码器（[anthropic.rs](../../crates/models/src/provider/protocols/anthropic.rs#L379)）必须同时解析 `input_tokens`、`cache_read_input_tokens`（写入 `cached_tokens`）和 `cache_creation_input_tokens`（写入 `cache_creation_tokens`），并令 `prompt_tokens = input_tokens + cache_read_input_tokens + cache_creation_input_tokens`。这样窗口基线校准与 Token 预算在所有厂商下口径完全一致。
- **Anthropic Messages 连续工具结果合并与缓存断点**：
  - **修复并行批次 400 错误**：在 [AnthropicMessagesProtocol::build_request](../../crates/models/src/provider/protocols/anthropic.rs#L45) 中，将相邻的多条 `Role::Tool` 消息**合并为同一条 `"role": "user"` 消息的 `content` 数组**（所有 `tool_result` 块按调用顺序排列，若紧跟同轮尾部提醒文本块则置于 `tool_result` 之后），严格满足 Anthropic 对同一批 `tool_use` 必须在紧随其后的单个 `user` 消息中配齐全部 `tool_result` 的协议要求；
  - `system` 改为分块数组，在静态系统块末尾、`tools` 末尾以及对话倒数第二个稳定回合边界写入 `cache_control: {"type": "ephemeral"}`（总断点严格 ≤ 4，支持配置 5m / 1h TTL）；默认 `DEFAULT_MAX_TOKENS` 从 `4096` 提升至 `16384`（按模型上限裁剪）。
- **OpenAI Responses & 自建网关会话亲和（吸收 PI-Desktop `session-affinity` 经验）**：
  - 废除对 `(messages, tools)` 全量哈希的错误做法，改为由 `cache_key_anchor`（`session_id + agent_profile_hash + tool_signature`，裁剪至 OpenAI 要求的 ≤ 64 ASCII 字符）生成会话期内恒定的 `prompt_cache_key`，默认开启并支持配置 `prompt_cache_retention`；
  - 对用户配置的自建代理/聚合网关（如 LiteLLM、NewAPI、Bifrost、OpenRouter 等非官方直连域名），支持按 provider 兼容策略附带会话亲和头（如 `x-session-affinity`）保证网关后端路由粘性，同时对官方直连域名保持纯净请求体、不注入非标字段；
  - 压缩摘要请求走同一套会话亲和头、`prompt_cache_key` 与 `Usage` 计量出口，并显式标记 `disable_continuation = true` 避免污染服务端会话线程状态。
- **缓存断崖观测**：在 `PromptBuilt` 中记录 `stable_prefix_hash`、`tool_signature`、`compact_boundary_seq`、`cache_key_anchor`、本轮缓存命中/创建量以及预期失效原因（TTL 过期 / 压缩推进 / 记忆撤回），便于自动化检测非预期前缀漂移。

### Token 会计与非对称滚动校准

借鉴 **PI-Desktop `ContextEstimateCalibration`**，解决纯 `bytes/4` 在中文对话、多语言注释与压缩后首轮的严重偏差：

- **有效窗口计算**：按当前模型真实上下文窗口（可由配置收紧）扣除 `max_output_tokens` 输出预留与 `压缩安全缓冲`。
- **双序列非对称动态校准**：
  1. **有实报锚点时（Anchored Trailing Ratio）**：上一轮 provider 实报的归一化 `prompt_tokens` 即为截至上一轮前缀的精确真值；本轮仅对新增尾部消息与图片块做原始估算，并乘以会话内观测到的滚动中位数比率 `trailing_ratio = (real_prompt_tokens - prev_real_prompt_tokens) / raw_trailing_estimate`。采用**非对称安全更新**：发现实际 Token 高于估算（如大量中文或紧凑代码）时**立即上调比率**防爆窗；下调比率需连续多轮样本一致且受 `0.85x` 硬下限保护，异常离群上报自动丢弃。
  2. **无实报锚点时（首轮或刚完成全量压缩后）**：显式计入 `系统提示 + 工具 Schema 完整 JSON 体积` 的实测固定开销（`overhead_tokens`）+ 消息正文（按 ASCII / 非 ASCII 字符分权估算）+ 图片固定 Token 预算。

### 三级上下文压力阶梯与近期事务尾部保留

结合 Claude Code 的分级减压与 PI-Desktop 的**近期事务尾部保留（`recent_window`）**，根除“每轮重压缩”和“压缩后失忆”：

| 层级 | 触发条件 | 执行动作 | 对缓存与持久化的影响 |
| --- | --- | --- | --- |
| **Tier 0：常态只追加** | 校准后占用低于软上限 | 完全不改写任何既有历史消息，吃满增量 Prompt Cache。 | 缓存命中率最高，零额外延迟。 |
| **Tier 1：冷/热感知微压缩（Microcompact）** | **冷缓存机会窗口**（距上次响应已超缓存 TTL 且有较早大块产物），或**热缓存高压窗口**（逼近软上限，且折叠旧大块产物可一次性释放显著空间，如 ≥ 20k Token / 15% 窗口） | **不调用模型**：将早于最近 $K$ 个完整事务回合组、且已落盘 `ToolArtifactStore` 的大体积可回收工具输出（`read_file`、`run_shell`、`search_code`、`list_directory`、`glob_paths`）折叠为含 `artifact_id`、路径/命令摘要与原字节数的占位符，并**冻结微压缩水位线**。若热缓存期可释放空间不足阈值，则跳过 Tier 1 直接走命中热缓存的 Tier 2，**避免热缓存期连续两次破前缀**。 | 零模型调用；冷缓存期零破缓存代价；原始输出仍在 `ToolArtifactStore` 可按引用重读。 |
| **Tier 2：前缀全量压缩 + 保留近期事务尾部** | 经 Tier 1 仍达自动压缩阈值，或用户主动 `/compact` | 1. **切分前缀与近期活跃尾部**：按原子事务单元（`Assistant(tool_calls)` + 全部配对 `ToolResult`，剔除已中止/无配对残缺项）切分，**原样保留最近 $M$ 个事务单元**（受尾部 Token 预算约束），仅对 `<= compacted_through_seq` 的更早前缀生成摘要；<br>2. **优先 Cache-Sharing Fork**：原样复用主对话静态 `system`、`tools` 与前缀消息（**不提前脱水前缀图片、绝不修改 `tool_choice` 以免破坏工具缓存前缀**），在末尾追加明确禁调工具的结构化摘要指令；**一旦流中监测到 `ToolUseStart` 或遇限流/不支持缓存，立即中止并降级**到现有有界 JSON 序列化摘要（[compaction.rs](../../crates/engine/src/context/compaction.rs#L987)，降级路径先将图片脱水为 `[image]`）；<br>3. **持久化推进 `compacted_through_seq`**：通过 `HistoryProjector` 向 `trace.jsonl` 写入携带 `compacted_through_seq` 的 `HistoryItem::Compacted`，彻底杜绝后续回合重复压缩；<br>4. **结构化状态回注**：在摘要块内按预算回注当前获批/草稿 Plan、生效中的用户补充约束、已激活路径 `AGENTS.md` 清单及变更工作集摘要（因近期事务尾部已原样保留，无需像 Claude Code 那样盲目重读磁盘整文件）；<br>5. 全程通过 `ActiveMemoryGuard` 擦除投影，保留 3 次连续失败熔断器与冷却退避。 | 压缩请求本身可命中主对话热缓存（省 80%+ 输入成本）；压缩后形成「摘要块 + 近期事务尾部」新稳定前缀，不断裂当前改码排错节奏。 |
| **Tier 3：PTL 紧急降级（Prompt Too Long）** | provider 实报 `ContextLengthExceeded` | 按原子事务单元剥离最早 20% 历史或截断单条超大未留存输出，最多自动重试 2 次；仍超限时明确指出超限部分并优雅终止。 | 防止会话陷入不可恢复的 400 死循环。 |

### 上下文与缓存验收场景

- **5 轮混合操作前缀零漂移 + Anthropic 并行配对**：连续执行并行 `read_file`、单次 `edit_file`、重读同一文件、进入含嵌套 `AGENTS.md` 子目录、进出 Plan Mode，验证静态前缀哈希、工具签名、既有历史字节与 OpenAI `prompt_cache_key` 零漂移；Anthropic 请求中同一批多个 `Role::Tool` 被合并进单个 `user` 消息，且归一化 `Usage.prompt_tokens` 准确包含 `cache_read + cache_creation + uncached`。
- **中文对话 Token 校准防爆窗**：用大段中文需求与代码注释驱动多轮回合，验证非对称校准器在首轮实报 `Usage` 后立即上调 `trailing_ratio`，在真实窗口耗尽前准时触发压缩。
- **冷/热微压缩与 `compacted_through_seq` 尾部保留**：构造越过软上限的长对话，验证热缓存下不会因微小收益无谓打穿缓存；触发 Tier 2 后，`<= compacted_through_seq` 的前缀被摘要替代，最近活跃的 `edit + test` 事务回合原样保留，随后 3 轮不再重复触发压缩；模拟摘要模型误发 `ToolUseStart`，验证立即无缝降级至有界确定性摘要。
- **记忆撤回不回流与 PTL 自救**：撤回持久记忆后执行压缩与落盘笔记，确认被删内容零残留；模拟 `ContextLengthExceeded` 与连续 3 次摘要失败，验证原子事务裁头自救与熔断器生效。

## 工具调用与文件编辑

对照 Rove 现有实现与参考架构，工具调度与文件编辑层需要一并解决 **6 个核心问题**：

1. **交互会话并行只读被误杀**：[can_run_parallel_batch](../../crates/engine/src/engine/tool_turn.rs#L283) 写死了 `self.input_provider.is_none()`，导致所有正常 Web / Desktop / TUI 会话连并行 `read_file`、`search_code`、`glob_paths` 都被迫全串行；混合批混入一个写工具就整批退化串行，且并行分支（[L627](../../crates/engine/src/engine/tool_turn.rs#L627)）无并发上限。
2. **串行失败直接 `break` 导致实时历史与恢复历史分裂**：普通串行分支遇错直接[跳出循环](../../crates/engine/src/engine/tool_turn.rs#L839)丢弃同批剩余调用，而带命令 Hook 的分支却调 `defer_tool_turn` 补结果（[L647](../../crates/engine/src/engine/tool_turn.rs#L647)），导致实时对话缺少配对结果、重启时又被误判为未知中断。
3. **未派发调用伪造 `ToolCallStarted`，而直接删掉又会打断 `tool_use_id` 映射**：[defer_tool_turn](../../crates/engine/src/engine/tool_turn.rs#L137) 先发 `ToolCallStarted` 再发 `ToolCallFailed`，污染执行统计与恢复判定；但同时 [`ToolCallFailed`](../../crates/foundation/src/events.rs#L221) 本身**不携带 `tool_use_id` 和 `name`**，[HistoryProjector](../../crates/engine/src/engine/history_projection.rs#L86)、[RunArtifactRecorder](../../crates/state/src/state/artifacts.rs#L360) 与 [TUI 视图](../../apps/cli/src/terminal/view.rs#L756) 全靠前置 `ToolCallStarted` 记录映射——若未派发调用简单停发 `ToolCallStarted` 却仍发旧 `ToolCallFailed`，生成的 `Tool` 消息将丢失 `tool_use_id` 并直接引发下一轮模型 400 报错。
4. **嵌套 `AGENTS.md` 首次触达不分读写一律打回整批**：[run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L1011) 首次遇到子目录 `AGENTS.md` 时对纯 `read_file` 也执行 `defer_tool_turn` 打回重跑，白白浪费一整轮模型调用并重复扣减工具预算。
5. **`edit_file` 与 `apply_patch` 手抄哈希摩擦过高**：常规不带 `offset/limit` 的 [FsReadTool](../../crates/tools/src/fs.rs#L207) 返回纯文本、不输出 `observation_id/version`，但 [EditFileTool](../../crates/tools/src/coding.rs#L53) 和 [ApplyPatchTool](../../crates/tools/src/apply_patch.rs#L20) 却强制模型手抄它们，且 `apply_patch` 要求先读完整个大文件才能打局部补丁。
6. **`run_shell` 大输出未纳入产物留存**：[retain_eligible_output](../../crates/tools/src/executor.rs#L133) 遗漏了最易产生长编译/测试日志的 `run_shell`。

### 分级并发调度、`ToolCallSkipped` 闭环与路径指令读写分流

首版坚持**等待完整模型响应后再分批派发**（保障 `LlmMessage` 落盘、`MaxTokens` 截断拦截与整轮重试的确定性）。完整响应到达后，按以下流水线调度：

```mermaid
flowchart LR
    M["完整模型响应<br/>校验非 MaxTokens 截断"] --> P["按安全与资源分级切分<br/>(partition_tool_calls)"]
    P --> R["连续安全只读并发段<br/>上限 8 · 互不短路 · 新路径 AGENTS.md 顺带激活"]
    P --> W["独占串行段<br/>路径写门禁 → 审批(可带 feedback 拒绝) → TraceFence → 写锁执行"]
    R --> O["按原请求顺序汇总完整配对结果<br/>未派发统一走 ToolCallSkipped 并退还预留配额"]
    W --> O
```

- **解开交互会话并行只读 + 类别并发上限**：在 `ToolDescriptor` 新增 `#[serde(default)] pub interactive: bool`（仅 `request_input` / `ask_user` 等需中途请求用户输入的工具为 `true`）。凡满足 `!destructive && parallel_safe && !interactive && pre_hook_count == 0` 且当前未受 `plan_mode_active` 禁用者，**无论会话是否挂载 `input_provider` 均可并行**。吸收 PI-Desktop `host-core` 的分级限流思路，只读并发段受有界信号量控制（默认 `max_parallel_reads = 8`），单个读取失败不阻断同段其他独立读取；`run_shell`、写入工具与 MCP 工具保持独占串行。
- **嵌套 `AGENTS.md` 读写分流（省轮次且守安全）**：当批次首次触达包含未激活嵌套 `AGENTS.md` 的子目录时：
  - **安全只读调用直接放行执行**，同时激活该路径 overlay 并在本轮工具结果尾部附带该目录 `AGENTS.md` 内容——模型一次往返同时拿到文件内容和目录规范；
  - **写/执行类调用（`destructive == true`）**若目标路径命中尚未向模型展示过的嵌套 `AGENTS.md`，则激活该 overlay 并对该写调用及后续依赖调用发出 `ToolCallSkipped`（提示“已加载目标目录 `AGENTS.md` 规范，请核对规范后重新发起修改”），既不让模型在未读目录规则前盲写，也不浪费只读回合。
- **彻底理顺 `ToolCallStarted` vs `ToolCallSkipped` 生命周期**：
  - **凡未真正进入执行器的调用，一律以 `StreamEvent::ToolCallSkipped` 收口**：涵盖整批 `MaxTokens` 截断拦截、能力/权限不足、Plan Mode 禁写、嵌套 `AGENTS.md` 写暂缓、用户审批拒绝（含拒绝 `feedback`）、前序串行工具失败短路、以及派发前检测到未消费用户补充暂缓。
  - `ToolCallSkipped` 自身完整携带 `{ call_id, tool_use_id, name, reason, status }`（`status` 区分 `Rejected` / `Skipped` / `Blocked`）：`HistoryProjector` 直接据此生成带正确 `tool_use_id` 与 `tool_name` 的配对 `Role::Tool` 消息（**彻底消除无 `ToolCallStarted` 导致 `tool_use_id` 丢失的 400 隐患**），同时退还 Kernel 预留但未实际执行的工具配额，不计入“已派发工具数”与静默检测。
  - 审批顺序明确为：需要用户审批的调用先发 `ToolCallApprovalNeeded`；用户拒绝则发 `ToolCallSkipped`（附用户 `feedback`）；用户批准（或无需审批）并通过全部前置校验后，才经 `TraceFence` 落盘 `ToolCallStarted` 并获取 `WorkspaceWriteLock` 执行（审批等待期绝不持写锁）。同步更新 `RunArtifactRecorder` 与 TUI / GPUI / Web 时间线按 `call_id` 兼容先 `ToolCallApprovalNeeded` 后 `ToolCallStarted` / `ToolCallSkipped` 的状态流转。

### 双模零摩擦文件编辑：运行时 `FileReadState`（赋能 `edit_file` 与 Hunk 级 `apply_patch`）

吸收 Claude Code 的无哈希参数体验与 Codex-rs 的多文件 Hunk `apply_patch` 生产力，同时保留 Rove 基于内容 SHA256 与读取区间校验的高安全性：

- **Agent 私有 `FileReadState` 账本**：按 `(run_id, agent_id, workspace_root, canonical_path)` 严格隔离记录本 Agent 实际读过的文件 SHA256 `version` 与合并后的字节覆盖区间列表 `Vec<Range<usize>>`。其他任务、子 Agent、代码搜索结果、目录列表和压缩摘要均**不能**写入本 Agent 的 `FileReadState`。
- **自然统一的 `read_file` 输出与可恢复元数据**：`read_file` 支持常规整读与分页读取，向模型返回自然易读内容，同时在内部更新 `FileReadState`，并将结构化的 `FileObservationFact { path, version, byte_start, byte_end, total_bytes }` 写入 `ToolExecutionMetadata`（随 `ToolCallCompleted` 落入 `trace.jsonl`，不膨胀模型可见正文），为崩溃恢复提供精确的哈希与区间依据。
- **双模写入简化契约（向下兼容旧参数）**：
  - **`edit_file`**：主参数简化为 `(path, old_text, new_text, replace_all?: bool)`，`observation_id` / `version` 降级为可选兼容字段；适用于单文件快速精确替换。
  - **`apply_patch`（保留 Codex `*** Begin Patch` 多文件 Hunk 语法）**：去掉必填的 `observations` 手抄数组（降级为可选兼容字段），主参数仅需 `{ patch }`；保留 [patch_preflight.rs](../../crates/tools/src/patch_preflight.rs#L40) 的路径规范化、大小写/NFD 冲突和父子路径预检，同时**解除“修改大文件前必须先读完整个文件”的人为限制**——对 `Update File` 仅要求每个 Hunk 在当前文件中的匹配字节区间已被本 Agent 的 `FileReadState` 覆盖（`Delete File` 与 `Move` 校验已读最新 `version`，`Add File` 校验目标不存在）。
  - **`write_file` / `delete_path`**：覆盖或删除已有文件同样由 `FileReadState` 校验已读最新版本，新建文件校验目标不存在。
- **四重零妥协守卫与连续编辑偏移平移**：
  1. 本 Agent 未通过 `read_file` 读过该路径 → 拒绝修改并提示先读取；
  2. 磁盘当前 SHA256 `current.version != observed.version`（如审批等待期用户/格式化器/其他任务改了文件）→ 100% 拦截版本冲突，要求重读合并；
  3. `edit_file` 匹配区间或 `apply_patch` Hunk 匹配区间未落在 `covered_ranges` 并集内 → 拒绝盲改并指出需补读的行/字节范围；
  4. 写入成功后，**立即将本 Agent 对该文件的 `observed.version` 刷新为 `after_version`，并将编辑点之后的已读字节区间按长度变化 `±Δ` 自动平移**，使同一 Agent 在大文件不同位置连续编辑时既无需重复重读，也不会因行号偏移误判覆盖范围。
- **`run_shell` 大输出留存与脱敏**：将 `run_shell` 纳入 [retain_eligible_output](../../crates/tools/src/executor.rs#L133)，超长日志经 `local_tool_output_sensitivity` 确认无敏感凭据后落盘 `ToolArtifactStore`，向模型返回可读头尾摘要与 `artifact_id`，支撑 Tier 1 微压缩按引用折叠。

### 工具与文件编辑验收场景

- **交互会话混合批并发 + 路径指令读写分流**：在挂载 `input_provider` 的会话中返回 `[read sub/a.rs, read sub/b.rs, edit sub/a.rs]`（`sub/AGENTS.md` 尚未激活），验证两次 `read` 并行完成并顺带在尾部注入 `sub/AGENTS.md`，而同批尚未获知该目录规范的 `edit sub/a.rs` 以 `ToolCallSkipped` 暂缓且退还工具配额，历史结果严格保持 3 条配对顺序。
- **审批带原因拒绝与 `tool_use_id` 完整性**：在 `Ask` 模式下拒绝一次 `edit_file` 并填写 `feedback: "不要改公开结构体字段"`，验证不产生 `ToolCallStarted`、产生携带 `tool_use_id` 与该反馈的 `ToolCallSkipped`，下一轮 Anthropic / OpenAI 请求均生成合法 `tool_result` / `function_call_output` 且无 400 错误。
- **大文件分段读取 + Hunk `apply_patch` + 连续编辑区间平移**：对 3000 行大文件只分段读取前 200 行与末尾 200 行，直接调用无 `observations` 参数的 `apply_patch` 修改这两处 Hunk 成功（尝试修改未读的中间第 1500 行则被精准拦截）；随后对末尾已读区继续二次 `edit_file`（尽管前段插入导致字节偏移变化），验证区间平移生效、无需重读即可通过；外部篡改磁盘内容后再次编辑则被 SHA256 守卫拦截。
- **`MaxTokens` 截断工具硬拦截**：Fake 模型返回 `StopReason::MaxTokens` 且带 2 个工具调用，验证 2 个调用全部走 `ToolCallSkipped` 不落盘任何副作用，下一轮升级输出上限让模型重发。

## 预算与子任务

对照 Rove 现有实现后，预算计量、配置传递与多 Agent 协作层存在 **7 个真实问题**：

1. **`max_steps = 20` 沿装配链静默钳制新路径模型轮次**：除了 [`ExecutionBudgetLimits::from_max_steps`](../../crates/foundation/src/execution.rs#L134) 外，[bootstrap/assembly.rs](../../apps/bootstrap/src/assembly.rs#L116) 和 [api/assembly.rs](../../apps/api/src/assembly.rs#L193) 把默认 `max_steps = 20` 传入了 `OperatorConstraints.max_steps_cap`，导致 [agents/validation.rs](../../crates/agents/src/validation.rs#L633) 拒绝任何 `> 20` 的 Agent 配置并将 `profile.max_steps.effective` 压为 `20`，最终在 [facade.rs](../../crates/engine/src/engine/facade.rs#L1513) 的 `execution_policy_for_agent` 中把 `React` 路径的 `max_model_turns` **静默砍回 20 轮**。
2. **恢复时墙钟时间归零，且直接路径从未检查 `max_wall_time_ms`**：[refresh_wall_time](../../crates/foundation/src/execution.rs#L346) 用 `self.started.elapsed()` 覆写 `wall_time_ms` 丢失前段耗时；且 [run_unplanned_loop](../../crates/engine/src/engine/run_loop.rs#L494) 全程未调用墙钟检查。
3. **内联子任务绕过父级 Token / 轮次 / 时间预算且滞后结算**：[SubRunSpawner](../../crates/engine/src/engine/subrun.rs#L211) 仅共享 `SharedToolBudget`，模型轮次用独立上限 16–64，且 [run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L618) 直到父运行结束才汇总 `subagent_usage_ledger`。
4. **内联子任务裸调模型（无重试/无控窗）且硬编码 `RunMode::Normal`**：[SubagentKernelHost](../../crates/engine/src/engine/subrun.rs#L437) 绕过重试策略直传全量 `state.history.clone()`，且未继承父级 `run_mode` 与 `plan_mode_active`。
5. **压缩摘要的 Token 用量被丢弃**：[generate_summary](../../crates/engine/src/context/compaction.rs#L943) 直接忽略 `ModelEvent::Usage`。
6. **用户审批等待与活跃执行时间混算**：交互任务中用户审阅方案或离开座位时按墙钟硬限计费会误杀正常任务。
7. **评测分段恢复合并丢弃前段 Token 与耗时**：[merge_run_reports](../../apps/bench/src/runner.rs#L681) 粗暴拼接 `trace.jsonl` 且只累加 `steps/tool_calls/tool_failures`，丢掉前段 `total_usage`、`model_turns` 与耗时。

### 统一预算账本与跨 crate 边界设计

严格遵守 [workspace_architecture.rs](../../crates/tests/workspace_architecture.rs#L68) 中 **`rove-core` 不得依赖 `rove-foundation`** 的单向依赖规则：
- 在 `rove-core` 保持轻量的纯原子配额原语（升级 `SharedToolBudget` 为支持预留与**未派发退还 `release_unexecuted`** 的原子计数器，使 `ToolCallSkipped` 不虚扣已执行工具配额，而已派发调用绝不回退）；
- 在 `rove-engine` 维护父任务与所有内联子任务共享的原子 **`SharedRunBudget`**（封装 `rove-foundation` 的 `ExecutionBudgetLimits` / `ExecutionBudgetUsage`），在主循环与子循环的 `before_model_turn`、`after_model_turn`、`tool_turn` 中实时原子结算，恢复时从持久化快照继承累计消耗。

| 维度 | 预留、退还与实时结算规则 | 默认策略与全链路解耦 |
| --- | --- | --- |
| **模型轮次与尝试** | 请求前原子预留逻辑轮次；**逻辑轮次（`model_turns`）**与**底层 HTTP 尝试（`model_attempts`）**分开计量（限流重试只计 `model_attempts`；修复、压缩、空尾恢复、子任务轮次按用途分项记录）。 | **全链路解耦 `max_steps` 与 `max_model_turns`**：`AppConfig`、`ProductModelConfig`、`OperatorConstraints`（新增 `max_model_turns_cap`）、`AgentDefinition` 与 `execution_policy_for_agent` 彻底拆开两个维度；统一循环默认 `max_model_turns = 80`，旧 `max_steps = 20` 仅约束显式 `PlanReact` 的步骤尝试数。 |
| **Token 与费用** | 主回合、重试、压缩摘要、内联子任务**单轮结束立即按归一化 `Usage` 实时入账**（分别记录 `prompt_tokens`、`completion_tokens`、`cached_tokens`、`cache_creation_tokens`、`total_tokens`）；达上限前拒绝开启新轮次。 | 仅在具备权威价格表（含缓存读写倍率）且 provider 实报完整时置 `cost_enforced = true` 执行 `max_cost_microunits`；缺价格或用量不全时显式标记 `cost_unknown` / `usage_incomplete`。 |
| **工具调用** | 整批（含关联 `pre_tool`/`post_tool` 命令 Hook）在派发前原子预留，预算不足则整批拒绝；执行期因短路/审批拒绝/补充暂缓而走 `ToolCallSkipped` 的**未派发调用退还预留槽位**，已派发调用无论成败均计入消耗。 | 在预算快照与报告中清晰分列：`requested_calls`、`dispatched_calls`、`skipped_calls`、`succeeded_calls`、`failed_calls`。 |
| **双轨时间预算** | 分段持久化累加三项耗时：`active_execution_ms`（模型流 + 重试退避 + 工具/Hook/子任务执行）、`user_wait_ms`（工具审批 / 方案审阅 / `InputNeeded` 等待期暂停活跃计时）、`offline_gap_ms`（进程停机至恢复间隔）。修复墙钟计算为 `prior_ms + current_segment_ms`，并把剩余截止时间联动注入所有在途请求、退避睡眠与工具执行。 | **交互会话**默认启用 `max_active_time_ms`（用户看方案或离开座位不误杀）；**无人值守 / Bench** 同时强制执行 `max_wall_time_ms` 端到端截止上限（不含跨重启离线间隔）。 |

**评测与跨重启累计口径**：保持每个 `run_id` 目录下的原始 `trace.jsonl` 与 `report.json` 不可变（不再覆写拼接原始文件）。聚合指标沿 `resumed_from_run_id` 链按 `(run_id, event_seq)` 去重逐段累加全部 Token、缓存明细、轮次、工具与双轨耗时；若恢复链缺段，显式标记 `incomplete_segment_chain = true`。

### 多 Agent 协作：内联委派 vs 独立协作

| 机制 | 适用场景 | 预算、取消与上下文隔离规则 |
| --- | --- | --- |
| **内联委派（`task` 工具，[subrun.rs](../../crates/engine/src/engine/subrun.rs#L190)）** | 单次工具调用内的短程子任务（跨模块调研、定位根因、局部验证） | - **实时共享父预算**：挂载父任务的 `SharedRunBudget`；子任务可用轮次取 `min(request.max_turns, DEFAULT_MAX_TURNS, parent_remaining_turns)`，每轮结束立即扣减父账本，超限即停。<br>- **同质内核能力**：复用 `run_kernel_model_turn`（享有 `ProviderRetryPolicy` 限流重试与 `ModelTurnRequest` 缓存锚点）及有界上下文窗口保护（支持子任务微压缩防 400 爆窗），严格继承父级 `run_mode` 与 **`plan_mode_active`**。<br>- **严格状态隔离**：拥有独立 `FileReadState`（不替父任务豁免先读后改）与独立对话上下文（仅向父任务回传精简结论、变更路径摘要与结构化用量）；禁止递归 `task`；父取消级联取消子任务，保留 `SubagentRegistry` 单子任务定向停止。<br>- **规划期只读与并发调研**：父任务 `plan_mode_active == true` 时，执行层强制拦截子任务一切写/执行工具；显式声明为只读且无交互的 `task` 调用可在受控上限（如最多 3 路）下并行调研。 |
| **独立协作任务（[Durable Collaboration](../architecture.md#durable-collaboration-groups)）** | 长程、可独立恢复或跨工作树管理的协作任务组 | 拥有独立会话、独立预算配额、检查点与恢复链；若共享同一工作区，写入受进程级 `WorkspaceWriteLock` 与各自私有 `FileReadState` 内容哈希双重保护；**规划期间禁止启动实施型协作子任务**。 |

### 预算与子任务验收场景

- **默认 80 轮不被 `max_steps = 20` 钳制**：在默认配置与激活常规 `AgentDefinition` 下启动统一循环任务，验证有效 `max_model_turns` 为 `80` 而非 `20`；显式 `plan_react` 任务仍保持 `20` 步上限。
- **双轨耗时与跨重启累加**：运行消耗 5 秒活跃耗时后进入审批弹窗停留 30 秒，批准后再中断重启续跑，验证 `active_execution_ms` 不计入 30 秒用户等待且重启后从前段耗时继续累加；直接路径设置 `max_wall_time_ms` 超时可立即中断在途流并诚实收口。
- **子任务实时扣账 + 规划期硬禁写 + 未派发退额**：父任务仅剩少量 Token/轮次时委派 `task`，验证子任务单轮超限立即停止；父任务在 `Auto` 策略下进入 `/plan` 后委派 `task`，验证子任务尝试 `write_file` / `run_shell` 被执行层 100% 拦截；批次因补充暂缓产生的 `ToolCallSkipped` 准确退还未执行工具配额。

## 结束与交付

对照 Rove 现有实现后，收尾与收敛层存在 **5 个真实缺口**：

1. **缺少停滞检测与预算逼近收尾提醒**：[UnplannedKernelHost::after_tool_turn](../../crates/engine/src/engine/run_loop.rs#L1066) 为空实现，模型陷入重复错误或临近预算耗尽时无任何引导，空转至硬上限后被粗暴截断。
2. **直接路径传给 `Finalizer` 的证据为空**：[run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L642) 传入 `revisions: &[], records: &[]`，导致异常进入 `FinalizationMode::Deterministic` 时丢失已做改动与测试验证事实。
3. **静默回复检测漏掉“工具后空尾回答”且插入中间 `Role::System`**：[SilentTurnObservation::is_silent](../../crates/engine/src/engine/recovery.rs#L289) 要求 `!self.tool_call_started`，做完工具后最终回答为空会直接放行交白卷；且 [run_loop.rs](../../crates/engine/src/engine/run_loop.rs#L1109) 往对话中间压入 `Message::system(SILENT_TURN_NUDGE)` 破坏消息角色规范与缓存。
4. **缺少受控的 `stop` 验证钩子**：[CommandHookConfig](../../crates/tools/src/hooks/command.rs#L8) 仅有 `pre_tool` / `post_tool`。
5. **自然语言核验易滑回“隐形 Evaluator”**：若靠启发式规则猜测自然语言里的“指定测试”，极易误伤纯问答或变相重造 `PlanEvaluator`。

**核心原则**：**运行时只拦截确定性硬信号与显式配置的验证门禁，语义级完成判断交还给模型**；同时用客观事实账本兜底一切正常与异常交付。

### 四道确定性收敛防线

```mermaid
flowchart TD
    T["工具回合结束<br/>(after_tool_turn)"] --> S["1. 确定性停滞监测<br/>重复失败签名 / 同版本同区间重读 / 未验证编辑震荡"]
    S --> W["2. 预算逼近软提醒<br/>剩余轮次或预算跌破收尾窗口时单次提醒"]
    W --> M["下一轮模型调用"]
    M -->|Action::Final 正常结束| AF["3. after_final 严格优先级链"]
    AF -->|1. 有当前任务新补充且有预算| M
    AF -->|2. 纯文本 MaxTokens 截断续写| M
    AF -->|3. 静默或工具后空尾回答恢复| M
    AF -->|4. 未提交规划态 / 显式 Stop Hook 要求修复| M
    AF -->|5. 临界区复核并原子关闭补充通道| FIN["4. RunEvidenceLedger 驱动交付<br/>正常 Direct 附账本 / 异常 Deterministic 诚实汇总"]
```

1. **`after_tool_turn` 确定性停滞监测（只看精确事实签名，绝不按工具名误伤连续读文件）**：
   - **重复失败签名**：连续 3 次出现相同的 `(tool_name, normalized_target_or_cmd_hash, error_code_or_exit_code)`；
   - **无效重读**：目标文件 `version` 未变，却连续重复读取同一路径的相同字节区间；
   - **编辑震荡**：同一文件在未执行验证命令的情况下反复改回历史已出现过的内容哈希（`H1 → H2 → H1`）。
   - **两段式有界引导**：首次命中注入一次尾部客观事实提醒，引导换思路或指出阻塞；若此后继续无新进展（无新文件版本、无新有效观察），再发一次收敛提醒要求直接总结阻塞并结束。
2. **预算逼近优雅收尾提醒**：剩余逻辑轮次（或 Token / 活跃时间额度）跌破收尾窗口（如最后 2 轮或剩余 10%）时，注入**恰好一次**尾部收尾提醒，要求模型停止铺开新调查，汇总已完成改动、当前验证状态与未完成项。
3. **`after_final` 严格优先级链**（仅对正常 `Action::Final` 触发，**API 错误、限流、认证失败与 PTL 绝不进入此链**）：
   - **优先级 1 — 当前任务未消费补充（Steer）**：有补充且预算允许时直接续跑下一轮，消耗正常轮次，不占自动恢复配额。
   - **优先级 2 — 纯文本输出截断（`StopReason::MaxTokens`）**：无工具调用但回答被输出上限截断且有预算时，升级 `max_output_tokens` 并注入尾部续写提示（最多 2 次）。
   - **优先级 3 — 静默或工具后空尾回答**：无论“零工具零可见文本”还是“执行过工具但最终文本为空”，有预算时均以**尾部 user-role 受控提醒**（不再插入中间 `Role::System`）恢复最多 1 次，并记录 `ExecutionDegraded`。
   - **优先级 4 — 未提交规划态 / 显式 `stop` 命令 Hook**：若 `plan_mode_active == true` 且尚未提交或结束讨论，提醒调用托管方案工具或向用户确认；若受信任项目配置了 `stop` Hook（扩展 [CommandHookConfig](../../crates/tools/src/hooks/command.rs#L8)，同样受 Project Trust、`CAP_HOOKS_EXTENSIONS`、超时与工具配额约束，`Review` 与 `plan_mode_active` 期间禁用）：返回 `prevent_continuation` 则立即终止并记录原因；返回 `blocking_feedback` 则把确定性错误输出作为尾部反馈退回模型修复（传入 `stop_hook_active = true`，单次运行最多触发 2 次、同一失败签名最多 1 次，且**绝不重置压缩熔断器与 PTL 计数器**）。
   - **优先级 5 — 原子关闭通道并完成**：在同一 `steer_rx` 锁临界区内确认队列为空并调用 `close()`，返回 `KernelFinalAction::Complete`。纯问答与代码解释任务单轮回答一次放行，零额外模型调用。
4. **运行事实账本（`RunEvidenceLedger`）驱动诚实交付**：
   - 从规范化事件流实时沉淀：每个变更文件的规范路径与前后 SHA256 版本、每次验证命令的退出码及**相对最新文件修改的新鲜度（`fresh` 修改后通过 / `stale` 修改前跑过但修改后未重跑 / `failed` 失败）**、以及权限拒绝/降级/副作用未知项；
   - 正常结束走 `FinalizationMode::Direct`，保留模型回答并将账本写入 `FinalizationRecord`；取消、权限阻塞、预算耗尽、模型错误或未知中断走 `FinalizationMode::Deterministic`（[Finalizer](../../crates/engine/src/planning/finalizer.rs#L52)），基于账本客观输出已完成修改、真实测试新鲜度与终止原因，绝不凭旧版通过记录宣称新版已验证。

## 中断与恢复

对照 Rove 现有实现后，持久化与崩溃恢复层存在 **4 个必须在设计层闭合的缺口**：

1. **拉式流下 `append_trace` 吞掉写盘错误，无法形成真正的派发前写盘栅栏**：在 [facade.rs](../../crates/engine/src/engine/facade.rs#L1449) 与 [`append_trace`](../../crates/engine/src/engine/facade.rs#L1578) 中，外层轮询拿到 `ToolCallStarted` 后用 `let _ = tw.append(&persisted)` 忽略写盘结果，而内层 `run_tool_turn` 生成器在下一轮 poll 时无条件继续执行工具；即便是子任务的确认通道（[subrun.rs](../../crates/engine/src/engine/subrun.rs#L250)），当前 [tool_turn.rs](../../crates/engine/src/engine/tool_turn.rs#L541) 也在 `yield` 后立刻回发确认而未检查磁盘落盘结果。
2. **恢复器无法区分“未派发”与“已派发但结果丢失”**：[close_unresolved_tool_calls](../../crates/state/src/state/initial_history.rs#L252) 只比对 `Assistant.tool_calls` 与 `Tool` 消息，把 `LlmMessage` 落盘后、派发前崩溃的调用也一律标成副作用未知。
3. **`HistoryItem::Compacted` 倒序扫描会误删保留的近期对话尾部**：[initial_history.rs](../../crates/state/src/state/initial_history.rs#L229) 从 `trace.jsonl` 文件末尾倒序扫描时一遇到 `HistoryItem::Compacted` 就直接 `break`，而压缩保留的近期事务尾部在 `trace.jsonl` 中位于压缩事件**之前**（较小 `seq`），直接复用旧逻辑会在重启后把保留尾部全部截断丢光；且生产 `HistoryProjector` 目前尚未输出 `HistoryItem::Compacted`，[history.rs](../../crates/core/src/history.rs#L72) 还会把它展开为中间 `Role::System`。
4. **`FileReadState` 重建缺少已读哈希/区间持久化，且旧 `plan_react` 在途任务需隔离恢复**：常规 `read_file` 纯文本结果不含文件 SHA256 与字节区间，若不在事件元数据中记录则重启后无法重建 `FileReadState`；同时 [RuntimeIdentity](../../crates/foundation/src/runtime_identity.rs#L181) 绑定了创建时的 `execution_policy`，在途旧任务绝不能被强拉进新循环。

### 持久化栅栏与恢复规则

恢复继续以 `trace.jsonl`（权威事件与显式历史流）和 `task_state.json`（检查点快照）为真相源，`report.json` 仅为派生摘要。[恢复链接](../../crates/state/src/state/initial_history.rs#L350) · [检查点核对](../../crates/state/src/state/reconcile.rs#L52)

- **显式 `TraceFence` 派发前落盘栅栏（适配异步流模型）**：
  - 将受控的 **`TraceFence`**（由 `TraceWriter` 提供，执行 `append` + 底层缓冲 `flush` 并返回 `io::Result<u64>`）注入 `ToolTurnContext`（或由外层在真正 `flush` 成功后才触发 `oneshot` 放行信号；写盘失败时外层立即触发 `stream_cancel.cancel()` 并终止流，绝不再 poll 内层执行器）；
  - 对任何有副作用（`destructive == true`）或副作用未知的工具调用（含内联子任务内的写调用与命令 Hook），**必须在 `ToolCallStarted` 经 `TraceFence` 确认落盘成功后才允许进入 `Executor` 执行**；写盘失败立即中止派发并按持久化故障收口，确保“磁盘无 `ToolCallStarted` 记录 ⇒ 副作用 100% 未执行”。
- **`compacted_through_seq` 精确历史恢复**：
  - `CompactedItem` 扩展为 `{ summary, covered_messages, compacted_through_seq }`，由 `HistoryProjector` 在处理 `PromptCompacted` 时同步写入 `trace.jsonl`；
  - `initial_history.rs` 倒序扫描遇到最新一条 `HistoryItem::Compacted` 时，**继续向回收集所有 `seq > compacted_through_seq` 的近期保留事务消息**，仅跳过 `seq <= compacted_through_seq` 的已归档旧历史，最终按 `[摘要与回注上下文块(user-role), 保留近期事务尾部, 压缩后新增回合]` 精确还原，确保恢复前后模型看到的上下文前缀字节完全一致。
- **`FileReadState` 与 `RunEvidenceLedger` 的幂等重建**：
  - **`FileReadState`**：在 [reconcile_task_state_with_trace](../../crates/state/src/state/reconcile.rs#L52) / 启动恢复时，仅从本 Agent 自身 `ToolCallCompleted` 中的 `ToolExecutionMetadata.observed_files`（记录 `read_file` 的 `(path, version, byte_range)`）与 `mutations`（记录编辑后的 `after_version` 与区间平移）幂等重建。恢复后编辑文件前仍校验磁盘当前 SHA256：停机期间未变则无缝续写，被外部改过则 100% 拦截重读。
  - **`RunEvidenceLedger`**：同样从事件流中的 `mutations`、验证命令结果与时间戳幂等投影重建，不制造第二份持久化真相源。

| 中断位置 | 恢复行为 |
| --- | --- |
| 方案已提交，审阅仍未决 | 恢复 `plan_mode_active`、进入前 `previous_approval_policy` 与托管草稿版本；旧交互通道作废，重新签发新 `approval_id` 发起审阅请求，过期旧 `approval_id` 拒绝受理。 |
| 补充消息已入队，下一轮尚未发出 | 按消息 ID 核对 `message_deliveries` 与 `SteerApplied` / `MessageAppliedCurrentRun`：已应用补充随历史原位（含附件引用）还原一次；未应用且仍属本任务的补充在首轮准备时消费；状态不明时标为待用户确认。 |
| 已有完整 `LlmMessage`，但**无 `ToolCallStarted` 且无 `ToolCallSkipped`** | 依托 `TraceFence` 不变量证明调用**尚未派发**：不标为未知副作用中断，恢复后按最新权限、预算和用户补充重新走调度或生成 `ToolCallSkipped`，不重复扣减配额。 |
| 有 `ToolCallStarted`（或 `ToolCallSkipped`）且终态已落盘，快照落后 | 从 `trace.jsonl` 尾部重放补齐工具结果、文件变更、`FileReadState` 与 `RunEvidenceLedger`，绝不重跑已完成工具。 |
| **有 `ToolCallStarted` 但缺失终态事件** | 安全纯只读工具可标未完成交模型重决；有副作用工具（或旧版无栅栏 trace 无法证明未派发时）严格保守标为 `interrupted` 并注入 `UnknownEffect` 提示，暂停自动执行列出待核对路径，等用户确认后再继续。 |
| 完成全量压缩或发生记忆撤回后中断 | 按 `compacted_through_seq` 还原「摘要回注块 + 保留近期事务尾部 + 后续消息」，并重新套用 `ActiveMemoryGuard` 擦除投影，保证恢复前后前缀一致且被删记忆零回流。 |

### Phase 1 实施记录

- React 默认 80 个模型回合，PlanReact 保留默认 20 次计划步骤尝试。运行时复用 `[runtime.execution]` 中的 `max_model_turns`，产品配置和 Agent 定义可单独提供轮次上限。旧 V1 评测脚本显式填写的 `max_steps` 继续作为其 React 轮次上限。
- 恢复执行以已有累计用量为基线，使用持久化策略并接受当前运营者更严的上限。墙钟计入每个执行段经过的时间，超时取消在途模型、重试退避和工具执行。
- 主工具、内联子任务和命令 Hook 的派发由 `TraceFence` 确认。API supervisor 完成 trace 与索引写入后才能恢复对内层流的轮询。序号 0 的运行身份可记录恢复源及其截止序号，读端也兼容旧的独立链接记录。
- 主回合、子任务、压缩和计划相关调用共用 Core 模型入口。Anthropic 合并并行工具结果，输入总量包含缓存读写。请求缓存键和网关亲和字段已预留，接线按迁移表安排在下一阶段。
- 压缩用量可随 `prompt_compacted` 写入 trace。单段报告只计本段用量。V1/V2 按恢复链另行生成累计结果，遇到缺段标记 `incomplete_segment_chain` 并保留原始证据。

## 迁移与回退

默认装配已切为共享 `react` 循环（[assembly.rs](../../apps/bootstrap/src/assembly.rs#L94)），`[runtime.execution].strategy = "plan_react"`、Agent 配置（[facade.rs](../../crates/engine/src/engine/facade.rs#L1653)）与 Bench 样例（[schema.rs](../../apps/bench/src/v2/schema.rs#L122)）仍可显式选择旧 `plan_react` 兼容路径；在途恢复继续读取持久化的 `execution_policy.strategy`，并在当前运营者限额下收紧预算。全部 **5 个阶段** 已完成实施与验收：

| 顺序 | 改动范围 | 进入下一阶段的准入门槛 |
| --- | --- | --- |
| **1. 底层修复与预算/协议地基（已实施）** | 全链路解耦 `max_steps`（20）与 `max_model_turns`（80）；修复 `refresh_wall_time` 恢复归零与直接路径墙钟失效；下沉 `TraceFence` 修复 `append_trace` 吞错；下传 `ModelTurnRequest`，统一跨协议 `Usage` 口径（补 `cache_creation_tokens`）并合并 Anthropic 连续 `Role::Tool` 消息；修复评测跨段恢复汇总丢段。 | `workspace_architecture` 守卫全绿；Anthropic 并行工具批次与缓存 Token 记账准确；崩溃恢复与评测跨段累计指标完全一致。 |
| **2. 只追加上下文、缓存校准与分级工具底座（已实施）** | 重构 `ContextManager` 为四层 append-only 结构；接入 Anthropic `cache_control`、OpenAI 固定 `prompt_cache_key` 与自建网关亲和；上线非对称 CJK Token 校准与三级压缩（冷/热微压缩、`compacted_through_seq` + 近期事务尾部保留、Fork 禁调工具降级）；上线 `ToolDescriptor.interactive`、`ToolCallSkipped`、工具审批 `feedback`、嵌套 `AGENTS.md` 读写分流、双模 `FileReadState`（`edit_file` + Hunk `apply_patch` + `observed_files` 元数据）与 `run_shell` 产物留存。 | 5 轮混合操作+进出目录缓存前缀零漂移；越过软上限仅触发一次压缩且重启后近期事务尾部不丢失；无哈希参数 `edit_file` / `apply_patch`、连续编辑偏移平移、并发脏写拦截与带原因拒绝审批全部通过。 |
| **3. 统一循环预算、子任务同质化与四道收敛防线（已实施）** | 接通跨父子实时结算的 `SharedRunBudget`（含双轨时间 `active_execution_ms` / `user_wait_ms`、压缩用量入账、未派发配额退还）；升级内联子任务复用重试、控窗与父级模式门禁；接通 `after_tool_turn` 停滞监测、预算收尾提醒、`after_final` 严格优先级链（含 `MaxTokens` 截断守卫、空尾恢复、显式 `stop` Hook、原子关通道）与 `RunEvidenceLedger` 诚实交付。 | 纯问答 1 轮完成；`MaxTokens` 残缺工具零误执行；空尾、停滞、Stop Hook 防死锁、收尾期追加要求与异常终态事实交付全部离线 `Fake` 可验证。 |
| **4. 接通共享循环内 Plan Mode（已实施）** | 接入具名 `capability_id` 的托管方案/清单工具（常驻普通 Agent Schema，Review 剔除）；对交互会话统一挂载 `PlanApprovalProvider`；落实 `plan_mode_active` 父子执行硬门禁、切换单次提示降噪、三动作审阅（带批注批准 / 继续规划 / 结束讨论）、无人值守降级与跨重启审阅恢复；贯通 API / Web / Desktop / TUI / GPUI。 | `Ask`/`Auto`/`Never` 下均可正常进出 `/plan` 并审阅；批注送达、旧审批 ID 失效、规划期父子禁写、工具 Schema 缓存前缀零变动及跨重启恢复全部通过。 |
| **5. 默认切换共享循环与旧任务恢复（已实施）** | 未显式指定 `strategy` 的新任务在 CLI / API / Web / Desktop / GPUI 统一默认走共享 `react` 循环（默认 80 轮）；新增 `[runtime.execution].strategy` 支持显式回切 `plan_react`，Agent 定义与 Bench 仍可显式选择 `plan_react`；旧 `plan_loop` 的前置计划审阅门禁限定仅在 `Ask` 下触发（`Auto`/`Never` 不再误阻塞或越权）；中断的 `PlanReact` 任务严格从快照恢复原策略并受当前更严运营限额约束；API 边界对计划审阅反馈与步骤批注做长度/数量/步骤 ID 校验与凭据脱敏。`StepRunner` / `PlanEvaluator` / `Replanner` 暂留给显式兼容任务与历史恢复。 | 全仓 Rust、GPUI Desktop 与 Web 单测/类型检查/构建全绿；默认 `react`、显式 `plan_react`（含 `Ask`/`Auto`/`Never` 门禁边界）与中断旧策略恢复均有离线 `Fake` 集成测试覆盖。 |

**回退原则**：默认路径开关只影响新建任务；在途任务始终沿用创建时记录的 `execution_policy`。旧版二进制遇到高版本 schema 或未知关键恢复字段时必须明确提示升级版本恢复，严禁静默丢数据。严禁对同一工作区并行跑两套有副作用的执行路径做对照。

### 事件、存储与接口契约演进清单

严格遵循 Rove 单向契约演进顺序：**先改 Rust 协议/类型与 `utoipa` 注解 → `ROVE_UPDATE_OPENAPI=1` 更新 [openapi.json](../../apps/api/openapi.json) 快照 → 编写幂等 SQLite 迁移（[product-store schema](../../apps/product-store/src/store/schema.rs) 与 [state index](../../crates/state/src/state/index.rs)）→ 同步持久化、SSE、Web/Desktop/TUI/GPUI 与 [event_contract.rs](../../crates/tests/event_contract.rs) → 同提交更新 `docs/decisions.md`、`docs/architecture.md`、`docs/user-guide.md`、`docs/api.md` 与 `TODO.md`**。所有新增序列化字段一律加 `#[serde(default)]`（及必要的 `skip_serializing_if`），确保历史 trace 与快照零破坏解码。

| 契约面 | 增量演进内容 |
| --- | --- |
| **`rove-models` 与 `rove-core` 边界** | 1. 新增协议无关 `ModelTurnRequest`（含 `cache_key_anchor`、静态 `system_blocks`、`max_output_tokens`、`session_affinity`、`disable_continuation`），由 `ModelClient::stream_request` 与 `rove_core::model_turn::run_model_turn` 统一承接；<br>2. `rove_models::Usage` 新增 `cache_creation_tokens: u32`，确立跨协议 `prompt_tokens = uncached + cached_tokens + cache_creation_tokens` 不变量；Anthropic 解码器补齐缓存字段解析，请求构建器合并相邻 `Role::Tool` 消息；<br>3. `CompactedItem` 新增 `compacted_through_seq: u64`，`history_to_messages` 改为生成非 `Role::System` 的结构化上下文摘要块；<br>4. `ToolDescriptor` 新增 `interactive: bool`（默认 `false`）；`ToolExecutionMetadata` 新增可选 `observed_files: Vec<FileObservationFact>`；原子工具配额支持 `release_unexecuted` 退还未派发预留。 |
| **`StreamEvent`（[events.rs](../../crates/foundation/src/events.rs#L191)）** | 1. 新增非派发终态事件 `ToolCallSkipped { call_id, tool_use_id, name, reason, status }`（覆盖一切未进入执行器的调用，自带 `tool_use_id` 与 `name`）；<br>2. 扩展 `PlanApprovalResolved` 显式区分 `approve` / `revise` / `end_discussion`（兼容旧 `approved_policy: None` 解码）并允许批准携带 `PlanApprovalFeedback`；<br>3. 扩展 `PromptBuilt` 记录 `compact_boundary_seq`、`cache_key_anchor`、`cache_break_reason` 与缓存命中/写入对比；<br>4. 扩展 `PromptCompacted` 记录 `compacted_through_seq`、保留尾部消息数与压缩模式（`micro_cold` / `micro_hot` / `cache_fork` / `bounded_fallback` / `ptl_truncate`）。 |
| **审批、配置与预算契约** | 1. **工具审批带原因拒绝**：保持 `ApprovalDecision` wire 枚举不变，`SubmitApprovalRequest`、`ToolApprovalResolution` 与 `StateIndex` 审批记录新增可选 `feedback: Option<String>`；<br>2. **轮次上限解耦**：`RuntimeConfig`、`ProductModelConfig`、`OperatorConstraints`、`AgentDefinition` 新增独立 `max_model_turns` / `max_model_turns_cap`（默认 `80`），与旧 `max_steps`（默认 `20`）彻底解绑；<br>3. **双轨时间与证据账本**：`ExecutionBudgetLimits` 新增 `max_active_time_ms`；`ExecutionBudgetUsage` 新增 `active_execution_ms`、`user_wait_ms`、`offline_gap_ms`、`cached_tokens`、`cache_creation_tokens`、`model_attempts`、`dispatched_tool_calls` / `skipped_tool_calls` 及用途分项；`FinalizationRecord` 附带 `RunEvidenceLedger` 摘要；`CommandHookConfig` 新增 `stop` 钩子列表。 |
| **持久化与数据库** | `TaskState` / `PromptCheckpoint` 新增可选 `compacted_through_seq`、`plan_session_state`（含 `plan_mode_active`、`previous_approval_policy` 与托管草稿版本）；`HistoryProjector` 补齐 `PromptCompacted -> HistoryItem::Compacted` 与 `ToolCallSkipped -> Role::Tool` 投影；`StateIndex` / `ProductStore` 新增列严格经各自 `CURRENT_SCHEMA_VERSION + 1` 迁移升级。 |

### 贯穿验收的一个任务

> 修复解析器，保持公共接口兼容，补回归测试。先给我看方案。

1. **任意初始策略下进入规划与三动作审阅**：会话即使初始处于 `Auto` 模式，进入规划后 `plan_mode_active` 仍硬拦截一切通用写文件与子任务写操作，且 `tools` Schema 列表字节不变。模型只读调研后调用托管 `submit_plan`；第一次审阅点「继续规划」并附条目批注，模型修订再提；第二次点「带批注批准」，模型保留完整调研上下文与批注直接进入实施。
2. **双模无摩擦编辑、连续编辑偏移平移与并发脏写拦截**：模型读取解析器与测试文件局部区间，直接用无 `observations` 参数的 `apply_patch` 与 `edit_file` 连续修改；在某次 `Ask` 审批等待期间外部进程将文件改为 V2，审批通过后运行时按 `FileReadState` SHA256 精准拦截脏写要求重读；另一次工具审批选择「拒绝并附原因」，模型收到原因与合法配对的 `tool_result` 调整实现。
3. **跨压缩与崩溃恢复的确定性续跑**：长调试触发一次 Tier 2 压缩（推进 `compacted_through_seq` 并保留近期 `edit + test` 事务尾部），随后在写工具 `TraceFence` 落盘前/后分别模拟进程崩溃重启。验证：落盘前崩溃按未派发重决；落盘后已完成调用不重跑；`FileReadState`、保留的近期事务尾部与 `RunEvidenceLedger` 完整重建；最终测试通过后 `RunEvidenceLedger` 标记验证为 `fresh`，分段评测准确汇总两段全部 Token、缓存明细与双轨耗时。
4. **中途补充与收尾临界区对照**：
   - 在混合批 `[read sub/a.rs, edit sub/b.rs, run_shell test]` 执行完 `read` 后、`edit` 进入审批前送入带截图补充，验证 `edit` 与 `run_shell` 均以 `ToolCallSkipped` 暂缓并退还配额，模型按 `[原任务, 工具回合, 新补充+截图]` 顺序重决；
   - 在流式输出最终结论期间送入带截图补充，验证 `after_final` 原子消费并续跑一轮（仅一个 `RunCompleted` 终态）；同一时点送入 `Successor` 排队消息则留给下一任务领取。[生成期间追加要求](../../crates/tests/api.rs#L9201) · [后续任务队列](../../crates/tests/api.rs#L9817)
5. **边界故障全矩阵**：在离线 `Fake` 下逐项覆盖 `MaxTokens` 残缺工具硬拦截、冷/热微压缩、Fork 误调工具降级、记忆撤回零回流、PTL 裁头自救、`TraceFence` 写盘失败阻断副作用、已派发丢结果保守 `interrupted`、嵌套 `AGENTS.md` 只读直通/写入暂缓、纯问答单轮直出、Stop Hook 防死锁、只读 Review 与旧版 `plan_react` 在途任务恢复。[历史恢复测试](../../crates/tests/history_resume.rs) · [工具契约](../../crates/engine/tests/tool_contract.rs)

## 参考架构源码对照

本方案综合取舍了四套生产级 Agent 运行时的源码实现，避免单一参考系的盲区：

- **Claude Code（私有快照 `41c26fc`）**：
  - 规划模式作为权限层叠加与三动作审阅见 `src/commands/plan/plan.tsx:70`、`src/types/permissions.ts:16`、`src/utils/permissions/permissionSetup.ts:1462`、`src/components/permissions/ExitPlanModePermissionRequest/ExitPlanModePermissionRequest.tsx:131–137` 与 `src/tools/ExitPlanModeTool/ExitPlanModeV2Tool.ts:481`（Rove 改为运行时托管草稿工具，不开文件系统写白名单）。
  - 主循环排队消息筛选与停止门禁见 `src/query.ts:1062`、`:1267`、`:1548–1590` 与 `src/query/stopHooks.ts:269`。
  - 缓存分界、微压缩、Cache-Sharing Fork 与缓存断崖检测见 `src/constants/prompts.ts`（`SYSTEM_PROMPT_DYNAMIC_BOUNDARY`）、`src/services/compact/microCompact.ts`、`src/services/compact/compact.ts:145/:435/:462/:517` 与 `src/services/api/promptCacheBreakDetection.ts`。
  - 读写批次分段与会话读状态见 `src/services/tools/toolOrchestration.ts:19`（`partitionToolCalls`）与 `src/tools/FileEditTool/FileEditTool.ts:280`（Rove 将纯 `mtime` 升级为内容 SHA256 + 字节覆盖区间 + 编辑偏移平移，并扩展支持 `apply_patch`）。
- **Pi（`earendil-works/pi` `58ac65df`）**：
  - **内外双层循环与 `length` 截断工具硬拦截**：[`packages/agent/src/agent-loop.ts`](https://github.com/earendil-works/pi/blob/58ac65df2476a35430267a9d0c77fb9f9cb9a5a4/packages/agent/src/agent-loop.ts#L172) 内层消化 `toolCalls + steeringMessages`、外层衔接 `followUpMessages`，并在 `stopReason === "length"` 时通过 `failToolCallsFromTruncatedMessage`（第 435 行）拒绝执行任何可能参数残缺的工具调用、直接回传错误让模型重发。
  - **规划模式提示去噪与进度提取**：[`packages/coding-agent/examples/extensions/plan-mode/index.ts`](https://github.com/earendil-works/pi/blob/58ac65df2476a35430267a9d0c77fb9f9cb9a5a4/packages/coding-agent/examples/extensions/plan-mode/index.ts#L52) 展示了避免在无关回合重复堆叠 `[PLAN MODE ACTIVE]` 提示词的做法（Rove 保留其提示去噪思想，但保持 `tools` Schema 恒定以保护 Prompt Cache）。
- **PI-Desktop（本地参考库 `references/pi-desktop`）**：
  - **非对称 CJK Token 动态校准**：`packages/agent-runtime/src/context-calibration.ts` 将「有锚点尾部滚动比率（向上立即修正、向下多样本保守修正并设 `0.85x` 硬下限）」与「无锚点系统/工具固定开销」解耦，解决了 `bytes/4` 在中文与混合代码场景下低估 2–4 倍的问题。
  - **事务单元切窗与保留近期对话尾部**：`packages/agent-runtime/src/context-plan.ts` 与 `compaction-tail.ts` 将 `Assistant(tool_calls) + ToolResults` 封为不可拆事务单元（自动剔除孤立或已中止残缺项），并在压缩后保留 `recent_window` 近期真实对话尾部，比全量摘要后重读磁盘整文件更省 Token 且可确定性恢复。
  - **多厂商/自建网关会话亲和与摘要记账一致性**：`packages/agent-runtime/src/session-affinity.ts` 与 `compaction-request.ts` 区分官方厂商域名与自建网关亲和头（`x-session-affinity`）、裁剪 `prompt_cache_key`，并保证压缩请求走同一套会话路由与用量记账边界。
  - **Rust 宿主分级工具并发与资源准入**：`crates/host-core/src/tool_budget.rs` 与 `file_batches.rs` 按 Read / Mutation / Shell / Plugin 类别分级控制并发槽位。
- **OpenAI Codex（`codex-rs`）**：
  - 会话级固定 `prompt_cache_key`（`codex-rs/core/src/client.rs`）与多文件 Hunk 补丁工具 `apply_patch`（`codex-rs/core/assets/tools/apply_patch.lark`，Rove 已内置同源补丁语法，本方案通过 `FileReadState` 消除其手抄整文件 `observations` 的使用门槛）。
