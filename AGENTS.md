# AGENTS.md — DeepMinecraft Agent 协作总手册

> 本文档面向参与 **DeepMinecraft** 开发、评审与测试的 AI Agent，提炼自 `docs/` 下全部设计规格。
> **核心原则**：任何 Agent 动工前必读本文件，再按下方「战线路由表」仅加载自己负责领域的 2–3 份规格文档，严禁盲猜接口或违反跨模块硬性不变量。

---

## 1. 当前项目状态与阶段约束

* **项目名称**：DeepMinecraft（Windows / macOS / Linux 跨平台 Minecraft 启动器 + AI 创作与排错工作台）
* **当前阶段**：**设计规格已锁定（v0.9），暂未进入编码**。除非用户明确指示开工，否则只维护设计文档，不创建应用源码。
* **开源状态**：暂不开源（闭源打磨至 Phase 1 稳定后再定协议）。
* **技术栈锁定**：Rust (Cargo Workspace + `tokio`) + Tauri v2 + React 19 + TypeScript + Tailwind CSS + SQLite (WAL / FTS5) + OpenAI 兼容 BYOK。

---

## 2. 跨模块硬性不变量（12 条红线，MUST / MUST NOT）

任何战线、任何插件都 **绝对禁止** 违反以下 12 条全局不变量：

1. **【INV-01 · 无 AI 完整性红线】** `MUST` 保证在未配置任何 AI API Key 的情况下，所有传统启动器能力（安装、多源下载、三类登录、0ms 中文搜索、Mod 关系图体检、0 AI 补齐确定性缺前置、0 AI 批量更新 Mod、15 条离线规则崩溃诊断与导出脱敏报告、存档保护）100% 独立可用；`MUST NOT` 弹窗催促配置 AI。
2. **【INV-02 · 单向依赖与领地隔离】** `dmc-protocol` `MUST NOT` 依赖任何业务 Crate；4 个业务插件 Crate（`infra` / `mc` / `content` / `harness`）之间 `MUST NOT` 直接互相引用内部实现，跨模块协作一律通过 `dmc-kernel` 注册的 Service Trait 或统一 Command 网关。并行 Agent `MUST NOT` 私自修改非自己领地目录的文件。
3. **【INV-03 · 插件可逆生命周期】** 所有 L1 插件在 `apply()` 中注册的服务、Command、监听、后台任务、UI Slot `MUST` 绑定到本插件 `EffectScope`，禁用或启动失败时 `MUST` 严格按逆序（LIFO）全部清理零残留。
4. **【INV-04 · 动态三级风控与 GUI 真身防冒充】** 风险评估 `MUST` 由 L0 `SecurityGateway` 按「命令 + 实际目标路径」动态判定（`MUST NOT` 仅凭命令名静态布尔值判断）；实例内命令越出沙盒边界 `MUST` 直接硬拒 `SANDBOX_VIOLATION`，仅显式宿主机系统路径操作（如切换 `DataRoot`、外部目录导入）进入 Level 3。Level 3（删/覆写 `saves/`、删正式实例、显式宿主机路径操作）`MUST` 仅接受经私密管道 `gui_session_secret` 或 OS 内核对端进程路径校验（`LOCAL_PEERPID`/`SO_PEERCRED`/`GetNamedPipeClientProcessId`）认证过的唯一受信 GUI 回复且校验 `approval_nonce`；CLI 等超时 60s（可 `--timeout`）。
5. **【INV-05 · 5 出口全局脱敏与私有加密凭据】** 所有令牌、API Key、代理账密 `MUST` 存于 `<AppDir>/credentials.enc`（Unix `0600` / Win 当前用户 ACL + `XChaCha20-Poly1305`），且在 ① 游戏日志 ② Tool Result ③ Session JSONL ④ LLM 请求 ⑤ 错误导出报告（含路径 `<USER_HOME>` 匿名化）这 5 个出口前 `MUST` 全部经 L0 脱敏；`MUST NOT` 将真实 Microsoft Client ID / API Key 明文提交进仓库。
6. **【INV-06 · 副本隔离与只读大包防写穿】** AI 试启动排错 `MUST` 默认在 `<DataRoot>/clones/<clone_id>/` 执行且 `MUST NOT` 复制 `saves/`；副本中只读大包（`.jar`/资源包/光影包）在无 CoW 平台用同盘硬链接 + OS 只读位保护，内核与插件 `MUST NOT` 原地 `open(O_WRONLY)` 修改任何 `.jar`/`.zip`，替换一律走新建临时文件 + 原子 `rename` 或 `unlink`。副本在「应用」或「丢弃」后 `MUST` 立即删除（用完即焚）。
7. **【INV-07 · 多文件写入 WAL 崩溃恢复与回收区预检】** `apply_clone` 与 `snapshot.rollback` `MUST` 走 `instance_transactions`（`PREPARING → APPLYING → DONE`），崩溃重启未达 `DONE` 时 `MUST` 自动回退至完整旧实例并在恢复期将实例置为 `RECOVERING` 锁启动。移除/替换旧 Mod `MUST` 先同盘原子 `rename` 移入 `<DataRoot>/trash/blobs/`（淘汰时优先保留 `has_remote_source = 0` 本地绝版 Mod）；回滚动任何文件前 `MUST` 先做完整性预检，缺文件立即返回 `ROLLBACK_MISSING_FILES`。
8. **【INV-08 · 取消勾选降级与仅最新一轮撤回】** 玩家在副本 Diff 卡片取消勾选任意项后，状态 `MUST` 立刻从绿色「已验证通过」降级为黄色「未经试启动验证」（破坏依赖额外标红）。聊天流「↩ 撤回本次修改」按钮 `MUST` 仅在后续无新改动时有效，一旦实例产生新修改旧卡片按钮自动失效置灰。
9. **【INV-09 · 前缀缓存 90%+ 确定性铁律】** 发往 LLM 的消息 `MUST` 严格按「第 1 层静态绝对冻结（System + `tools`）→ 第 2 层会话冻结背景 → 第 3 层尾部纯追加动态层」组织；`tools` 与 JSON Schema `MUST` 使用 `BTreeMap` 确定性字典序序列化（`MUST NOT` 使用遍历顺序随机的 `HashMap`），且会话内 `MUST NOT` 动态增删工具或原地改写历史 `tool_result`。超 8–12 KB 输出 `MUST` 先落盘外置再将摘要与路径写入上下文。
10. **【INV-10 · DeepSeek 思考链与幂等防重跑】** 同一 User Turn 内的多轮 Tool Calling `MUST` 原样回传 `reasoning_content`，跨入新 User Turn 后剥离旧轮思考链。所有写操作类 Tool 调用 `MUST` 附带 `idempotency_key = "<session_id>:<call_id>"` 写入 SQLite `command_executions`，崩溃恢复发现悬空 `tool_call` 时先查表对齐，`MUST NOT` 静默重复执行写操作。
11. **【INV-11 · 元数据驱动 Java 与准确 Mod 关系图】** Java 选择 `MUST` 按版本清单 `javaVersion.majorVersion`（覆盖至 MC 26.1 所需的 Java 25 及未来版本）+ OS/Arch 动态匹配（Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2 x86_64），`MUST NOT` 硬编码 8/17/21。`jar.inspector` `MUST` 支持 3 层 Jar-in-Jar 递归解包、虚拟环境节点与双版本区间，且 `MUST` 仅对 `Ordering` 边做环检测（合法双向 `Depends` 绝不误报）。
12. **【INV-12 · 高频防卡顿与热关镜像韧性】** 下载进度 `MUST` 按 100ms 聚合推送、日志按 50ms 批打包（前端 5,000 行环形虚拟滚动）；关闭单个下载镜像插件时 `MUST` 取消在途连接并自动切剩余活跃源续下，仅 0 活跃源时优雅暂停为 `PAUSED_NO_MIRROR`。

---

## 3. 按战线精确路由（最小必读文档清单）

不要一次性通读全部 12 份文档！按你认领的波次/战线，只加载对应规格即可：

| 波次 / 战线 | 独占写入目录 | 必读规格文档 | 核心验收门禁 |
| :--- | :--- | :--- | :--- |
| **Wave 0（底座）** | `Cargo.toml`, `crates/dmc-protocol/`, `crates/dmc-kernel/` | `docs/PLUGIN_KERNEL.md`, `docs/PROTOCOL.md`, `docs/STORAGE_SCHEMA.md` | 插件 5 状态机/逆序清理、5 出口脱敏、三级风控单测全绿 |
| **Wave 1 · A（基建）** | `crates/dmc-plugins-infra/` | `docs/PLUGIN_KERNEL.md`, `docs/ECOSYSTEM.md`, `docs/STORAGE_SCHEMA.md`, `docs/PROTOCOL.md` | 微软 Mock 双模式、断网回收区回滚/预检、热关 BMCLAPI 换源/0 源暂停 |
| **Wave 1 · B（MC 运行）** | `crates/dmc-plugins-mc/` | `docs/PLUGIN_KERNEL.md`, `docs/ECOSYSTEM.md`, `docs/STORAGE_SCHEMA.md` | Java 25 / Rosetta 匹配、5 大核心启动、WAL 故障注入断电回退旧实例 |
| **Wave 1 · C（体检崩报）** | `crates/dmc-plugins-content/` | `docs/PLUGIN_KERNEL.md`, `docs/INSPECTOR_CRASH_SPEC.md`, `docs/ECOSYSTEM.md` | `fabric-api.jar` 套娃 0 误报、0 AI 补前置、15 类崩报规则与脱敏 `.zip` |
| **Wave 1 · D（AI 大脑）** | `crates/dmc-harness/` | `docs/PLUGIN_KERNEL.md`, `docs/HARNESS_SPEC.md`, `docs/WORKFLOWS.md`, `docs/PROTOCOL.md` | 前缀序列化字节 100% 稳定、悬空 `tool_call` 幂等补全、连错 4 轮早停 |
| **Wave 1 · E（桌面 GUI）** | `apps/desktop/` | `docs/GUI_SPEC.md`, `docs/PROTOCOL.md`, `docs/PLUGIN_KERNEL.md` | 新构成主义审美（纸底/墨黑/单信号色钴蓝&朱红/1px细线/微纸纹/准星与斜线进度条/等宽数字）、单屏零滚动、精密微倒角（8/6/4/2px）、去 AI 味、PCL 级动效、OLED 主题、颜文字开关、取消勾选黄条、L3 60s 倒计时弹窗 |
| **Wave 2（总装）** | `crates/dmc-daemon/`, `crates/dmc-cli/` | `docs/PROTOCOL.md`, `docs/ECOSYSTEM.md` | OS 对端真身防冒充（拦截伪造 GUI）、三程序同包握手自愈、CLI 退出码 0–4 |
| **Wave 3（总验收）** | 集成测试与跨端打包 | `docs/DESIGN.md` (§7), `docs/ROADMAP_PHASE1.md` | macOS Apple Silicon + Windows x64 实机全过 Tier 1（2 旅程 + 底线 A~E） |

---

## 4. 文档元数据约定与质量门禁

* `docs/` 下每份规格文档顶部均包含标准 YAML Frontmatter（`doc_id`、`phase`、`applies_to_crates`、`depends_on`、`status`），Agent 可先扫前 10 行快速定位受影响范围。
* 完整文档总地图与名词词典见 `docs/README.md`。
* 进入编码阶段后，每波提交合并前必须全部通过：
  * Rust：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`
  * 前端（`apps/desktop`）：TypeScript 类型检查、lint 与构建校验
  * 安全自检：严禁出现未脱敏凭据日志、严禁硬编码真实 `DMC_MS_CLIENT_ID` / API Key / 隐私路径。
