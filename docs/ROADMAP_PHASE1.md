---
doc_id: roadmap-phase1
title: Phase 1 渐进开发施工图（v1.0 实用极简版：M1 → M2 → M3）
phase: [1]
audience: [human, agent]
applies_to_crates: [all]
depends_on: [design, plugin-kernel, protocol, storage-schema, harness-spec, inspector-crash-spec, ecosystem, gui-spec]
status: locked
---

# DeepMinecraft Phase 1 分步施工图（M1 → M2 → M3 渐进落地）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md) · [总纲](./DESIGN.md)
>
> **⚡ 30 秒看懂本篇**：
> * **小步快跑、每站真机可玩**：放弃“铺开大架构最后才总装”的高风险做法，改为 **M1（能玩 MC）→ M2（100% 无 AI 完整好用 + 简单 CLI）→ M3（AI 隔离副本自愈工作台）** 三个清晰里程碑；**每完成一站就能在 Mac 真机跑起来亲手试用**！
> * **4-Crate 零冲突分工**：**Neon / Carbon / Codex** 按清晰模块目录并行写 Rust 与前端代码，**Hydrogen** 专职持续编译检查、自动化测试与真机冒烟，彻底不撞文件。
> * **项目规则**：暂不开源（首版稳定后再定协议），每次合入必过 `cargo fmt`、`clippy`、`cargo test` 与安全脱敏自检。

---

## 1. 4-Crate 代码领地与多 Agent 并行分工

```text
deep-mc-launcher/
├── Cargo.toml
├── crates/
│   ├── dmc-core/          # 1. 纯启动器核心（零 AI 依赖！）
│   │   └── src/
│   │       ├── storage/   # 双根目录、config.toml、instance.toml、4 表 SQLite、快照/回收区、pending_op
│   │       ├── security/  # credentials.enc、沙盒路径校验、动态三级风控、5 出口脱敏
│   │       ├── net/       # HTTP/代理/DoH、官方+BMCLAPI 切源下载、100ms 进度聚合
│   │       ├── auth/      # 离线 / 微软双模式 / 外置登录 (authlib-injector)
│   │       ├── java/      # 元数据匹配 Java 至 25 + Apple Silicon Rosetta 2 自动装
│   │       ├── mc/        # 版本清单、5 大核心安装、启动/多开 active_runs、50ms 日志、M3 隔离副本
│   │       └── content/   # trigram 中文搜、Modrinth、3 层套娃体检、0 AI 补前置、15 条离线崩报
│   ├── dmc-ai/            # 2. 内置 AI 工作台（依赖 dmc-core）
│   ├── dmc-cli/           # 3. 轻量命令行 dmc（依赖 dmc-core，支持双模式）
└── apps/
    └── desktop/           # 4. Tauri v2（内嵌 dmc-core + dmc-ai + 本机 HTTP API）+ React 19 UI
```

| 角色 / 战线建议 | 负责领地 | 协作边界 |
| :--- | :--- | :--- |
| **核心研发组（Neon / Carbon / Codex）** | 按模块认领 `dmc-core/src/<子模块>/`、`dmc-ai/`、`dmc-cli/`、`apps/desktop/` | 严禁多人同时改同一模块；跨模块改动先对齐 `dmc-core` 公共数据结构与错误码 |
| **构建与测试专员（Hydrogen）** | 只读/测试目录与 CI 脚本，专跑 `cargo test`/`clippy`/前端构建/真机冒烟 | 不抢业务源码，第一时间拦截编译报错、脱敏回归与跨平台坑 |

```text
[M1 能玩 MC] ──▶ Mac 真机进 Vanilla 26.1 / Fabric / NeoForge + 实时日志
     │
     ▼
[M2 完整无 AI + CLI] ──▶ 5 大核心 + 0ms 中文搜 + 0 AI 补前置 + 离线崩报 + 回收区 + dmc CLI
     │
     ▼
[M3 AI 副本自愈 + 打包] ──▶ 物理隔离副本 + dmc-ai + 6 大反例验收 + Mac/Win 双端正式打包
```

---

## 2. 三个可真机体验的渐进里程碑

### 🚩 里程碑 M1：能玩 MC 的极简跨平台启动器（第一站：Mac 真机进游戏！）
**目标**：用最短路径打通“打开桌面软件 → 登录 → 自动装 Java → 下载并启动 MC 进游戏 → 实时看脱敏日志”的真实全链路。

* **模块清单**：
  1. **Workspace + 基础存储与安全（`dmc-core/{storage,security}`）**：建立 4-Crate Cargo Workspace；实现双根目录引导、`config.toml`、单源真值 `instance.toml`（含 `mutation_rev`）、`credentials.enc`（Unix `0600` / Win DPAPI + 当前用户 DACL + `XChaCha20-Poly1305`）、基础 5 出口脱敏器（含 `<REDACTED:...>` 与含 `@` 代理口令遮蔽）、SQLite **4 张业务表 + 1 张 FTS5 虚表**一次建好 DDL（M1 先用 `active_runs`/`cache_kv`，M2 启用词典检索与回收区）；
  2. **双源下载（`dmc-core/net`）**：HTTP/代理/可选 DoH、`DownloadMirror`（Mojang 官方 + BMCLAPI）、SHA1/SHA256 校验、100ms 进度聚合，**设置页关掉 BMCLAPI 立即取消该源连接切回官方源**；
  3. **三类登录（`dmc-core/auth`）**：离线（自定义 UUID/皮肤）、微软正版（Auth Code 本地回调〔含 PKCE S256 + `state` 校验〕+ 8 位 Device Code 双模式，开发期 Mock + `DMC_MS_CLIENT_ID` 测试 ID）、外置登录（常见皮肤站一键预设 + `authlib-injector` 自动下载）；
  4. **Java 与主力核心启动（`dmc-core/{java,mc}`）**：按版本清单自动装 Java（覆盖 **MC 26.1 / Java 25** 与 Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2）；实现 **Vanilla + Fabric（顺带勾装 Fabric API）+ NeoForge** 安装与启动、启动前缺损点名补齐、`-XstartOnFirstThread`、启动与改写共用单实例锁（锁内先登记 `active_runs.state = 'STARTING'` 再回填 `pid` 切 `RUNNING`）、50ms 脱敏日志批推送；
  5. **Tauri 基础桌面联调（`apps/desktop`）**：新构成主义首页/版本页初版、首次 2 步极简引导（选大硬盘 + 登录/跳过）、Tauri `invoke`/`emit`（`"dmc:event"`）实时进度条与日志流。
* **✅ M1 真机交付验收**：在当前 **macOS Apple Silicon** 真机跑通 3 类登录、自动装好 Java 25、成功启动 **Vanilla 26.1 / Fabric / NeoForge** 进入游戏并重启复启，关 BMCLAPI 不断流，日志零明文令牌；**额外反例**：模拟在 `active_runs` 写完 `STARTING` 窗口内强杀重启，验证身份未核实前依然拒写该实例！

---

### 🚩 里程碑 M2：100% 无 AI 完整好用版 + 轻量 `dmc` CLI
**目标**：不填任何 AI Key 时，已经是一把可日常主力使用的 PCL2 级跨平台启动器，同时开放给外部脚本/外部 AI 用的极简 `dmc` 命令行。

* **模块清单**：
  1. **补齐 5 大核心（`dmc-core/mc`）**：补齐 **Forge + Quilt（顺带勾装 QSL）** 安装与启动、启动直连服、启动后最小化/隐藏、导出独立脚本、快捷开子目录、存档列表与备份还原；
  2. **中文搜索、套娃体检与离线崩报（`dmc-core/content`）**：
     * SQLite `zh_mod_index` + FTS5 **`trigram`**（1–2 字 `LIKE` 兜底 + 500 条分批刷新）实现 0ms 中文搜 Mod + Modrinth 聚合；
     * 4 大 `JarMetaParser` + **3 层防解压炸弹（64 MiB / 4,096 条）Jar-in-Jar 体检**（仅对 `Ordering` 边检环）+ **0 AI 唯一匹配一键补前置** + **0 AI 批量更新 Mod**；
     * **15 条 PCL2 级离线崩溃规则** + 一键导出黄金四件套 `.zip`（**含 JVM `hs_err_pid*.log` / `crash-reports` 全文件脱敏 + `<USER_HOME>` 匿名化**）；
  3. **轻快照、回收区与防半残（`dmc-core/storage`）**：改前自动拍轻快照、旧 Mod 同盘移进 `<DataRoot>/trash/blobs/`（2 GB / 14 天，淘汰优先死保 `has_remote_source = 0` 本地绝版，回滚前预检 `ROLLBACK_MISSING_FILES`）、`.dmc/pending_op.json` 防中断半残、沙盒文件读写 `workspace`；
  4. **轻量 `dmc` CLI 与本机 HTTP API（`dmc-cli` + `apps/desktop`）**：桌面端起 `127.0.0.1` HTTP JSON/SSE 服务并落盘 `0600` `api.json`（校验 `Bearer` + 拒 `Origin` + **无任何 HTTP 审批接口**）；`dmc` 支持 `schema`/`call`/`events`/快捷子命令与退出码 `0/1/2/3/4`，桌面开着转发联动、没开直调 `dmc-core`（L3 删档直返 `GUI_NOT_CONNECTED` 退出码 `4`）；
  5. **完整桌面 UI（`apps/desktop`）**：补全 4 大主页面、OLED 纯黑主题、5,000 行虚拟滚动日志、0 AI 补前置/批量更新横幅、离线崩溃详情卡、桌面端内 **L3 60 秒倒计时红框弹窗**。
* **✅ M2 真机交付验收**：零 API Key 在 Mac 真机完整体验——0ms 搜“机械动力”、0 AI 一键补 Fabric 前置、断网从回收区完整滚回绝版本地 Mod（淘汰后报 `ROLLBACK_MISSING_FILES`）、模拟改写中断由 `pending_op.json` 恢复、实测真崩溃导出 ZIP 全文件 0 泄露、`dmc inspect` / `dmc launch` 联动与无桌面删档退出码 `4`！

---

### 🚩 里程碑 M3：AI 隔离副本自愈工作台 + 双端总验收打包
**目标**：打通 DeepMinecraft 最核心差异化体验——AI 在物理隔离副本里自主排错、试启动验货、卡片交付、可安全反悔，并在 macOS + Windows 双端完成首版打包验收。

* **模块清单**：
  1. **物理隔离测试副本（`dmc-core/mc`）**：建副本于 `<DataRoot>/clones/<clone_id>/`（Mac/Linux 优先 CoW、Win 及无 CoW 先验空间直接独立拷贝，**绝不含 `saves/` 且默认禁用 `[hooks]`**，应用/丢弃后用完即焚）+ 白名单 Diff；
  2. **内置 AI 工作台（`crates/dmc-ai`）**：
     * 10 种只追加 JSONL 日记（写前先 `flush` `tool_call`、闪退悬空补 `INTERRUPTED` 不重跑、取消不篡改已落盘项、任意节点 Fork）；
     * OpenAI 兼容 SSE 流式引擎（DeepSeek / OpenAI / Ollama）+ `ReasoningReplayPolicy`（DeepSeek 思考模式配工具默认保留防 HTTP 400，脱敏优先于回放）；
     * ~15 个 `BTreeMap` 冻结核心工具 + 三段分层（前缀字节 100% 稳定硬单测门禁）+ 超 8–12 KB 外置 `<DataRoot>/cache/artifacts/<session_id>/` + 会话强绑定 **`artifact.read`**；
     * 闭合边界 75%–80% 记忆压缩（6 项记忆卡）+ 60 轮软熔断 / 连错 4 轮早停 + 同目标读写屏障；
     * 连续修订段 `turn_snapshot_ref`「↩ 撤回」（对照 `instance.toml` 的 `mutation_rev`，中途遇手动/CLI 修改立刻停用变灰提示）；
  3. **AI 交互界面（`apps/desktop`）**：推拉式去 AI 味右侧抽屉 & 全屏工作台（顶栏实时水位与缓存命中观测）、4 类交互卡片（含**副本 Diff 取消勾选立刻降级黄色「未经试启动验证」警示**、连续撤回变灰提示）。
* **✅ M3 双端总验收（macOS Apple Silicon + Windows x64 正式双程序打包：桌面端 + `dmc` CLI）**：
  * **核心指标**：以**真实修崩溃成功率、单次成功修复成本、无进展轮数**为主验收（缓存命中率按模型与场景分别报告观测值）；微软公开发版前换官方获批 Client ID；
  * **6 项必测反例（全过才准发版）**：
    1. **交错三次写保护**：`AI (10→11)` → `CLI/手动 (11→12)` → `AI (12→13)`，验证一键撤回自动停用变灰且玩家第 12 次修改 100% 完好；
    2. **外部记事本手改指纹拦截**：AI 改完配置文件后，玩家绕过启动器用外部编辑器直接改写该配置（`mutation_rev` 保持不变），点「↩ 撤回」时在实例锁内触发目标文件指纹不符，立刻停用一键撤回、一字节不动并提示去快照历史恢复；
    3. **部分提交后取消**：同批 1 项已落盘 + 1 项待审批时点取消，验证已落盘项保留 `OK` 与撤回锚点，待审批项闭合为 `CANCELLED`；
    4. **强杀应用留活 JVM（含 `STARTING` 窗口）**：游戏运行中（以及刚落盘 `STARTING` 的登记窗口内）强杀启动器，再由 `dmc` CLI 尝试改写/回滚该实例，验证 `active_runs` 拦截写入；
    5. **双模型跨轮续聊**：DeepSeek（Thinking Mode 配工具）与 OpenAI 各实测一次「双 User Turn + 并行工具 + 重启续聊」，零 HTTP 400；
    6. **全链路脱敏与无审批后门**：含 `@` 代理口令（`http://user:p@ss@proxy:8080`）与真实崩溃导出 `.zip` 全文件（含 JVM `hs_err_pid*.log`）0 泄露；Windows `credentials.enc` 重开不自锁；`api.json` `0600` + 拒 `Origin` + 无 HTTP 审批接口实测全绿。

---

## 3. 里程碑速查与每日开发节奏

| 里程碑 | 首要体验目标 | 必跑命令门禁（Hydrogen 把关） | 真机验证重点 |
| :--- | :--- | :--- | :--- |
| **M1** | Mac 本机真正进游戏玩上 MC | `cargo test -p dmc-core` + `clippy` + Tauri dev 启动 | 3 类登录、Java 25/Rosetta、3 大核心进游戏、关 BMCLAPI 切源 |
| **M2** | 不填 Key 当主力启动器 + 用上 `dmc` | `cargo test --workspace` + SQLite `trigram`/回收区/崩报单测 | 0ms 中文搜、0 AI 补前置、回收区断网滚回、`dmc` 双模式与 L3 退码 4 |
| **M3** | AI 在隔离副本修通崩溃并可安全撤回 | 全仓单测 + 前缀字节确定性测试 + Mac/Win 双端 Release 打包 | 副本禁钩子、取消勾选黄条、6 大必测反例、真实修崩溃成功率与成本 |
