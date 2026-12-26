# Rove GPUI 首轮本地评审

2026-12-15 · `feature/gpui-p0` · 基线 `7a2bb166554e844d974053848970c7ab74f297eb` · [设计提案](../../../docs/plans/gpui-refactor-design.md) · [复现步骤](../../../docs/development.md#gpui-feasibility-probe)

**结论：共享 Rust UI 在 macOS 和两种浏览器图形后端可运行。建议继续隔离验证，暂缓迁移产品页面。** 这次检查覆盖 G0/G1 的首个可运行切片。原生输入回调较快，浏览器端刷新、资源体积和流式更新后的下一帧回调仍有明显成本。当前结果不足以支持替换现有 React/Tauri 产品。

| 影响 | 评审发现 | 关闭条件 |
|---|---|---|
| 阻断主工作区集成 | `icu_casemap ~2.2.0` 与候选依赖图无法共同解析。临时副本改用 2.4 后，API 和探针联合编译通过 | 独立评审 ICU 约束及根锁文件变化，覆盖各平台路径和别名合同 |
| 阻断浏览器性能结论 | Web 静态目录 19.38 MiB，React 为 6.13 MiB。流式更新至下一帧回调 P95 分别为 31.45 和 19.80 ms | 在相同复杂内容上核对合成器实际呈现、资源加载和长帧，再判断用户可感知差异 |
| 阻断产品功能切换 | 探针把静态 Markdown 与等高虚拟行分开。传输页、生成的 Rust 解码器和回放 UI 各自验证，尚缺真实产品会话贯通 | 在同一会话验证历史、流式富文本、附件、审批、用户输入、队列、文件、diff 与 Canvas，保留完整数据和阅读位置 |
| 阻断平台验收 | Windows/Linux 仅有交叉检查。macOS 用程序注入按键与组合文本 | 实机测试原生输入法、跨字体回退、系统剪贴板、键盘导航、读屏、DPI 切换、预览生命周期与安装升级 |

## 尾部跟随和中文输入

[共享界面](../../../apps/gpui/src/lib.rs) 使用 GPUI Kit 窗口、Graphite 浅色 token、可选中 Markdown、`InputState` 和 `uniform_list`。启动时显示 160 行，每 16 ms 增加 32 行，到 20,000 行停止。定时器以绝对截止时间补齐迟到的批次。上滚手势取消上一轮排队的跳底请求，点击「回到最新」后恢复跟随。

[自动检查](../../../apps/gpui/verify.mjs) 在 Chrome WebGPU 上观察到总行数从 992 增至 1,568，可见范围一直为 `[919, 939)`。在 Chromium WebGL2 上总行数从 896 增至 1,440，可见范围一直为 `[855, 875)`。范围使用从零开始的索引。两次都把视口高度从 800 改为 720 再恢复，回到底部，完整回放到第 20,000 行，重播、暂停、继续，全程保留 `Rove 中文草稿`。Chromium 禁用硬件和软件渲染后出现中文启动错误。[实测输出](browser-checks.txt)

| 后端 | 上滚阅读 | 到达末行 |
|---|---|---|
| Chrome 159.0.8154.59 · WebGPU | [阅读位置](gpui-BrowserWebGpu-reading.png) | [第 20,000 行](gpui-BrowserWebGpu-latest.png) |
| Chromium 148.0.7778.96 · WebGL2 / SwiftShader | [阅读位置](gpui-Gl-reading.png) | [第 20,000 行](gpui-Gl-latest.png) |

## 六轮浏览器对照

Apple M6，12 核 GPU，24 GiB 统一内存，macOS 27.2.1（26B131），Metal 4，系统随附驱动。使用 Chrome 159 headless、1280 × 800 CSS 像素、1×，在同一台机器上交替先运行 React 和 GPUI，各三次。两边使用发布构建和新浏览器进程，系统磁盘和图形缓存可以复用。每轮恢复 160 行文本，刷新后逐次按 `a` 120 次、向上滚动 60 次，回到底部，再追加 60 批相同的编号文本至 2,080 行。[逐轮数据](web.jsonl) · [对照脚本](../../../apps/gpui/compare.mjs) · [React 夹具](../../../apps/gpui/react-fixture.mjs)

每个数值取六轮对应统计量的中位数。每轮 P50/P95 采用 nearest rank。CPU 和 RSS 后的括号是各轮范围。

| 测量项 | React / Next.js | GPUI / WASM |
|---|---:|---:|
| 首次导航至恢复标记，ms | 138.5 | 123.0 |
| 刷新至恢复标记，ms | 62.0 | 96.5 |
| 按键至下一次 rAF，P50 / P95，ms | 15.40 / 16.20 | 15.15 / 15.95 |
| 滚轮至下一次 rAF，P50 / P95，ms | 1.00 / 1.70 | 0.20 / 0.35 |
| 输入与滚动采样窗口，ms | 4,075 | 4,027 |
| Chrome 进程合计 CPU，ms | 1,267（1,122–1,577） | 1,345（936–1,629） |
| 窗口结束时 RSS，MiB | 825.5（822–828） | 829（825–834） |
| 批次产生至界面更新，P50 / P95，ms | 10.50 / 18.30 | 9.10 / 15.30 |
| 批次产生至更新后下一次 rAF，P50 / P95，ms | 13.90 / 19.80 | 25.10 / 31.45 |
| 每轮观测的不同更新时间数 | 60（60–60） | 56.5（55–58） |
| 第一批至最后一批产生，ms | 970 | 955 |
| 第一批产生至末批更新后下一次 rAF，ms | 990 | 981.5 |

- 恢复标记在 React 侧要求输入框可编辑且 DOM 中已有第 160 行，在 GPUI 侧要求窗口已就绪且列表已投影至第 160 行。React 经过 Playwright mock API 和产品状态，GPUI 在内存构造列表。两边均排除真实模型与磁盘读取。
- 输入和滚轮捕获监听器排入 `requestAnimationFrame`（rAF）。这些时间受事件分发相位影响。脚本另行断言最终字数与滚动距离。Chrome CPU 取 CDP 进程计数器差值，退出进程可能漏计，RSS 合计可能重复计入共享页。CPU 区间重叠，样本无法证明 CPU 节省。
- React 向生产 reducer 注入 `llm_chunk`，以 `MutationObserver` 首次发现对应行计时。GPUI 用 Rust 回放任务，在列表计算可见范围时计时。两边都为每个批次记录首次包含它的更新，合并更新时所有涉及批次均进入统计。迟到后同时补发的 GPUI 批次共用实际追加时间。
- GPUI 通常在 rAF 内计算列表，再申请一次 rAF 会跨到下一帧。React 的 DOM 更新有机会赶上当帧回调。两个探针均未观测像素实际呈现，回调差值不能换算成用户看到内容的额外等待。滚轮回调也无法推算掉帧率。GPU 忙碌度、显存峰值、合成器呈现与视图子树 CPU 尚缺采样。

## macOS 桌面对照

[Tauri 脚本](../../../apps/gpui/desktop.mjs) 将 160 行的 React 响应夹具注入临时 `desktop-dist` 副本。两次独立构建各启动三次，WebKit 内容区均为 1280 × 800，2×。原生 GPUI 连续启动五次，内容区一次为 1280 × 800、四次为 1280 × 801，均为 2×。每轮每组连续输入 120 次。表中是逐轮分位数的中位数。[逐轮记录](desktop.json) · [原生测量](../../../apps/gpui/src/measure.rs)

| 场景 | P50 | P95 | 计时区间 |
|---|---:|---:|---|
| Tauri 静态 | 17.00 ms | 17.50 ms | WebKit `insertText` 调用前至下一次 rAF |
| GPUI 静态 | 8.332 ms | 8.401 ms | `dispatch_keystroke` 前至 GPUI 下一帧回调 |
| GPUI 回放中 | 8.332 ms | 8.482 ms | 持续追加文本，输入一半后上滚并检查位置 |

GPUI 验证原生窗口句柄、焦点、初始跟随、滚动偏移、全选、标记文本和中文替换后关闭。GPUI 入口至首帧回调中位数为 205 ms。Tauri 的 WebKit 导航至就绪中位数为 109 ms，启动宿主和 API 的时间在其计时起点之前。`totalMs` 还包含 120 次输入和上报。刷新调度、输入注入路径和产品功能量均有差异，现有数据只能支持进一步验证原生输入响应。

## 构建、体积与依赖

Rust 1.100.1，Node 24.22.1，pnpm 10.0.0，wasm-bindgen 0.2.130。原生和 WASM 使用 Cargo `release`，React 使用 `next build` 静态产物，Tauri 使用 `tauri/custom-protocol`。静态体积按目录下文件字节数相加，gzip 按文件独立压缩后相加，级别 6。实际首屏传输量取决于请求集合与服务器压缩配置。

| 产物 | 原始字节 | gzip 字节 |
|---|---:|---:|
| React `web-dist`，106 个文件 | 6,428,143 | 1,714,141 |
| GPUI `target/gpui-web`，9 个文件，含字体、许可及连接测试页 | 20,319,247 | 6,540,333 |
| 其中去除名称段的 `.wasm` | 19,824,663 | 6,360,852 |
| Tauri 正式构建裸可执行文件 | 92,958,800 | — |
| GPUI 原生探针裸可执行文件 | 26,972,272 | — |

原生探针只含窗口和回放场景，Tauri 包含产品 UI、API 与运行时。安装包、签名和清洁机器冷启动仍需单独验收。

| 目标 | `cargo check --locked` | 已运行的验证 |
|---|---|---|
| `aarch64-apple-darwin` | 通过 | 原生发布版、`--measure`、Clippy、格式检查 |
| `x86_64-pc-windows-msvc` | 通过 | macOS 上使用 Homebrew LLVM 交叉检查，待链接和 Windows 实机测试 |
| `x86_64-unknown-linux-gnu` | 通过 | macOS 上使用 Zig 0.14.1 交叉编译 C/C++ 和 Debian amd64 pkg-config 元数据，待链接和 Linux 实机测试 |
| `wasm32-unknown-unknown` | `--lib` 通过 | Clippy、发布版加载、WebGPU 和 WebGL2 回归 |

[独立清单](../../../apps/gpui/Cargo.toml)和[锁文件](../../../apps/gpui/Cargo.lock)将原生窗口、Kit 控件、原生句柄检查与浏览器 JS 桥接依赖限制在实验目录。现有 Tauri/WebView 和 React 依赖无法提供 GPUI 原生与 WASM 共用的渲染树。`check-contracts.mjs` 仅在临时 crate 中使用锁内的 Serde 与 serde_json，前端 TypeScript 类型无法直接参与 Rust 解码验证。

- 对四个目标执行 `cargo tree --locked --manifest-path apps/gpui/Cargo.toml --target <triple> --prefix none --format '{p} {f}'`。活动图只有 `gpui-pre 0.3.15`、`gpui-kit`、`gpui-base`、`gpui-component` 和 `gpui-kit-assets` 各一份，后四者均为 0.12.0。活动图中 `gpui-fast`、`lb-wry` 和 `wry` 的数量均为零。
- 原生 `gpui-kit` 使用默认 `gpui-pre,component,assets,x11,web-threads`，`raw-window-handle` 为 0.6.2。WASM Kit 只选 `gpui-pre,component,assets`。四个目标上 `gpui-pre` 经传递依赖合并后都显示 `default,font-kit,wayland,windows-manifest,x11`。直接依赖的 `default-features = false` 仅影响该条声明。
- 在仓库临时副本移除探针清单的独立 `[workspace]` 并加入根 `members`，使用原根锁和 `cargo tree --offline -p rove-gpui-probe` 可重现解析失败。Kit 的可选 `gpui-fast-web` 在锁文件解析时引入对 `icu_properties ^2.4.0` 的需求，`icu_casemap 2.2.0` 要求 `icu_properties ~2.2.0`。选中的 `gpui-pre` 也要求 `icu_segmenter ^2.3.0`。锁文件解析包含可选包，实际编译图由目标和 feature 决定。
- 同一临时副本把 `icu_casemap` 改为 `~2.4.0` 并重解锁，`cargo check --locked -p rove-gpui-probe -p rove-api` 在 macOS 通过。`cargo test --locked -p rove-engine --test apply_patch_contract` 在根工作区 2.2 和临时 2.4 各通过 12 项。该升级仍需独立评审。

### SHA-256

```text
bec4ed30b4b8caecd43d55e6b688a8375b317bd62e820446be066b15deb18ff6  apps/gpui/Cargo.lock
886a975a4d7e2e50ce56b30a25e945e9897c18c5a52248381ea03a5c318910cf  apps/api/openapi.json
395554e4ff5cdd87e97c8ce551b724f0ccad6e60a5736bae61913d0493c83762  target/gpui-web/rove_gpui_probe_bg.wasm
d5530f38a9bc6393aaafa1c48242685d846bf045e08bbf9c90f6bc420b51acac  target/release/rove-gpui-probe
621f4a454ea80d194f1a0037cdfce93850c80354b5db577bd2f5dbc6bdeecd58  target/release/rove-desktop
f648fd6f539447eb77d5f7d9f9a946a6cc180cc0c57c4d59f78fbdd379cd1642  target/gpui-tauri/release/rove-desktop
```

## 传输和生成合同

[连接测试页](../../../apps/gpui/web/transport.js) 复用 Web 的 `browser-auth.ts`。两个浏览器均用隔离临时目录里的 `rove-api --web-dist` 和 Fake 模型验证登录、清空输入、HttpOnly Cookie、刷新后 REST、新标签页缺少绑定时返回 401、Job SSE 断开后使用 `Last-Event-ID` 取到下一个序号、登出清除 Cookie。禁用 `sessionStorage` 后当前页面可登录，刷新后重新要求登录。UI 回放和传输检查使用同源静态包的两个入口。

[生成实验](../../../apps/gpui/check-contracts.mjs) 读取 `apps/api/openapi.json`，从五个根类型展开生成 106 个 Rust 类型。原生运行两项测试，覆盖 51 个 `StreamEvent` 变体、3 个含 `allOf` 的计划事件、递归 `subagent_event`、游标缺省与显式 null、文本与整数游标、错误响应、子任务及其尝试列表、缺字段和未知变体。生成库通过 WASM 检查。独立的原生解码程序经标准输入读取实际 Fake Job 的 18 条 SSE 事件，确认首条是 `run_started` 且包含 `run_completed`。证据仅保留通过状态和数量。

本次生成覆盖选中响应的反序列化形状，合成样本只验证结构。当前快照有 160 条路径、498 个 schema。完整请求生成、值域及格式校验、生成漂移门禁、浏览器端实际 Rust 解码和过期游标重同步仍属于 G2。`cargo test --locked -p rove-integration-tests --test api openapi_snapshot` 已对运行时和快照执行逐字节比较。

## 页面、权限与用例映射

以下用例名相对 `apps/web/tests/e2e/`（省略 `.spec.ts`），其他路径相对 `apps/web/`。表中列出的基准用例包括后续签核所需的用例，实跑范围见表后。完整产品操作继续以现有 API 的授权、状态和事件为准。

| 页面或动作 | 边界和 API | 现有基准 | GPUI 进度 |
|---|---|---|---|
| Home、工作区、会话、固定、标签、归档、搜索与命令面板 | `/product/workspaces`、`/product/sessions`、`/product/search`，工作区绑定与会话隔离 | `home-surface`、`session-rail`、`search-surfaces`、`command-palette` | 待测 50 个工作区和数百会话 |
| 历史恢复、分页、Fork、注释、长文本、回到底部 | 会话 `transcript`、`messages`、`fork`、`annotations`，游标与完整历史 | `transcript-scroll`、`transcript-pagination`、`continuity`、`rich-text-segments`、`state/transcript-projection.test.ts` | 已测等高行和静态 Markdown，待测可变高度、多轮和长代码块 |
| 草稿、附件、队列、计划和工具审批、用户输入、停止和恢复 | 会话 `attachments`、`messages`，Job `approvals`、`inputs`，服务端校验有效请求和权限 | `attachment-composer`、`queue-reorder`、`shell`、`workbench-panel`、`api/run-controller.test.ts` | 已测草稿和事件解码，产品操作待接入 |
| 连接、重放、终态、部分恢复 | `/auth/session`、`/product/events`、`/jobs/{job_id}/events`，同源与标签绑定 | `auth-login`、`real-api`、`state/product-event-stream.test.ts` | 已测本机浏览器和 Job 续传，远程 HTTPS、刷新过期、服务重启待测 |
| Inspector、文件、diff、工具证据、Review、回滚 | 工作区 `files`、会话 `artifacts`、`reviews`、`mutations/revert`，路径校验和明确授权 | `work-panel`、`structured-file-preview`、`tool-timing`、`runtime-result` | 待接入 |
| 隔离 Git 会话、多仓库交付 | `/product/delivery-worktrees` 等，内容绑定的预览及逐仓确认 | `real-api`、`delivery/WorktreeReview.test.tsx`、`delivery/DeliveryCenter.test.tsx` | 待接入 |
| 子任务、角色、尝试和用量 | 会话 `task-groups`、`/product/subtasks/{task_id}`，按父子任务归属显示 | `collaboration/SubtaskTab.test.tsx`、`product/collaboration-client.test.ts` | 已测嵌套响应结构 |
| 表格、Markdown、Mermaid、SVG、HTML、Canvas 与 Wiki | 工作区 `previews`、`canvases` 和知识接口，预览所有者、TTL 与撤销 | `structured-file-preview`、`workbench-preview-origin`、`canvas/CanvasPane.test.tsx` | 已测现有预览服务，待验证两种宿主打开、关闭和撤销 |
| Settings、信任、模型、审批规则、MCP、记忆、技能、知识、定时任务、快捷键和主题 | `/product/preferences`、`/product/mcp/servers`、`/product/scheduled-tasks` 等，区分浏览器和原生凭据入口 | `settings`、`project-trust`、`settings/*test.tsx` | 已测偏好读取，待接入设置与双语资源 |
| 本地与远程 Web、移动布局、键盘和读屏 | 标签页存储、浏览器剪贴板、文件选择、下载、辅助技术 | `accessibility`、`layout-sweep`、`polish`、`platform/browser-auth.test.ts` | 已测本机 Chrome 和 Chromium，其他浏览器、读屏和真实 IME 待测 |
| macOS、Windows、Linux 桌面 | 单实例、目录选择、原生凭据、托盘、通知、退出与 API 排空、安装更新 | `desktop-onboarding`、`platform/desktop-transport.test.ts`、[桌面矩阵](../../../docs/desktop-plan.md) | 已测 macOS 窗口和部分输入，完整生命周期待测 |
| 受开发开关控制的 `/dev/workbench` | 开发专用路由，单独检查是否发布 | `workbench`、`real-api` 可选用例 | 本轮跳过可选用例 |

预览验收候选路径为浏览器中的隔离 iframe，以及原生端通过系统浏览器打开 API 签发的短期预览会话。验证时需同时覆盖关闭、撤销、超时、信任变化及外部浏览器历史对短期 URL 的处理。`cargo test --locked -p rove-integration-tests --test api product_preview_` 已通过现有服务的 6 项隔离预览测试。原生入口方案仍待评审。

## 复测记录

[开发指南](../../../docs/development.md#gpui-feasibility-probe)列出构建和运行命令。以下为额外执行的检查。跨平台检查需先安装对应 Rust target，Windows 需要提供 LLVM 工具，Linux 需要准备目标依赖和 `pkg-config` 元数据。此 Mac 的 Linux 检查通过目标专属 `CC`、`CXX`、`AR` 指向 Zig 包装器，通过 `PKG_CONFIG_SYSROOT_DIR` 和 `PKG_CONFIG_LIBDIR` 指向临时 Debian amd64 目录。

```bash
cargo fmt --check --manifest-path apps/gpui/Cargo.toml
cargo clippy --locked --manifest-path apps/gpui/Cargo.toml --release --all-targets -- -D warnings
cargo clippy --locked --manifest-path apps/gpui/Cargo.toml --lib --target-dir target/wasm --target wasm32-unknown-unknown -- -D warnings
cargo check --locked --manifest-path apps/gpui/Cargo.toml --target aarch64-apple-darwin
cargo check --locked --manifest-path apps/gpui/Cargo.toml --target x86_64-pc-windows-msvc
cargo check --locked --manifest-path apps/gpui/Cargo.toml --target x86_64-unknown-linux-gnu
cargo check --locked --manifest-path apps/gpui/Cargo.toml --lib --target-dir target/wasm --target wasm32-unknown-unknown
```

React 测试使用 `apps/web` 目录。Vitest 12 个文件共 123 项通过，Next.js 生产构建的 Playwright 8 个文件共 45 项通过。后者使用 mock，运行中 Next 代理有 3 次连接默认 8787 端口被拒绝的日志。独立托管验收使用真实 API 与 Fake 模型，在项目根目录以 `TMPDIR=/private/tmp bash scripts/serve-acceptance.sh --skip-cargo-build --addr 127.0.0.1:18796` 运行，7 项通过，1 项可选开发工作台检查跳过。该套件单独构建英文版本，性能对照使用原始中文版本。

```bash
pnpm exec vitest run canvas inspector/canvas-panes.test.tsx state/transcript-projection.test.ts api/run-controller.test.ts delivery collaboration/reading-position.test.ts platform/browser-auth.test.ts state/product-event-stream.test.ts inspector/diagram-preview.test.ts
ROVE_E2E_WORKERS=2 ROVE_WEB_PORT=13949 pnpm test:e2e:prod tests/e2e/transcript-scroll.spec.ts tests/e2e/attachment-composer.spec.ts tests/e2e/structured-file-preview.spec.ts tests/e2e/workbench-panel.spec.ts tests/e2e/rich-text-segments.spec.ts tests/e2e/shell.spec.ts tests/e2e/work-panel.spec.ts tests/e2e/workbench-preview-origin.spec.ts --trace off --reporter=dot
```
