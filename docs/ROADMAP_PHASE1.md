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
> * **开发策略**：先由主控锁死 `Wave 0`（协议词典 + 微内核底座），随后拆出 **5 条完全不撞文件的并行 Agent 战线** 同步开工。
> * **项目规则**：暂不开源（首版打磨稳定后再定协议），每波合并强制通过 `cargo test`、`cargo clippy` 与自动化底线测试。
> * **真机验收**：在 macOS 苹果芯片本机 + Windows 实机上跑通全部 Tier 1 验收（微软开发期用 Mock + 测试 ID，公开发版前换官方获批 ID）。

---

## 0. Wave 1 五条并行战线 3 秒认领速查表

| 战线 | 独占代码目录（严禁互改） | 必读规格文档 | 核心交付物 |
| :--- | :--- | :--- | :--- |
| **战线 A** | `crates/dmc-plugins-infra/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) | DoH 网络、多源下载与热关换源、三类登录、快照回收区、沙盒 `workspace` |
| **战线 B** | `crates/dmc-plugins-mc/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) | 元数据 Java 25/Rosetta、5 大核心安装启动与自检、零拷贝副本与 WAL 事务 |
| **战线 C** | `crates/dmc-plugins-content/` | [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) | 3 层套娃 4 大解析器、中文 FTS、0 AI 补前置/批量更新、15 类离线崩报 |
| **战线 D** | `crates/dmc-harness/` | [HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md) | 10 种日记本、幂等对齐、DeepSeek 思考链、90%+ 前缀缓存、压缩与 60 轮熔断 |
| **战线 E** | `apps/desktop/` | [GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) | PCL2 顶栏首页、Modrinth 实例页、OLED 主题、弹性 AI 抽屉与 4 类交互卡片 |

---

## 1. 为什么这套架构天生适合多 Agent 并行干活？

因为我们把代码拆成了 **9 个硬隔离的 Rust 代码包（Cargo Crate）** + 统一协议词典 `dmc-protocol`：
* **第 0 波（Wave 0）** 由主控 Agent 先把 **“普通话词典（`dmc-protocol`）”** 和 **“积木插槽地基（`dmc-kernel`）”** 一次性定死并编译通过；
* 一旦 Wave 0 锁定接口，后面就能同时派出 **5 条完全独立、文件零重叠的并行 Agent 战线**齐头并进——哪怕前端 React 界面也能照着 `dmc-protocol` 契约立刻开工，不用苦等后端全部写完！

```text
Wave 0 (单兵/主控：锁定协议词典 + 微内核底座 + 10 张 SQLite 建表 + 抽象接口)
   │
   ├──────────────┬──────────────┬──────────────┬──────────────┐
   ▼              ▼              ▼              ▼              ▼
[战线 A]        [战线 B]        [战线 C]        [战线 D]        [战线 E]
infra 插件      mc 运行插件     content 体检    harness 大脑    desktop GUI
(下载/DoH/三登录 (Java25/5核心/  (套娃4解析/中文 (日记/缓存90%/  (PCL2×Modrinth
 快照/回收区)    副本/WAL事务)   0AI补前置/崩报) 思考链/熔断)    AI抽屉/卡片)
   │              │              │              │              │
   └──────────────┴──────────────┴──────────────┴──────────────┘
                                 │
                                 ▼
Wave 2 (总装联调：dmc-daemon 塔台装配 + dmc-cli 命令行 + OS 防冒充校验 + 前后端真连接)
                                 │
                                 ▼
Wave 3 (双端真机验收：macOS 苹果芯片本机 + Windows 实机跑通 2 条旅程 + 5 条底线 A~E)
```

---

## 2. 分波次任务拆解与 Agent 领地边界

### Wave 0：契约与地基锁定（串行先行，不可并行改接口）
* **负责领地**：根目录 `Cargo.toml`、`crates/dmc-protocol/`、`crates/dmc-kernel/`。
* **核心产出**：
  1. `dmc-protocol`：NDJSON 帧类型、全部核心 Command 入参/出参结构与 `schemars` 自动导出、16 个标准错误码、高频批事件类型；
  2. `dmc-kernel`：
     * **L0 固定地基**：双根路径沙盒、`app.db` 10 张表自动建表迁移、`credentials.enc`（`0600` + `XChaCha20-Poly1305`）、L0 动态三级风控与 5 出口全局脱敏网关、`BTreeMap` 确定性指令注册表；
     * **L1 插件引擎**：5 状态机（`DISABLED`/`PENDING`/`STARTING`/`ACTIVE`/`FAILED`）、`EffectScope` 逆序清理、环依赖检测、逆拓扑级联挂起；
     * 定义全部跨包 **抽象 Service Trait**（`DownloadMirror`、`AuthProvider`、`LoaderInstaller`、`JarMetaParser`、`ModSourceProvider`）与纯内存测试 Mock 夹具。
* **本波门禁**：`cargo test -p dmc-protocol -p dmc-kernel` 100% 通过（含插件级联挂起/唤醒、5 出口假令牌脱敏、三级风控路径判定单元测试）。

---

### Wave 1：5 条零冲突并行 Agent 战线（同步开工！）

> **防撞车铁律**：每条战线只改自己领地目录内的文件；如确需微调 `dmc-protocol` 或 `dmc-kernel`，统一提给主控 Agent 合并，严禁并行 Agent 私自互相改对方 Crate。

#### 战线 A：`crates/dmc-plugins-infra`（网络、下载、登录、快照与沙盒）
* **领地**：`crates/dmc-plugins-infra/`
* **交付模块**：
  * `core.net`（代理/限速/可选 DoH 加密解析切换系统 DNS）+ `download.core`（100ms 进度聚合、SHA1/SHA256 强校验、镜像故障自动回退官方源、**热关单镜像自动换源 & 0 源暂停 `PAUSED_NO_MIRROR`**）；
  * `download.mirror.mojang` + `download.mirror.bmclapi`（规范 `User-Agent` 与退避）；
  * `auth.core`（全局默认 + 实例覆写）+ `auth.offline`（自定义 UUID/皮肤）+ `auth.microsoft`（Auth Code 本地回调 + Device Code 双模式，**开发期用内置 Mock 服务器跑通 100% 单元测试，真机联调通过 `DMC_MS_CLIENT_ID` 注入测试 ID**）+ `auth.yggdrasil`（常见皮肤站一键预设 + 拖入链接 + `authlib-injector` 自动下载）；
  * `core.snapshot`（轻清单 + `configs.tar.zst` + 本地回收区 2GB/14天优先保绝版 + 回滚前预检 `ROLLBACK_MISSING_FILES`）；
  * `workspace`（实例目录沙盒内安全 `read_file`/`edit_file`/`grep`）。
* **独立验收**：Mock 跑通微软双模式登录；断网替换本地无来源 Mod 从回收区 100% 回滚 + 淘汰后预检报错；下载中途关掉 BMCLAPI 无缝切官方源、全关暂停续传。

#### 战线 B：`crates/dmc-plugins-mc`（Java 25、五大核心启动、副本与 WAL 事务）
* **领地**：`crates/dmc-plugins-mc/`
* **交付模块**：
  * `java.probe` + `java.installer`（元数据驱动至 **MC 26.1 / Java 25**，Mojang 清单 + Adoptium 双源 + Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2 兜底）；
  * `mc.manifest` + `mc.pool` + `mc.installer` + **4 大加载器插件**（`loader.fabric`［顺带勾装 Fabric API］、`loader.neoforge`、`loader.forge`、`loader.quilt`［顺带勾装 QSL］）；
  * `mc.launch` / `mc.stop`（启动前快速点名缺损自补、独立 `run_id` 多开池、同实例默认锁与 `--force`、macOS `-XstartOnFirstThread`、启动直连服、启动后窗口行为、50ms 日志批推送）+ `log.stream`；
  * `instance.core`（纯净实例、子目录快捷路径、**CoW / 只读硬链接零拷贝副本**、白名单 Diff 与 **WAL 三阶段防断电崩溃恢复事务 `PREPARING → APPLYING → DONE` + `RECOVERING` 锁**）+ `asset.saves`（备份/还原/L3 保护）。
* **独立验收**：故障注入测试模拟 `apply_clone` 写到一半崩溃重启，自动回退完整旧实例；实机跑通 Vanilla 26.1（自动装 Java 25）与 4 大加载器启动。

#### 战线 C：`crates/dmc-plugins-content`（套娃体检、中文搜索、0 AI 补前置与离线崩报）
* **领地**：`crates/dmc-plugins-content/`
* **交付模块**：
  * `jar.inspector` + 4 大解析器（`fabric`/`quilt`/`neoforge`/`forge`，支持 **3 层 Jar-in-Jar 套娃递归**、`provides` 别名、虚拟环境节点、SemVer/Maven 双版本区间、4 种边且仅对 `Ordering` 检环、损坏/错加载器/`unknown` 精准三分、增量缓存与 AI「问题优先紧凑视图」）；
  * `content.zh_index`（内置开源中文译名兜底快照 + SQLite FTS5 0ms 反查 + 7 天 ETag 后台更新）+ `content.hub` + `content.modrinth`；
  * `mod.manager`（批量启停、**0 AI 一键扫描并批量更新 Mod**、**0 AI 确定性缺前置一键补齐**、安全替换进回收区）；
  * `crash.analyzer`（**15 条 PCL2 级高频离线规则** + 堆栈反查 `.jar` 高度嫌疑 Mod 排序 + 一键导出黄金四件套脱敏 `.zip` 错误包，路径用户名替换为 `<USER_HOME>`）。
* **独立验收**：用真实 `fabric-api.jar` 样本测试套娃 0 误报；构造缺前置实例验证 0 AI 补齐与 AI 紧凑视图；15 类崩溃样本离线诊断单测全绿 + 导出 `.zip` 零隐私泄露。

#### 战线 D：`crates/dmc-harness`（对齐 `dsh` 的 AI 大脑与 90%+ 缓存优化）
* **领地**：`crates/dmc-harness/`
* **交付模块**：
  * `harness.session`（10 种 Append-Only JSONL 事件、Resume + **`command_executions` 持久化幂等键防崩溃重跑**、任意节点 Fork）；
  * OpenAI 兼容 SSE 流式客户端 + **DeepSeek `reasoning_content` 同 Turn 回传、跨 Turn 剥离铁律** + 主/辅双槽模型路由；
  * **90%+ 前缀缓存引擎**：三段静动分层拼装、`BTreeMap` 确定性序列化与会话内工具集冻结、8–12 KB 大产物外置落盘、实时解析 `prompt_cache_hit_tokens` 上报水位与命中率；
  * `harness.compaction`（75%–80% 高水位批量压缩保静态前缀 + 6 项防失忆工作记忆卡片）+ 60 轮软熔断 + 连续 4 轮原地打转早停；
  * 6 步 Tool 执行管线（只读 `tokio` 并发、同实例写串行、保留失败轨迹、报错纠偏导航、尾部目标进度）。
* **独立验收**：用 Mock LLM 服务器验证多轮工具调用前缀字节 100% 稳定（缓存不抖动）、验证崩溃悬空 `tool_call` 查幂等表补全不重跑、验证连错 4 轮早停。

#### 战线 E：`apps/desktop`（Tauri v2 壳 + React 19 桌面界面）
* **领地**：`apps/desktop/`
* **交付模块**：
  * 应用壳与 5 个声明式 `UI_SLOT_REGISTRY` 锚点、PCL2 顶栏通透美学 + Modrinth 宽幅实例工作区 + 四档主题（浅色/深色/**OLED 纯黑**/跟随系统）与窗口透明度/动效开关；
  * 首次 2 步极简引导（选大硬盘 + 登录或跳过，绝不强迫配 AI）+ 无 AI 纯净态；
  * 四大主页面完整 UI（首页控制卡、实例页含 Mod 体检横幅/0 AI 补前置/批量更新/5,000 行虚拟滚动日志/离线崩溃详情与导出报告、中文资源下载页含顺带勾装 Fabric API、7 分区设置页含 DoH/皮肤站预设/插件开关双向同步）；
  * 弹性右侧 AI 抽屉 & 全屏工作台（顶栏 `上下文水位 · 缓存命中率` 胶囊、对齐 `dsh` 轨迹视图）、4 类交互卡片（含**副本 Diff 取消勾选立刻降级黄色「未经验证」警示**与**仅最新一轮有效的「↩ 撤回」条**）+ 最高层级 **L3 60 秒倒计时外部 CLI 红框审批弹窗**。
* **独立验收**：在 Mock Socket 模式下 100% 跑通所有界面交互、空态/错态、`RECOVERING` 锁启动状态与 L3 倒计时弹窗。

---

### Wave 2：总装集成与三端贯通（单兵/双 Agent 联调）
* **负责领地**：`crates/dmc-daemon/`、`crates/dmc-cli/`、Tauri Sidecar 打包配置。
* **核心产出**：
  1. `dmc-daemon` 装配全部 Phase 1 插件，实现 Local Socket（macOS/Linux UDS `0600` + Windows Named Pipe 当前用户 ACL）、**OS 级对端进程真身校验 + 私有管道 `gui_session_secret` 防冒充**、30 秒空闲自动下班、以及三程序同步更新时的 `hello` 版本自愈协商；
  2. `dmc-cli` 实现全套元命令（`schema`/`call`/`events`/`daemon`）与快捷子命令、退出码 `0/1/2/3/4`、L2 持久化口令回传与 L3 60 秒阻塞等 GUI 弹窗；
  3. 打通真实 `Desktop GUI ↔ dmc-daemon ↔ dmc-cli` 全链路同步。

---

### Wave 3：双端真机总验收（macOS Apple Silicon + Windows 实机）
在当前 **macOS 苹果芯片本机** 与 **你的 Windows x64 实机** 上分别编译安装（同包三程序），逐条勾检 [DESIGN.md](./DESIGN.md) 第 7 节的全部 **Tier 1 发布硬阻断清单**：
1. **旅程一**：干净环境跑通离线 / 微软正版（先用 `DMC_MS_CLIENT_ID` 测试 ID，**公开发版前换官方获批 ID**）/ 外置登录，自动装 Java 25 跑通 **MC 26.1** 及 4 大加载器各进一次游戏，重启复启正常；
2. **旅程二**：验证无 AI 0 门槛一键补前置；验证 AI 在隔离副本修通装坏的 Fabric 实例 → 取消勾选触发黄条警示 → WAL 应用落盘 → 最新一轮「↩ 撤回」；
3. **底线 A ~ E + 缓存命中率实测**：断网回收区完整回滚与缺失预检、故障注入模拟断电 WAL 回退与幂等对齐、含假令牌 5 出口零泄露、伪造 GUI 被拦截 `GUI_AUTH_FAILED` 与真 GUI 60 秒删档弹窗、热关 BMCLAPI 自动换源与 0 源暂停、真实 DeepSeek 多轮排错观测缓存命中率达 **85%–95%+**。
