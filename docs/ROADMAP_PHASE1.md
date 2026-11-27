---
doc_id: roadmap-phase1
title: Phase 1 渐进开发施工图（M1 → M2 → M3）
phase: [1]
audience: [human, agent]
applies_to_crates: [all]
depends_on: [design, plugin-kernel, protocol, storage-schema, harness-spec, inspector-crash-spec, ecosystem, gui-spec]
status: locked
---

# DeepMinecraft Phase 1 分步施工图（M1 → M2 → M3）

> 导航：[总目录](./README.md) · 上一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md) · [总纲](./DESIGN.md)

Phase 1 拆分为 **M1（可启动 MC）→ M2（完整无 AI 启动器 + `dmc` CLI）→ M3（AI 隔离副本工作台 + 双端打包）** 三个里程碑，每完成一个里程碑即可在真机端到端验证。所有合入必须通过 `cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 与安全脱敏自检。

---

## 1. 4-Crate 代码归属与并行分工

```text
deep-mc-launcher/
├── Cargo.toml
├── crates/
│   ├── dmc-core/          # 1. 纯启动器核心（零 AI 依赖）
│   │   └── src/
│   │       ├── storage/   # 双根目录、config.toml、instance.toml、4 表 SQLite、快照/回收区、pending_op
│   │       ├── security/  # credentials.enc、沙盒路径校验、动态三级风控、5 出口脱敏
│   │       ├── net/       # HTTP/代理/DoH、官方+BMCLAPI 切源下载、100ms 进度聚合
│   │       ├── auth/      # 离线 / 微软双模式 / 外置登录 (authlib-injector)，支持同渠道多账号并存
│   │       ├── java/      # 元数据匹配 Java 至 25 + Apple Silicon Rosetta 2 自动装
│   │       ├── mc/        # 版本清单、5 大核心安装、启动/多开 active_runs、50ms 日志、M3 隔离副本
│   │       └── content/   # trigram 中文搜、Modrinth、3 层套娃体检、0 AI 补前置、15 条离线崩报
│   ├── dmc-ai/            # 2. 内置 AI 工作台（依赖 dmc-core）
│   ├── dmc-cli/           # 3. 轻量命令行 dmc（依赖 dmc-core，支持在线转发/离线直调双模式）
└── apps/
    └── desktop/           # 4. Tauri v2（内嵌 dmc-core + dmc-ai + 本机 HTTP API）+ React 19 UI
```

| 角色 | 负责领地 | 协作边界 |
| :--- | :--- | :--- |
| **核心研发（Neon / Carbon / Codex）** | 按模块独占 `dmc-core/src/<子模块>/`、`dmc-ai/`、`dmc-cli/`、`apps/desktop/` | 严禁跨目录互改；公共数据结构变更先对齐 `dmc-core` 导出类型与错误码 |
| **测试与门禁（Hydrogen）** | 只读审计、测试目录与 CI 脚本，执行 `cargo test`/`clippy`/前端构建/真机冒烟 | 不修改业务源码，负责拦截编译错误、脱敏回归与跨平台兼容性问题 |

```text
[M1 可启动 MC] ──▶ Mac 真机启动 Vanilla 26.1 / Fabric / NeoForge + 实时日志
      │
      ▼
[M2 完整无 AI + CLI] ──▶ 5 大核心 + 0ms 中文搜 + 0 AI 补前置 + 离线崩报 + 回收区 + dmc CLI
      │
      ▼
[M3 AI 副本自愈 + 打包] ──▶ 物理隔离副本 + dmc-ai + 6 项反例验收 + Mac/Win 双端打包
```

---

## 2. 三个渐进里程碑

### 里程碑 M1：基础跨平台启动闭环

**目标**：打通「首次引导 → 多渠道登录 → 自动配 Java → 下载并启动 MC → 查看脱敏日志」全链路。

* **交付清单**：
  1. **Workspace + 存储与安全（`dmc-core/{storage,security}`）**：建立 4-Crate Workspace；实现双根目录引导、`config.toml`、`instance.toml`（含 `mutation_rev`）、`credentials.enc`（Unix `0600` / Win DPAPI + 当前用户 DACL + `XChaCha20-Poly1305`）、5 出口脱敏器（含 `<REDACTED:...>` 与含 `@` 代理口令遮蔽）、SQLite **4 张业务表 + 1 张 FTS5 虚表**完整 DDL（M1 启用 `active_runs`/`cache_kv`，M2 启用词典检索与回收区）。
  2. **双源下载（`dmc-core/net`）**：HTTP/代理/可选 DoH、`DownloadMirror`（Mojang 官方 + BMCLAPI）、SHA1/SHA256 校验、100ms 进度聚合，关闭 BMCLAPI 立即取消该源连接并切回官方源续传。
  3. **多账号三类登录（`dmc-core/auth`）**：支持离线、微软正版（PKCE S256 + `state` 本地回调 + 8 位 Device Code 双模式，开发期 Mock + `DMC_MS_CLIENT_ID` 环境变量）、外置登录（主流皮肤站预设 + `authlib-injector` 自动下载），支持同渠道多账号同时登录与无感切换。
  4. **Java 与主力核心启动（`dmc-core/{java,mc}`）**：按版本清单自动匹配并安装 Java（覆盖 **MC 26.1 / Java 25** 与 Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2）；实现 **Vanilla + Fabric（含 Fabric API 勾选）+ NeoForge** 安装与启动、启动前缺损点名补齐、`-XstartOnFirstThread`、启动与改写共用单实例锁（锁内先登记 `active_runs.state = 'STARTING'` 再回填 `pid` 切 `RUNNING`）、50ms 脱敏日志批推送。
  5. **Tauri 桌面端初版（`apps/desktop`）**：新构成主义左侧 5 页导轨骨架、首页（带零跳变阶段方块进度条、单列可滚动 `RUN` 链、多账号快切弹层与 4 色系可移动矢量壁纸）、2 步首次引导（选数据目录 + 登录/跳过）、Tauri `invoke`/`emit("dmc:event")` 联动。
* **M1 真机验收**：在 macOS Apple Silicon 真机验证三类登录、自动安装 Java 25、启动 **Vanilla 26.1 / Fabric / NeoForge** 并重启复启、下载中途关 BMCLAPI 不断流、日志零明文令牌；反例测试：在 `active_runs` 写入 `STARTING` 窗口内强杀重启，确认未核实进程前拒绝写入该实例。

---

### 里程碑 M2：完整无 AI 启动器 + `dmc` CLI

**目标**：在不填写任何 API Key 的情况下提供完整主力启动器体验，并开放双模式 `dmc` CLI。

* **交付清单**：
  1. **补齐 5 大核心与版本管理（`dmc-core/mc`）**：补齐 **Forge + Quilt（含 QSL 勾选）** 安装与启动、直连服务器、启动后最小化/隐藏、导出独立脚本、快捷打开 8 类子目录、存档列表与备份还原、三模式内存策略（自动配置 / 跟随全局 / 手动）。
  2. **中文搜索、套娃体检与离线崩报（`dmc-core/content`）**：
     * SQLite `zh_mod_index` + FTS5 **`trigram`**（1–2 字 `LIKE` 兜底 + 500 条分批刷新）实现 0ms 中文搜索与 Modrinth 聚合；
     * 4 大 `JarMetaParser` + **3 层防解压炸弹（64 MiB / 4,096 条）Jar-in-Jar 体检**（仅对 `Ordering` 边检环）+ **0 AI 唯一匹配补前置** + **0 AI 批量更新 Mod**；
     * **15 条离线崩溃规则** + 一键导出崩溃诊断全脱敏 `.zip`（含 JVM `hs_err_pid*.log` / `crash-reports` 全文件脱敏 + `<USER_HOME>` 匿名化）。
  3. **轻快照、回收区与防半残（`dmc-core/storage`）**：改前自动拍轻快照、旧 Mod 同盘移入 `<DataRoot>/trash/blobs/`（2 GB / 14 天，淘汰优先保留 `has_remote_source = 0` 本地无源 Mod，回滚前预检 `ROLLBACK_MISSING_FILES`）、`.dmc/pending_op.json` 防中断半残、沙盒文件读写 `workspace`。
  4. **轻量 `dmc` CLI 与本机 HTTP API（`dmc-cli` + `apps/desktop`）**：桌面端监听 `127.0.0.1:0` 提供 HTTP JSON/SSE 服务并落盘 `0600` `api.json`（校验 `Bearer` + 拒 `Origin` + 无 HTTP 审批接口）；`dmc` 支持 `schema`/`call`/`events`/短命令与退出码 `0–4`，桌面开着转发联动、没开直调 `dmc-core`（L3 删档直返 `GUI_NOT_CONNECTED` 退出码 `4`）。
  5. **完整桌面 UI（`apps/desktop`）**：补全 `01 首页 / 02 版本 / 03 下载 / 05 设置` 全部视图、4 种风格（钴蓝海洋鲸鱼 / 翠绿苦力怕 / 末影紫末地 / 朱红下界）+ 独立深色模式（OLED 纯黑）切换与可移动矢量壁纸、构图主义页面转场、5,000 行虚拟滚动日志、0 AI 补前置/批量更新横幅、版本内直达兼容资源下载按钮、离线崩溃详情卡、桌面端内 **L3 60 秒倒计时红框弹窗**。
* **M2 真机验收**：零 API Key 在 Mac 真机验证 0ms 搜「机械动力」、0 AI 一键补 Fabric 前置、断网从回收区回滚本地无源 Mod（淘汰后报 `ROLLBACK_MISSING_FILES`）、模拟写入中断经 `pending_op.json` 恢复、实测崩溃导出 ZIP 全文件 0 泄露、`dmc inspect`/`dmc launch` 联动与无桌面删档退出码 `4`。

---

### 里程碑 M3：AI 隔离副本工作台 + 双端打包验收

**目标**：交付 `dmc-ai` 工作台与隔离副本排错闭环，完成 macOS + Windows 双端首版 Release 打包与 6 项强制反例验收。

* **交付清单**：
  1. **物理隔离测试副本（`dmc-core/mc`）**：创建于 `<DataRoot>/clones/<clone_id>/`（Mac/Linux 优先 CoW、Win 及无 CoW 先验空间直接独立拷贝，不含 `saves/` 且默认禁用 `[hooks]`，应用/丢弃后立即删除）+ 白名单 Diff。
  2. **内置 AI 工作台（`crates/dmc-ai`）**：
     * Project 级多会话管理（`管理所有` / `启动器本体` / 各版本 Project，支持置顶、重命名、归档/恢复、搜索、分叉、Markdown 导出与内置/自定义提示词预设）；
     * 10 种只追加 JSONL 事件日志（派发写工具前先 `flush` `tool_call`、闪退悬空补 `INTERRUPTED` 不重跑、取消不篡改已落盘项）；
     * OpenAI 兼容 SSE 流式引擎（DeepSeek / OpenAI / Ollama）+ `ReasoningReplayPolicy`（DeepSeek 思考模式配工具默认保留防 HTTP 400，脱敏优先于回放）；
     * ~15 个 `BTreeMap` 冻结核心工具 + 三段分层（前缀字节稳定硬单测门禁）+ 超 8–12 KB 外置 `<DataRoot>/cache/artifacts/<session_id>/` + 会话强绑定 `artifact.read`；
     * 闭合边界 75%–80% 记忆压缩（6 项记忆卡）+ 60 轮软熔断 / 连错 4 轮早停 + 同目标读写屏障；
     * 连续修订段 `turn_snapshot_ref`「↩ 撤回」（校验 `instance.toml` 的 `mutation_rev` 与锁内目标文件指纹，中途遇手改/CLI 修改自动停用变灰）。
  3. **桌面 AI 界面（`apps/desktop`）**：`04 助手` 完整页面（左侧 Project 切换与紧凑会话轨、顶部上下文水位/缓存命中/压缩/导出栏、4 类交互卡片含取消勾选即降级黄色「未经试启动验证」提示、底部斜杠提示词预设栏）。
* **M3 双端总验收（macOS Apple Silicon + Windows x64 桌面端与 `dmc` CLI）**：
  * **主指标**：真实修崩溃成功率、单次成功修复成本、无进展轮数（缓存命中率按模型与场景分别报告观测值）；公开发版前替换为获批 Microsoft Client ID。
  * **6 项强制反例验收（全部通过方准发版）**：
    1. **交错写保护**：`AI (10→11)` → `CLI/手动 (11→12)` → `AI (12→13)`，一键撤回自动停用变灰且第 12 次用户修改保持完好；
    2. **外部编辑器手改指纹拦截**：AI 修改配置后绕过启动器手动修改该文件（`mutation_rev` 不变），点击「↩ 撤回」时锁内触发文件指纹不符，停用一键撤回、不改动文件并提示前往快照历史恢复；
    3. **部分提交后取消**：同批 1 项已落盘 + 1 项待审批时取消，已落盘项保留 `OK` 与撤回锚点，待审批项闭合为 `CANCELLED`；
    4. **强杀应用遗留活 JVM（含 `STARTING` 窗口）**：运行中或 `STARTING` 登记窗口内强杀启动器后，由 `dmc` CLI 尝试改写/回滚实例，`active_runs` 准确拦截；
    5. **双模型跨轮续聊**：DeepSeek（思考模式配工具）与 OpenAI 各完成一次「双 User Turn + 并行工具 + 重启续聊」，零 HTTP 400；
    6. **全链路脱敏与无审批后门**：含 `@` 代理口令（`http://user:p@ss@proxy:8080`）与真实崩溃导出 `.zip` 全文件（含 JVM `hs_err_pid*.log`）0 泄露；Windows `credentials.enc` 重启不自锁；`api.json` `0600` + 拒 `Origin` + 无 HTTP 审批接口验证通过。

---

## 3. 里程碑检查清单

| 里程碑 | 核心目标 | 门禁命令 | 真机验证项 |
| :--- | :--- | :--- | :--- |
| **M1** | Mac 真机启动 MC 进游戏 | `cargo test -p dmc-core` + `clippy` + Tauri dev | 三类多账号登录、Java 25/Rosetta、3 核心进游戏、关 BMCLAPI 切源 |
| **M2** | 无 Key 完整主力使用 + `dmc` CLI | `cargo test --workspace` + SQLite `trigram`/回收区/崩报单测 | 0ms 中文搜、0 AI 补前置、回收区断网回滚、`dmc` 双模式与 L3 退码 4 |
| **M3** | AI 隔离副本排错与安全撤回 | 全仓单测 + 前缀字节确定性测试 + Mac/Win 双端 Release 打包 | 副本禁钩子、取消勾选黄条、6 项必测反例、真实修崩溃成功率与成本 |
