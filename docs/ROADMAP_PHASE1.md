---
doc_id: roadmap-phase1
title: Phase 1 多 Agent 并行开发施工图
phase: [1]
audience: [human, agent]
applies_to_crates: [all]
depends_on: [design, plugin-kernel, protocol, storage-schema, harness-spec, inspector-crash-spec, ecosystem, gui-spec]
status: locked
---

# DeepMinecraft Phase 1 分步开发施工图（专为多 Agent 并行协作设计）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md) · [总纲](./DESIGN.md)
>
> **⚡ 30 秒看懂本篇**：
> * **开发策略（真机小闭环先行）**：先把 `Wave 0` 拆为 **Wave 0A（契约与地基编码）→ Wave 0B（双端实机最小纵向闭环验证）**——用真本地 Socket、真对端校验、真 L3 审批、真 `credentials.enc` 重开、真 L0 WAL 事务与活 JVM `active_runs` 对账实测通过后，再正式冻结跨包接口并放行 **5 条完全不撞文件的并行 Agent 战线**。
> * **项目规则**：暂不开源（首版打磨稳定后再定协议），每波合并强制通过 `cargo test`、`cargo clippy` 与自动化底线测试。
> * **真机验收**：在 macOS 苹果芯片本机 + Windows 实机上跑通全部 Tier 1 验收与 5 大必测反例（微软开发期用 Mock + 测试 ID，公开发版前换官方获批 ID）。

---

## 0. Wave 1 五条并行战线 3 秒认领速查表（Wave 0B 达标冻结接口后启动）

| 战线 | 独占代码目录（严禁互改） | 必读规格文档 | 核心交付物 |
| :--- | :--- | :--- | :--- |
| **战线 A** | `crates/dmc-plugins-infra/` | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) + [PROTOCOL.md](./PROTOCOL.md) | DoH 网络、多源下载与在线热关换源、三类登录、快照回收区（经 L0 事务执行）、沙盒 `workspace` |
| **战线 B** | `crates/dmc-plugins-mc/` | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) | 元数据 Java 25/Rosetta、5 大核心安装（`LoaderInstaller` 同包内聚）与启动、文件级隔离副本（默认禁钩子）与 L0 `FileMutationPlan` 接入 |
| **战线 C** | `crates/dmc-plugins-content/` | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) | 3 层防炸弹套娃 4 大解析器（`JarMetaParser` 同包内聚）、中文 FTS、证据唯一 0 AI 补前置/批量更新（经 L0 事务）、15 类离线崩报与全文件流式脱敏导出 |
| **战线 D** | `crates/dmc-harness/` | [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md) + [PROTOCOL.md](./PROTOCOL.md) | 10 种日记本、先刷盘后幂等、取消不篡改已落盘项、`ReasoningReplayPolicy`、`artifact.read`、连续修订段撤回、确定性前缀门禁与 60 轮熔断 |
| **战线 E** | `apps/desktop/` | [GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) + [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) | 新构成主义单屏桌面 UI、OLED 主题、弹性 AI 抽屉与 4 类交互卡片、中途手改停用一键撤回提示、L3 60 秒倒计时弹窗 |

---

## 1. 为什么采用「Wave 0B 真机小闭环先行 → 五线并行」？

因为我们把代码拆成了 **9 个硬隔离的 Rust 代码包（Cargo Crate）** + 统一协议词典 `dmc-protocol`，但**跨边界的所有权裁决（谁授予审批权、谁提交实例状态、谁宣布工具调用终结）不能只靠纯内存 Mock 验证**：
* **Wave 0A（契约与地基编码）**：先搭建 `dmc-protocol` 与 `dmc-kernel`（含不可卸载的 L0 `InstanceCoordinator`、11 张 SQLite 表与精简跨包 Trait）；
* **Wave 0B（双端实机最小纵向闭环验证）**：在 macOS Apple Silicon 与 Windows x64 上立刻用**真实本地 Socket、真实同包二进制对端校验、真实 L3 审批、真实 `credentials.enc` 重开、真实 L0 WAL 崩溃恢复、以及本机真实轻量 Java/JVM 活进程下 Daemon 重启对账**跑通纵向小闭环；
* **验证通过后再冻结跨包接口并放行 Wave 1 五条零冲突并行战线**——彻底避免在 Wave 2 总装时才暴露接口/权限/恢复返工！

```text
Wave 0A (协议词典 + 微内核 L0 InstanceCoordinator + 11 张 SQLite 建表 + 精简跨包 Trait)
   │
   ▼
Wave 0B (双端实机最小纵向闭环：真 Socket/对端校验/L3 审批/凭据重开/L0 WAL/活 JVM 对账)
   │  ✅ 实机全绿 → 正式冻结跨包接口契约，放行五线并行！
   ├──────────────┬──────────────┬──────────────┬──────────────┐
   ▼              ▼              ▼              ▼              ▼
[战线 A]        [战线 B]        [战线 C]        [战线 D]        [战线 E]
infra 插件      mc 运行插件     content 体检    harness 大脑    desktop GUI
(下载/DoH/三登录 (Java25/5核心/  (套娃4解析/中文 (日记/策略思考链 (新构成主义UI/
 快照/回收区)    禁钩子副本)     0AI补前置/崩报) artifact.read)  AI抽屉/卡片)
   │              │              │              │              │
   └──────────────┴──────────────┴──────────────┴──────────────┘
                                 │
                                 ▼
Wave 2 (总装联调：dmc-daemon 塔台装配 + dmc-cli 命令行 + 退出后更新切换 + 前后端全链路贯通)
                                 │
                                 ▼
Wave 3 (双端真机总验收：macOS 苹果芯片 + Windows 实机跑通 2 条旅程 + 5 条底线 + 5 大必测反例)
```

---

## 2. 分波次任务拆解与 Agent 领地边界

### Wave 0A：规格与地基代码搭建（串行先行）
* **负责领地**：根目录 `Cargo.toml`、`crates/dmc-protocol/`、`crates/dmc-kernel/`。
* **核心产出**：
  1. `dmc-protocol`：NDJSON 全部控制帧（含 `protocol_error`、`security.approval_request`/`reply`）、核心 Command 入参/出参结构（含 `artifact.read`）与 `schemars` 自动导出、`DmcError` 统一错误码全集（含 `DAEMON_BUSY_GAME_RUNNING`、`RECOVERY_FAILED`）、高频批事件类型；
  2. `dmc-kernel`：
     * **L0 固定地基**：双根路径句柄级防 TOCTOU 沙盒、`app.db` **11 张表**自动建表迁移（含 `active_runs`、`command_executions` 扩展列与 `instances.mutation_rev`）、**不可卸载 `InstanceCoordinator`**（独占 `pub(crate)` 私有 `InstanceWriteGuard` 签发、运行占用对账、`FileMutationPlan` 统一防断电事务与恢复前全量预检/未知文件保全转 `RECOVERY_FAILED`）、`credentials.enc`（Unix `0600` / Win 统一 `AllowedVaultSids` DACL + `XChaCha20-Poly1305`）、L0 动态三级风控（连接代次绑定 + 唯一受信 GUI 窄化原值帧）与 5 出口全局脱敏（含 TV-03 含 `@` 代理密码与滑动窗口）、`BTreeMap` 确定性指令注册表（三分类 `SideEffect::{ReadOnly, Mutating, TransientControl}` + `target_key_extractor`）；
     * **务实分层 L1 引擎**：区分可在线热切换插件（带原子准入门禁的 `PluginTaskGroup` + 严格 LIFO `EffectScope` 清理 + `DrainTimedOut` 告警态）与常驻核心 L1 服务（`critical: true`）；
     * **精简跨包抽象 Trait**：`dmc-kernel` 仅锁定真正跨包共享的 3 个单实例 Service（`NetClientService`、`DownloadService`、`SnapshotTrashService`）与 3 个多实现 Extension（`DownloadMirror`、`AuthProvider`、`ModSourceProvider`），同包内聚的 `LoaderInstaller` / `JarMetaParser` 留在各自业务 Crate 内部。
* **本步门禁**：`cargo test -p dmc-protocol -p dmc-kernel` 100% 通过（含 L1 热切与原子准入、5 出口 TV-03 脱敏、三级风控、L0 WAL 故障注入与预检单测）。

### Wave 0B：双端实机最小纵向闭环验证（冻结接口前的必过门槛！）
* **为什么必须先过 Wave 0B**：纯内存 Mock 裁决不了真实 OS 对端二进制核验、Windows DACL 读写自锁、跨卷 WAL 持久性与活 JVM 重启对账。必须在 **macOS Apple Silicon 与 Windows x64** 上用最小可打包验证桩提前跑通全部 6 项真机闭环，**全部通过后再冻结跨包接口、正式放行 Wave 1 五线并行**：
  1. **真本地 Socket + 固定锁 + 双入口真身校验**：使用固定 `<AppDir>/run/daemon.lock`（与端点发现文件）+ 真实打包二进制跑通 **GUI 先开、CLI 先开、GUI 断连重连**三条路径，验证两条入口均校验同包桌面主程序且伪造程序返回 `GUI_AUTH_FAILED`；
  2. **真 L3 审批闭环与代次作废**：验证原始 `approval_nonce` 仅通过专用控制帧抵达唯一受信 GUI（日志/事件投影 0 泄露），且 GUI 断连重连后旧 `conn_generation` 待决审批立即失效；
  3. **真 `credentials.enc` 写入重开**：在 Windows（统一 `AllowedVaultSids` DACL，无 `SYSTEM` ACE）与 macOS（`0600`）上实测创建凭据箱、写入密文、重启塔台重新解密全通且不自锁；
  4. **真 L0 WAL 事务与故障恢复**：在 APFS 与 NTFS 上分别实测 `FileMutationPlan` 进程崩溃自动回退、恢复中途再崩溃幂等重入、以及注入未知文件触发保全现场并落盘 `RECOVERY_FAILED`（同时显式区分记录「进程崩溃」与「卷掉电」验收边界）；
  5. **活 JVM 脱管重启对账**：使用本机**真实轻量 Java/JVM 阻塞子进程**（如启动 `java` 运行 5 行保活测试类）按标准路径写入 `active_runs`，强杀 Daemon 后拉起新塔台并连入 CLI 尝试对该实例写入/回滚，验证通过 `active_runs`（`pid` + `proc_start_time_ns`）成功识别存活脱管 JVM 并拦截写入（注：仅在无 JDK 的纯单测环境允许使用通用睡眠子进程冒烟，双端 Wave 0B 放行门禁**必须**跑通真实 JVM 子进程）；
  6. **冻结跨包契约**：以上 5 项双端实机全绿后，打标签冻结 `dmc-protocol` 与 `dmc-kernel` 接口，正式放行 Wave 1 五条并行战线！

---

### Wave 1：5 条零冲突并行 Agent 战线（Wave 0B 通过后同步开工！）

> **防撞车铁律**：每条战线只改自己领地目录内的文件；如确需微调 `dmc-protocol` 或 `dmc-kernel`，统一提给主控 Agent 合并，严禁并行 Agent 私自互相改对方 Crate。

#### 战线 A：`crates/dmc-plugins-infra`（网络、下载、登录、快照与沙盒）
* **领地**：`crates/dmc-plugins-infra/`
* **交付模块**：
  * `core.net`（代理/限速/可选 DoH 加密解析切换系统 DNS）+ `download.core`（100ms 进度聚合、SHA1/SHA256 强校验、镜像故障自动回退官方源、**在线热关单镜像自动换源 & 0 源暂停 `PAUSED_NO_MIRROR`**）；
  * `download.mirror.mojang` + `download.mirror.bmclapi`（规范 `User-Agent` 与退避）；
  * `auth.core`（全局默认 + 实例覆写）+ `auth.offline`（自定义 UUID/皮肤）+ `auth.microsoft`（Auth Code 本地回调 + Device Code 双模式，**开发期用内置 Mock 服务器跑通 100% 单元测试，真机联调通过 `DMC_MS_CLIENT_ID` 注入测试 ID**）+ `auth.yggdrasil`（常见皮肤站一键预设 + 拖入链接 + `authlib-injector` 自动下载）；
  * `core.snapshot`（轻清单 + `configs.tar.zst` + 本地回收区 2GB/14天优先保绝版 + 回滚前预检 `ROLLBACK_MISSING_FILES`，所有正式实例文件落盘统一提交 `FileMutationPlan` 给 L0 `InstanceCoordinator`）；
  * `workspace`（基于已验证目录句柄的实例沙盒安全 `read_file`/`edit_file`/`grep`，写正式实例经 L0 事务）。
* **独立验收**：Mock 跑通微软双模式登录；断网替换本地无来源 Mod 从回收区 100% 回滚 + 淘汰后预检报错；下载中途热关 BMCLAPI 无缝切官方源、全关暂停续传。

#### 战线 B：`crates/dmc-plugins-mc`（Java 25、五大核心启动、文件级副本与 L0 事务接入）
* **领地**：`crates/dmc-plugins-mc/`
* **交付模块**：
  * `java.probe` + `java.installer`（元数据驱动至 **MC 26.1 / Java 25**，Mojang 清单 + Adoptium 双源 + Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2 兜底）；
  * `mc.manifest` + `mc.pool` + `mc.installer` + **同包内聚的 `LoaderInstaller` 与 4 大加载器插件**（`loader.fabric`［顺带勾装 Fabric API］、`loader.neoforge`、`loader.forge`、`loader.quilt`［顺带勾装 QSL］）；
  * `mc.launch` / `mc.stop`（启动前快速点名缺损自补、启动前先在 L0 `InstanceCoordinator` / `active_runs` 登记 `STARTING` 再回填 `pid` + 启动时间戳、独立 `run_id` 多开池、同实例默认锁与 `--force`、macOS `-XstartOnFirstThread`、启动直连服、启动后窗口行为、50ms 日志批推送）+ `log.stream`；
  * `instance.core`（纯净实例、子目录快捷路径、**文件级隔离副本（默认禁用 `[hooks]`；无 CoW 时可变资产全独立拷贝并先预检空间，硬链接仅限只读大包；用完即焚）**、白名单 Diff 与对接 L0 `InstanceCoordinator` 的 `apply_clone` `FileMutationPlan`）+ `asset.saves`（备份/还原/L3 保护）。
* **独立验收**：验证副本启动忽略 `[hooks]` 且可变资产不写穿正式实例；验证 `apply_clone` 经 L0 事务崩溃自动回退；实机跑通 Vanilla 26.1（自动装 Java 25）与 4 大加载器启动。

#### 战线 C：`crates/dmc-plugins-content`（套娃体检、中文搜索、0 AI 补前置与离线崩报）
* **领地**：`crates/dmc-plugins-content/`
* **交付模块**：
  * `jar.inspector` + **同包内聚的 `JarMetaParser` 与 4 大解析器**（`fabric`/`quilt`/`neoforge`/`forge`，支持 **3 层防解压炸弹预算〔64 MiB / 4,096 条目〕的 Jar-in-Jar 套娃递归**、`provides` 别名、虚拟环境节点、SemVer/Maven 双版本区间、4 种边且仅对 `Ordering` 检环、损坏/错加载器/`unknown` 精准三分、增量缓存与 AI「问题优先紧凑视图」）；
  * `content.zh_index`（内置开源中文译名兜底快照 + SQLite FTS5 `trigram` + 1–2 字 `LIKE` 兜底 + 500 条分批提交防长锁 + 7 天 ETag 后台更新）+ `content.hub` + `content.modrinth`；
  * `mod.manager`（批量启停、**0 AI 一键扫描并批量更新 Mod**、**仅当远端身份/加载器/版本区间唯一核对无歧义时执行 0 AI 自动补前置〔歧义交玩家确认〕**，所有写正式实例统一提交 `batch_mod_mutation` `FileMutationPlan` 给 L0 `InstanceCoordinator`）；
  * `crash.analyzer`（**15 条 PCL2 级高频离线规则** + 堆栈反查 `.jar` 高度嫌疑 Mod 排序 + 一键导出黄金四件套 `.zip` 错误包，**打包的所有文件〔含 JVM `hs_err_pid*.log`/`crash-reports/*.txt`/`latest.log`〕均经 L0 带分块重叠窗口流式脱敏**与 `<USER_HOME>` 匿名化）。
* **独立验收**：用真实 `fabric-api.jar` 样本测试套娃 0 误报与解压炸弹预算拦截；验证唯一前置 0 AI 补齐与多候选歧义拦截；15 类崩溃样本离线诊断单测全绿 + 导出 `.zip` 全文件零隐私泄露。

#### 战线 D：`crates/dmc-harness`（对齐 `dsh` 的 AI 大脑、适配思考链与连续修订段撤回）
* **领地**：`crates/dmc-harness/`
* **交付模块**：
  * `harness.session`（10 种 Append-Only JSONL 事件、派发写操作前先 `tool_call` `flush() + sync_data()`、整批 `tool_result` 闭合后批次级 `flush() + sync_data()`、Resume 查 `command_executions` 含 `after_mutation_rev`/`error_json` 防重跑、**取消绝不将已提交/进入 `APPLYING` 的项篡改为 `CANCELLED`**、任意节点 Fork）；
  * OpenAI 兼容 SSE 流式客户端 + **可配置 `ReasoningReplayPolicy`**（DeepSeek Thinking Mode 配 `tools` 默认 `PreserveAcrossTurnsWithTools` 完整保留历史 `reasoning_content` 防 400；脱敏安全永远优先于原文回放）+ 主/辅双槽模型路由；
  * **确定性前缀缓存工程 + `artifact.read`**：三段静动分层拼装、`BTreeMap` 确定性序列化与 `<AppDir>/tool_catalogs/<tools_sha256>.json` 内容寻址持久化（硬性字节稳定门禁）、8–12 KB 大产物脱敏外置至 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt` 并提供会话授权分页回读工具 **`artifact.read`**、实时解析 `prompt_cache_hit_tokens` 上报观测值；
  * `harness.compaction`（仅在完整闭合的 tool 批次边界触发、75%–80% 高水位批量压缩保静态前缀 + 6 项防失忆工作记忆卡片）+ 60 轮软熔断 + 连续 4 轮原地打转早停；
  * 6 步 Tool 执行管线（按 `target_key_extractor` 分波次读写屏障 + 只读 `tokio` 并发、保留失败轨迹、报错纠偏导航、尾部目标进度）+ **连续修订段 `turn_snapshot_ref` 撤回锚点与 L0 锁内修订号/文件指纹二次复核**。
* **独立验收**：用 Mock LLM 服务器验证跨重启/插件开关前缀字节 100% 稳定、验证崩溃悬空 `tool_call` 查账本重建完整锚点不重跑、验证交错三次写切断一键撤回、验证部分提交后取消保留 `OK`、验证连错 4 轮早停。

#### 战线 E：`apps/desktop`（Tauri v2 壳 + React 19 桌面界面）
* **领地**：`apps/desktop/`
* **交付模块**：
  * 应用壳与声明式 `UI_SLOT_REGISTRY` 锚点、新构成主义单屏零滚动美学 + 四档主题（浅色/深色/**OLED 纯黑**/跟随系统）与窗口透明度/动效开关；
  * 首次 2 步极简引导（选大硬盘 + 登录或跳过，绝不强迫配 AI）+ 无 AI 纯净态；
  * 四大主页面完整 UI（首页控制卡、版本/实例页含 Mod 体检横幅/0 AI 补前置/批量更新/5,000 行虚拟滚动日志/离线崩溃详情与导出报告、中文资源下载页含顺带勾装 Fabric API、设置页含 DoH/皮肤站预设/插件开关双向同步）；
  * 弹性右侧 AI 抽屉 & 全屏工作台（顶栏 `上下文水位 · 缓存观测` 胶囊、对齐 `dsh` 轨迹视图）、4 类交互卡片（含**副本 Diff 取消勾选立刻降级黄色「未经验证」警示**、**连续修订段「↩ 撤回」条及中途检测到手动修改时的停用变灰提示**与 `RECOVERY_FAILED` 引导态）+ 最高层级 **L3 60 秒倒计时外部 CLI 红框审批弹窗**。
* **独立验收**：在 Mock Socket 模式下 100% 跑通所有界面交互、空态/错态、`RECOVERING`/`RECOVERY_FAILED` 锁启动状态、中途手改撤回置灰提示与 L3 倒计时弹窗。

---

### Wave 2：总装集成与三端贯通（单兵/双 Agent 联调）
* **负责领地**：`crates/dmc-daemon/`、`crates/dmc-cli/`、Tauri Sidecar 打包配置。
* **核心产出**：
  1. `dmc-daemon` 装配全部 Phase 1 插件（衔接 Wave 0B 已实测通过的 Local Socket、固定 `daemon.lock`、双入口 OS 真身核验 + 私密匿名管道 `gui_session_secret`、连接代次审批与 `active_runs` 脱管 JVM 对账）、30 秒空闲自动下班，以及三程序更新自愈协商（**Phase 1 取消游戏中强换塔台**：有活跃游戏返回 `DAEMON_BUSY_GAME_RUNNING`，游戏退出后再切新塔台）；
  2. `dmc-cli` 实现全套元命令（`schema`/`call`/`events`/`daemon`）与快捷子命令、退出码 `0/1/2/3/4`、L2 持久化口令回传与 L3 60 秒阻塞等 GUI 弹窗；
  3. 打通真实 `Desktop GUI ↔ dmc-daemon ↔ dmc-cli` 全链路同步。

---

### Wave 3：双端真机总验收（macOS Apple Silicon + Windows 实机）
在当前 **macOS 苹果芯片本机** 与 **Windows x64 实机** 上分别编译安装正式同包三程序，逐条勾检 [DESIGN.md](./DESIGN.md) 第 7 节的全部 **Tier 1 发布硬阻断清单** 与以下 **5 大必测反例**：
1. **旅程一（真实登录与运行时矩阵）**：提前就位微软正式 Client ID（开发期可先用 `DMC_MS_CLIENT_ID` 测试 ID，**公开发版前必须换官方获批 ID**），锁定有依据的双端测试矩阵跑通离线 / 微软正版 / 外置登录、自动装 Java 25 跑通 **MC 26.1** 及 4 大加载器各首次进游戏与重启复启；
2. **旅程二（AI 排错闭环与真实效能指标）**：验证无 AI 唯一前置一键补齐；验证 AI 副本自愈（默认禁钩子）→ 取消勾选降级黄条 → L0 WAL 应用 → 最新一轮「↩ 撤回」；以**真实修崩溃成功率、单次成功修复成本、无进展轮数**为核心验收门禁，前缀字节 100% 稳定为硬门禁，云端缓存命中率按模型与场景分别报告观测值；
3. **5 条底线 A ~ E + 5 大必测反例（缺一不可）**：
   * **反例 ① · 交错三次写撤回保护**：同一实例顺序执行 `AI (10→11)` → `CLI/手动 (11→12)` → `AI (12→13)`，验证 `interrupted_by_external_write = true` 立刻停用一键撤回并变灰提示，且玩家第 12 次修改与锁内指纹复核 100% 完好；
   * **反例 ② · 部分提交后取消并重启**：同批次 1 项写操作已提交 + 1 项待审批，玩家点击取消并待取消决定（`feedback_resolved(decision = "cancelled")`）刷盘落盘后强杀重启，分别验证：① 已提交项在 **SQLite `command_executions.status == 'SUCCEEDED'`**、**JSONL `tool_result.status == 'OK'`** 且完整保留/幂等补齐 `turn_snapshot_ref`；② 未执行的待审批项在 JSONL 闭合为 **`tool_result.status == 'CANCELLED'`**（补充对照：若在取消决定落盘前即强杀，未提交项诚实闭合为 `INTERRUPTED`，已提交项仍保留 `SUCCEEDED` / `OK` 与 `turn_snapshot_ref`）；
   * **反例 ③ · 活 JVM 脱管对账**：启动 MC 游戏后强杀 Daemon 保留活 JVM，再连入 CLI 拉起新塔台尝试改写或回滚该实例，验证通过 `active_runs` 对账成功拦截写入；
   * **反例 ④ · 双模型跨轮思考链与续聊**：真实 **DeepSeek（Thinking Mode 配工具）** 与 **OpenAI** 各实测一次「双 User Turn + 并行工具调用 + 重启续聊」，零 HTTP 400 且脱敏冲突安全降级；
   * **反例 ⑤ · 全链路脱敏边界与真实导出包**：实测含 `@` 代理口令 **TV-03**（`http://user:p@ss@proxy:8080` → `http://<REDACTED:proxy_auth>@proxy:8080`）、流式日志分块滑动窗口边界、`<DataRoot>/cache/artifacts/<session_id>/` 外置产物文件，以及真实崩溃导出 `.zip` 全文件（含 JVM `hs_err_pid*.log` 与 `crash-reports/*.txt`）零明文泄露；
   * **其余底线必检**：断网回收区完整回滚与 `ROLLBACK_MISSING_FILES` 预检、L0 WAL 进程崩溃与恢复中再中断（含未知文件保全转 `RECOVERY_FAILED`）及独立记录卷掉电边界、正式打包实测 GUI 先开 / CLI 先开 / GUI 断连重连三路径与 Windows 统一 DACL 凭据重开、热关 BMCLAPI 自动换源与 0 源暂停续传。
