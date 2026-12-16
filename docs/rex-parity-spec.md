# REX 1:1 Parity Architecture Specification & Verbatim Archival Record (`docs/rex-parity-spec.md`)

> **文档状态**：Wave 0 权威真源规范（Authoritative Archival & Parity Spec）
> **编制日期**：2026-12-16
> **对标对象**：REX by Superlogical（`https://www.superlogical.com/rex`，GA `1.0.0` @ 2026-12-03，追踪至 `server 1.0.2-preview.3` / `mac 1.0.1-preview.3` / `ios 1.0.3-preview.2419` / `windows 0.1.1-preview.57`）
> **重构基线**：Kore 仓库（`dev` @ `ba63264`，领先 `v0.8.0` / `main` @ `249ce9e`）
> **目标**：原封不动归档 REX 五大维度全部探索发现与一手原文引用，并将每一项能力 1:1 映射为可并行施工、可自动化验收的 Kore 重构清单（`REX-01` .. `REX-50`）。

---

## 0. Kore 不可动摇的工程不变量（Non-Negotiable Invariants）

在 1:1 复刻 REX 五大支柱的全部能力时，所有工程流（`pty-core`、`server-proto`、`multihost`、`term-ux`、`ui-layout`）**必须**严守 Kore 既有的五大底线与护城河，绝不倒退：

1. **100% Python stdlib 零外部运行依赖后端**：`src/kore/` 运行时严禁引入第三方 PyPI 依赖（保持 Python ≥ 3.8 单命令极简集群部署；详见 `CLAUDE.md`）。
2. **浏览器零安装单文件 SPA 交付**：前端编译为单文件 `src/kore/workbench/index.html`（`vite-plugin-singlefile`），天然覆盖 Linux / Windows / macOS / Android / iOS / Chromebook，绝不放弃 Web 端。
3. **Kore Soft Onyx 视觉契约（非焦点窗格全亮度）**：采用 `#111114` Chrome / `#070708` 卡片、无噪信号指示（仅 `busy`/`waiting`/`done`/`dead` 显点）、统一 `1px currentColor` 聚焦框，**默认绝不压暗非焦点窗格文本内容**（与 REX macOS 默认 70% 非焦点内容暗化区分；若暴露该选项默认必须为 `100%`）。
4. **NFS / GPFS 生存纪律**：热运行态（`KORE_RUNTIME_DIR` 默认 `/tmp/kore-<uid>`、高频 SQLite `events.db` 落本机 SSD `$DSHOK_HOT_ROOT`）与持久态（`~/.kore`）严格隔离，严禁在 NFS/GPFS 上执行高频 `open()`/`fsync()` 或创建指向本机路径的软链。
5. **保留并放大 Kore 既有富块优势**：REX 今日仍受限于「Today a block is always a terminal」，Kore 必须保留并增强现有 `ChatView`（Composer 2.0 + Busy Queue/Steer + `@终端选区`）、`FilesView`、`BrowserView`、双模式 `[对话 | 终端]` 与 `kore mcp` 护城河。

---

# Part I：REX 五大维度全量原封不动归档与一手探索原文引用

> 本部分完整、无删节、无弱化地保留全部 5 个维度的每一条功能、协议字段、快捷键、参数边界与一手原文摘录，并严格执行 `verification.md` 的全部事实纠偏口径。
>
> **原始探索档案索引**：
> - `[SRC-SITE]` `scratch/site-recon.md`（官网、完整文档树、149 个 Changelog、下载端点与设置项全量侦察）
> - `[SRC-ARCH]` `scratch/tech-arch.md`（底层系统架构、Wire 协议、第三方开源客户端 `rexctl` / `rex-rune` / `chompy` 交叉逆向与性能实测）
> - `[SRC-COMM]` `scratch/community-intel.md`（创始人博客/Mastodon/YouTube、HN 两次 #1 主帖、Zellij 公开信、`rex-gnome` / `rexmod` / `rex-bones` 与深度评测）
> - `[SRC-KORE]` `scratch/kore-baseline.md`（Kore `dev` @ `ba63264` 逐行源码基线审计）
> - `[SRC-VERIF]` `scratch/verification.md`（一手事实交叉核验与 5 项纠偏裁决）
> - `[SRC-DEEP]` `rex-deep-dive.md`（十章节综合深度拆解报告）

---

## 1. 设计思想与核心架构（Design Philosophy & Core Architecture）

### 1.1 团队基因、产品定位与三步走愿景 `[VERIFIED]`
- **创始团队（Superlogical, Inc.）**：
  - **Mitchell Hashimoto**：Ghostty 创始人；HashiCorp 联合创始人（Vagrant、Terraform、Vault 缔造者）；2025-12-03 将 Ghostty 捐赠给联邦非营利组织，使 `libghostty` 成为 MIT 许可公共组件。
  - **Jack Pearkes**：HashiCorp 1 号员工，前工程 VP 与研发 VP。
  - **Alasdair Monk**：前 Poolside 体验负责人、Vercel 设计 VP，曾任 HashiCorp 与 Heroku 资深设计负责人。
  - **Hector Simpson**：前 Poolside Agent 体验设计师，曾于 Heroku、HashiCorp、Clearbit、Vercel 打造开发者产品。
  - **投资人与天使**：Notable Capital、Amplify Partners；天使包括 Aaron Levie、Armon Dadgar、**Dax Raad（OpenCode/SST）**、Greg Foster、Guillermo Rauch、Jacob Thornton、**Mario Zechner（Pi 创始人）**、Merrill Lutsky、Patrick Collison、Paul Copplestone、Stephen Haney、Steve Ruiz、Tobias Lütke、Tomas Reimers。
- **官方原文定位**（`[SRC-SITE]` 引用 `https://www.superlogical.com/`、`/vision`、`/rex`、`/rex/docs/what-is-rex`）：
  > *"Meet Rex. The magical, modern terminal."*
  >
  > *"Rex is a new type of terminal. It combines a native terminal app, built around the libghostty core, with a powerful multiplexer. Your sessions run on a Rex server, so they keep going when you disconnect, and any device picks them up right where they are. Run a server on your Mac, a dev box, a build server or a homelab, and every one of them feels like localhost."*
  >
  > *"We are building the multiplexer for all work."*（官网词轮循环：`all work`, `local development`, `remote access`, `coding agents`, `background jobs`, `production applications`, `live debugging`, `sandboxes`, `shared terminals`, `incident response`, `humans and machines`, `operational history`, `multiplayer work`）
  >
  > *"The terminal experience is the first application we are building on this platform."*
- **三步走总纲**（`[SRC-SITE]` 引用 `https://www.superlogical.com/vision`）：
  1. **"Build an incredible multiplexer."**
  2. **"Make everything in it composable."**
  3. **"Make it safe and operable in production."**
- **定价、隐私与商业化承诺**（`[SRC-SITE]`、`[SRC-COMM]`）：
  > *"Rex is free, forever. Your data is yours and yours alone."*
  > *"Nothing. Rex is free and always will be. You don't need an account. You can self-host it."*
  > *"Rex doesn't collect telemetry. It has no usage analytics, no crash reporting of its own, and no account or license checks."*
  - 公开维护完整外联网络端点表（`blob.superlogical.com`, `pkgs.superlogical.com`, `dl.superlogical.com`, `relays.superlogical.com`, Tailscale, Let's Encrypt, Apple）；甚至 WinGet 源显式拒收用户已装软件列表。
  - 未来商业化方向（Mitchell HN `#50750082`/`#50750196`）：① 企业机群 PAM / 访问控制与审计平面（类 HashiCorp Boundary/Vault）；② 按需即开的临时远端算力（如 macOS REX 内临时拉起 Windows 分屏测 1–2 小时）。

### 1.2 核心设计思想一：消灭「终端 + 传输 + 复用器」三层割裂（全量 PTY 流 vs tmux 视口差分）`[VERIFIED]`
- Mitchell 在 2026-12-02 Mastodon（`117719249911337851`）及 *The Changelog* 播客 Ep. 622 中指出：`tmux`、`screen`、`zellij`（v0.46 前）受限于「终端 / 传输 / 复用器分离 + 视口差分重编码」的架构死胡同，引发**双重解析、原生滚动与回卷断裂、复制粘贴割裂、强制记忆前缀快捷键（Prefix Key）**，且无法优先为聚焦窗格分配网络带宽。
- **创始人原文摘录**（`[SRC-COMM]` 引用 Mitchell Mastodon `2026-08-28`, `117175343438307850`）：
  > *"I can't tell you the number of people over my career that have said 'I tried learning tmux' First problem: the fact you have to 'learn it' at all. The world's best multiplexer is the one you don't have to learn. It just works."*
- REX 合并三层，原生 `Cmd+T` / `Cmd+Shift+P` / 触控板像素滚动直接作用于本地与远端会话（同时可选保留 leader key 序列照顾老手）。

### 1.3 核心设计思想二：双端同构 VT 状态机（Twin `libghostty-vt`）`[VERIFIED]`
- **对比三种范式**（`[SRC-ARCH]` §1.1）：
  - *传统裸 PTY 流（如 WS 裸传字节 + 环状缓冲重放）*：重连时要么重放数 MB 原始转义日志（解析慢、重放响铃/OSC 查询副作用），要么截屏（丢失回卷与 VT 模式）。
  - *传统 `tmux`*：服务端虚拟终端再向客户端终端重编码差分流，破坏原生回卷、像素滚动、Kitty 图形、同步输出并增加双倍解析延迟。
  - *REX 双端同构架构*：Go 服务端与所有原生客户端共同嵌入 Zig 编译 C ABI 的 **`libghostty-vt`**。附着时直接导出内部页表/网格/模式二进制快照（`GHOSTSNP\x01\x00`），随后流式同步原始实时 PTY 字节流，双端状态机位级一致（第三方 `chompy` 实测 **`0/26` 行差异、`0/12` 模式差异**）。

### 1.4 核心设计思想三：开放带内协议（`OSC 7501` / `OSC 7577`）取代抓屏启发式与私有 Socket `[VERIFIED]`
- **原探索依据**（`[SRC-COMM]` §2.3，引用 `https://mitchellh.com/writing/program-status-osc7501`）：
  - Mitchell 审计了 **>250 个「agentic inbox」编排工具**，指明两类破损模式：
    1. 脆弱正则抓屏/标题启发式（例如 Herdr 仅为了跟上 Claude Code 的 spinner/标题改动，3 个月内就提交了 **10 次兼容修复**）；
    2. 私有带外 Socket API（`cmux notify`、Herdr Socket API），形成 $O(N)$ 集成矩阵，且一过 SSH 或容器即失效。
  - 解决方案：定义沿 PTY 带内穿行的开放标准协议 **`OSC 7501`（程序状态）** 与 **`OSC 7577`（程序安全恢复）**——天然穿透 SSH/容器/嵌套会话，不绑定任何 AI 模型或封闭聊天框，对 Claude Code、Codex、Pi、OpenCode、Cargo、Terraform、Homebrew 一视同仁。

### 1.5 核心设计思想四：Server 零终端感知的五层 Block 抽象 + 不可变 UUID `[VERIFIED]`
- **五层对象模型**（`[SRC-SITE]` §3、`[SRC-ARCH]` §0.1、`[SRC-COMM]` §2.3）：
  - **Server**：Go 单二进制（`/usr/bin/rex`），持有 PTY/状态/回卷、运行嵌入式 Lua 5.1（`init.lua`），客户端可同时连接多台 Server（本机 + 远端 Linux/FreeBSD/Windows）统一呈现在一个 UI 中。
  - **Session**：一组相关工作（如一个项目），客户端全断开仍继续运行，拥有不可变 UUID（`session:01a10cf3-...`）与可变人类标签。
  - **Window**：Session 内的一个 Tab，持有 Block 布局树。
  - **Block**：Window 内的一个应用/窗格（`block:01a10d99-...`）。内置 Block Creator 已含：`com.superlogical.terminal`（flavor `com.superlogical.terminal.shell`）、`com.superlogical.tunnel`、`com.superlogical.fs`、`com.superlogical.audio`、`onboarding`，文档侧栏预留 `Block Plugins`。
  - **Client**：任意连接的原生客户端（Mac/iOS/Windows）或 CLI（`rex`），提供 UI Actions，开启 `Remote Control` 后可被远程驱动。
- **创始人原文摘录**（HN `#50750082`, `#50750196`, 2026-12-03）：
  - Rex Server 核心代码中 **零次出现 `terminal`、`term`、`pty` 或 `vt`**，终端只是首批可插拔 Block 之一。Mitchell 预言：*"in less than 12 months we're going to see Rex screenshots with zero terminals."*

### 1.6 核心设计思想五：消灭 Local / Cloud 二元边界 `[VERIFIED]`
- **创始人原文摘录**（`[SRC-COMM]` 引用 Mitchell Mastodon `2026-11-16`, `117628595852925836`）：
  > *"The moment any UI shows a selector between 'local' and 'cloud', the product has failed. The lines should blur, and we should build the foundational technology that makes it happen performantly, securely, and beautifully."*
- Mitchell 在 `2026-09-08` 甚至表示自己服务器上已不再开 SSH，全面用 Rex Server + Tailscale 替代交互式会话、文件传输与端口转发。

---

## 2. 性能工程（Performance Engineering）

### 2.1 双端 `libghostty-vt` 版本、渲染管线与基准口径 `[VERIFIED]`
- **版本演进（严格核验 `[SRC-VERIF]`）**：
  - GA 稳定版 `Rex Server 1.0.0`（2026-12-03）内置 **`libghostty-vt 1.0.1`**（`/rex/changelog` L663, L1769）。
  - 最新预览版 `Rex Server 1.0.2-preview.3`（2026-12-10）升级至 **`libghostty-vt v1.1.0`**（`/rex/changelog` L210）。
- **吞吐基准（严格区分首方自测 vs 第三方实测 `[SRC-VERIF]`）**：
  - **首方 Changelog 声明**（`server-0.1.0-preview.5` / `Rex Server 1.0.0` L770，无公开 benchmark harness）：
    > *"IO performance of terminal processing is now within 1% of libghostty (the fastest we can go). We previously regressed ~30%."*
  - **第三方独立实测**（Android/Kotlin 客户端 `jeffarese/chompy/docs/perf/results.md`，4-vCPU ARM64 模拟器，Ghostty commit `f54340ad` Zig `ReleaseFast` — **非官方 macOS `Rex.app` 数据**）：
    - 纯 ASCII 解析：**123.8 MB/s**（区间 122.9–190.9 MB/s）
    - Unicode 高密文本（宽 CJK、Emoji、组合音标）：**100.1 MB/s**
    - 同步整屏重绘（`DEC 2026`）：**99.6 MB/s**
    - SGR 高密样式（256 色 / 真彩色）：**83.3 MB/s**
- **原生 GPU 渲染、帧率与降级策略**（`[SRC-SITE]` §5A、`[SRC-ARCH]` §1.1）：
  - macOS / iOS 原生 Metal 渲染栈，支持 **Display P3 广色域**、**120 Hz ProMotion 像素级平滑滚动**、**9 种自定义 GPU 光标着色器**。
  - Windows 原生 GPU 渲染支持可配置 `Max FPS` 上限；将标签脉动工作点与进度条动画统一限制在 **30 FPS** 以节省 CPU 与电池（`windows-0.1.1-preview.53`）；无 GPU（如 VM/RDP）时自动切软件渲染器并**自动关闭 Backdrop Blur** 保持帧稳（`windows-0.1.1-preview.50`）。
  - **启动首帧即就绪**（`mac-1.0.1-preview.2`）：*"Faster launch. Rex opens faster, and its first frame already shows the sidebar, your selected tab and attention dots in place, with no scrolling or popping in."*
  - **iOS 会话保活秒切**（`ios-1.0.0`）：返回会话列表时该会话的所有标签保持连接不断，切换标签瞬间打开。

### 2.2 分页压缩 Scrollback、视口优先恢复与大块分页 `[VERIFIED]`
- **服务端有界分页回卷**：每个终端在服务端保存约 **64 MiB** 回卷内存（约 **100,000 行** 80 列纯文本；更宽或高样式终端行数相应减少），满后按固定页粒度淘汰最旧历史（`/rex/docs/reference/cli` `rex capture`）。
- **页压缩实测**（`jeffarese/chompy` 第三方实测）：14,000 行 × 150 列最坏随机 Base64 文本，**18.5 MB 未压缩 → 6.67 MB 压缩后**（带样式 **24.2 MB → 10.5 MB**）。
- **就地压缩恢复无内存尖峰**（`mac-0.1.0-preview.10`）：*"Restoring disk-snapshotted terminals now compresses in-place to avoid a large memory spike during restore."*
- **视口优先 `GHOSTSNP` 加载**（`chompy` 实测）：活屏幕恢复 CPU 仅 **0.12 ms**（13 KB），14,000 行全历史仅 **6.7 ms**（2.1 MB）；在 48 KB/s 极慢链路上，无论历史是 2K 还是 14K 行，**首屏展示恒为 ~1.5 s**（vs 43.5 s 全部下完）。
- **局部 `format` 切片 + 分片 Blob**：`com.superlogical.terminal.format` 支持仅序列化当前活屏或光标前内容避免扫描 64 MiB 全量历史（`server-1.0.2-preview.1`）；超限大结果/选区返回 `blob id`，通过 `blob_read(id, offset, max_bytes)`（UTF-8 边界安全，~5 分钟 TTL）分页拉取，不撑破 1 MiB 控制帧限制。

### 2.3 单机高密扩展：C Trampoline `unshare` + 静默 PTY 移入共享 `epoll` `[VERIFIED]`
- **原始记录**（`[SRC-COMM]` §2.2、`[SRC-VERIF]` §1 #7，Mitchell Mastodon `2026-10-07`, `117401363575721742`）：
  - **首方 alpha 构建自测**：单机运行 **10,000 个活跃终端仅占 3.8 GB 内存**（设计目标 **100,000**）。
  - **两项核心系统工程手法**：
    1. Linux fork 阶段通过 **C trampoline 执行 fd-table `unshare`**，绕过 Go 运行时在高 fd 数量下的 fork 锁与复制风暴；
    2. **动态 fd 迁移**：静默空闲超过 **2 秒**的 PTY fd 自动从阻塞读线程剥离，移入共享 **`epoll`** 事件循环线程，有新输出时再动态调度。
  - **严格口径备注**：首方 alpha 自测，未与其他复用器同口径对比，且测试中静默 >2s 终端已停泊于共享 `epoll`（非 10,000 个终端并发满速 stdout 洪水）。

### 2.4 Per-Terminal `systemd` cgroup OOM 隔离 `[VERIFIED]`
- 在 systemd 托管模式（`rex.service`、NixOS、home-manager、`rex server install`）下，**每个终端运行在独立的 Linux cgroup 中**（`/rex/changelog` L665）。单个终端内失控进程触发 `systemd-oomd` 时，仅杀死该终端进程树，绝不连带击毁 Rex Server 与其他全部会话。

### 2.5 权威 PTY 背压、事件合并、查询洪水防护、流压缩与 OS 极端边界 `[VERIFIED]`
- **权威 PTY 背压**（`mac-0.1.0-preview.11` 原文）：
  > *"The authoritative terminal applies backpressure on the pty when all connected clients have a queue."*
- **慢/休眠客户端多订阅隔离**（`/rex/changelog` L623 原文）：
  > *"A terminal that paused its output for a client that stopped reading, such as a sleeping laptop, now resumes as soon as another client connects to it, instead of showing only its snapshot for minutes."*
- **元事件限流合并**（`mac-0.1.0-preview.11` 原文）：
  > *"Terminal events such as bells, title changes, etc. are now rate limited and coalesced to 10/s to avoid DoS from malicious programs."*
- **VT 查询回写队列防 OOM**（`/rex/changelog` L564 原文）：
  > *"A program that prints queries but never reads its input, such as `cat` on a file full of them, no longer makes the server's memory grow without limit."*
- **传输压缩**：控制面 `permessage-deflate` + 数据面流压缩（`/rex/changelog` L740）+ Kitty 本地文件/shm 图形压缩转码（~5× 缩小，L562）。
- **嵌入式 Lua 5.1 引擎优化**（`server-1.0.0` / `1.0.1`）：Fork Go Lua 依赖，修复 `string.rep` 运行时崩溃，10 万次 `string.gsub` 从 **1.2s 压至 7ms**，Lua 密集循环 +15%，快捷键 +12%，`tostring` +24%。
- **生产级 OS/容器/硬件边界打磨**（`[SRC-ARCH]` §4.2）：
  - 大页内存适配（如树莓派 5 的 16 KB / 64 KB 页，L758）；
  - 并行 SIGHUP 关闭（关闭会话/窗口/服务并行发信号，总耗时 ~1s 而非 1s×N，L615）；
  - Tailscale MTU < 1360 启动告警（防分片卡死，L768）；
  - 容器同 PID 复用清理与启动时间戳联合校验（L684）；
  - Windows 企业 EDR（如 BeyondTrust）拒绝 `AssignProcessToJobObject` 兼容（L511）；
  - macOS 合盖或息屏时推迟 Sparkle 自动更新重启防 GPU 管线假死（L858）。

### 2.6 Kore 现有 5 大性能瓶颈源码实证（`[SRC-KORE]` & `[SRC-VERIF]` 8/8 核验）
1. **HiDPI 强制 DOM 渲染**：`src/kore/workbench/web/src/lib/term/settings.ts:52-60` 中 `wantsWebgl()` 返回 `dpr === 1`（规避 `@xterm/addon-webgl@0.19` + `@xterm/xterm@6.0` 在 `dpr >= 2` 缩放 bug `#2662`），导致所有 Retina/4K 设备退化为慢速 DOM 渲染。
2. **进程级 Tap 子进程 + `MAX_STREAMS = 32`**：`server.py:614,2456,2785` 与 `koreops.py:6383-6406` 每终端窗格 fork 独立 `python3 koreops.py tap` 子进程 + 读线程。
3. **Base64-in-JSON 文本帧 + 逐字节 JS 解码**：`server.py:2795-2798`（无 `permessage-deflate`、无二进制帧）+ `terminal.ts:404-417` `atob()` 逐字节构造 `Uint8Array`。
4. **串行 HTTP POST 输入 + 无池化 TCP 握手**：`terminal.ts:309-338` `sending = true` 逐 RTT 串行阻塞 `POST /api/kore/input` → 5 跳链路 → `kore-bridge.py:238-280` 每次 `urllib.request.urlopen()` 建新 TCP 连接。
5. **隐藏 Tab 与双模式常驻泄露流**：`TabGroupPanel.tsx:368-427` 已访问窗格及 `ChatView`/`TerminalView` 双视图永久保持挂载（`invisible pointer-events-none`），持续占用 `MAX_STREAMS` 与后台 `tap` 进程。

---

## 3. 终端连接稳定性与漫游（Connection Stability & Multi-Client Roaming）

### 3.1 三层故障边界与完整恢复语义 `[VERIFIED]`
1. **客户端崩溃 / 退出 / 切设备**：服务端权威持有全部 PTY、布局树与 64 MiB `libghostty-vt` 状态及回卷中的 Kitty 图像，任意设备重附着零损失。
2. **瞬时断网 / Wi-Fi↔5G 漫游 / 笔记本休眠唤醒**：双平面 Token 断点续传 + **60 秒**服务端留存，零闪屏、零丢滚、零丢字节。
3. **服务端重启 / 升级 / 宿主机重启 / 崩溃**：磁盘持久化快照（`servers/<id>/snapshot`，权限 `0600`/`0700`，CWD 变更 ~1s 刷盘、新窗格立即刷盘）+ **`OSC 7577` 签名恢复** + `detect` 规则；保留完全一致的 Session/Window/Block UUID 与标签，在用户原 Shell（`zsh`/`bash`/`fish`/`nushell`/`pwsh`/`cmd`/Git Bash）完成启动与 `direnv` 钩子后以**真实 Shell 作业（支持 `Ctrl-Z` / `fg`）**恢复程序；`login-server` 升级不重启个人会话进程。

### 3.2 双平面分离 Wire Protocol 全量精确规范（`[SRC-ARCH]` §2.2 & `[SRC-VERIF]` §1 #6 100% 核验）
- **控制面：`GET /api/control`（`Sec-WebSocket-Protocol: rex.control.v1`）**：
  - JSON 文本帧、`permessage-deflate`、单帧上限 **1 MiB**、版本化 `api_revision`（0–41+）。
  - `hello` → `welcome` 下发 `reconnect_token`；优雅关闭（WS Close `1000`）立即释放，突发 TCP 断开保留状态 **60 s**（`connection_state: "lost"`）。
  - **`session.bootstrap` 单 RTT 原子引导**：一次 RPC 同时完成事件订阅（`event_scope`）、列出会话、附着偏好/多个会话、并预签发最多 **8 个** 可见 Block 的 `data_tickets`。
  - **先订阅后快照（消除 Subscribe-vs-Snapshot 竞态）**：服务端先将连接加入事件流订阅，再拍状态快照，并给 RPC 响应和每条事件打上单调无空洞 `seq`。客户端先应用快照，再重放所有 `event.seq > response.seq` 的事件（含早于 RPC 响应先抵达线上的事件）。
  - **>8 MiB 慢消费者熔断**：客户端在控制面落后超过 **8 MiB** 时，服务端直接关闭连接（绝不静默丢事件或撑爆内存），迫使客户端重连执行全新 bootstrap。
  - **并发读 vs 严格保序写**：同一控制连接上 `block.event` 与 `client.key` 严格按到达顺序串行执行，而只读方法（`block.method`、`session.view`）可并发管线化；`terminal.input` / `rex send --submit` 原子合并粘贴文本与回车防并发插队。
- **二进制数据面：`GET /api/data`（子协议 `rex.data.terminal.v1` / `rex.data.audio.microphone.pcm16k.v1` / `rex.data.audio.speaker.pcm48k.stereo.v1`）**：
  1. 控制面调用 `data.connect(session_id, block_id, data_ref_id="terminal", subprotocol="rex.data.terminal.v1")` → 获取 16 字节 base64url **单次有效 `ticket`**（**60 s TTL**，绑定调用者 principal；他人冒用返回 `REJECT 0x01` 并当场烧毁票据）。
  2. 打开 `/api/data` 二进制 WebSocket，**5 秒内**发送 17 字节 **`HELLO`**：`[0x01][16B ticket]`。
  3. 服务端回复 32 字节 **`WELCOME`**：`[0x81][16B resume_token][3B zero][u32_le keep_ms][u64_le nonce]`，或 2 字节 **`REJECT`**：`[0x82][u8 reason]`（原因码 `1`–`7`）。
  4. 服务端以 1 B–64 KiB 二进制分块流式发送：首先是 **`GHOSTSNP\x01\x00` TLV 快照**（活屏幕在前，回卷历史在后，以 `tag == 6` `FINISH` + CRC 收尾），紧接无缝流式发送实时原始 PTY 字节。
  5. **64-bit Nonce 防伪造带内 APC 帧**：数据流中穿插 `ESC _ rex1;<u64_nonce>;<json> ESC \`（承载 `resize`、`theme`、`child_exited`）。因 `nonce` 每通道在 `WELCOME` 随机下发，远端不可信程序 stdout 无法伪造控制事件。
  6. **60 秒字节偏移断点续传**：断线 60 s 内重连发送 25 字节 **`RESUME`**：`[0x02][16B resume_token][u64_le received_bytes]`（计入快照字节，不含 `WELCOME`）→ 服务端返回轮换后的新 `resume_token` 与**同一 `nonce`**，从精确字节偏移补传缺失段。
  7. **Abrupt TCP Drop `REJECT 3` 边界条件**（`rexctl/PROTOCOL.md` L160）：突发 TCP 硬断时，偶发已 flush 但未被服务端尾缓冲保留的字节，此时即便客户端字节计数完全精确也会收到 `REJECT 3`；客户端平滑回退至 `data.connect` 拉取全新 `GHOSTSNP` 快照（同时对瞬态快照解码失败自动重试，`windows-0.1.1-preview.55`）。

### 3.3 弱网心跳、Waiting Cover、0-RTT 缩放 vs Mosh 取舍 `[VERIFIED]`
- **解耦 Ping 防队头阻塞**：修复大快照/海量 stdout 排队导致心跳回包超时误断的经典问题（`/rex/changelog` L622, L739；`chompy` 证实数据连接不再由客户端盲发 ping，由服务端统筹保活）；OS 级半开连接击穿推荐配置 `TCP_KEEPIDLE=15s`, `TCP_KEEPINTVL=5s`, `TCP_KEEPCNT=3`, `TCP_USER_TIMEOUT=30s`（`rex-rune/src/transport.rs`）。
- **OS 网络路径瞬时感知**（`ios-1.0.1`, L404）：断网瞬间立刻显示 `"No internet connection"` 而非干等 ~5 秒超时。
- **非破坏性 Waiting Cover**（`ios-1.0.0`, L417, L900 原文）：
  > *"While a terminal connects, reconnects or fails to connect, it dims and shows the reason, with a Retry button when retrying can help. You can still scroll its history meanwhile."*
- **显式断开/重连主机**：右键远端主机可暂停断开（灰显、跨重启记忆、不删配置）。
- **0-RTT 客户侧投机缩放（Smooth Terminal Resizing）**：*"Reflow terminal text on the frame a pane changes size, without waiting for the server."*
- **vs Mosh / Eternal Terminal 理性取舍**（`[SRC-ARCH]` §2.4）：REX 放弃 Mosh 预测本地回显（换取 64 MiB 完整回卷、Kitty 图形、复杂 TUI 零错乱与 0-RTT 本地重排），用 Tailscale/Pairing WireGuard UDP 覆盖 IP 漫游 + TCP/`ssh://` 60s 字节偏移续传 + TCP 443 防火墙穿透。*（Kore 进阶反超策略：仅在终端处于规范行编辑 `canonical && echo` 时选择性开启轻量化预测本地回显，TUI 原始模式自动关闭。）*

### 3.4 多端协同与防误操作安全网 `[VERIFIED]`
- **Per-Block 尺寸所有权队列（`session.own_block` / `session.disown_block`）**：
  - 两种声明模式：`take`（立刻成为 Owner 并压入队头）与 `request`（仅当无 Owner 时接管，否则排在所有 `take` 之后）。
  - 仅当前 Owner 的几何尺寸（`columns`, `rows`, `cell_width_px`, `cell_height_px`）决定 PTY 尺寸；Owner 掉线时移交下一客户端，若在宽限期内重连且无人显式抢占则**自动收回原 Block 所有权**。
  - 手机从后台切回时自动重新接管/适配手机高度（L168）；手机端查看最小化悬浮窗不会导致桌面端展开（L419）；**各客户端独立维护每个 Session 的当前激活 Tab**（`rex-rune` #237）。
- **关闭后悔期（`undoable_for_secs` — 严格三层口径 `[SRC-VERIF]` §1 #1）**：
  1. **GA `1.0.0`（Dec 3）**：固定约 **1 分钟**（布尔 `undoable: true`，API rev 20–32）。
  2. **Post-GA GUI 设置**（`Mac 1.0.1-preview.1` Dec 5 / `Windows 0.1.1-preview.55` Dec 11）：滑块可配 **Off 到 5 分钟（0–300 s，默认 1 分钟）**。
  3. **Server API rev 33+**（`/rex/docs/reference/api` L172, L775, L814）：整数参数 `undoable_for_secs`，服务端硬上限 **600 s（10 分钟）**，0 或省略为立即关闭。保留期内 PTY 在服务端 hold buffer 持续活跑，`⌘⇧T` / iOS 摇一摇瞬间满血复活。
- **Antithesis 确定性仿真测试 & 前后向 API 兼容**（`/rex/changelog` 原文）：
  > *"Terminal streams that drop and reconnect no longer get stuck when the client stops reading partway through catching up, or when a reconnect reply is lost. We're increasingly using Antithesis (https://antithesis.com/) to test the Rex server, and many of the bugs above were found via Antithesis runs."*
  > *"No more Rex server restarts! This release includes our new system for forwards and backwards API compatibility. As a result, required server restarts from this point forward will be exceptionally rare."*

### 3.5 Kore 现有连接稳定性 7 大缺口源码实证（`[SRC-KORE]` & `[SRC-VERIF]`）
1. **`since_seq` 全链路未接线**：`native_pty.py:226-231` 已写好 `EventRing.events_since(since_seq)`，但 `kore-agent.py:1059`、`koreops.py:6339,6383-6406`、`server.py:2574-2575,2764-2815`、`kws.ts:89,216` 全程 0 处传参 → 每次断连执行 `terminal.ts:412` `term.reset()` 闪屏清历史。
2. **客户端半开/漫游失明**：`kws.ts:157-177` 无应用层 ping/pong watchdog，无 `online`/`offline`/`visibilitychange` 监听。
3. **4.2s 瞬断永久降级 SSE**：`terminal.ts:433-443` 在 3 次 `err`（600/1200/2400 ms）后永久跌落 1Hz `subScreen()` 且永不自动恢复。
4. **网络闪断静默丢按键**：`terminal.ts:329-330` `flush()` `.catch()` 直接 `queue = []`。
5. **零预测本地回显**：`terminal.ts:305` 仅在 `screen` 降级模式做本地回显。
6. **SSH 反向隧道无自动重连**：`tunnel.py:5` 注释声称 `(auto-reconnect)`，但 `tunnel.py:215-246` `_watch_proc` 遇退出直接设 `state = "error"` 结束。
7. **tmux Tap 突发丢帧 + 非聚焦跳过 `fitGeom()`**：`koreops.py:6359-6361` 超 256 KiB 丢字节全屏重绘；`terminal.ts:231` `if (!focused || document.hidden) return` 导致非聚焦分屏几何错位。

---

## 4. 多机架构与远端人体工学（Multi-Machine & Remote Ergonomics）

### 4.1 传输层完整分类（1 本地 + 6 远端 + 实验性 `tailcat`）`[VERIFIED]`
依据 `[SRC-VERIF]` §1 #4 权威核验分类：
- **本地（默认，非远端）**：Unix Domain Socket（`unix://`）/ Windows Named Pipe（`\\.\pipe\rex-<SID>`）。敏感管理 RPC（`server.stop`、`server.pairing.*`、`server.tailscale.*`）强制仅限本机 IPC，网络调用返 HTTP 403。
- **远端模式 1 — `ssh://[USER@]HOST[:PORT][/SOCKET]`（官方推荐默认）**：
  - 桌面端调用用户真实系统 `ssh` 子进程（完整继承 `~/.ssh/config`、`ProxyCommand` 如 `aws ssm start-session`、Jump Host `-J`、SOCKS5/HTTP 代理、macOS 可选 SSH Agent：System / Secretive / 1Password / Bitwarden / yubikey-agent / gpg-agent / 自定义 socket）。
  - 工程打磨细节：隧道刻意关闭用户 `ControlMaster`（L669），在 `/tmp` 创建短路径 ControlSocket 避开 Unix `sun_path` 104 字节限制与 `~/Library/Application Support` 空格（L658, L668）；支持交互式 MFA（Duo 菜单、Tailscale SSH check URL，5 分钟超时），跨多路登录复用密码/口令但**绝不重放一次性 MFA 码/Duo 推送**（L517–519）；重试 `MaxStartups` 丢包（L660）及 SSH 网关登录后 1–2s 端口转发竞态（L595）；**远端未启动时自动按需拉起个人 Rex Server**。
  - iOS 端内置 `swift-nio-ssh` + Secure Enclave P-256（或 Keychain P-384）硬件 SSH 密钥，支持跳板机与 SOCKS5/HTTP 代理。
- **远端模式 2 — 内置 Tailscale（`--tailscale`）**：Server 与 iOS 内嵌 `tsnet`（`server-1.0.2-preview.3` 升级至 **v1.106.4**），无需独立 Tailscale App，支持自定义控制面（Headscale）、MagicDNS + Let's Encrypt HTTPS、ACL Tags、实验性出站 `Connect through this server's Tailscale`，支持 **ML-KEM-768** 后量子 WireGuard。
- **远端模式 3 — Host Tailscale Serve（`tailnet-serve://`）**：复用宿主机 `tailscaled` 并凭其识别调用者身份。
- **远端模式 4 — Host Tailnet Address（`tailnet://:7297`）**：直连宿主机 Tailnet 地址。
- **远端模式 5 — Plain HTTP / 自定义 VPN（`--extra-listen` + `--allow-anonymous`）**：适配自建 WireGuard / ZeroTier / NetBird，默认拒绝无鉴权明文监听，显式开启后仍强制 **DNS-rebinding 防护**（L554）。
- **远端模式 6 — Zero-VPN Pairing（免 VPN 端到端加密配对）**：
  - 无需 Tailscale、VPN 或公网开端口：两端拉取 `https://relays.superlogical.com/v1/relays.json`（每小时刷新，当前 `r901a` US East + `r902a` Gravelines），保持连接最近 2 个中继（TCP 443 + UDP 3478 STUN），用 5 分钟一次性 QR / `rex://pair` + 6 位可视化确认码（`server.pairing.open` → `confirm`）建立 **端到端加密 WireGuard + PSK（后量子对称抗性）隧道**，并主动尝试直连 UDP 打洞 + UPnP/NAT-PMP/PCP 端口映射。
- **实验特性 — `tailcat`（"Superlogical Networking"）**：位于 Mac 开发者设置的独立实验开关（*"Use Superlogical's experimental tailcat network instead of Tailscale"*）；与 Pairing 可能共享底层网络组件 `[INFERRED]`，但文档将其作为独立实验开关区分。

### 4.2 主机发现、Home Server 同步、多端点容灾与去重 `[VERIFIED]`
- **Home Server 主机注册表**：`rex hosts` 将最多 1 MiB 主机表存储在用户指定的 Home Server（`hosts.list`/`put`/`remove` + `hosts_changed` 事件），Home 离线时本地编辑进入暂存（`held`）队列待恢复后同步。*（注：官方披露 `rex hosts` 目前为 CLI 专用，尚未同步至 GUI 客户端。）*
- **多端点按序降级**：`rex hosts add studio unix:///tmp/fwd.sock https://studio.ts.net ssh://studio`——在不存在该本地 Unix Socket 的机器上自动跳过并尝试下一个端点；裸主机名自动探测 `https://HOST:443` → `https://HOST:7297` → `http://HOST:7297`。
- **同 Server 主机自动去重**：指向同一台 Rex Server 的多条已保存主机配置仅建一条连接，多余条目显示 `"Same server as <other host>"`。
- **本地配置跨远端叠加**：客户端可将本机 `init.lua` 的快捷键、模式与自定义 Lua 动作安全叠加/中继到远端主机上的会话（`rex-rune/AGENTS.md` L95–96）。

### 4.3 三种 Linux/FreeBSD Server 模式、Windows 降权与一键安装 `[VERIFIED]`
- **Personal Mode（个人模式）**：非特权用户运行在 `$XDG_RUNTIME_DIR/rex`（无 `systemd-logind` 时退至 `~/.local/state/rex/run`），按需自启，无会话/客户端 10s 后自动退出（除非显式启动或开启 linger）。
  - **NFS / GPFS 共享家目录自动分片**：通过 `/etc/machine-id`（Linux）或 `kern.hostuuid`（FreeBSD）+ 文件锁探测共享 `~/.local/state/rex`，首台机器占用主路径，后续机器自动隔离至 `~/.local/state/rex/machines/<machine-id>`，同时所有机器共享 `~/.config/rex/init.lua`（L570）。
- **Shared Mode（`rex.service` / `rex.socket`）**：锁定系统账号 `rex` 运行，`rex` 组 `0660` 访问，支持 systemd Socket Activation（`ListenStream=`）零闲置内存。
- **Login Server Mode（`rex-login-server.service` / `.socket`）**：仿 `sshd` Root Broker，凭 Tailscale 身份或 `SO_PEERCRED` 鉴权，读取热重载 `/etc/rex/accounts.jsonc`，开启真实 **PAM 登录会话**（资源限制、`/etc/nologin`、logind session），校验目标 Socket Peer UID 后移交至该用户的非特权 Personal Server；**升级 `rex-login-server` 永不杀用户活跃会话**。
- **Windows 服务降权**：`RexServer-<SID>` 以用户身份运行，在拉起 Shell/插件前**显式剥离管理员 Token**（除非 `--elevated`）。
- **一键远端部署（`rex server install ssh://HOST`）**：本地拉取 `install.sh`，向用户逐条预览远端命令（支持 `--yes`），适配 `apt/dnf/zypper/pacman/apk`（处理 Perl 同名 `(R)?ex` 包优先级、Fedora Silverblue/CoreOS/Omarchy/Amazon Linux 2/容器）、无 sudo `--user` 装入 `~/.local/bin`、离线 `--tarball-file`、自动启 `systemd` user socket + `loginctl enable-linger` 并注册主机。

### 4.4 五大远端人体工学与安全/图形/终端细节 `[VERIFIED]`
1. **`com.superlogical.tunnel` 隧道块 + 自动端口发现**：`rex forward new -L/-R`（TCP 与 Unix Socket 互转）、`rex forward open <URL|port|BLOCK>`、`rex forward share`；以 Session 内一等 Block 存在，支持 `active` / `away` / `orphaned` 状态与断线重连、重跑自动接管孤儿隧道保留固定 `-R` 端口；**`terminal.ports_changed` 自动发现终端内新监听的 dev server 端口**。
2. **动态虚拟 `SSH_AUTH_SOCK`（`rex forward ssh-agent`）**：每个终端出生自带专属虚拟 `SSH_AUTH_SOCK`；随时执行转发即可把**已打开的老 Shell** 动态切至本机 Agent（零重启 Shell、零 `eval $(tmux show-env)`），停止后平滑回退远端默认 Agent。
3. **`BROWSER=rex-open` 与 OAuth `localhost` 回调自动打洞**：终端自动注入 `BROWSER=rex-open`；当远端 CLI 触发带 `localhost:<port>` 回调的 OAuth 链接时，自动拉起临时 `-L` 转发到远端主机并在本机浏览器打开，授权完成后自动拆除隧道（L201）。
4. **原子 `rex cp` + 拖放上传/截图直贴（`com.superlogical.fs`）**：`rex cp [-r]` 暂存原子提交（保留权限/mtime/软链，中断绝不破坏目标）；Finder 拖放或直接 `⌘V` 粘贴截图到远端终端/Claude Code/Codex 窗格，自动并行上传至当前 `cwd`（单终端 **2 GiB 配额** + 剩余磁盘 **<2 GiB 拒绝保护**，剥离文件名中不可见 Unicode BiDi/ZWSP 字符，L53, L681–682），再把 Shell 转义后的远端路径直接敲入提示符。
5. **全局剪贴板 + Kitty 图形远端转码 + Terminfo/键盘/PQC/MDM**：
   - 全局跨机文本/图像剪贴板 + `OSC 52` 读剪贴板权限门（`Ask` / `Allow` / `Deny`）+ 大选区 `blob_read`。
   - 服务端拦截 Kitty 图形 `t=f`（本地文件）与 `t=s`（POSIX shm，带防 shm 收缩 SIGBUS 与 PNG 炸弹保护，L563），**压缩（~5×）转码为内联分块发往远端**，并注入初始 `TIOCSWINSZ` 像素宽高（L670）让 `chafa`/图片预览首帧即精准。
   - 自定义 `xterm-rex` terminfo + `/etc/ssh/ssh_config.d/50-rex.conf` 智能降级 `xterm-256color`（规避 OpenSSH <7.8 `SetEnv` 崩溃、<9.6 主机名注入、Nushell/tcsh 强制 `/bin/sh`，L555, L746）。
   - 全功能 **Kitty 键盘协议**（Caps/Num Lock、iPad 移位符号、越南语/中日韩 IME 组合、北欧死键）+ 微软 **`win32-input-mode`**（修复 ConPTY 下 `Shift+Enter`/`Ctrl+Enter`/`Ctrl+Tab`/`Ctrl+Break`/`Ctrl+Shift+Letter`，L200）+ 鼠标/焦点事件降噪（状态变化才发 focus、跨格才发 motion，修好 Codex 丢点击，L588）。
   - **后量子密码（PQC）**：Go `X25519MLKEM768` TLS + tsnet `ML-KEM-768` + Pairing WireGuard PSK（并坦诚披露 macOS 系统 SSH、Windows OpenSSH 9.5、iOS `swift-nio-ssh` 暂为经典算法）。
   - **企业 Fail-Closed MDM**：`/etc/rex/device-policy.jsonc`、macOS `com.superlogical.rex`、Windows `HKLM`、NixOS `programs.rex.devicePolicy`，支持锁死 `allow_remote_access`、`allow_tailscale`、`allow_anonymous`、`allow_pairing`、`websocket_origins`、`minimum_version`，多来源取最严交集，文件可被非 root 写入或为软链即 fail-closed。

### 4.5 Kore 现有多机 8 大痛点源码实证（`[SRC-KORE]`）
1. 强依赖 Server→Client `:8199` 入站直连，NAT/防火墙/笔记本无法接入（`kore-agent.py:1132-1174`、`README.md:132-138`）。
2. 浏览器↔Server 与 Server↔Agent（RCE `/exec`）全程明文 HTTP 携带静态 Bearer Token（`kore-bridge.py:254-280`、`kore-agent.py:1168`）。
3. 缺少 SSH 原生接入、`~/.ssh/config` 解析与一键远端自动 bootstrap。
4. `_agent_post()` 用无连接池 `urllib.request.urlopen()`，每次远端按键/resize/轮询均付出新 TCP 握手（`kore-bridge.py:238-280`）。
5. `sh -c "<cmd>"` 受 `MAX_ARG_STRLEN`（128 KiB）限制，文件上传被迫切 48 KiB 块（`CLAUDE.md:51-54`）。
6. `/api/kore/ports` 仅扫本机 `/proc`（`server.py:130-135,1651-1652`），无法发现/代理远端节点端口。
7. 工作区布局/置顶/终端偏好仅存浏览器 `localStorage`，无跨设备同步。
8. 异构旧版 `kore-agent` 返 HTTP 404 需手工兼容垫片与手工升级（`kore-bridge.py:201-213`）。

---

## 5. 布局、UI、UX、键盘、移动端与 Agent 生态（Layout, UI, UX & Agents）

### 5.1 视觉系统、4 方位 Chrome 与窗格打磨 `[VERIFIED]`
- **品牌字体与色彩基调**（`[SRC-SITE]` §4）：`Suisse Intl`、`JetBrains Mono` / `SF Mono`、暖灰白纸面 `#f5f5f4` / 深橄榄炭黑 `#10120f` / `#191b17`；默认主打主题 `merino-light` & `merino-dark`（12pt），共 **41 套内置主题** + 实时主题编辑/Fork + Ghostty / `.itermcolors` 原生主题导入；6 款可选 App 图标（`Rexie` / `Bright` / `Twilight` / `Vibe` / `Shell` / `Spookie`）。
- **macOS 材质与开发者外观覆写**：原生 **Liquid Glass** vs **Classic**、Tint with Theme、**Specular Highlights**（窗口/标签/窗格边缘高光）、开发者模式窗口透明度 / 2× 背景模糊 / 饱和度 / 亮度 / 非活跃窗口重绘。
- **4 方位工具栏/标签栏**（`Settings > Interface > Toolbar`）：
  - `Above` / `Below` / `Left`（240pt 侧栏，按 Host → Session → Tab 分组） / `Right`，`⇧⌘S`（`client.tab_style.toggle`）切换布局，`⌘/` 开关侧栏。
  - 显隐模式：`Always show`、`Show on hover`、`Hidden`（`⌥⌘T` 临时偷瞄）。
  - 侧栏人体工学：可调字号、`Preserve width when resizing sidebar`（调侧栏只缩窗格不改 OS 窗宽）、双指横滑开关侧栏（按 `⌥` 改横滚内容）、会话折叠/展开/折叠其他、Tab 程序图标数（竖排 0–3 / 横排 ≤5）及着色策略（`Always`/`Active panes`/`Active tabs`/`Never`）、按住 `Go to Tab` 修饰键在标签浮现**数字快捷键键帽**（Windows `0.1.1-preview.53/54`）、**撕离标签（Torn-off Tabs）**在原侧栏留占位符支持 `Go to Window` / `Restore Tab`。
- **窗格卡片、顶栏与色彩融合**（`[SRC-SITE]` §4、`[SRC-COMM]` §3.2 `rex-gnome` 审计）：
  - 密度：`Comfortable`（`10pt` 圆角卡片 + `8pt` 间距）vs `Compact`（极细分割线）。
  - `36pt` 窗格顶栏（`Always show` / `Show on hover` / `Hidden` + `⌥⇧⌘T` 偷瞄）：展示约 **180 个彩色程序图标**（玻璃胶囊 LED 点阵风格：Claude Code、Docker、Node、GitHub、GitLab、Vercel 等）、程序名、弱化 `cwd`、悬停操作（右分、下分、悬浮、缩放、关闭）。
  - **`Fill with program colors`**（`Off`/`Automatic`/`Always`）将 TUI/Neovim 背景色无缝延展进窗格内边距 + **`Include pane header`** 同步染色顶栏。
  - **聚焦环与非焦点压暗**：聚焦边缘高亮（accent/ANSI/text、透明度、`fade`/`move` 滑移/`off` 动效）；独立调节非焦点 **Content opacity**（macOS 默认 70%）与 **Surface opacity**（可至 0% 隐去 Chrome）。*（Kore 落地严守全亮度契约：默认 Content opacity 锁定 100%，保留统一 `1px currentColor` + 可选平滑滑移聚焦环。）*
  - **排版与色彩保护**：可变字重滑块、行高、字距、连字、独立粗/斜/粗斜体、合成样式回退、字体加粗/平滑、有序回退字体链、**Display P3**、**自动最小文本对比度**、**Force theme palette for text**（强行把任意 TUI 真彩/256 色重映射至主题色板 + 对比度修正）。
  - **分屏、手势与微交互**：左/右/上/下分屏（`⌘D`/`⇧⌘D`/`⇧⌘Arrows`）+ **Best Fit 智能分屏（`⌘Enter` `pane.split.auto`）**；`Autobalance splits`（尊重手动拖过的分割线）+ `Balance Splits`；`Focus follows mouse`；`Zoom Pane`（`⇧⌘Enter`）+ **双指张合捏合缩放窗格**；**9 种 GPU 光标拖尾着色器**（`warp`, `sweep`, `comet`, `blaze`, `blaze_tapered`, `blaze_no_trail`, `rainbow`, `gradient`, `frozen`）+ 粗细 `0.5–3px`/圆角胶囊/平滑格间滑行；**复制微光（Selection Copy Sheen）** + 圆角选区；动效曲线 `Snappy` / `Natural` / `Off`（尊重 Reduce Motion）。
- **悬浮窗格、Quick Terminal 与快捷微件**：
  - **Floating Panes**：`⌥⌘Enter`（`pane.float`）任意窗格变浮窗，`pane.new_floating` 新建浮窗，`⌥⌘M` 最小化为四角可拖放「胶囊/聊天气泡」。
  - **Quick Terminal（全局下拉终端）**：全局热键呼出，四边停靠（Top/Left/Right/Bottom）、百分比宽高、选屏（鼠标/活窗/菜单栏）、**可选连接本机或任意远端主机**、失焦关闭、**`Hide during screen sharing`（录屏/共享屏幕/截屏自动隐身）**、独立窗格样式与透明度。
  - **Quick Look（`⌘Y`）**：原生预览屏幕上的文件路径与网页链接。
  - **Path Browser（`⌃⌘I` Insert Path / `⇧⌘G` Go to Directory）**：按主机维护 MRU 最近路径，`Option+Return` 复制/插入 Shell 转义路径。

### 5.2 Activity Mode（`⌘.`）与多 Agent 注意力通知体系 `[VERIFIED]`
- **Activity Mode（`⌘.`）**：跨所有已连接主机聚合状态，支持 **By Session** 与 **By Priority（`blocked` → `failed` → `done` → `working` → 可选 `idle`）** 两种分组视图。
- **高辨识标签指示**：工作中脉动点、确定性**进度饼图（Progress Pie）**、需注意红点、阻塞/失败标签的**弹跳图标与跑马灯滚动消息**（`Animate blocked tabs` 可开关）。
- **4×4 精细化通知矩阵**（`Working` / `Blocked` / `Error` / `Done` × 4 通道）：
  1. Tab 指示器；
  2. 系统桌面通知（点击直跳目标窗格）；
  3. Dock 角标计数；
  4. **7 种定制音频音效**（`attention`, `warning`, `error`, `success`, `ready`, `loading`, `tap` + 全局音量滑块）。
- 兼容 `OSC 9` / `OSC 777`、Tailscale 系统告警、**Mute Tab**、收件箱式 **Mark as Unread（`⌥⌘U`）**、6 方位应用内通知停靠图、**Ask Before Closing Busy Work** 指向性防误关确认卡（列出运行/阻塞/未读/刚完成程序名并可点击直跳）。

### 5.3 键盘人体工学全景 `[VERIFIED]`
- **三层快捷键解析**：Client 默认 < `init.lua`（`rex.bind`/`rex.unbind`）< 应用内 `Change Shortcut...` 覆写；支持物理键码（`[KeyA]`, `[Digit1]`）。
- **Key Sequences + Which-Key + 独占 Key Modes**：原生 `ctrl+b>c` 多键和弦 + Which-Key 下一步提示胶囊；可栈化/一次性（`once = true`）/独占（`exclusive = true`）命名模式（如 `resize`），内置 `switcher/`、`palette/`、`activity/` 列表模式及列表搜索框 `⌃J`/`⌃K` Vim 导航。
- **命令面板与统一检索**：
  - `Command Palette...`（`⇧⌘P`，多词乱序模糊搜索）支持选中任意命令按 **`⌘Return` 原地改键**；
  - `Change Session...`（`⌘K`，跨全主机实时过滤）；
  - `Go to Anything...`（`⌘P`，聚合所有 Session、Block 与上报状态进程）；
  - `Focus Tab Filter`（`⌥⌘F`）、`Find...`（`⌘F`）、OSC 133 Prompt 跳转（`⌘↑`/`⌘↓`）；
  - **点击外部同时关闭面板并穿透点击到底层目标**（`mac-1.0.1-preview.3`）。
- **浏览器式导航历史**：`⌥⌘[`（`client.navigate.back`）与 `⌥⌘]`（`client.navigate.forward`）跨窗格、跨标签、跨会话前后跳。
- **原生客户端 Vim Copy Mode（`⇧⌘C`）**：`h/j/k/l`, `w/b/e`, `W/B/E`, `0/^/$`, `H/M/L`, `ctrl+u/d/b/f`, `g/G`, `{/}`, 计数前缀, `v`/`V`/`ctrl+v`（字符/行/块选）, `o` 换端, `y` 复制, `D` 复至行尾, `/` `?` 搜索 + `n`/`N`, `f`/`F`/`t`/`T` + `;`/`,`。

### 5.4 两大开放协议精确规范（严格核验 `[SRC-VERIF]` §1 #5）

#### `OSC 7501` — Program Status Protocol
- **语法**：`OSC 7501 ; key=value:key=value ST`；探测发送 `OSC 7501 ; ? ST` + `CSI c` DA1 哨兵免超时等待。
- **精确 7 字段**：
  1. `state`（必填）：`idle` | `working` | `done` | `blocked` | `error` | `clear`
  2. `id`（可选）：分层路径，≤ **8 级**，≤ **128 B**
  3. `kind`（可选，仅 `blocked` 有效）：`permission` | `question` | `auth`
  4. `progress`（可选，仅 `working`|`blocked` 有效）：`0..100`
  5. `app`（可选）：≤ **32 B**
  6. `title`（可选）：Base64 UTF-8，解码 ≤ **192 B**
  7. `msg`（可选）：Base64 单行 UTF-8，解码 ≤ **2048 B**
- **硬边界**：单序列 ≤ **4096 B**；单终端 **256 条记录 LRU**；拒绝控制字符（`U+0000–001F`, `0x7F`, `0x80–009F`）与解除网格外 BiDi 覆盖；进程退出或新 `OSC 133 A` 提示符自动清理 `working`/`blocked`，保留 `done`/`error` 直至审阅；见到 `OSC 7501` 后停用 `OSC 9;4` 映射。
- **24 小时生态采纳（精准口径 `[SRC-VERIF]` §2 #2）**：24h 内 **4 个工具上线集成**（Amp、Factoryai、TUIOS、libghostty）+ **6 个工具口头支持/PR 进行中**（Claude Code、cmux、Codex、Herdr、OpenCode、Pi），随后 Zellij 0.46 正式采纳。

#### `OSC 7577` — Program Resume Protocol
- **语法**：`OSC 7577 ; pid=<pid>:time=<epoch>:argv=<b64,...>[:cwd=<b64>][:need=<csv>]:mac=<64位hex> ST`
- **精确 7 字段**：
  1. `pid`（必填，联合进程启动时间防 PID 复用）
  2. `time`（必填，±**60 s** 单调窗口）
  3. `mac`（必填，**必须位于末尾**，`[0-9a-f]{64}`）
  4. `argv`（b64 CSV，与 `clear=1` 互斥）
  5. `clear=1`（与 `argv` 互斥）
  6. `cwd`（可选，b64 绝对路径）
  7. `need`（可选，CSV 依赖）
- **MAC 算法（严格纠偏 `[SRC-VERIF]` §1 #5，引用 `/rex/docs/build/program-resume` L394–397 原文）**：
  > *"The `mac` is a **plain SHA-256 hash with the token at the end. It is not an HMAC (RFC 2104).**"*
  - 公式：`mac = SHA256(body_before_mac + ":" + OSC7577_TOKEN)`（每窗格注入独立 128-bit+ 随机环境变量 `OSC7577_TOKEN`；不用 HMAC 是为了允许 Shell 脚本通过 stdin `sha256sum` 计算而不将 token 泄露在 `argv`）。
- **纵深信任引擎**：即使 MAC 合法，默认拒绝恢复；仅当命中 `init.lua` 显式 opt-in `resume.trust.*` 规则（目录白名单、参数白名单与 `drop` 剥离——内置 8 条规则如 `resume.trust.claude` 自动剥离 `--dangerously-skip-permissions`；校验进程血缘拒绝沙盒/包装进程；按原 spawn `PATH` 解析可执行文件并排除 `.`；防崩溃循环不二次恢复；`root`/`SYSTEM` 或 `init.lua` 解析出错禁用；广播事件脱敏 `command`）；绝不拼接 Shell 字符串，在 Shell 钩子就绪后以真作业恢复。

### 5.5 Agent 编程生态、Lua 与迁移 `[VERIFIED]`
- **JSON CLI + 自描述 API**：注入 `REX_BLOCK`、`REX_SERVER`、`REX_BIN_DIR`；五原语 `rex run`、`rex wait`（透传退出码）、`rex capture`（屏幕+回卷）、`rex send --submit`、`rex events`；暴露 `/api/help`、`/llms.txt` 与 `rex api list|describe|call` 动态 Schema 自发现。
- **`rex skill setup`**：自动检测配置 Claude Code、Codex、OpenCode、Pi、Antigravity CLI（`agy`），支持 `--session-naming`。
- **服务端 Lua 5.1 + 跨端抢答 Custom UI**：`init.lua`、`rex.on`、`rex.action`、**`rex.ui.input` / `rex.ui.pick`**（暂停 Lua 协程向所有已连客户端同步弹窗，首个响应胜出，其余自动关闭）。
- **原生主题导入 vs LLM 辅助配置迁移（严格区分 `[SRC-VERIF]` §1 #3）**：确定性原生导入仅处理**主题/颜色**（Ghostty 主题文件/颜色字段 + `.itermcolors`）；Onboarding 配置/快捷键迁移（Ghostty / tmux / Zellij / Windows Terminal → `init.lua`）由 **LLM Coding Agent（Claude Code/Codex/OpenCode/Pi）辅助完成**。

### 5.6 移动端（iOS / iPadOS / iPhone Duo）体验 `[VERIFIED]`
- **多形态原生布局**：iPhone、iPhone Duo（折叠双屏并行会话列表 + Agent）、iPad 桌面级多窗格。
- **Compose Input（`client.composer.open`）**：上滑快捷键栏唤出多行提示词撰写器，最多附带 10 张照片/文件（含实验性「推荐最近截图」）。
- **可定制快捷键栏 + Arrow Joystick**：重排/隐藏键位、自定义分组、符号/文本切换、触觉反馈、独立横纵重复率的虚拟方向摇杆；**Shake-to-Undo Close**（`ios-1.0.3-preview.2419`）。
- **独立异步滚动 + Apple 生态 + 语音编码**：iPad/iPhone 异步回翻历史不干扰桌面活光标；原生 Shortcuts / Siri / Spotlight；硬件键盘重复与重音抑制；CJK/IME 光标内组合；**实验性 Rex Microphone & Speaker（`com.superlogical.audio`，`pcm16k.v1`/`pcm48k.stereo.v1` + CoreAudio HAL）** 让手机充当远端主机麦克风/扬声器。

### 5.7 社区真实口碑与 Kore 反超锚点摘要 `[VERIFIED]`
- **GA 官方采纳**：~140,000 邀请、数万日常主力用户（Alasdair Monk 12-03 GA 博文）；HN 两次 #1（796 pts / 1,120 pts）；HN 竞品心智提及：Herdr (63) > tmux (49) > Ghostty (41) > mosh (12) > Claude Code (11) > Zellij (10) > Codex/T3 Code (8)。
- **REX 短板**：闭源 + VC 信任争议（Zellij 12-08 公开信）、无官方 Linux 桌面/Android/Web 客户端、强 Apple OS 门槛（macOS 15+/iOS 26+）、无内建 Diff/评审/文件/浏览器富块（迫使用户二进制打补丁 `rexmod` 或并排混用 T3 Code）、无内建细粒度 AuthN/AuthZ、磁盘明文存恢复命令。
- **Kore 反超点**：100% 开源透明 + 纯 Python stdlib 极简部署 + 零安装全平台 Web SPA + 已落地的 `ChatView`/`FilesView`/`BrowserView`/`Composer 2.0`/`kore mcp` 富块工作台 + 本规格书 1:1 补齐的 REX 全栈底座。


---

# Part II：Kore 1:1 REX Parity 主施工与验收总表（`REX-01` .. `REX-50`）

> **并行工程流归属说明**（严格对齐 `docs/rex-wire-contract.md` 非重叠文件所有权）：
> - `pty-core`：PTY 守护进程、协议解析（`OSC 7501` / `OSC 7577`）、分页压缩回卷、单选择器高密复用、cgroup 隔离、尺寸所有权、后悔期、机器 ID 分片。
> - `server-proto`：双平面二进制 WebSocket（`PROTOCOL_VERSION = 3`）、`session.bootstrap`、60s 断点续传、WS 管线输入、自描述 `/api/help` & `/llms.txt`、JSON CLI、`ui_prompt`、布局同步、Activity 聚合、音频流与仿真测试。
> - `multihost`：出站反向 WS Agent、连接池与 TLS/SSH 加密、`ssh://` 原生自举、多端点容灾去重、自动重连隧道与 Tunnel Block、跨节点端口发现、虚拟 `SSH_AUTH_SOCK`、`BROWSER=kore-open` OAuth 转发、流式原子文件上传、Fail-Closed Device Policy。
> - `term-ux`：前端终端渲染（HiDPI GPU 修复）、二进制 WS 接收与 `since_seq` 零闪屏重连、WS 输入重试队列 + 规范行预测回显、Waiting Cover + 退出永久 SSE 降级、隐藏窗格退订与 0-RTT 重排、搜索/链接/OSC133/OSC52/Shift 鼠标穿透、Vim Copy Mode、复制微光/光标/40+主题/对比度保护、拖放与截图直传。
> - `ui-layout`：4 方位 Chrome、Soft Onyx 全亮度契约 + 程序色融合 + ~180 程序图标、完整窗格键盘与焦点历史、三层快捷键引擎/原地改键/Key Sequences/Which-Key/Key Modes、跨机 Activity Mode 与 4×4 通知音效矩阵、防误关确认、Floating Panes & Quick Terminal、Quick Look & Path Browser、跨端 `ui_prompt` 与布局同步、移动端 Compose/Joystick/Shake-to-Undo/Voice、主机与隧道管理 UI。

## Stream 1：`pty-core`（`REX-01` .. `REX-11`）

| ID | 维度 | 1:1 对标能力与核心规格 | 目标 Kore 文件 | 验收标准（Acceptance Criteria） |
|---|---|---|---|---|
| **REX-01** | P1 | **不可变 UUID 实体模型 + 可插拔 Block 注册表**：统一 `session:<uuid>` / `window:<uuid>` / `block:<uuid>` 与可变人类标签；抽象 `terminal`/`chat`/`files`/`browser`/`tunnel`/`fs`/`audio` Block 类型元数据（Server 核心零硬编码终端假设）。 | `src/kore/protocols/entity_ids.py`, `src/kore/backends/native_pty.py` | 重命名/重启后实体 UUID 恒定；单元测验证 `make_id`/`parse_id` 与多 Block 类型注册表往返一致，旧会话平滑兼容迁移。 |
| **REX-02** | P1/P5 | **`OSC 7501` 程序状态协议完整实现**：解析全部 7 字段（`state`, `id` ≤8 级/128B, `kind` 仅 `blocked`, `progress` 0..100 仅 `working`/`blocked`, `app` ≤32B, `title` b64 ≤192B, `msg` b64 ≤2048B）；硬限单序列 ≤4096 B、256 条 LRU；过滤控制字符与 BiDi；支持 `OSC 7501 ; ? ST` 探测应答、`OSC 133 A` / 退出自动清理 `working`/`blocked` 并保留 `done`/`error`、屏蔽 `OSC 9;4`。 | `src/kore/protocols/osc7501.py`, `src/kore/backends/native_pty.py` | 覆盖全部 7 字段、4096B 截断/拒绝、256 LRU 淘汰、BiDi/控制字符净化、分层 `id` 聚合、`OSC 133 A` 自动清零的 pytest 套件 100% 通过。 |
| **REX-03** | P1/P3/P5 | **`OSC 7577` 程序安全恢复协议 + 信任引擎**：解析全部 7 字段（`pid`+start_time, `time` ±60s, `mac` 末尾 64 hex, `argv` 与 `clear=1` 互斥, `cwd`, `need`）；每窗格注入 ≥128-bit `OSC7577_TOKEN`；**严格使用后缀加盐纯 SHA-256 `SHA256(body + ":" + token)`（绝非 HMAC）**；默认拒绝，仅命中白名单 `resume.trust` 规则（内置规则含自动剥离 `--dangerously-skip-permissions`）、通过血缘/PATH（禁 `.`）/防崩溃循环/非 root 校验后，在 Shell 就绪后以真作业恢复且广播事件脱敏 `command`。 | `src/kore/protocols/osc7577.py`, `src/kore/backends/native_pty.py` | pytest 验证正确 SHA-256 通过、HMAC-SHA256/篡改/超 ±60s/无 trust 规则/root/崩溃循环/含危险 flag 均被正确拦截或剥离；事件输出不含原始密钥参数。 |
| **REX-04** | P2 | **分页压缩 Scrollback + 视口优先快照 + 局部切片与 Blob 分页**：`EventRing` 升级为有界分页（可配上限如 64 MiB）+ stdlib `zlib` 冷页压缩；构造视口优先二进制快照（活屏在前、历史在后）；支持 `format` 局部切片与大结果 `blob_read(id, offset, max_bytes)`（UTF-8 边界安全，5 分钟 TTL）。 | `src/kore/backends/native_pty.py` | 14,000 行压测验证压缩率 ≥50%、内存受上限约束、视口段先于历史段发出、`blob_read` 绝不截断多字节 UTF-8。 |
| **REX-05** | P2 | **高密单 Selector 复用 + 静默 PTY 调度 + 权威背压与 DoS 防护**：静默 >2s 的 PTY 驻留共享 `selectors.DefaultSelector` 低频轮询集合；多客户端订阅时单慢/休眠客户端不阻塞活跃客户端；全客户端积压时对 PTY 施压；元事件（bell/title）限流合并至 10/s；有界 VT 查询回写队列；关闭会话并行发 SIGHUP（~1s 内收口）。 | `src/kore/backends/native_pty.py` | 单元测验证：慢客户端隔离不卡活客户端、1000 条 bell/title 洪水被合并至 ≤10/s、查询洪水不致内存增长、10 个忽略 SIGHUP 的子进程并行关闭 <2s。 |
| **REX-06** | P2 | **Per-Terminal Linux `systemd` cgroup OOM 隔离**：在支持 `systemd-run --user --scope` 的 Linux 主机上自动将每个 PTY 进程树包裹至独立瞬态 scope（可配置开关），不支持环境无感回退直启。 | `src/kore/backends/native_pty.py` | 检测命令构造、scope 命名隔离与不可用环境回退单测通过。 |
| **REX-07** | P2/P3 | **`since_seq` 端到端增量续传 + 进程内 `in_process_tap()` 突破 32 流上限**：`NativePtyTap` 完整暴露 `since_seq`、`seq_gap` 指示与进程内异步/回调订阅接口，取代每窗格 fork `python3 koreops.py tap` 子进程模式，解除 `MAX_STREAMS = 32` 瓶颈。 | `src/kore/backends/native_pty.py`, `src/kore/backends/router.py` | 并发 64+ 订阅零额外 `tap` 子进程；`events_since(seq)` 命中返回精确增量，超环返回明确 `seq_gap` 信号。 |
| **REX-08** | P3 | **Per-Block 优先级尺寸所有权队列（`own_block` / `disown_block`）**：将 30s `resize lease` 升级为 `take`（抢占队头）与 `request`（无主接管否则排在所有 `take` 之后）队列；仅 Owner 几何生效；掉线移交，60s 宽限期内重连且无人抢占则自动收回。 | `src/kore/backends/native_pty.py` | 模拟桌面 `take` + 手机 `request`（不缩屏）、桌面异常断连移交 + 30s 内重连自动收回的完整状态机单测通过。 |
| **REX-09** | P3 | **关闭后悔期活进程留存（`undoable_for_secs`）**：支持 `undoable_for_secs`（默认 60s、GUI 滑块 0–300s、API 硬上限 600s，0 立即关闭）；窗口期内 PTY 活进程与回卷留在 hold buffer，调用 `undo_close` 瞬间复活，到期后台回收。 | `src/kore/backends/native_pty.py` | 验证关闭后进程仍在运行、60s 内 `undo_close` 恢复输出完整、超 600s 被 clamp/校验、0s 立即清理。 |
| **REX-10** | P3/P4 | **NFS/GPFS `/etc/machine-id` 状态分片 + 磁盘会话快照**：通过 `/etc/machine-id`（含 FreeBSD/macOS 回退）自动将共享家目录下的运行/持久状态按机分片至 `machines/<id>`，同时共享用户配置；会话拓扑与 CWD ~1s 防抖落盘（新窗格立即），`0600`/`0700` 权限，热态仍严守本机 SSD/tmpfs。 | `src/kore/protocols/machine_id.py`, `src/kore/backends/native_pty.py` | 验证两台不同 `machine-id` 写入共享根目录零冲突；重启 `PtyDaemon` 后会话元数据与 CWD 从 `0600` 快照准确恢复。 |
| **REX-11** | P2/P4 | **现代 PTY 边缘加固**：建 PTY 时即通过 `TIOCSWINSZ` 注入像素宽高（`ws_xpixel`/`ws_ypixel`）；拦截 Kitty 图形 `t=f`/`t=s` 做安全读取（防 shm 异常与体积炸弹）+ `zlib` 压缩内联转码；原子化 `send --submit`；PID 与进程启动时间联合追踪防复用。 | `src/kore/backends/native_pty.py` | 单测覆盖像素尺寸 ioctl、Kitty `t=f` 内联重写与超限保护、并发发送不撕裂粘贴内容与换行。 |

## Stream 2：`server-proto`（`REX-12` .. `REX-22`）

| ID | 维度 | 1:1 对标能力与核心规格 | 目标 Kore 文件 | 验收标准（Acceptance Criteria） |
|---|---|---|---|---|
| **REX-12** | P2/P3 | **双平面二进制 WebSocket（`PROTOCOL_VERSION = 3`，向后兼容 v2）**：RFC 6455 Opcode `0x02` 紧凑帧头 `[u8 ver=1][u8 type][u16 sub_id][u64 seq][payload]`（`TERM_DATA 0x01`, `TERM_SNAPSHOT 0x02`, `TERM_INPUT 0x03`, `TERM_RESUME_REQ 0x04`, `TERM_RESUME_ACK 0x05`, `TERM_SEQ_GAP 0x06`, `TERM_APC_EVENT 0x07`, `AUDIO_PCM 0x08`），叠加可选 stdlib `zlib` 压缩，零 base64 JSON 膨胀。 | `src/kore/protocols/binary_wire.py`, `src/kore/workbench/server.py` | 二进制编解码往返单测 + v2 文本客户端兼容回归 + 传输载荷体积较 base64 JSON 降低 ≥30%。 |
| **REX-13** | P3 | **`session.bootstrap` 1-RTT 先订阅后快照 + >8 MiB 慢消费者熔断**：单次控制消息原子完成事件订阅 + 全量快照（单调无空洞 `seq`）+ 预签发 ≤8 可见块数据票据；先注册订阅再拍快照消除竞态；`ProjectionBroker` / WS 队列落后超 **8 MiB** 主动断开促重连。 | `src/kore/workbench/server.py`, `src/kore/orchestration/broker.py` | 并发事件注入测试证明零事件遗漏/乱序；慢消费者超 8 MiB 触发熔断关闭并释放内存。 |
| **REX-14** | P3 | **60s 字节偏移断点续传 + 单次 Ticket + 64-bit Nonce 防伪造 APC**：签发 16B 单次 `ticket`（60s TTL，绑定调用者）；`WELCOME` 下发 16B `resume_token` + 60s 留存 + 64-bit `nonce`；带内控制事件 `rex1;<nonce>;<json>` 防不可信 stdout 伪造；`RESUME` 支持精确偏移补传及突发断连 `REJECT 3` / `TERM_SEQ_GAP` 平滑回退全量快照。 | `src/kore/protocols/binary_wire.py`, `src/kore/workbench/server.py` | 完整测试：正常 60s 内断点续传零丢字节、伪造不同 nonce APC 被忽略、冒用 ticket 被拒并烧毁、偏移过期返 `TERM_SEQ_GAP` 触发快照重同步。 |
| **REX-15** | P3 | **解耦应用层 `ping`/`pong` + 优雅 `1000` vs 异常 60s 留存**：控制面与应用层心跳独立调度不被大快照队头阻塞；正常 Close `1000` 立刻释放，异常 TCP 断开保留连接上下文 60s 供 `reconnect_token` 续接。 | `src/kore/workbench/server.py` | 大数据流刷屏期间 `ping`/`pong` RTT 稳定不超时；Close `1000` 立即回收、硬断 60s 内可续接。 |
| **REX-16** | P2/P3 | **WS 管线化全双工终端输入（替代串行 HTTP POST）**：支持 `TERM_INPUT` 二进制帧与控制面 `term_input`（带 `client_seq` 去重与原子 `submit` 标志），同连接严格保序执行、只读请求并发不阻塞，同时保留既有审计与策略校验。 | `src/kore/workbench/server.py`, `src/kore/koreops.py` | 乱序/重复 `client_seq` 自动幂等去重；输入审计与 `dispatch-allowlist.json` 策略保持 100% 生效；端到端输入延迟显著低于 HTTP POST。 |
| **REX-17** | P1/P5 | **自描述 JSON-Schema API（`/api/help`、`/llms.txt`、`kore api`）+ 前后向版本协商**：服务端运行时动态导出全部 RPC/REST 方法 Schema 与人类/LLM 友好文档；支持 `api_revision` 协商遵循 Postel 定律避免升级断服。 | `src/kore/workbench/server.py`, `src/kore/cli.py` | `GET /api/help` 返回合法 JSON Schema、`GET /llms.txt` 返回 200 Markdown、`kore api list/describe/call` 实测可用。 |
| **REX-18** | P5 | **Agent-First JSON CLI 五原语 + `kore skill setup`**：终端注入 `KORE_BLOCK`/`KORE_SERVER`/`KORE_BIN_DIR`；CLI 提供 `kore run`、`kore wait`（透传退出码）、`kore capture`、`kore send --submit`、`kore events`（实时 JSONL 流）；`kore skill setup` 自动发现并配置 Claude Code / Codex / OpenCode / Pi / `agy`（支持 `--session-naming`）。 | `src/kore/cli.py`, `src/kore/koreops.py` | 端到端测试用 `kore run` → `kore wait` 准确拿到子命令非零退出码，`kore capture` 拉回输出，`kore skill setup --dry-run` 准确识别主流 Agent。 |
| **REX-19** | P5 | **跨端 Human-in-the-Loop `ui_prompt`（`input`/`pick`）+ 事件钩子自动化**：服务端暴露 `ui_prompt` RPC/CLI，挂起调用者并向所有已连客户端广播弹窗，首个响应返回结果并自动关闭其余客户端弹窗；支持用户事件钩子脚本（`init.py` / hooks）。 | `src/kore/workbench/server.py`, `src/kore/orchestration/broker.py` | 双客户端并发测试：A 端提交答案后调用方立刻解除阻塞，B 端收到 `ui_prompt_dismiss` 自动关闭。 |
| **REX-20** | P4/P5 | **服务端工作区布局/主题/快捷键同步**：新增 `/api/kore/layout`（读写持久化至本机 SSD `events.db`）与 `layout_sync` WS 广播，打破浏览器 `localStorage` 孤岛。 | `src/kore/workbench/server.py`, `src/kore/chat/event_store.py` | 设备 A 调整分屏/主题/快捷键后，设备 B 刷新或通过 WS 实时同步完全一致状态。 |
| **REX-21** | P5 | **Activity Mode 服务端跨机聚合 + 忙碌防误关接口**：`/api/kore/activity` 与 `activity_update` 融合 `OSC 7501` + Claude Hook + 运行态，按 `blocked` → `error` → `done` → `working` → `idle` 排序；支持 `mark_unread`、`mute_tab` 及 `close_check`（返回忙碌/阻塞/未读进程清单）。 | `src/kore/workbench/server.py`, `src/kore/orchestration/orchestrator.py` | 多节点混合状态排序准确；关闭运行中终端时 `close_check` 返回准确进程与状态摘要。 |
| **REX-22** | P3/P5 | **远程音频块管线（`/api/kore/audio` + `AUDIO_PCM 0x08`）+ 确定性故障注入重连测试套件**：复用二进制 WS 透传 `pcm16k` 语音编码上行流；编写 Antithesis 风格的确定性随机断网/半读/丢回包/重连状态机仿真测试集。 | `src/kore/workbench/server.py`, `tests/test_rex_resilience_sim.py` | 音频二进制帧端到端路由单测通过；故障注入仿真 100+ 随机种子全部收敛、无死锁无丢状态。 |

## Stream 3：`multihost`（`REX-23` .. `REX-32`）

| ID | 维度 | 1:1 对标能力与核心规格 | 目标 Kore 文件 | 验收标准（Acceptance Criteria） |
|---|---|---|---|---|
| **REX-23** | P4 | **反向出站持久化 Agent WS（`kore client --reverse` → `/ws/agent`）**：Client 主动向 Server 建立出站长连接，单条 WS 多路复用 `/exec`、`/runtime`、`/tap`，彻底摆脱 Server→Client `:8199` 入站直连依赖，支持 NAT/防火墙/笔记本节点接入。 | `src/kore/multihost/reverse_ws.py`, `src/kore/kore-agent.py`, `src/kore/kore-bridge.py` | 模拟单向出站网络（禁入站 `:8199`）下，反向 Agent 注册、执行命令、实时终端 tap 与断线自动重连全部正常。 |
| **REX-24** | P2/P4 | **HTTP 长连接池 + TLS/mTLS 加密 + DNS-Rebinding 防护 + 本机 IPC 隔离**：`kore-bridge.py` 用线程安全 stdlib `http.client.HTTPConnection` 池替代每次新建 `urllib`；Agent 通道支持 stdlib `ssl` TLS/mTLS；明文 HTTP 强制校验 `Host` 防 DNS Rebinding；危险管理操作限本机 IPC/鉴权。 | `src/kore/kore-bridge.py`, `src/kore/kore-agent.py`, `src/kore/workbench/server.py` | 连续 50 次远程调用复用同一 TCP 连接；恶意 `Host` 头返回 403；TLS 握手测试通过。 |
| **REX-25** | P4 | **原生 `ssh://` 传输与一键远端自举（`kore node add ssh://HOST`）**：解析 `~/.ssh/config`（ProxyCommand/JumpHost）、`/tmp` 短路径 ControlSocket（避 104B `sun_path` 限制、禁用户 ControlMaster）、MFA 友好超时与重试、向用户预览远端安装命令、推送纯 stdlib 包并启 `systemd --user` linger，支持 `--tarball-file` 离线内网自举。 | `src/kore/multihost/ssh_bootstrap.py` | 单测验证 `~/.ssh/config` 解析、短路径 socket 生成、命令预览生成与 `--tarball-file` 打包流程。 |
| **REX-26** | P4 | **多端点容灾降级 + 主机去重 + 显式暂停主机**：单主机支持有序多端点（`unix://` → HTTPS/Tailnet → `ssh://`，自动跳过不存在的本机 socket）；按远端 Server ID 自动合并重复主机条目；支持显式 Disconnect/Connect 主机并持久化暂停态。 | `src/kore/multihost/ssh_bootstrap.py`, `src/kore/kore-bridge.py` | 多端点首个不可达自动降级第二端点；两别名指向同 `server_id` 合并为单连接；暂停主机重启后保持灰显断开。 |
| **REX-27** | P3/P4 | **修复 `tunnel.py` 自动重连 + 一等 Tunnel Blocks（`active`/`away`/`orphaned`）**：为 `tunnel.py` 补齐指数退避守护重启（1s→30s + 抖动 + `ServerAliveInterval=15`/`CountMax=3`/`ExitOnForwardFailure=yes`）；实现 `-L`/`-R` TCP/Unix 隧道块生命周期与 `/api/kore/tunnels` 管理接口及孤儿接管。 | `src/kore/workbench/tunnel.py`, `src/kore/multihost/port_tunnel.py` | mock 子进程异常退出后 `_watch_proc` 自动按退避拉起并恢复 `running`；孤儿隧道可被平滑接管。 |
| **REX-28** | P4 | **跨节点监听端口自动发现 + 跨机 `BrowserView` 反代**：`kore-agent.py` `/runtime` 新增 `ports_list`（扫描本机 `/proc/net/tcp*` 监听端口并发出 `ports_changed`）；`/api/kore/ports?node=...` 与 `_wview` 支持无缝发现并反代任意远端节点的 Web dev server。 | `src/kore/multihost/port_tunnel.py`, `src/kore/kore-agent.py`, `src/kore/workbench/server.py` | 远端节点起临时 HTTP 服务后，`/api/kore/ports?node=<remote>` 返回该端口且 `_wview` 可通过反代返回 200。 |
| **REX-29** | P4 | **动态虚拟 `SSH_AUTH_SOCK` 转发（老 Shell 免重启）**：每个 Kore PTY 出生即配专属本地虚拟 `SSH_AUTH_SOCK` 代理套接口；开启 `kore forward ssh-agent` 时将已有 Shell 流量动态路由到客户端 Agent，停止时平滑回退宿主机原生 Agent。 | `src/kore/multihost/port_tunnel.py`, `src/kore/backends/native_pty.py` | 单元测验证在不重启子进程前提下动态切换代理上游与断开回退。 |
| **REX-30** | P4 | **`BROWSER=kore-open` 远端浏览器拉起 + OAuth `localhost` 回调自动打洞**：终端自动注入 `BROWSER=kore-open`；拦截远端 URL 打开请求发往当前 Owner 客户端，自动识别 `http://localhost:<port>/...` OAuth 回调参数，自动建临时 `-L` 隧道并在授权回调后自动拆除。 | `src/kore/multihost/kore_open.py` | 模拟含 `redirect_uri=http://localhost:54321/cb` 的 OAuth URL，验证自动建隧道、放行回调请求并随后自动拆除。 |
| **REX-31** | P4 | **流式二进制原子文件传输（破 128 KiB 天花板）**：新增 `kore cp` 与 `/api/kore/upload` 流式端点（暂存→原子 `os.replace` 保留权限/mtime），彻底摆脱 `sh -c` `MAX_ARG_STRLEN` 48 KiB 分块；内置 2 GiB 单终端配额、<2 GiB 磁盘剩余拒收与文件名 Unicode BiDi/ZWSP 净化。 | `src/kore/multihost/kore_open.py`, `src/kore/kore-agent.py`, `src/kore/workbench/server.py` | 上传 >512 KiB 二进制文件原子落盘校验 SHA-256 一致；含 `\u202e`/`\u200b` 恶意文件名被净化；磁盘低余量模拟测试正确拒收。 |
| **REX-32** | P4 | **企业级 Fail-Closed Device Policy + 多模式 systemd 模板**：解析 `/etc/kore/device-policy.json`（及环境变量覆写），多策略取最严交集（可锁死 `allow_remote_access`/`allow_anonymous`/`allow_tunnel`/`minimum_version`/`websocket_origins`）；若策略文件为软链或非 root 可写则 **fail-closed 拒绝加载**；提供 Personal / Shared / Login-Server PAM systemd 模板与 `xterm-kore` terminfo 降级配置。 | `src/kore/multihost/device_policy.py` | 软链/可写权限文件触发 fail-closed 拒绝；多策略合并取最严交集测试通过。 |

## Stream 4：`term-ux`（`REX-33` .. `REX-41`）

| ID | 维度 | 1:1 对标能力与核心规格 | 目标 Kore 文件 | 验收标准（Acceptance Criteria） |
|---|---|---|---|---|
| **REX-33** | P2 | **HiDPI GPU 渲染修复 + 优雅降级与省电帧控**：修复 `wantsWebgl()` 在 `dpr >= 2` 强制回退 DOM 的瓶颈（正确处理 HiDPI WebGL2 上下文缩放或高分 Canvas2D 离屏回退）；WebGL 失败自动切换软件渲染并关闭昂贵 Backdrop Blur 样式；环境呼吸/进度动画限 30 FPS（尊重 `prefers-reduced-motion`）。 | `src/kore/workbench/web/src/lib/term/settings.ts`, `src/kore/workbench/web/src/lib/term/terminal.ts` | `dpr = 2` 下 `wantsWebgl()` 不再无条件禁用 GPU；上下文丢失/不可用时自动降级且关闭模糊类。 |
| **REX-34** | P2/P3 | **前端二进制 WS 客户端 + `since_seq` 零闪屏续传**：`kws.ts` 解析 RFC 6455 二进制 `ArrayBuffer`（零 `atob()` 字符串拷贝），记录每终端最后 `seq`；重连携带 `since_seq`，仅收到 `TERM_SEQ_GAP` 时调用 `term.reset()`，正常重连零清空、零丢滚动位置；校验 64-bit `nonce` 处理带内 APC 事件。 | `src/kore/workbench/web/src/lib/term/kws.ts`, `src/kore/workbench/web/src/lib/term/terminal.ts` | 模拟断连重连后滚动位置与既有内容完整保留（`term.reset` 未被调用）；收到 `TERM_SEQ_GAP` 才触发全量重置。 |
| **REX-35** | P2/P3 | **WS 管线化输入 + 断网重试缓冲 + 可选规范行预测本地回显**：按键经 WS `TERM_INPUT` 携带 `client_seq` 直发；网络断开时保留待发队列并展示「已缓存 N 字符（Esc 清空）」而非 `.catch()` 清零；可选在 `canonical && echo` 模式下启用轻量化预测本地回显（TUI 原始模式自动关闭）。 | `src/kore/workbench/web/src/lib/term/terminal.ts`, `src/kore/workbench/web/src/lib/term/kws.ts` | 模拟断网敲入 5 字符，恢复连接后自动按序送达零丢失；TUI 模式绝不错误本地回显。 |
| **REX-36** | P3 | **应用层心跳 Watchdog + `online`/`visibilitychange` 秒连 + Waiting Cover + 取消永久 SSE 降级**：15s ping / 10s 超时击穿半开 WS；监听 `online`/`offline`/`visibilitychange` 瞬间重置退避探活；断连期间显示半透明非破坏性 **Waiting Cover**（原因 + Retry 按钮，**期间保持回卷历史可自由滚动**）；取消 3 次 `err` 永久跌入 SSE，降级后每 15s 自动恢复 WS 二进制流。 | `src/kore/workbench/web/src/lib/term/kws.ts`, `src/kore/workbench/web/src/lib/term/terminal.ts`, `src/kore/workbench/web/src/components/TerminalView.tsx` | 触发 `offline`→`online` 立即发起重连；Waiting Cover 覆盖时滚轮可正常浏览历史；降级 SSE 后自动回切 WS。 |
| **REX-37** | P2/P3 | **隐藏窗格后台流休眠 + 解耦本地 `fitGeom()` 与远端 Owner `resize`（0-RTT 投机重排）**：窗格不可见 >15s 自动 `unsub` 释放流配额（保留 xterm 实例缓存），重见瞬间靠 `since_seq` 无感续传；移除 `terminal.ts:231` 的 `!focused` 阻塞，所有可见窗格拖拽同帧 0-RTT 本地重排，但仅 Owner 上报远端 PTY 尺寸。 | `src/kore/workbench/web/src/lib/term/terminal.ts`, `src/kore/workbench/web/src/components/TabGroupPanel.tsx` | 切走 20s 后后台流退订，切回无闪烁补齐；拖动分屏时非聚焦窗格同步重排无错位滚动框。 |
| **REX-38** | P5 | **终端搜索 + 可点链接 + OSC 133 提示符跳转 + OSC 52 权限门 + Shift 鼠标穿透**：接入 `@xterm/addon-search`（终端 `⌘F` 查找条）与 `@xterm/addon-web-links`（可点击 URL）；`⌘↑`/`⌘↓` 按 `OSC 133` 跳上下条命令；实现 `OSC 52` 读写剪贴板权限门（`Ask`/`Allow`/`Deny`）；TUI 鼠标跟踪默认原生生效 + **按住 `Shift` 临时穿透框选复制**。 | `src/kore/workbench/web/src/lib/term/terminal.ts`, `src/kore/workbench/web/src/components/TerminalView.tsx` | `⌘F` 高亮检索回卷；URL 点击可打开；OSC 52 读请求弹出权限确认；按住 Shift 可在 vim/htop 内直接框选文本。 |
| **REX-39** | P5 | **客户端原生 Vim Copy Mode（`⇧⌘C`）**：0 RTT 操作本地回卷缓冲区，支持 `h/j/k/l`、`w/b/e`、`W/B/E`、`0/^/$`、`H/M/L`、`ctrl+u/d/b/f`、`g/G`、`{/}`、数字计数、`v`/`V`/`ctrl+v`（字符/行/块选）、`o` 换端、`y` 复制、`D` 复至行尾、`/`/`?` 搜索 + `n`/`N`、`f`/`F`/`t`/`T` + `;`/`,`。 | `src/kore/workbench/web/src/lib/term/vim-copy-mode.ts`, `src/kore/workbench/web/src/components/TerminalView.tsx` | 覆盖全部导航、三类选区、搜索与 yank 复制逻辑的单元/集成校验通过，Esc 干净退出并恢复活终端输入。 |
| **REX-40** | P5 | **复制微光 + 光标打磨 + 40+ 主题库 + Ghostty/`.itermcolors` 导入 + 对比度保护 / Force Theme Palette**：复制选区触发高光扫过动画（Selection Copy Sheen）；可调光标粗细（0.5–3px）、圆角与平滑插值及可选光标拖尾特效；内置 41 套精选主题（含 `merino-light`/`merino-dark`）+ 原生导入 Ghostty 主题与 `.itermcolors`；实现自动最小文本对比度修正与 **Force Theme Palette** 强行重映射 TUI 颜色。 | `src/kore/workbench/web/src/lib/term/themes.ts`, `src/kore/workbench/web/src/lib/term/terminal.ts` | 主题切换与 `.itermcolors`/Ghostty 配色解析单测通过；浅色主题下低对比度 ANSI 文本经修正后对比度达标；复制触发 Sheen CSS 动画。 |
| **REX-41** | P4/P5 | **终端拖放上传 / `⌘V` 截图直传远端 `cwd` + 输入事件降噪**：向远端终端窗格拖放多文件或粘贴剪贴板图片时，并行流式上传至 `/api/kore/upload`（带进度胶囊），成功后自动将 Shell 转义后的远端路径输入终端；仅在焦点真正变化或鼠标跨单元格时发送终端报告，消除 Codex/TUI 丢点击。 | `src/kore/workbench/web/src/components/TerminalView.tsx`, `src/kore/workbench/web/src/lib/term/terminal.ts` | 拖入文件/粘贴图片触发上传并准确插入转义路径；同格微动不刷重复鼠标事件。 |

## Stream 5：`ui-layout`（`REX-42` .. `REX-50`）

| ID | 维度 | 1:1 对标能力与核心规格 | 目标 Kore 文件 | 验收标准（Acceptance Criteria） |
|---|---|---|---|---|
| **REX-42** | P5 | **4 方位可停靠 Chrome + 程序色融合 + ~180 程序图标 + Soft Onyx 全亮度契约**：支持工作区栏 `Left`/`Right`/`Top`/`Bottom` 切换（`⇧⌘S`）、`Always`/`Hover`/`Hidden`（`⌥⌘T` 偷瞄）；`Comfortable`（10px 圆角卡片）vs `Compact` 密度；`Fill with program colors` 将程序背景无缝延展至内边距与顶栏；内置 ~180 常见 CLI/Agent/Dev 程序图标；**严守 Kore 契约：非焦点窗格默认 100% 全亮度，统一 `1px currentColor` + 平滑滑移聚焦环**。 | `src/kore/workbench/web/src/App.tsx`, `src/kore/workbench/web/src/components/TabGroupHeaderStrip.tsx`, `src/kore/workbench/web/src/components/SessionSidebar.tsx`, `src/kore/workbench/web/src/lib/icons/program-icons.ts` | 4 方位切换与密度切换布局无溢出；非焦点窗格内容 opacity 恒为 1（除非用户主动调低）；常见进程准确匹配对应图标。 |
| **REX-43** | P5 | **完整键盘分屏管理 + 焦点导航历史 + 修饰键 Tab 键帽**：补齐 `⌘D`（右分）、`⇧⌘D`（下分）、`⌘Enter`（Best Fit 智能分屏）、`⌥⌘Arrows`（方向切焦）、键盘调分割比例、`⇧⌘Enter`（Zoom/Unzoom 窗格）、自动均分（尊重手拖分割线）；浏览器式跨窗格/工作区焦点历史栈 **`⌥⌘[` / `⌥⌘]`**；按住 `Alt` 修饰键在工作区条目浮现数字快捷键键帽。 | `src/kore/workbench/web/src/App.tsx`, `src/kore/workbench/web/src/lib/pane/store.ts`, `src/kore/workbench/web/src/lib/pane/tree.ts` | 纯键盘可完成分屏、四向切焦、缩放、均分、历史前后跳全流程；`tsc -b` 与构建零报错。 |
| **REX-44** | P5 | **三层快捷键引擎 + 命令面板 `⌘Return` 原地改键 + Key Sequences/Which-Key/Key Modes + `⌘P` Go to Anything**：默认 < 服务端配置 < 用户覆写；物理键码支持；命令面板多词乱序模糊搜并支持 **`⌘Return` 原地录键改绑**；支持 `ctrl+b>c` 多键和弦与 Which-Key 提示胶囊；支持栈化/一次性/独占 Key Modes（如 `resize` 模式及列表 `⌃J`/`⌃K` Vim 导航）；点击面板外部关闭并穿透点击；新增 `⌘P` Go to Anything 全局跳。 | `src/kore/workbench/web/src/lib/keys/keybind-engine.ts`, `src/kore/workbench/web/src/components/CommandPalette.tsx` | 面板内 `⌘Return` 改键立即生效并持久化；输入前缀键弹出 Which-Key 胶囊；`⌃J`/`⌃K` 可在列表上下移动。 |
| **REX-45** | P5 | **跨机 Activity Mode（`⌘.`）+ 4×4 通知音效矩阵 + 防误关忙碌确认**：`⌘.` 切换 Activity 视图（By Session / By Priority：`blocked`→`failed`→`done`→`working`→可选 `idle`）；标签展示确定性进度饼图、阻塞/失败弹跳图标与跑马灯消息（尊重 Reduce Motion）；4 状态×4 通道通知配置（Tab / Web Notification 点击直跳 / Favicon 角标 / 7 种 Web Audio 合成音效 `attention`/`warning`/`error`/`success`/`ready`/`loading`/`tap` + 音量）；Mute Tab、`Mark as Unread (⌥⌘U)`、6 方位 Toast 锚点；关闭忙碌/阻塞/未读窗格弹出指向性确认卡（可点直跳）。 | `src/kore/workbench/web/src/components/ActivityPanel.tsx`, `src/kore/workbench/web/src/lib/notifications/activity-sound.ts`, `src/kore/workbench/web/src/components/SessionSidebar.tsx` | 模拟 `OSC 7501` `blocked` 事件立即置顶 Activity 列表、触发对应音效与角标；关闭忙碌窗格弹出含程序名的确认卡。 |
| **REX-46** | P5 | **Floating Panes 悬浮窗与角落胶囊 + Global Quick Terminal**：`⌥⌘Enter` 将任意窗格变浮窗，`⌥⌘M` 最小化为四角可拖放胶囊；Global Quick Terminal 支持四边停靠、百分比宽高、**选择本机或任意远端主机直连**、失焦隐藏与隐私遮罩/录屏隐藏切换。 | `src/kore/workbench/web/src/components/FloatingPanes.tsx`, `src/kore/workbench/web/src/components/QuickTerminal.tsx` | 浮窗可拖拽缩放与最小化为四角胶囊并恢复；Quick Terminal 可在任意界面呼出并直连远端节点。 |
| **REX-47** | P3/P5 | **Undo Close（`⇧⌘T`）+ Quick Look（`⌘Y`）+ Path Browser（`⌃⌘I` / `⇧⌘G`）**：关闭窗格后弹出带倒计时的撤销条，`⇧⌘T` 调用服务端 `undo_close` 秒复活原活进程；`⌘Y` 弹窗预览选中文件路径或 URL；`⌃⌘I` / `⇧⌘G` 呼出按主机维护 MRU 的路径浏览器，`Option+Return` 插入转义路径。 | `src/kore/workbench/web/src/components/PathBrowserModal.tsx`, `src/kore/workbench/web/src/components/QuickLookModal.tsx` | 关闭后 60s 内 `⇧⌘T` 恢复原窗格与活进程；Path Browser 准确列出目标主机目录与最近路径。 |
| **REX-48** | P5 | **跨端 `ui_prompt` 抢答弹窗 + 服务端布局同步水合 + 引导式迁移**：收到服务端 `ui_prompt`（`input`/`pick`）弹出原生风格模态框，另一端已答自动关闭；启动与变更时与 `/api/kore/layout` 双向同步布局/主题/快捷键；Onboarding 引导含 Ghostty/`.itermcolors` 主题导入与 Agent 辅助配置迁移说明/入口。 | `src/kore/workbench/web/src/components/RemotePromptModal.tsx`, `src/kore/workbench/web/src/lib/pane/store.ts` | `ui_prompt` 弹窗可提交结果并响应远端 dismiss；刷新或跨设备打开还原服务端布局与主题。 |
| **REX-49** | P5 | **移动端体验 1:1 升级（Compose Input / Joystick / Shake-to-Undo / 异步滚动 / Voice Mic）**：升级 `MobileInput` 为上滑多行 Compose Drawer（支持最多 10 张图片/文件上传）；解耦移动端触控回卷历史；可定制快捷键栏 + 虚拟触觉 **Arrow Joystick**（独立横纵重复率 + Vibration 触觉）；**Shake-to-Undo** 摇一摇撤销关闭；平板/折叠屏双栏响应布局；实验性语音 Push-to-Talk 麦克风直推 `/api/kore/audio`。 | `src/kore/workbench/web/src/components/MobileInput.tsx`, `src/kore/workbench/web/src/components/MobileJoystick.tsx` | 移动端视口下 Compose 多文件附加、Joystick 四向连续输入与异步滚屏均无布局遮挡与卡顿。 |
| **REX-50** | P4 | **主机、远端端口与隧道管理面板**：新增一键添加远端主机向导（`ssh://HOST` 自动自举命令预览 / 反向 Agent 连接命令 / QR 配对）、显式断开/恢复主机按钮、跨节点监听端口抽屉（一键在 `BrowserView` 打开或复制转发链接）、实时 Tunnel Blocks 状态面板（`active`/`away`/`orphaned` + 新建 `-L`/`-R`）。 | `src/kore/workbench/web/src/components/HostManagerModal.tsx`, `src/kore/workbench/web/src/components/TunnelsPopover.tsx` | UI 完整驱动 `/api/kore/ports?node=...`、`/api/kore/tunnels` 与主机暂停/添加流程。 |

---

# Part III：流级汇总与质量门禁

| 工程流 | 覆盖条目 | 条目数 | 核心验证门禁 |
|---|---|---|---|
| **`pty-core`** | `REX-01` .. `REX-11` | **11** | `python -m pytest -q tests`（含 `osc7501`、`osc7577`、压缩环、`own_block`、`undo_close`、`machine_id`）+ 零第三方依赖检查 |
| **`server-proto`** | `REX-12` .. `REX-22` | **11** | `python -m pytest -q tests`（含二进制帧、`bootstrap` 无竞态、60s 续传、`REJECT 3`、Antithesis 风格故障仿真、`/api/help` & `/llms.txt`） |
| **`multihost`** | `REX-23` .. `REX-32` | **10** | `python -m pytest -q tests`（含反向 WS、连接池、SSH 自举、`tunnel.py` 退避重连、跨机端口、`kore-open` OAuth、流式原子上传、fail-closed policy） |
| **`term-ux`** | `REX-33` .. `REX-41` | **9** | `cd src/kore/workbench/web && npm run lint && npm run build`（`tsc -b && vite build` 零错误）+ 前端单测/手工验证 |
| **`ui-layout`** | `REX-42` .. `REX-50` | **9** | `cd src/kore/workbench/web && npm run lint && npm run build && cp -f dist/index.html ../index.html` + `scripts/leakscan` 通过 |
| **总计** | **`REX-01` .. `REX-50`** | **50** | **100% 覆盖 REX 1–5 全部核心维度与细颗粒特性，严守 Kore 五大工程不变量** |
