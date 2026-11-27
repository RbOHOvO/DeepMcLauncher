# AGENTS.md — DeepMinecraft Agent 协作总手册（v1.0）

> 本文档面向参与 **DeepMinecraft** 开发的 AI Agent。开始编码前必须阅读第 2 节 **8 条硬红线** 与第 3 节 **模块路由表**，再按职责查阅对应领域的 2 份规格文档。

---

## 1. 项目定位与 4-Crate 架构

* **项目名称**：DeepMinecraft（Windows / macOS / Linux 跨平台 Minecraft 启动器 + 可选 AI 工作台）
* **开源状态**：项目源码按 GPL-3.0-only 授权，仍在开发中。详见 [LICENSE](./LICENSE) 与 [第三方声明](./THIRD_PARTY_NOTICES.md)。
* **当前阶段**：v1.0 规格已锁定，按用户指示进入 M1 → M2 → M3 编码
* **技术栈**：Rust (Cargo Workspace + `tokio`) + Tauri v2 + React 19 + TypeScript + Tailwind CSS + SQLite (WAL / FTS5 `trigram`) + OpenAI 兼容 BYOK
* **4 个代码包**：
  * `crates/dmc-core/`：纯启动器核心引擎（**零 AI 代码**，编译期保证无 AI 完整可用；内部按 `storage/`、`security/`、`net/`、`auth/`、`java/`、`mc/`、`content/` 分模块）；
  * `crates/dmc-ai/`：内置 AI 工作台（单向依赖 `dmc-core`）；
  * `crates/dmc-cli/`：轻量命令行 `dmc`（单向依赖 `dmc-core`；桌面端运行时转发本机 HTTP API，未运行时直调 `dmc-core`）；
  * `apps/desktop/`：Tauri v2 桌面端（内嵌 `dmc-core` + `dmc-ai` 并暴露本机 HTTP JSON API）+ React 19 界面。

---

## 2. 全局 8 条硬红线（INV-01 ~ INV-08，MUST / MUST NOT）

1. **【INV-01 · 无 AI 100% 完整可用】** `dmc-core` `MUST NOT` 引入任何 AI 依赖；不配置 API Key 时，安装、多源下载、多渠道多账号同时登录、0ms 中文搜索、3 层套娃体检、0 AI 唯一补前置、批量更新、15 条离线崩报与脱敏 ZIP、存档保护全部独立可用，`MUST NOT` 弹窗催促配置 AI。
2. **【INV-02 · 4-Crate 单向依赖与命名边界】** 依赖严格单向（`dmc-core` ← `dmc-ai`/`dmc-cli` ← `apps/desktop`）；并行 Agent 严格按模块目录独占写入，`MUST NOT` 越界改文件；前端中文界面统一展示 **「版本」**，后端所有代码/协议/目录统一保持 **`instance`** 语义不变。
3. **【INV-03 · 桌面内嵌核心 + 本机 CLI API + 不可伪造 L3 审批】** 桌面前端经 Tauri `invoke`/`emit` 直连 Rust；对外仅在 `127.0.0.1:<随机端口>` 提供轻量 HTTP JSON API（Token 存于 `<AppDir>/run/api.json`，Unix `0600` / Win 当前用户 DACL，强验 `Authorization: Bearer` 且**拒绝携带浏览器 `Origin` / `Sec-Fetch-Site` 头**防 CSRF）；**绝不暴露任何 HTTP 审批接口**（`/v1/call` 同时显式拦截审批决议命令），L3 删正式存档/实例与显式宿主机路径操作 `MUST` 由桌面端内真人类点击固定 60s 倒计时红框弹窗确认（桌面未开时 CLI 直返 `GUI_NOT_CONNECTED` 退出码 `4`；实例内命令越界直接硬拒 `SANDBOX_VIOLATION`）。
4. **【INV-04 · 5 出口全局脱敏与私有加密凭据】** 所有令牌、API Key、代理账密 `MUST` 存于 `<AppDir>/credentials.enc`（Unix `0600` `credentials.key` / Win DPAPI + 当前用户 DACL + `XChaCha20-Poly1305`）；① 游戏日志 ② 工具结果与外置产物 ③ Session JSONL ④ LLM 请求 ⑤ 崩溃导出 ZIP 全文件（含 JVM `hs_err_pid*.log`/`crash-reports`、`<USER_HOME>` 匿名化及最后一个 `@` 结构化遮蔽含 `@` 代理口令）前 `MUST` 统一脱敏为 `<REDACTED:...>`；严禁将真实 Microsoft Client ID / API Key 提交进仓库。
5. **【INV-05 · 物理隔离副本 + 默认禁钩子 + 用完即焚】** AI 试启动排错 `MUST` 在 `<DataRoot>/clones/<clone_id>/` 执行且 `MUST NOT` 复制 `saves/`，副本试启动 `MUST` 默认禁用 `[hooks]`；macOS/Linux 优先系统 CoW（失败回退拷贝），Windows 及无 CoW 分区直接做独立文件拷贝（先预检剩余磁盘空间，禁用 NTFS 硬链接）；应用或丢弃后立刻删除；该边界为文件级防误改与崩溃隔离，而非 OS 恶意软件进程沙箱。
6. **【INV-06 · 单源真值 `instance.toml` + 轻快照与本地回收区】** 每个实例唯一真值为 `instance.toml`（含单调递增 `mutation_rev`），SQLite 为 **4 张业务表 + 1 张 FTS5 虚表**（M1 建好表结构先用 `active_runs`/`cache_kv`，M2 启用 `zh_mod_index`/`zh_mod_fts` 词典检索与 `trash_entries` 回收区）；正式实例改前加单实例锁（`active_runs` 有存活或未核实 `STARTING` 进程拒写）、自动拍快照、旧 Mod 同盘移入 `<DataRoot>/trash/blobs/`（淘汰优先保留 `has_remote_source = 0` 本地绝版，回滚前预检 `ROLLBACK_MISSING_FILES`）、写 `.dmc/pending_op.json` 防半残；AI 聊天「↩ 撤回」仅限连续修订段（`before_rev == last_rev`）并在锁内复核目标文件指纹，中途遇外部手改立刻变灰停用并提示去快照历史恢复。
7. **【INV-07 · AI 稳定前缀 + 适配思考链 + 安全闭合】** 三段分层 + `BTreeMap` 冻结 ~15 核心工具（前缀字节稳定为硬单测门禁，缓存率为观测指标，修崩溃成功率为核心标准）；超 8–12 KB 外置 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt` 并经会话强绑定的 `artifact.read` 分页回读；按模型配置 `reasoning_replay_policy`（DeepSeek 思考模式配工具保留防 HTTP 400，脱敏优先于回放）；派发写工具前先 `flush` JSONL，闪退悬空补合成 `INTERRUPTED` `MUST NOT` 静默重跑，取消 `MUST NOT` 篡改已落盘项，闭合批次边界压缩，60 轮软熔断 / 4 轮早停。
8. **【INV-08 · 元数据驱动 Java + 准确套娃体检 + 高频防卡顿】** Java 按版本清单动态匹配至 MC 26.1 / Java 25 及 Apple Silicon Rosetta 2 兜底；3 层防炸弹（64 MiB / 4,096 条）Jar-in-Jar 解析，仅对 `Ordering` 边检环，0 AI 补前置仅限唯一匹配；下载 100ms 聚合 / 日志 50ms 批打包（前端 5,000 行虚拟滚动），关闭 BMCLAPI 立刻取消该源连接切回官方源。

---

## 3. 按模块与里程碑路由表（M1 → M2 → M3）

| 里程碑 / 模块领地 | 独占写入路径 | 必读规格文档 | 核心交付 |
| :--- | :--- | :--- | :--- |
| **M1 · 核心底座与存储** | `Cargo.toml`, `crates/dmc-core/src/{storage,security}/` | `docs/PLUGIN_KERNEL.md`, `docs/STORAGE_SCHEMA.md` | 4-Crate 骨架、`config.toml`、`credentials.enc`、5 出口脱敏、4 业务表+1 FTS5 虚表 DDL、`instance.toml` |
| **M1 · 下载与多账号登录** | `crates/dmc-core/src/{net,auth}/` | `docs/ECOSYSTEM.md`, `docs/STORAGE_SCHEMA.md` | 官方+BMCLAPI 切源续下、DoH、离线/微软双模式/外置多账号同时登录 |
| **M1 · Java 与启动** | `crates/dmc-core/src/{java,mc}/` | `docs/ECOSYSTEM.md`, `docs/STORAGE_SCHEMA.md` | Java 25/Rosetta、Vanilla/Fabric/NeoForge(M1)+Forge/Quilt(M2)、`active_runs`、M3 隔离副本 |
| **M2 · 体检崩报与市场** | `crates/dmc-core/src/content/` | `docs/INSPECTOR_CRASH_SPEC.md`, `docs/ECOSYSTEM.md` | `trigram` 0ms 中文搜、3 层套娃体检、0 AI 补前置/批量更新、15 条离线崩报与脱敏 ZIP |
| **M2 · 轻量命令行** | `crates/dmc-cli/` | `docs/PROTOCOL.md`, `docs/STORAGE_SCHEMA.md` | 双模式 `dmc` CLI（连桌面 `api.json` 或直调 `dmc-core`）、退出码 0–4 |
| **M3 · AI 工作台** | `crates/dmc-ai/` | `docs/HARNESS_SPEC.md`, `docs/WORKFLOWS.md` | Project 级多会话（置顶/重命名/归档/分叉/提示词预设）、JSONL 日记、`ReasoningReplayPolicy`、`artifact.read`、连续修订段撤回、60 轮熔断 |
| **M1–M3 · 桌面 GUI** | `apps/desktop/` | `docs/GUI_SPEC.md`, `docs/PROTOCOL.md` | 新构成主义左侧 5 页骨架（4 种风格独立构图可动矢量壁纸 + 独立深色 OLED 开关/构造主义转场）、单列滚动 RUN 链、Tauri 直通 + 本机 HTTP API、4 类卡片与 L3 60s 弹窗 |

---

## 4. 多 Agent 协作与合并门禁

* **角色分工**：核心研发（Neon / Carbon / Codex）按第 3 节独占目录并行编写 Rust 与前端模块；测试专员（Hydrogen）负责编译、单测、Clippy 与真机冒烟；跨模块公共数据结构变更先对齐 `dmc-core` 导出类型再修改调用方。
* **完整文档导航**：`docs/README.md`（总目录与词典）；渐进交付细节见 `docs/ROADMAP_PHASE1.md`（M1 → M2 → M3）。
* **合并前必过门禁**：
  * Rust：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`；
  * 前端（`apps/desktop`）：TypeScript 类型检查、lint 与 Vite 构建全绿；
  * 安全自检：0 处未脱敏凭据日志、0 处硬编码真实 `DMC_MS_CLIENT_ID` / API Key / 本机绝对路径、0 处 HTTP 审批后门。
* **代码结构与可读性铁律**：
  * 单文件生产代码默认控制在 **400 行以内**，坚持「一文件一职责」（如 `mc/loaders/` 一加载器一文件、`app/` 与 `types/` 按领域拆分），每个文件顶部必须写简明 `//!` 职责说明；
  * 较长的单元测试统一抽离至同级 `tests.rs` 或 `tests/` 目录（测业分离），避免单文件混杂数百行测试代码。
* **视觉保护红线**：桌面 UI 严格遵循 `docs/GUI_SPEC.md` 与 `docs/DESIGN.md` §3.5（新构成主义、4 级微倒角、单屏零滚动、纯矢量几何主题色块、零阴影与零毛玻璃），后端改动严禁越界修改前端视觉规范。
