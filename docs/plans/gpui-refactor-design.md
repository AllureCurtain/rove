# Rove 全端 GPUI 重构设计与实施方案

- 日期：2026-12-14 起草，2026-12-15 更新
- 状态：**提案，已完成首轮本地 P0 实测，G0/G1 仍有待验收项**。详见[评审、数据与兼容性清单](../../evidence/pilot/2026-12-15-gpui-p0/VALIDATION.md)。
- 基线：Rove `7b19cab`，包括隔离 Git 会话与多仓库交付
- 范围：以一套 GPUI Rust UI 替代 Rove 的 React/Next.js 产品界面和 Tauri/WebView Desktop 展示层，分别构建桌面原生版本与浏览器 WebAssembly 版本。

## 1. 提案摘要

本提案评估将现有共享界面迁移到 Rust，并在 Desktop 上采用 GPUI 原生窗口渲染。主要待验证的问题是浏览器能否运行同一套界面，以及长会话流式渲染、滚动和输入响应能否改善。比较时需使用相同数据、设备和发布配置，单独测量模型、工具和文件访问延迟。

目标架构保留 `rove-api`、`rove-engine`、`StreamEvent`、ProductStore、StateIndex、CLI/TUI、权限与恢复路径。GPUI 是新的展示层与客户端，不创建第二个 Engine，不直接读写数据库，也不绕过 API 的认证、工作区边界与工具授权。

本提案的目标交付是：

1. 一个共享的 GPUI 产品 UI，可针对原生桌面与 `wasm32` 浏览器目标构建。
2. 原生 Desktop 继续启动本机唯一的 `rove-api`，通过现有 API 和 SSE 与产品运行时通信。
3. Web 使用 `rove-api` 同源静态托管 GPUI WASM 产物，沿用当前浏览器会话、tab binding 和 API 认证约束。
4. 在逐项功能、数据连续性、平台能力、性能与发布升级验收通过后，才移除 Next.js/Tauri 产品 UI 构建路径。

只有原生 GPUI 桌面版而没有 Web 功能对齐，不构成本提案定义的全面重构完成。

## 2. 当前基线与设计约束

Rove 的 Web Console 与 Tauri 2 Desktop 目前共用一套 Next.js 16 + React 19 界面。Tauri Desktop 加载 Web 静态包，在进程内启动 `rove-api`，API 在随机 loopback 端口提供服务。浏览器产品界面通过 REST 与 SSE 访问同一 API。CLI/TUI 与 Bench 也复用同一 Engine。

Web 当前覆盖的产品面包含：

| 区域 | 现有能力范围 |
|---|---|
| 产品导航 | Home、workspace、session、session rail、固定/标签/归档、会话管理、全局与会话搜索、命令面板 |
| 对话与执行 | 草稿、附件、FIFO 消息队列、计划审批、工具审批、用户输入、停止/恢复/重试、session 恢复、历史分页、Fork、注释、用量与上下文信息 |
| 工具证据 | 工具调用及输入/输出、Subagent 拓扑与详情、文件变更、diff、artifact、Review、文件浏览与受控文件操作、Workspace 回滚 |
| 本地交付 | 隔离 Git 会话、变更预览与检查、同步、逐仓确认合并、恢复与清理、多仓库试点与分批执行、对比和导出 |
| 工作台 | CSV/TSV/JSON 表格、代码/Markdown/图像预览、隔离 HTML 预览、Mermaid/SVG、Canvas 及版本、Wiki/Knowledge source |
| 设置与管理 | provider、session model、Project Trust、审批规则、MCP、runtime、skills、knowledge、memory 与权限、scheduled tasks、usage、keyboard、主题、浏览器会话 |

以下项目继续作为系统约束：

- `StreamEvent` 是唯一 run 生命周期合同，仍然是 trace、SSE、恢复与 UI 之间的事件来源。
- OpenAPI 的运行时 utoipa schema 是 API 字段权威，`apps/api/openapi.json` 是生成/校验快照。
- 产品数据和运行数据仍由现有 ProductStore、StateIndex、`trace.jsonl`、`task_state.json` 与 `report.json` 各自负责。
- API 的身份认证、浏览器会话绑定、loopback Host/Origin 检查、provider key onboarding 与 secret redaction 保持有效。
- 工作区文件读取、写入、预览、回滚和工具调用继续经过当前 API/运行时授权与路径校验。
- 不新增独立 agent loop、并行生命周期事件、第二份持久会话事实源或桌面专属业务行为。

当前正式决策仍然采用 Tauri 2 与同一 React/Web UI。本文在技术门槛通过且重构获得明确批准以前，不覆盖 `docs/decisions.md`、`docs/desktop-plan.md` 或 `apps/web/AGENTS.md` 中的活动约束。

## 3. GPUI 版本与组件选择

### 3.1 候选依赖与组件

G1 可行性验证（P0）拟从以下原生端依赖配置开始，浏览器端需独立核对目标平台支持和 feature 集合。

```toml
gpui = { package = "gpui-pre", version = "=0.3.15", default-features = false, features = ["windows-manifest"] }
gpui-kit = { version = "=0.12.0" }
raw-window-handle = "0.6.2"
```

这份配置将 `gpui-pre` 作为 `gpui` 引入。验证时检查 `gpui-kit 0.12.0`、`gpui-base 0.12.0`、`gpui-component 0.12.0`、`gpui-kit-assets 0.12.0` 与 `gpui-pre 0.3.15` 的解析结果，避免引入两套不兼容的 GPUI 类型。

可通过 `gpui_kit::component` 评估以下组件能力。

| GPUI Kit 能力 | 可借鉴用途 |
|---|---|
| `Root`、`Theme` | 每个窗口的根组件、主题初始化与 token 对接 |
| `input::{Input, Textarea, InputState, TextareaState}` | 单行设置项和对话编辑器 |
| `text::{TextView, TextViewState}` | 静态 Markdown、格式化内容 |
| `switch::Switch` | 设置中的布尔选项 |
| `tooltip::Tooltip` | 提示和简短辅助信息 |
| `scroll::ScrollableElement`、`Sizable` | 通用滚动及尺寸组合 |
| `highlighter::HighlightTheme` | 代码与 Markdown 呈现的主题支持 |

Rove 应优先复用这套工具包提供并且通过 P0 验证的基础组件。会话 rail、对话流、工具调用证据、审批卡、队列、可变高度 transcript、Inspector tab、文件树、diff、Canvas 数据视图和子任务拓扑属于产品交互，需要 Rove 自己实现和测试，不能假定组件库已经包含可直接接入的完整产品控件。

Rove 还需要把现有 `zh-CN` / `en-US` 文案从 TypeScript 页面迁移到 Native 与 WASM 均能载入的资源。G2 应评估 `fluent 0.17` 与 `unic-langid 0.9` 的跨端编译、语言回退、复数与格式化处理。语言资源随包分发，支持离线使用。

原生主界面应关闭 `gpui-component` 的可选 `webview` feature，避免引入 `lb-wry`。隔离 HTML/Canvas 预览需单独验收。

### 3.2 版本选择状态

`gpui-pre 0.3.15` 与 `gpui-kit 0.12.0` 已在[独立 Cargo 工作区](../../apps/gpui/Cargo.toml)通过四个目标的编译检查，并在 macOS、Chrome WebGPU 和 Chromium WebGL2 运行。Windows 和 Linux 仍需实机验证。主工作区集成受 ICU 版本约束，临时副本的验证结果见[本地评审](../../evidence/pilot/2026-12-15-gpui-p0/VALIDATION.md)。

加入 Rove 工作区前，P0 必须用上述精确版本在隔离分支验证 macOS 原生、Windows 原生、Linux 原生及目标浏览器 WASM 构建。最终版本、Rust target、Cargo features 和 transitive dependency 图都写入新的 `Cargo.lock` 与验证记录。不得以浮动版本或跨 GPUI revision 拼接依赖解决单点问题。

Rove 当前将 `icu_casemap` 固定在 2.2 系列。P0 应使用选定版本验证依赖解析与编译，执行 Unicode 路径与别名回归测试。如需调整 ICU 约束，单独提交评审。

## 4. 目标架构

建议新增以下展示层边界，具体 crate 名在 P0 后冻结：

| 建议落点 | 责任 |
|---|---|
| `crates/ui-api-client/` | 从 OpenAPI 生成的请求/响应合同、错误映射、原生/浏览器传输适配、REST 与 SSE 客户端 |
| `crates/ui-gpui/` | 可同时编译到 native 与 WASM 的 GPUI 应用状态、视图、组件、主题和产品交互 |
| `apps/gpui/` | 原生 Desktop 入口、本机 `rove-api` 启停、窗口/托盘/菜单/系统集成、平台资源和打包 |
| `apps/gpui-web/` | WASM 启动器、`index.html`、少量浏览器宿主桥接代码和静态产物构建 |
| `apps/web/` | 迁移期间保留的 React/Next.js 旧 UI 与对照验收，完整切换后再退休 |

依赖方向为 `apps/gpui` 与 `apps/gpui-web` → `rove-ui-gpui` → `rove-ui-api-client`。原生入口可以依赖 `rove-api` 来启动现有 API server；共享 UI crate 和 WASM 入口不能依赖 `rove-api`、`rove-engine`、`rusqlite` 或 native-only desktop crate。

各表面的运行关系：

- GPUI Desktop 在单一进程中启动 `rove-api`，监听随机 loopback 端口，并使用 `rove-ui-api-client` 的原生传输层访问现有 REST/SSE 合同。API 的 ProductStore 目录锁、启动恢复和有界 shutdown 保持当前语义。
- 浏览器由 `rove-api --web-dist` 同源提供 GPUI WASM、JS loader 和静态资源。浏览器 API 客户端只访问 `/api/*`，不引入 Next proxy 或远程第三方 API origin。
- CLI/TUI 和 Bench 继续经现有 bootstrap/Engine 启动或测量 runtime，不依赖 GPUI crate。
- REST/OpenAPI 和 `StreamEvent` 不因界面迁移而改版，除非存在单独的 API 需求及其 schema migration/测试。

GPUI 主线程只处理交互和渲染。模型请求、SSE 读取、文件内容、搜索、图表解析、长 Markdown 解析及 API 请求均在后台任务中运行。后台任务只传输普通数据与业务结果，不持有 GPUI `Window`、`Entity`、`Context` 或渲染树。UI 更新回到 GPUI 前台 executor，并带有 session/run/revision 标识，拒绝过期结果。

客户端 UI state 仅是 API 状态的投影与短时编辑数据。已提交的 session、消息、queue、approval、run、memory、knowledge 与 Canvas 状态仍以服务器返回为准。浏览器偏好继续支持当前偏好迁移；桌面窗口状态、托盘 close action 等 host-only 设置落在桌面用户配置目录，不写入 workspace 或 ProductStore，除非该字段本身是跨设备产品偏好。

## 5. API、认证与事件流实施规则

### 5.1 API 类型

Web API 字段当前以 `utoipa` 标注和运行时 OpenAPI 为准。GPUI Rust client 应从 `apps/api/openapi.json` 生成并提交可审查的 API types/client 产物，并增加生成漂移检查。Rust 生成工具在 P0 必须验证以下现有形状：分页 cursor、nullable/optional 语义、枚举、错误 envelope、嵌套合作任务与 `StreamEvent` 的 discriminated `oneOf`。SSE transport 可以手写，但它解析的数据类型必须来自生成的事件合同。

若现有 OpenAPI Rust generator 无法正确表达一个或多个事件 variant，应先为该生成路径补 fixture 和 schema drift 检查，再开始消费该类型的 GPUI 产品功能。禁止建立长期手抄且不受 schema 检查的 Rust response 类型集。

### 5.2 原生和浏览器传输

- 原生 transport 设置 `Authorization: Bearer` 时仅从 Desktop host 的进程内凭据读取。UI state、错误文本、span、日志和诊断不输出 token 或 provider key。
- 浏览器认证沿用当前短期 HttpOnly browser session 与 origin/tab binding。tab binding 使用 `sessionStorage`，不可用时只留在当前页面内存；API cookie 保持 HttpOnly。登录 token 只在受控输入中读一次并立即清空，不保存到 GPUI state、localStorage、文件或日志。
- 浏览器上的 REST、上传和 SSE 均保持同源 `/api/*`，请求携带现有 tab binding header 和 cookie。sign-out/revoke 继续撤销服务端 session 并关闭该 tab 的活跃 SSE。
- Provider 凭据录入遵循当前宿主能力。Windows Desktop 使用原生凭据提示，macOS/Linux Desktop 和本机浏览器表单通过现有 loopback-only API 提交。设置页只展示凭据保存状态、可用的 profile metadata 和安全错误摘要。

### 5.3 SSE、断线与恢复

`GET /jobs/{job_id}/events` 与 `GET /product/events` 保留现有 `id`、`Last-Event-ID`、cursor expiry、replay 与 terminal event 语义。浏览器侧不能依靠不带当前 tab-binding header 的 EventSource 快捷路径；使用经过验证的浏览器 fetch-stream adapter 或等效 transport，完整处理取消、断线、服务器 cursor 过期、重新读取 job state 和 transcript。

每条 run 事件只进入一个 reducer/projection。UI 可以在一个 paint 周期内合并重复渲染工作，但不能丢失 canonical seq、改写事件顺序、以客户端成功状态覆盖 server terminal state，或在状态不明时重发用户提交。断流、序号异常与恢复路径沿用当前语义：读取 authoritative state/transcript 后按服务器 cursor 继续；终止事件只有经过运行时持久化成功才展示为完成。

## 6. GPUI 页面和组件分工

| GPUI 区域 | 对齐的现有 Web 能力 | 关键状态/交互要求 |
|---|---|---|
| Shell / Home | 登录、首启、workspace 选择、最近 session、建议任务 | 未配置/离线/Fake 状态要明确；开会话仍需用户显式发送 |
| Session rail | workspace 分组、session 排序、pin/tag/archive、搜索和批量管理 | 分页、焦点、选中态、误删确认、网络失败都保持可恢复 |
| Conversation | transcript、composer、附件、队列、计划/工具审批、提问卡、Follow/Reading History | 继续实现 SSE 恢复、草稿保存、IME、键盘和 session continuity 契约 |
| Work panel | run、files、diff、artifacts、Review、Subagents、usage、文件 tab | tab 的 session 归属、关闭/重排、历史证据和非当前 session 状态需可辨认 |
| Local delivery | 隔离会话、工作树审查、批次管理、对比和离线导出 | 展示目标分支、预览与校验状态，逐仓确认合并，区分已交付清理和未交付丢弃 |
| File viewer | 文本/代码/Markdown/图片/表格/图表/目录操作 | 路径安全由 API 控制；预览内容不能变成产品 UI 的可信执行环境 |
| Canvas / Knowledge | Canvas block/version/export、wiki/source/引用导航 | 保持版本不可变、owner/session/workspace 校验与 evidence 链接 |
| Settings | provider/model、trust、approval rules、MCP、runtime、memory、skills、knowledge、scheduled、usage、keyboard | 保持 revision CAS、显式保存/测试、加载/空/错状态与凭据边界 |
| Collaboration | Agent Roles、task groups、subtask transcript、attempt/retry/stop | 继续调用 durable Product Session / Engine 合同，保留幂等键和恢复提示 |
| Advanced development tools | `/dev/workbench` | 迁移前将其归为产品界面或开发工具并逐项登记；移除 Next.js 前必须有目标入口或明确退役批准 |

Rove 的 `DESIGN.md`、`docs/web-console-design.md` 和中英文 copy 是视觉与行为来源。迁移时将颜色、字体、间距、圆角、层级、动画时长、交互焦点与状态映射为 Rust 主题/token；Rove 组件不得散落硬编码颜色或任意尺寸。旧 CSS 样式规则只在语义上适用时转换，DOM 结构或 CSS 实现细节不原样机械翻译。

现有设计中明确依赖浏览器 DOM 的能力必须单独做 host 方案：

- 用户工作区 HTML 预览及 Canvas export 继续使用 API 创建的隔离 preview session、token-gated URL 和受控清理流程。WASM 版可以使用独立 sandbox iframe，原生版 P0 必须确定经安全审查的预览窗口/外部浏览器路径；不能把任意 HTML 直接嵌到 GPUI 产品树执行。
- Mermaid/SVG 保持当前 sanitizer、no-script 或 opaque-origin sandbox 契约。若原生版无法等价展示，必须提供隔离预览入口与源码回退并标注能力状态。
- 图片、附件与文件内容维持现有尺寸和媒体类型上限、下载/预览政策及权限边界。
- UI Automation、读屏、键盘焦点顺序、屏幕缩放、简繁/中英文、输入法组合、文本选择与复制都需要真实目标平台验收。原生绘制不自动等于无障碍完整。

## 7. 分阶段实施

每个阶段单独落地、评审和验收。测试与证据保存在仓库中，不以“编译成功”替代实际用户交互。

### G0：复核范围并冻结性能基线

**产物**：React 页面/动作/权限/API 清单；现有 Playwright、unit 和 acceptance fixture 映射；当前 Web 与 Desktop release 基线；GPUI 0.3.15/Kit 0.12.0 锁文件草案。

**验收**：

- 目标功能、未发布的 `/dev/workbench`、browser-only 交互、三平台 Desktop 能力与远端/本地 Web 场景都列入 parity matrix。
- 使用固定的 Fake、长 transcript、附件、file/diff、approval/input、Canvas/preview 夹具记录当前版本；不使用真实用户 workspace 或密钥。
- 明确同设备、OS、GPU/驱动、窗口尺寸、版本、release profile、payload 和次数，分别记录启动到可交互、输入响应、增量流式处理、滚动、内存/CPU/GPU 和包体大小。
- 每个指标写明实际测量边界。CPU view-tree 时间、GPU/compositor presentation、端到端 API 延时不能互相代替。

### G1：GPUI 与跨目标 P0

**产物**：最小独立 GPUI 桌面窗口、最小 WASM 页面、GPUI Kit root/theme、一个输入框、一个 Markdown 阅读视图、一个假数据列表、同源 API ping/SSE probe、锁定依赖与平台报告。

**验收**：

- 在 macOS、Windows、Linux 原生目标及浏览器 WASM 目标分别执行 `cargo check`，记录各自的 Rust target triple、feature 和结果。对缺少实机运行记录的平台标注待验收。
- 浏览器加载 wasm、输入、IME 基本操作、登录、cookie/tab-binding、REST、Job SSE 与 `Last-Event-ID` 重新连接成功。
- 原生窗口打开/关闭、DPI/窗口边界、焦点、中文输入法、系统字体 fallback、选择/复制与键盘导航有真实结果。
- 不出现重复 GPUI 主版本、意外 `lb-wry` 主界面依赖、后台网络操作阻塞 UI 线程或未经测量的全量 TextView streaming 重建。
- 在 G0 的相同 fixture 下得到一组可复现的 UI frame/输入延迟/内存/CPU 指标。没有显著体验收益时，产品/负责人仍可选择继续为跨端统一而迁移，但文档需写出收益依据。

G1 任一阻断项未解决前，不迁移完整页面，也不删除 React 或 Tauri 构建路径。

### G2：客户端合同、UI state 与宿主骨架

**产物**：OpenAPI Rust types/client 生成与漂移检查、native/browser transport、统一 API error、浏览器登录、session binding/SSE adapter、GPUI reducer/store、native shell 与 WASM shell。

**验收**：

- generated client 能编译现有 OpenAPI snapshot，并正确解码每个 `StreamEvent` variant、可选字段与错误 envelope。
- 原生与浏览器使用同一应用命令及 UI state reducer；transport 只处理 HTTP、SSE、auth 和平台桥。
- browser login、refresh、new tab、session expiry/revoke、blocked sessionStorage、API restart 和 SSE cursor expired 均有自动化契约测试。
- 无 API schema、ProductStore 或 StateIndex 迁移。

### G3：核心对话与 session 连续性

**范围**：Home、workspace/session rail、会话创建/切换、消息、composer、附件、FIFO 队列、Stop、计划/工具审批、用户输入、transcript 分页/恢复、用量回执、搜索、Fork。

**验收**：

- 从 refresh/restart 恢复完整 transcript 或按 API 原因显示 partial history，不伪造完整状态。
- Fake model 下完成新 session、发送/排队、批准/拒绝工具、输入 gate、停止、resume/continue、搜索与 fork。
- SSE 掉线、恢复、事件延迟/乱序、terminal persistence error、请求结果未知的情况下不重复提交有副作用的动作。
- 用户上翻阅读时，新事件、历史加载和窗口大小变化不抢回阅读位置；用户输入/焦点/草稿不会被流式更新清空。
- 中文 IME 组合期间 Enter 不发送；文件附件与拖入/粘贴保持大小和类型限制。

### G4：证据面板与工作台

**范围**：Run inspector、files、tabular data、diff、artifacts、Review、Subagents、Canvas、Wiki/knowledge、image/diagram/code/Markdown viewing、isolated previews、download/export/revert、隔离 Git 会话与工作树审查。

**验收**：

- 文件/目录操作仍调用对应 Product API，不由 GPUI client 直接访问工作区路径。
- session/workspace ownership 校验、revision CAS、bounded preview、binary/unavailable/partial reason、secret path guard、download disposition 与 file mutation revert 的拒绝条件均由当前 API contract 决定。
- HTML、SVG、Mermaid 与 Canvas export 用隔离 host；不得在 `rove-ui-gpui` 主应用上下文执行 workspace HTML 或 model 输出脚本。
- 隔离会话通过交付 API 创建、同步和恢复。目标或文件变化后重新预览，合并时逐仓确认并提交最新 `preview_id` 和 `preview_fingerprint`。丢弃未交付工作必须单独确认，清理后仍可查看历史证据。
- 大型文件、长 diff、表格分页和多 tab 下，滚动/关闭/切换不把响应丢到错误 session 或 workspace。

### G5：设置、信任与管理功能

**范围**：providers/models/credentials、Project Trust、approval rules、MCP、runtime、memory/permissions/procedures、skills、knowledge import/jobs、scheduled tasks、usage、keyboard、session management、浏览器会话设置与多仓库交付。

**验收**：

- provider key 只短暂存在于一次表单动作，不出现在普通 state snapshot、Debug/Display、诊断、error、日志或截图。
- revision / expected_revision 冲突保留用户输入并读取权威 state；失败写操作不假装成功；结果归属正确 workspace。
- permission、capability、approval 和 Trust 只能通过现有 API/Engine 授权机制改变，UI 的组件或文案没有授权权力。
- memory deletion/revocation、skills trust digest、knowledge jobs、MCP server process trust、scheduled task 细节与用户指南所述一致。
- 多仓库交付覆盖计划版本、试点校验、手动和自动放行、暂停与恢复、单项停止、重试、重新校验、批次对比及 JSON/HTML 导出。试点复检失败时暂停后续分发，批次放行后各仓库仍须分别确认合并。

### G6：原生 Desktop parity 与 host 生命周期

**范围**：当前 Desktop 菜单、托盘、close action、窗口位置/尺寸、通知、folder picker、provider credential capability、open external、reveal、single instance、embedded API、启动失败、drain 与三平台包。

**验收**：

- 主产品 UI 不使用 Tauri/WebView；GPUI host 不拥有 Engine 或 store。
- 随机 loopback API 启动、产品数据锁、重复启动拒绝、API graceful shutdown、托盘隐藏/退出、窗口恢复与通知均通过原生验收。
- Windows、macOS、Linux 分别检查 DPI、多显示器、系统菜单/托盘、密钥能力、外部链接、文件选择和退出流程。只在当前机器编译不能作为安装验收。
- release package 保留应用 ID、用户数据根、现有 `ROVE_DESKTOP_ROOT` 隔离测试约定、配置与用户数据语义。

### G7：Web parity、正式切换与旧 UI 退役

**范围**：产品功能全量 matrix、GPUI WebAssembly CI、静态产物托管、纯浏览器操作及部署、正式安装/升级、旧 Next.js/Tauri UI build removal。

**验收**：

- GPUI Web UI 由 `rove-api --web-dist` 同源提供，WASM MIME、`index.html` navigation fallback、版本化静态资源缓存和缺失资源 404 已覆盖。
- browser 本地 API、认证模式、sessionStorage 被禁用、session refresh/revoke、不同 origin 拒绝与 SSE cursor recovery 都有 Playwright 等价覆盖。
- parity matrix 中每个保留的产品动作在 Native 与 Web target 均标为 PASS，或有明确产品批准的行为差异与文档。
- 当前 Playwright 核心场景移植到新 host 后仍覆盖授权、会话恢复、队列、回滚、安全文件操作、外部预览、memory/trust、Canvas/knowledge 和 collaboration 的关键合同。
- 至少一个正式 macOS、Windows、Linux 已安装路径通过完整用户流验收；Signed release 和 clean-machine gates 按现有 release policy 另行通过。
- 仅此阶段完成后，才能移除 Next.js/Tauri UI 依赖，更新 `apps/web/AGENTS.md`、`docs/desktop-plan.md`、架构图、开发/发布命令和用户指南。

## 8. 功能兼容与迁移基线

从当前 React 代码迁移的不是 JSX 文件，而是下列合同与已测行为：

| 合同类别 | 迁移资产 | 必须守住的语义 |
|---|---|---|
| API 调用 | `product-client.ts`、`rove-client.ts`、collaboration client、OpenAPI/types | REST 路径、请求幂等键、游标、错误码与 revision CAS |
| 实时状态 | `run-controller.ts`、product event stream、transcript projection、SSE tests | canonical seq、完整历史、replay、resync、terminal state 和 partial history |
| 交互状态 | drafts、queue order、follow scroll、work-panel tabs、session continuity | server authority、操作取消/迟到响应防护、阅读位置和 session 隔离 |
| 安全边界 | auth transport、desktop transport、workspace root、preview session | token 只在 host、tab binding、同源、权限检查、沙箱预览 |
| 产品 IA | settings sections、work-panel tabs、session rail、search、collab | 可发现性、键盘操作、空/载入/错误状态、中英文 copy |
| 视觉合同 | `DESIGN.md`、`docs/web-console-design.md`、tokens | 颜色对比度、层次、响应式布局、减少动画、焦点状态 |

React 单元测试和 Playwright 用例按行为映射到 Rust pure reducer tests、UI client integration tests、GPUI UI tests 与 Browser/Native acceptance tests。旧测试不应整组删除；当某个 DOM 专属断言不适用于 GPUI 时，测试必须换成等价的用户可观察合同。

## 9. 性能与产品验收

GPU 绘制适用于 UI frame 构成和合成，不会自动使网络、模型、Agent、工具或磁盘读写加速。性能验收分别记录 UI 与运行时指标，不能把模型 TTFT 或 API 延迟归功于 GPUI。

固定 fixture 至少覆盖：

- 50 个 workspace、数百 session 的导航列表滚动与搜索。
- 单 session 多 run transcript、数万 canonical event、长 Markdown、长代码块、表格与持续 token 更新。
- 同时展示审批卡、队列、子任务状态与文件/diff/Canvas tab 的真实 work panel。
- 冷启动、热启动、浏览器刷新、窗口隐藏/恢复、SSE reconnect、休眠唤醒及 GPU/driver 初始化失败。

每项按同一设备与版本记录冷/热启动时间、输入响应 p50/p95、run event 到可见更新的 p50/p95、scroll frame/掉帧、GPUI UI subtree CPU time、全进程 CPU 与内存、GPU busy/显存、二进制与安装包体。指标分别注明 native compositor present 是否可观测。仅窗口代码中的 `Instant` 计时不能宣称 GPU present latency。

阶段门槛：

1. G0 保存当前 React/Tauri 基线和每个测量工具的局限。
2. G1 在 P0 fixtures 上报告 GPUI native 与 WASM 结果，不用独立人工操作替代可重复的相同负载。
3. G3/G4 优先保证功能正确和长 transcript 可用，数据不得为降低 frame time 而截断或丢弃。
4. 正式切换前，常用工作流的输入响应与持续流式更新不应显著劣于当前基线；任何性能改善声明必须给出同机器、同构建配置和足够样本的结果。

GPUI 初始化或目标 GPU 不可用时必须显示可理解的启动错误并留下不含秘密的诊断信息。最低支持 GPU/驱动、软件降级路径与不支持环境的处理由 G1 的实测结果决定，不应预先承诺一套尚未验证的硬件兼容范围。

## 10. 风险和处理方法

| 风险 | 影响 | 处理门槛 |
|---|---|---|
| GPUI 0.3.15/Kit 0.12.0 的 WASM 能力、依赖 features 与浏览器限制未知 | 无法得到同一套跨端 UI | G1 用精确锁定版本编译并真实加载登录、REST、SSE、输入与滚动 |
| Web API Rust client 的 schema codegen 不能覆盖当前复杂 OpenAPI/StreamEvent | 类型 drift 或运行时事件解码错误 | G2 先生成全部 variant，加入 lockstep CI，不手抄类型 |
| browser cookie + sessionStorage tab binding + SSE | 登录后 REST 可用、实时流却无授权或断流 | G1/G2 覆盖同源、CORS、tab header、Last-Event-ID、cursor expiry 与 revoke |
| 长 transcript 与增量 Markdown 重绘 | 操作滞后、选区丢失、GPU raster overload | G1 建 long-run probe，G3 用块级缓存、可变高度虚拟化和固定阅读锚点验证 |
| IME/无障碍/字体/键盘可达性依 GPUI 平台版本而异 | CJK 输入、读屏或窗口缩放回退 | 真实 OS/浏览器验收，不把“native”当作通过证据 |
| HTML/Canvas/diagram 依赖 sandboxed iframe | 功能或隔离降级 | G1/G4 先确定每个 host 的安全 preview 方案，保持 preview API 的 owner/token/TTL 边界 |
| 将当前 Web 子功能漏出 parity matrix | 完成后仍缺设置或工作台能力 | 每个阶段对照 `apps/web` route、tab、API client 与 Playwright 用例逐项签核 |
| Tauri host 能力被遗漏 | tray、notification、close/drain 或升级行为退化 | G6 以 `docs/desktop-plan.md` 已实现项和三平台表为清单，不删除旧 host 直到安装验收 |
| GPUI 包引入 GPU/字体/本机依赖许可与打包变化 | clean machine 无法启动或许可不全 | G6 做依赖 license、系统库、启动检测、离线安装与 package manifest 审计 |

## 11. 工作量与实施切片

按一名熟悉 Rust 与 GPUI 的全职工程师粗估，G1 平台/浏览器可行性切片约 3–5 个工作日；完整 native UI parity 约 3–5 个月；包含浏览器 WASM parity、认证/预览与替换 CI/发布的全端重构约 6–10 个月。该范围不包含新增业务功能、API 合同扩展、无法复用的 GPUI platform bug、签名与清洁机器验证，也不代表排期承诺。

实现应以垂直场景分 PR，保持旧 React/Tauri UI 随时可启动：

1. GPUI P0 与 dependency lock。
2. API client/auth/SSE 及 Fake 运行切片。
3. Home → workspace → session → send → stream → approval → refresh 场景。
4. transcript/workbench、文件/Review/subagent/Canvas 和隔离工作树审查。
5. Settings、memory/knowledge/skills/MCP/usage/collaboration 和多仓库交付。
6. Browser WASM 与部署切换。
7. Desktop host 与各 OS 安装验收。
8. 通过全量 parity matrix 后移除旧 UI 与旧依赖。

每个垂直切片交付实现、测试、截图/录像或其他用户可观察证据、更新后的 parity matrix；不能只提交空壳页面或 crate 拆分。

## 12. 回退、数据迁移与正式决策步骤

UI 重构第一阶段不改变数据库 schema、ProductStore 权威、StateIndex、用户目录或 API 事件记录。因此 G0–G6 回退应退回应用版本即可，任何 UI-local preference migration 需支持旧 key 读取并验证不会抹掉用户偏好。不要建立一次性会改写 runtime artifacts 的格式迁移。

正式切换前需完成：

1. 负责人批准以 GPUI 替换 Web 与 Desktop 的当前技术决定。
2. 决策记录新增 GPUI 全端 UI 的正式 ADR，并说明 Tauri + React/Next.js 决策被什么条目 supersede。
3. 更新 `docs/desktop-plan.md`、`apps/web/AGENTS.md`、`docs/architecture.md`、`docs/system-overview.md`、架构 SVG、`docs/development.md`、用户指南和构建/CI 文件。
4. 通过 G0–G7 对应门槛，记录 `Cargo.lock`、Node/Rust、OS、GPU、浏览器、安装包 hash、真实命令和未运行项。
5. 旧 React/Tauri 源码只有在所有受支持的使用路径有 GPUI 替代、浏览器与原生升级/恢复验收通过且回退方案可用时才从默认构建中移除。

如 G1 无法建立稳定的 browser WASM UI、API transport 或必要的 sandbox preview 路径，则暂停全面切换并提交实测结果；重构范围需要重新明确后再继续。

## 13. 实施前阅读索引

- Rove 当前模块与依赖方向：[architecture.md](../architecture.md)
- Rove 系统说明：[system-overview.md](../system-overview.md)
- 活动桌面合同与验收：[desktop-plan.md](../desktop-plan.md)
- 当前 Web 交互规范：[web-console-design.md](../web-console-design.md)
- 设计 token 约束：[../../DESIGN.md](../../DESIGN.md)
- OpenAPI 与 auth/SSE：[api.md](../api.md)
- Rust/Web/desktop 测试与 Git 流程：[development.md](../development.md)
- 隔离会话与多仓库操作：[user-guide.md](../user-guide.md)
- 当前技术决策：[decisions.md](../decisions.md)
