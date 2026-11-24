---
doc_id: plugin-kernel
title: 插件底座与代码结构规格
phase: [1, 3]
audience: [human, agent]
applies_to_crates: [dmc-kernel, dmc-plugins-infra, dmc-plugins-mc, dmc-plugins-content, dmc-harness, dmc-daemon, desktop]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 插件底座与代码结构规格（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[AI 怎么干活](./WORKFLOWS.md) · 下一篇：[三端统一通信协议](./PROTOCOL.md)
>
> **⚡ 30 秒看懂本篇**：
> * **9 包硬隔离 + L0 唯一写权收口**：逻辑上拆成 40+ 积木模块，物理上整理成 9 个 Rust Crate；正式实例写锁、脱管 JVM 运行占用（`active_runs`）与防断电文件事务全部收归 L0 不可卸载的 **`InstanceCoordinator`**，彻底消灭跨包依赖环。
> * **务实分层插拔 + 倒序打扫**：L0 水电地基焊死；Phase 1 的 L1 插件明确区分「**可在线热切插件**（镜像/内容源/AI/可选 UI 插槽，严格执行原子准入与 INV-03 逆序零残留清理）」与「**常驻核心服务**（`critical: true` 运行期常驻，配置重启生效）」。
> * **热关不翻车**：下载中途关掉单镜像自动换源续下（全关才暂停）；后端开关插件后递增 `capabilities_rev`，前端按最新版本号同步收敛 UI 插槽。
> * **Wave 0 精确契约锁定（第 8 节）**：L0 `InstanceCoordinator`（私有构造不可伪造写锁令牌）、精简后的 **6 个跨包抽象 Trait**、`CommandMeta` 声明式风控/缓存元数据、L3 审批连接代次绑定与修复版原子准入热卸载协议全部定死。

---

## 1. 代码怎么分文件夹？（9 个独立 Rust 代码包）

虽然功能在逻辑上拆成了 **40 多个小插件**，但如果建 40 多个工程，电脑编译一次会慢到怀疑人生。所以我们把它们按职责装进 **9 个代码包（Cargo Crate）** 里，用 Rust 编译器硬性规定“谁能引用谁”，防止代码越写越乱：

```text
deep-mc-launcher/
├── Cargo.toml                      # 总工程配置
├── crates/
│   ├── dmc-protocol/               # 1. 公共词典包：三端通用的指令、事件、错误码与数据结构（不依赖任何业务）
│   ├── dmc-kernel/                 # 2. 核心底座包：L0 固定地基 + L1 插件调度引擎 + L2 外部插件口
│   ├── dmc-plugins-infra/          # 3. 基础设施插件：网络代理、并发任务、快照/回收区、沙盒文件、下载、登录
│   ├── dmc-plugins-mc/             # 4. MC 运行插件：Java 管理、版本清单、下载安装、4 大加载器、启动、实例、存档
│   ├── dmc-plugins-content/        # 5. 内容与体检插件：拆包体检 + 4 大解析器、Mod 市场、中文译名、崩溃分析
│   ├── dmc-harness/                # 6. 内置 AI 大脑：日记本、工具管线、循环、压缩、熔断、审批卡片
│   ├── dmc-daemon/                 # 7. 单内核后台进程（机场塔台）：把上面所有插件装在一起，对外开本地通道
│   └── dmc-cli/                    # 8. 命令行工具 `dmc`：极轻客户端，只引用公共词典包，秒启连塔台
└── apps/
    └── desktop/                    # 9. Tauri v2 桌面壳（只引用公共词典包）+ React 19 界面
```

### 防混乱铁律（单向依赖，守住 INV-02）
* `dmc-protocol` 是最底层的“普通话词典”，谁都能用，但它不依赖任何人；
* 四个业务插件包（`infra` / `mc` / `content` / `harness`）之间**严禁直接互相引用内部实现**，跨包协作一律通过 **L0 `CoreServices.instances`（`InstanceCoordinator`）**、`dmc-kernel` 精简保留的 **6 个跨包抽象 Trait**（3 单实例 + 3 扩展点，见第 8.2 节）或统一 Command 网关沟通；同包实现、同包消费的扩展（`LoaderInstaller`、`JarMetaParser`）留在各自领域 Crate 内部定义，不污染全局内核；
* `dmc-cli` 和桌面壳 `src-tauri` 都是极轻的“遥控器”，只引用词典包连塔台，所以命令行启动只要几毫秒，桌面壳和业务核心也彻底解耦。

---

## 2. 三层插件机制怎么运作？

### 2.1 第 0 层：固定地基（L0 `CoreServices`，焊死在底座里）
文件系统、数据库、实例写锁与统一防断电事务执行器这些永远不可能被关掉的“水电承重墙”，直接打包成强类型 `CoreServices` 传给每个插件，既省去无意义的动态查找，又从根源消灭跨包循环依赖：

| 地基组件 | 管什么事？ |
| :--- | :--- |
| `fs: FsPaths` | 管系统目录和用户自选大硬盘的路径，提供句柄锚定防 TOCTOU 沙盒校验（守住实例边界） |
| `db: SqlitePool` | 数据库连接池（`WAL` + `synchronous = FULL`）、11 张表自动建表迁移、中文 FTS5 全文检索 |
| `config: ConfigStore` | 读写全局设置与 `plugins.toml`，保证原子落盘不丢原文件 |
| `instances: InstanceCoordinator` | **唯一不可热卸载的实例总管家（P0-2/P0-3/P1-1）**：唯一签发不可伪造写锁令牌 `InstanceWriteGuard`、持久化运行占用对账（`active_runs`）、全渠道统一防断电文件事务执行器（`execute_mutation_plan`）与启动崩溃恢复 |
| `events: EventBus` | 内部广播喇叭 + 对外节流打包频道 + 版本化能力快照（`capabilities_rev`）；**结构化出站分流**：仅发往唯一受信 GUI 的 `security.approval_request` 类型化控制帧放行原始 `approval_nonce`，其余全部走脱敏投影（P0-4） |
| `commands: CommandRegistry` | 统一指令总台（全程 `BTreeMap` 确定性注册与 Schema 规范化，三端共用） |
| `security: SecurityGateway` | **动态三级风险裁判** + **双入口合流同包真身核验与 L3 审批绑定 `(conn_generation, req_id, target_paths, expires_at)`** + **受保护本地加密凭据箱** + **5 出口全局打码脱敏器** |

### 2.2 第 1 层：分层可插拔业务积木（L1 `Plugin`，务实区分热切与常驻）
Phase 1 采取务实的分层生命周期模型（P1-2）——**只让真正需要在线即时开关的模块承担热卸载复杂度，核心运行与写服务保持常驻稳如磐石**：
* **`PluginLifecycleMode::HotSwappable`（可在线热切换 L1 插件）**：下载镜像（`download.mirror.*`）、内容市场源（`content.modrinth` / Phase 2 `curseforge`）、AI 助手（`harness.core`）与可选 UI 插槽插件（如 Phase 2 `ui.wallpaper`）。支持运行期秒级开关，严格执行原子任务准入与 INV-03 逆序零残留清理；
* **`PluginLifecycleMode::Resident`（常驻核心 L1 服务）**：标记 `critical: true` 的核心运行与底座服务（`core.net`、`download.core`、`core.snapshot`、`instance.core`、`mc.launch`、`auth.core`、`java.*`、`mc.installer` 等）。随塔台同启同停，运行期拒绝在线卸载（避免在途 `Arc` 悬挂与复杂状态重绑定），其配置修改于重启后生效。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginLifecycleMode {
    /// 支持运行期在线启停（执行原子准入、Drain 与 INV-03 逆序零残留清理）
    HotSwappable,
    /// 常驻核心服务（随塔台同启同停，运行期拒绝在线卸载，配置变更重启生效）
    Resident,
}

pub struct PluginMeta {
    pub id: &'static str,                // 身份证号，例如 "download.mirror.bmclapi"、"content.modrinth"
    pub display_name: &'static str,      // 给人看的名字
    pub category: PluginCategory,        // 分类：底座 / 登录 / 运行时 / 内容 / AI / 界面
    pub critical: bool,                  // true = 必选核心（设置页加锁禁关）；false = 玩家可自由开关
    pub lifecycle: PluginLifecycleMode,  // HotSwappable（在线热切）| Resident（常驻核心）
    pub inject: InjectSpec,              // 依赖清单：需要哪些前置插件
}

pub struct InjectSpec {
    pub requires: &'static [&'static str], // 强依赖：名单里缺一个就先等着；上游热停时自动级联挂起
    pub optional: &'static [&'static str], // 弱依赖：有的话锦上添花，没有我也能照常工作
}

#[async_trait]
pub trait Plugin: Send + Sync + 'static {
    fn meta(&self) -> PluginMeta;

    /// 当 requires 全部就绪后，内核自动调用这里启动插件。
    /// 通过 `ctx` 登记的所有资源都会自动记在本插件的“清理账本”里。
    async fn apply(&self, ctx: &mut PluginContext) -> Result<(), PluginError>;
}
```

### 2.3 自动打扫卫生（`EffectScope` 逆序清理）
插件启动时干的每一件“会留下痕迹的事”，内核都会帮它记进专属账本（`EffectScope`）：
* 提供的单实例服务与多实现扩展（`provide_singleton` / `register_extension`）→ 关闭时自动撤下（扩展注销会先触发该扩展独立 `CancellationToken` 并通知总管切源，见第 8.1 节）；
* 注册的指令/AI 工具（`register_command`）→ 关闭时自动注销并通知更新说明书；
* 订阅的广播事件（`on_event`）→ 关闭时自动退订；
* 启动的后台小任务（`spawn_task`）→ 关闭时自动发取消信号让它停手退出；
* 挂在界面的 UI 插槽（`register_ui_slot`）→ 关闭时立刻通知前端拆掉对应界面；
* 自定义收尾（`on_dispose`）→ 比如关闭文件句柄、释放实例锁、取消本地临时端口监听（如微软登录本地回调监听）。

**为什么按相反顺序（LIFO）清理？** 就像搭积木先拆顶层再拆底层——只要关闭插件（或者启动一半报错失败），内核按账本**倒着一条条撤销**，保证零残留、不漏内存、不留幽灵监听。

### 2.4 一类功能拆三段（不把逻辑搅成一锅粥）
凡是有多种实现的功能（下载源、登录、加载器、Mod 市场、JAR 解析器），都严格按三段拆：
1. **统一标准接口**：比如规定“所有加载器安装器长什么样”；
2. **各家具体实现**：`loader.fabric`、`loader.forge` 等只管干好自己的活，往总管那里报到；
3. **统一对外指令**：总管（如 `mc.installer`、`content.hub`）把指令统一暴露给桌面端、AI 和命令行，AI 只要学会调一个 `content.search`，不管背后开了 Modrinth 还是 CurseForge 都能直接用。

---

## 3. 插件的 5 种状态与连锁反应

```text
                       （玩家在设置里关掉）
     ┌───────────────────────────────────────────────────────┐
     ▼                                                       │
 [DISABLED 禁用] ─(开启)─▶ [PENDING 等待] ◀─(强依赖的上游停了)─┤
                               │                             │
                  (所有 requires 都变成 ACTIVE)               │
                               ▼                             │
                        [STARTING 启动中] ─(成功)─▶ [ACTIVE 运行中]
                               │
                           (中途出错)
                               ▼
                        [FAILED 启动失败]（自动撤销已做一半的登记，记下错误原因）
```

### 5 条清晰运行规则
1. **不怕加载顺序乱**：启动时先查有没有「A 等 B、B 又等 A」的死循环（有的话直接报错）；其余插件谁的前置先好，谁就自动从 `PENDING` 醒来变成 `ACTIVE`。
2. **关掉上游，下游自动体面休眠**：如果玩家关了插件 A，内核先按**从下游到上游的倒序**，把所有强依赖 A 的插件一个个清理干净退回 `PENDING`，最后再关 A。
3. **重开上游，下游自动苏醒**：玩家重新打开 A 后，内核自动唤醒刚才休眠的下游插件恢复工作。
4. **常驻核心防手滑保护（P1-2）**：核心必选服务（`critical: true` / `PluginLifecycleMode::Resident`，如实例管理、游戏启动、下载总控、快照核心）在设置页带锁且运行期常驻不可在线卸载，配置更改于下次启动生效；只有 `HotSwappable` 插件（如镜像源、内容市场、AI、可选 UI 插槽）执行在线热启停与完整逆序清理。若热卸载 Drain 超时仍有残留任务，插件进入可观测异常态 `DRAIN_TIMED_OUT`（禁止立即重开，见第 8.4 节），绝不静默宣称卸载干净。
5. **正在下载时手动关掉镜像怎么办？**
   * 如果你在装整合包中途关掉一个镜像（比如 `download.mirror.bmclapi`）：该镜像正在连的网络立刻掐断，没下完的文件**无缝重新排队到剩下的可用源（如官方源）接着下**，整个整合包安装不会失败；
   * 只有当你把**全部**下载源都关掉（一个源都不剩）时，任务才会优雅暂停成 **`PAUSED_NO_MIRROR`**（下了一半的碎片保留不丢），等你重开任意一个下载源就能一键续传。

---

## 4. 第一期核心插件依赖关系图（零循环、L0 收口写权与运行占用）

```text
[L0 固定地基: FsPaths / SQLite(11表) / Config / InstanceCoordinator(写锁·active_runs·统一WAL事务) / EventBus / CommandRegistry / SecurityGateway]
   │
   ├──▶ core.net (Resident) ──▶ download.core (Resident) ◀──(HotSwappable镜像)── download.mirror.mojang / bmclapi
   │
   ├──▶ auth.core (Resident) ◀── auth.offline / auth.microsoft / auth.yggdrasil
   │
   ├──▶ java.probe ──▶ java.installer (按版本元数据动态装 Java，含 Java 25 / Rosetta)
   │
   ├──▶ core.snapshot (轻快照 + 本地回收区; 写盘计划提交 L0 InstanceCoordinator)
   │
   ├──▶ instance.core (纯净实例 + 副本构建/Diff; 写盘计划提交 L0 InstanceCoordinator，零反向依赖 mc.launch!)
   │
   ├──▶ workspace (实例沙盒内读写搜索; 写盘计划提交 L0 InstanceCoordinator)
   │
   ├──▶ mc.manifest + mc.pool ──▶ mc.installer ◀── [Crate内私有扩展] loader.fabric / neoforge / forge / quilt
   │                                  │
   │                                  ▼
   ├──▶ log.stream ◀─────────── mc.launch / mc.stop (向 L0 InstanceCoordinator 登记 active_runs，零循环依赖!)
   │        │
   │        ▼
   │    crash.analyzer (无 AI 离线规则诊断 + 黄金四件套流式脱敏导出)
   │
   ├──▶ jar.inspector ◀── [Crate内私有扩展] jar.meta.fabric / quilt / forge / neoforge
   │
   ├──▶ content.zh_index ──▶ content.hub ◀──(HotSwappable)── content.modrinth (+ Phase 2: CurseForge)
   │                             │
   │                             ▼
   │                        mod.manager (批量启停/更新/0 AI 补前置; 写盘统一提交 L0 FileMutationPlan!)
   │
   └──▶ harness.core (HotSwappable 内置 AI 大脑: 日记本 / artifact.read / 工具管线 / 熔断 / 卡片)
```

---

## 5. `plugins.toml` 配置文件（普通玩家完全不用碰）

软件内置了全套默认插件开关，普通玩家开箱即用。只有当你在设置页里开关了某个插件，或者进阶玩家自己改参数时，才会写入系统目录下的 `plugins.toml`（与设置页双向实时同步）：

```toml
# DeepMinecraft 插件用户覆写设置（与 GUI「设置 -> 插件管理」实时同步）
schema_version = 1

[plugins."download.mirror.bmclapi"]
enabled = true
priority = 100

[plugins."ui.wallpaper"]
enabled = false  # Phase 2 可选：关掉后，首页背景壁纸插槽立刻隐藏并释放图片缓存

[plugins."content.curseforge"]
enabled = true
# 自定义备用 Key（真正密码存在 0600 加密凭据文件里，这里只写个代号）
api_key_ref = "cred:curseforge_custom"

# 未来第三期外挂进程插件示例
# [[external_plugins]]
# id = "ext.multiplayer.p2p"
# enabled = true
# transport = "stdio"
# command = "/path/to/dmc-plugin-multiplayer"
```

---

## 6. 前后端界面怎么联动？（UI Slot 插槽协议）

后端是 Rust，界面是 React 网页，后端关掉一个插件时，前端怎么知道要把对应按钮藏起来？靠一张极简单的广播清单：

1. 每当有插件开启或关闭，内核递增单调版本号 `capabilities_rev` 并给客户端广播 **`kernel.capabilities`**（前端与订阅方一律按最新高版本号收敛状态，乱序旧快照直接丢弃）：
   ```json
   {
     "capabilities_rev": 7,
     "active_plugins": ["ui.theme", "harness.core", "content.modrinth", "ui.wallpaper"],
     "ui_slots": [
       { "slot": "topbar.right", "widget_id": "harness.drawer_toggle", "plugin_id": "harness.core", "order": 10 },
       { "slot": "home.background", "widget_id": "wallpaper.canvas", "plugin_id": "ui.wallpaper", "order": 20 }
     ]
   }
   ```
2. React 前端提前在界面几个固定位置留好“插槽”（比如顶栏右侧 `topbar.right`、Phase 2 首页背景层 `home.background`、实例页签栏 `instance.tabs`），只渲染名单里出现的组件。比如玩家在设置页关掉 `harness.core` 或 `ui.wallpaper`，名单里对应的 `harness.drawer_toggle` 或 `wallpaper.canvas` 一删，前端立刻卸载对应组件并释放资源，干干净净。

---

## 7. 第三期外部插件口（L2 独立进程扩展）

以后做独立联机插件或社区插件，不需要用 Rust 重新编译整个启动器：外部插件作为独立小进程跑起来，用标准 **JSON-RPC / MCP 协议** 跟塔台握手，报上自己提供哪些指令和界面插槽。塔台给它套一层普通 L1 代理外壳——**它同样受安全门禁和 5 出口脱敏监管，而且万一外部插件自己崩了，只会把代理标为 `FAILED`，绝不会把主启动器带崩**。

---

## 8. Wave 0 精确内核与跨包服务契约（编码施工标准）

> [!IMPORTANT]
> **前后端命名边界锁定（避免混淆）**：
> 前端中文界面按国内 MC 玩家习惯将单个独立游戏环境/整合包展示为 **「版本」**（如「新建版本」「版本管理」）；但 **后端全部代码——包括所有插件 ID（`instance.core`）、L0 协调器（`InstanceCoordinator`）、指令名（`instance.*`）、目录路径（`instances/<instance_id>/`）与数据库列（`instance_id`、`instances.mutation_rev`）——一律严格保持 `instance` 语义不变**，避免与 Minecraft 官方游戏版本号 `mc_version`（如 `"1.21.1"`、`"26.1"`）混淆。

本节把 Wave 0（`dmc-kernel`）与 Wave 1（4 个业务插件包）之间必须对齐的底层接口一次锁死。每一小节先用大白话讲清“为什么要这么设计”，再给出可直接照抄进 `crates/dmc-kernel/` 的 Rust 契约骨架。

### 8.1 单实例服务 vs 多实现扩展点（守住 INV-03 & INV-12）

**大白话先懂**：内核把跨包能力按职责清晰拆成三档，绝不混为一谈：
* **L0 固定地基总管家（`CoreServices.instances: InstanceCoordinator`）**：正式实例的写锁签发、脱管 JVM 运行占用（`active_runs`）与全渠道防断电文件事务执行器全部焊死在 L0 不可热卸载地基中（见第 8.2 节），从根源消灭跨包写权分散与启动依赖环。
* **L1 单实例服务（Singleton Service）= 全城唯一的“专业总管局”**：比如全塔台只能有一个 `NetClientService`（网络出口）、一个 `DownloadService`（下载总控）和一个 `SnapshotTrashService`（快照与回收区）。提供方在 `apply()` 中调 `ctx.provide_singleton::<dyn DownloadService>(svc)` 挂牌；其他插件先在 `InjectSpec::requires` 声明强依赖，再通过 `ctx.get_singleton::<dyn DownloadService>()` 拿句柄。重复抢注直接报错 `PluginError::DuplicateSingleton`。
* **L1 多实现扩展点（Extension Point）= 可同时挂牌排队的“多门店联盟”**：跨包共享的扩展点仅保留真正跨 Crate 协作的 3 组——`DownloadMirror`、`AuthProvider`、`ModSourceProvider`（同包实现、同包消费的 `LoaderInstaller` 与 `JarMetaParser` 留在 `dmc-plugins-mc` 与 `dmc-plugins-content` 各自 Crate 内部，不污染全局内核）。插件通过 `ctx.register_extension::<dyn DownloadMirror>(priority, ext)` 登记，内核返回绑定到该插件 `EffectScope` 的句柄，并始终按 **`(priority 降序, plugin_id 字典序升序)`** 排好队（支持被 `plugins.toml` 里的 `priority` 覆写）。
* **热关单镜像为什么不会误杀其他下载源？（独立 `CancellationToken` + 版本化回调）**：
  * 依赖方向规定：**扩展插件强依赖总管插件**（如 `download.mirror.bmclapi` 的 `requires` 为 `["download.core"]`），**严禁反向依赖**；因此关闭单个镜像绝不会把 `download.core` 级联挂起。
  * 内核会为每一次 `register_extension` 单独派发一把 **专属取消令牌 `ext_token`**（它是该插件根 `CancellationToken` 的子令牌）。`download.core` 给每个发往 BMCLAPI 的在途 HTTP 请求都挂上 `entry.cancel_token.child_token()`。
  * 玩家在下载中途关掉 `download.mirror.bmclapi` 时：① 内核只触发 BMCLAPI 的 `ext_token.cancel()`，正在连 BMCLAPI 的连接立刻掐断，而正在连官方源的连接毫发无损；② 内核摘除该条目后，通过独立异步通知通道在释放 `registry` 与 `lifecycle_op_lock` **锁外**派发带单调版本号 `ext_rev` 的 `ExtensionChangeEvent::Removed { ext_rev, plugin_id, remaining_count }` 回调；③ `download.core` 依据最新高版本号拉取 `list_extensions` 快照收敛状态，立刻把被掐断的未完成文件重新排队给剩余活跃源继续断点续传；仅当 `remaining_count == 0` 时保留 `.part` 碎片并将任务优雅暂停为 `PAUSED_NO_MIRROR`（守住 INV-12）。

```rust
// crates/dmc-kernel/src/context.rs
use std::future::Future;
use std::sync::Arc;
use dmc_protocol::{EventEnvelope, UiSlotRegistration};
use tokio_util::sync::CancellationToken;
use crate::command::{CommandHandler, CommandMetaSpec};
use crate::{CoreServices, PluginError};

/// 单条多实现扩展的只读快照条目（按 priority DESC, plugin_id ASC 排好序）
pub struct ExtensionEntry<T: ?Sized + Send + Sync + 'static> {
    pub registration_id: u64,
    pub plugin_id: &'static str,
    /// 最终生效优先级（默认取注册值，若 plugins.toml 覆写则取用户值；数值越大越优先）
    pub priority: i32,
    pub service: Arc<T>,
    /// 该扩展专属取消令牌：单插件热关时只取消它，不波及兄弟扩展（守住 INV-12）
    pub cancel_token: CancellationToken,
}

/// 扩展点动态增删通知（带单调 `ext_rev`；由内核通过独立异步通知通道在释放 `registry` 与 `lifecycle_op_lock` 锁外派发）
/// 订阅方（如 `download.core`）收到通知后按最新版本号拉取 `list_extensions` 快照收敛状态，乱序旧通知直接忽略。
#[derive(Debug, Clone)]
pub enum ExtensionChangeEvent {
    Added {
        ext_rev: u64,
        plugin_id: &'static str,
        priority: i32,
        active_count: usize,
    },
    Removed {
        ext_rev: u64,
        plugin_id: &'static str,
        remaining_count: usize,
    },
}

/// 绑定到插件 EffectScope 的扩展注册句柄。
/// 通常插件无需手动释放（卸载时由 EffectScope 逆序自动注销）；也可提前显式调用 `unregister()`。
pub struct ExtensionHandle {
    pub registration_id: u64,
    pub(crate) unregister_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl ExtensionHandle {
    pub fn unregister(mut self) {
        if let Some(f) = self.unregister_fn.take() {
            f();
        }
    }
}

/// L1 插件在 `apply()` 中操作内核的唯一上下文入口。
/// 凡经由 `ctx` 登记的资源一律绑定本插件 `EffectScope`，卸载或启动失败时严格 LIFO 零残留清理（INV-03）。
///
/// 【Wave 0 实现提示】因为 `T: ?Sized`（如 `dyn DownloadService`）不能直接调 `TypeId::of::<T>()`，
/// 内部 `TypeMap` 统一以 `std::any::TypeId::of::<Arc<T>>()` 作为 Key（`Arc<T>` 恒为 `Sized + 'static`）。
pub struct PluginContext { /* 内部持有 CoreServices、plugin_id、根 CancellationToken、PluginTaskGroup、EffectScope 等 */ }

impl PluginContext {
    pub fn plugin_id(&self) -> &'static str { todo!() }
    pub fn core(&self) -> &CoreServices { todo!() }
    /// 本插件根取消令牌；插件卸载或塔台关闭时最先触发
    pub fn cancel_token(&self) -> CancellationToken { todo!() }

    // ── 1. 单实例服务（Singleton Service） ──
    /// 注册全局唯一单实例服务；若该类型 T 已被活跃插件占用，返回 `PluginError::DuplicateSingleton`。
    pub fn provide_singleton<T: ?Sized + Send + Sync + 'static>(
        &mut self,
        service: Arc<T>,
    ) -> Result<(), PluginError> { todo!() }

    /// 获取已注册单实例服务；调用方必须在 `InjectSpec::requires` 声明强依赖。
    pub fn get_singleton<T: ?Sized + Send + Sync + 'static>(
        &self,
    ) -> Result<Arc<T>, PluginError> { todo!() }

    // ── 2. 多实现扩展点（Multi-Impl Extension Point） ──
    /// 注册多实现扩展：返回绑定到本插件 `EffectScope` 的 `ExtensionHandle`，
    /// 按 `(priority DESC, plugin_id ASC)` 排序并分配独立子 `CancellationToken`。
    pub fn register_extension<T: ?Sized + Send + Sync + 'static>(
        &mut self,
        priority: i32,
        ext: Arc<T>,
    ) -> Result<ExtensionHandle, PluginError> { todo!() }

    /// 读取某扩展点当前全部活跃实现（返回已排好序的克隆快照，绝不对外暴露内部锁）。
    pub fn list_extensions<T: ?Sized + Send + Sync + 'static>(
        &self,
    ) -> Vec<ExtensionEntry<T>> { todo!() }

    /// 订阅某扩展点的增删回调（例如 `download.core` 监听 `DownloadMirror` 热关以立刻切源或暂停）。
    pub fn watch_extensions<T: ?Sized + Send + Sync + 'static, F>(&mut self, on_change: F)
    where
        F: Fn(ExtensionChangeEvent) + Send + Sync + 'static,
    { todo!() }

    // ── 3. 指令、事件、受管后台任务、UI 插槽与自定义收尾 ──
    /// 注册指令：入参为 `CommandMetaSpec`（不含 `owner_plugin`），
    /// 内核自动写入 `self.plugin_id()` 生成不可篡改的 `CommandMeta`，并校验 `Mutating => supports_idempotency == true`。
    pub fn register_command<H>(&mut self, spec: CommandMetaSpec, handler: H) -> Result<(), PluginError>
    where
        H: CommandHandler,
    { todo!() }
    pub fn on_event<F>(&mut self, topic: &'static str, listener: F)
    where
        F: Fn(EventEnvelope) + Send + Sync + 'static,
    { todo!() }
    /// 原子派生受管后台任务：在 `PluginTaskGroup` 互斥门禁内先核验 `accepting == true` 再同时登记
    /// `TaskTracker` 与 `AbortHandle`；若插件已进入停用关闭期，返回 `Err(PluginError::PluginStopping)`（P1-2）。
    pub fn spawn_task<Fut>(&mut self, name: &'static str, fut: Fut) -> Result<(), PluginError>
    where
        Fut: Future<Output = ()> + Send + 'static,
    { todo!() }
    pub fn register_ui_slot(&mut self, slot: UiSlotRegistration) -> Result<(), PluginError> { todo!() }
    /// 登记本地同步收尾钩子（如关文件句柄、关本地端口监听）：
    /// **严禁**在 `on_dispose` 内调用 `enable_plugin` / `disable_plugin` 或阻塞等待 `lifecycle_op_lock`。
    pub fn on_dispose<F>(&mut self, cleanup: F)
    where
        F: FnOnce() + Send + 'static,
    { todo!() }
}
```

---

### 8.2 L0 `InstanceCoordinator` 与精简跨包 Trait 清单（守住 INV-02、P0-2 & P1-1）

**大白话先懂**：四个业务代码包（`infra` / `mc` / `content` / `harness`）的 `Cargo.toml` 里**严禁互相依赖**。同时为了彻底根除「三方各写正式文件断电无法整批恢复」与「`instance.core` ↔ `mc.launch` 启动强依赖环」，我们把跨包架构大瘦身并收口写权：
1. **写锁 + 运行占用 + 统一防断电文件事务收归 L0 `InstanceCoordinator`**（挂在 `CoreServices.instances`，焊死在 L0 底座、永不热卸载）：
   * `InstanceWriteGuard` 写锁令牌的构造器改为 **`pub(crate)` 私有**（严禁对外暴露任何公开构造器），全进程只有 L0 `InstanceCoordinator` 在核对健康态与 `active_runs` 运行占用后能签发令牌，编译器直接杜绝任何业务插件伪造或拿错实例锁；
   * 无论 `instance.core` 合并副本（`apply_clone`）、`core.snapshot` 回滚快照（`snapshot_rollback`）、`mod.manager` 批量更新/0 AI 补前置（`batch_mod_mutation`），还是 `workspace` / 配置编辑（`single_file_edit`），**三方均不再直接改正式实例文件**，一律构造声明式 `FileMutationPlan` 提交给 L0 `InstanceCoordinator::execute_mutation_plan(&guard, plan)` 统一走防断电 WAL 事务与 Phase 0 全量恢复预检！
   * `mc.launch` 启动 JVM 前先向 L0 `InstanceCoordinator` 在 SQLite 第 11 张表 `active_runs` 登记 `STARTING`，启动后回填 `pid` 与进程启动时间戳；重启时由 L0 先核验脱管进程身份，彻底切断 `instance.core` ↔ `mc.launch` 依赖环（P0-3）。
2. **同包扩展留在各自 Crate，全局 Trait 精简至 6 个（3 单实例 + 3 扩展点）**：
   * `LoaderInstaller` 仅在 `dmc-plugins-mc` 内实现并消费，移至 `crates/dmc-plugins-mc/src/loader.rs` 私有定义；
   * `JarMetaParser`（含 `ReadOnlyZipIndex` 与 3 层套娃防炸弹预算）仅在 `dmc-plugins-content` 内实现并消费，移至 `crates/dmc-plugins-content/src/inspector.rs` 私有定义；
   * `dmc-kernel` 仅保留真正跨包共享的 **3 个单实例 Service + 3 个多实现 Extension**，大幅削减全工程 DTO 耦合！

| 层级 / 类别 | 名称 | 归属 / 提供方（所属 Crate） | 主要消费方 | 核心错误码映射（`dmc_protocol::DmcError`） |
| :--- | :--- | :--- | :--- | :--- |
| **L0 固定地基** | `InstanceCoordinator` | `CoreServices.instances` (`dmc-kernel` 不可卸载) | 全部业务 Crate、`dmc-daemon` | `INSTANCE_BUSY`, `INSTANCE_RECOVERING`, `RECOVERY_FAILED`, `ROLLBACK_MISSING_FILES`, `SANDBOX_VIOLATION`, `CLONE_BASE_CONFLICT`, `DAEMON_BUSY_GAME_RUNNING` |
| **L1 单实例** | `NetClientService` | `core.net` (`infra`, Resident) | `download.core`, `auth.*`, `content.*`, `harness` | `NETWORK_ERROR`, `CANCELLED` |
| **L1 单实例** | `DownloadService` | `download.core` (`infra`, Resident) | `mc.installer`, `loader.*`, `java.installer`, `mod.manager` | `PAUSED_NO_MIRROR`, `CANCELLED`, `HASH_MISMATCH`, `DISK_FULL` |
| **L1 单实例** | `SnapshotTrashService` | `core.snapshot` (`infra`, Resident) | `instance.core`, `mod.manager`, `workspace`, `harness` | `ROLLBACK_MISSING_FILES`, `INSTANCE_RECOVERING`, `RECOVERY_FAILED`, `SANDBOX_VIOLATION` |
| **L1 扩展点** | `DownloadMirror` | `download.mirror.mojang` / `bmclapi` (`infra`, HotSwappable) | `download.core` | `NETWORK_ERROR`, `CANCELLED` |
| **L1 扩展点** | `AuthProvider` | `auth.offline` / `microsoft` / `yggdrasil` (`infra`, Resident) | `auth.core`, `mc.launch` | `AUTH_FAILED`, `CANCELLED` |
| **L1 扩展点** | `ModSourceProvider` | `content.modrinth` / Phase 2 `curseforge` (`content`, HotSwappable) | `content.hub`, `mod.manager` | `NETWORK_ERROR`, `CF_DISTRIBUTION_BLOCKED` |
| *(领域内私有)* | `LoaderInstaller` | `crates/dmc-plugins-mc/src/loader.rs`（移出 `dmc-kernel`） | 仅 `mc.installer` (`mc`) | `NETWORK_ERROR`, `PAUSED_NO_MIRROR`, `DEP_CONFLICT` |
| *(领域内私有)* | `JarMetaParser` | `crates/dmc-plugins-content/src/inspector.rs`（移出 `dmc-kernel`） | 仅 `jar.inspector` (`content`) | `INVALID_JAR_META`（交由体检器归类三分） |

> **统一错误与 DTO 归属契约**：
> * **统一错误类型**：L0 协调器与全部 6 个跨包 Trait 的失败返回一律使用 **`dmc_protocol::DmcError`**（含 `code: ErrorCode`、`message`、`retryable`、`hint`、`details`，与 [PROTOCOL.md](./PROTOCOL.md) §4.2 全量错误码逐项对齐），严禁透传原始裸字符串或未脱敏凭据；全局脱敏占位符一律统一为 **`<REDACTED:...>`**（如 `<REDACTED:secret>`、`<REDACTED:token>`）。
> * **跨包 DTO 归属边界**：
>   * **`dmc_protocol`**：跨进程 IPC 协议共享结构体与枚举（`DmcError`、`ErrorCode`、`InstanceConfig`、`InstanceConfigPatch`、`LoaderKind`、`EventEnvelope`、`UiSlotRegistration`、`CapabilitiesSnapshot`），均实现 `Serialize + Deserialize + Send + Sync + 'static`；
>   * **`dmc_kernel::types`**：进程内跨包 Trait 与 L0 `InstanceCoordinator` 共享 DTO 及不可伪造能力令牌（含 `InstanceWriteGuard`、`FileMutationPlan`、`ActiveRunRecord`、`RedactedSecret`、`TargetScope`、`HashAlgo`、`BoxByteStream` 及下文全部 DTO），所有值类型均强制满足 **`Send + Sync + 'static`**（流对象 `BoxByteStream` 满足 `Send + 'static`）。

#### A. 跨包共享 DTO 与不可伪造写锁令牌（`crates/dmc-kernel/src/types.rs`）

```rust
// crates/dmc-kernel/src/types.rs
// 约定：本模块全部值 DTO 强制满足 `Send + Sync + 'static`（Wave 0 单测通过 static_assertions 断言）。
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use bytes::Bytes;
use dmc_protocol::{DmcError, InstanceConfig, LoaderKind};
use futures_core::Stream;
use tokio::sync::OwnedMutexGuard;

// ── 通用作用域、哈希、脱敏包装与不可伪造写锁令牌 ────────────────────────────────

/// 操作目标范围：区分正式实例与隔离测试副本（副本绝对不含 saves/，INV-06）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetScope {
    FormalInstance { instance_id: String },
    Clone { clone_id: String, base_instance_id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgo { Sha1, Sha256 }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedHash {
    pub algo: HashAlgo,
    pub hex: String,
}

/// 敏感凭据/令牌内存包装器：Debug/Display 永远输出 `<REDACTED:secret>`，杜绝日志误打印（INV-05）
#[derive(Clone)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(raw: impl Into<String>) -> Self { Self(raw.into()) }
    pub fn expose_secret(&self) -> &str { &self.0 }
}
impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("<REDACTED:secret>") }
}
impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("<REDACTED:secret>") }
}

/// 正式实例独占写锁能力令牌（不可伪造！P1-1）：
/// - 构造器严格 `pub(crate)` 私有（不提供任何公开构造器），全进程仅 L0 `InstanceCoordinator`
///   能在校验健康态与持久化 `active_runs` 运行占用后签发，外部 Crate 编译期无法伪造或传错 `instance_id`。
pub struct InstanceWriteGuard {
    instance_id: String,
    _permit: OwnedMutexGuard<()>,
}

impl InstanceWriteGuard {
    pub(crate) fn new(instance_id: String, permit: OwnedMutexGuard<()>) -> Self {
        Self { instance_id, _permit: permit }
    }
    pub fn instance_id(&self) -> &str { &self.instance_id }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceHealthState {
    Ready,
    /// WAL 崩溃恢复期间锁死启动与写入，返回 `INSTANCE_RECOVERING`
    Recovering,
    /// 持久化故障态：当 `tx_plan.json`/回收区 blob/快照物理损坏或遇到磁盘未知内容保全现场时落盘并回报 `RECOVERY_FAILED`
    RecoveryFailed { tx_id: String, reason: String },
}

// ── 0. L0 InstanceCoordinator 统一文件事务与持久化运行占用 DTOs（P0-2 / P0-3）──

/// 全渠道正式实例文件事务分类（与 SQLite `instance_transactions.kind` 一一对应）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    ApplyClone,
    SnapshotRollback,
    BatchModMutation,
    SingleFileEdit,
}

/// 单条声明式文件变更项（提交给 L0 统一执行，旧文件先核验哈希并原子进回收区，绝不原地覆写 .jar）
#[derive(Debug, Clone)]
pub enum FileMutationOp {
    /// 新增文件：目标相对路径当前不得存在未知文件；`staged_source` 为已落盘待移入的新文件
    Add {
        rel_path: String,
        staged_source: PathBuf,
        new_sha256: String,
        set_readonly_after_apply: bool,
    },
    /// 替换旧文件：先核验原文件哈希吻合 `expected_old_sha256` 再移入回收区并原子替换
    Replace {
        rel_path: String,
        staged_source: PathBuf,
        expected_old_sha256: String,
        new_sha256: String,
        old_has_remote_source: bool,
        set_readonly_after_apply: bool,
    },
    /// 删除旧文件：先核验原文件哈希吻合 `expected_old_sha256` 再同盘原子移入回收区
    Delete {
        rel_path: String,
        expected_old_sha256: String,
        old_has_remote_source: bool,
    },
}

/// L0 WAL 事务私有执行令牌（不可伪造！P0-2）：
/// 仅由 L0 `InstanceCoordinator` 在激活的防断电 WAL 事务临界区内构造并传递，
/// 彻底封死业务插件持 `&InstanceWriteGuard` 绕过 WAL 直接调用底层回收区移动/还原正式文件的旁路。
pub struct WalTxContext {
    tx_id: String,
    instance_id: String,
}

impl WalTxContext {
    pub(crate) fn new(tx_id: String, instance_id: String) -> Self {
        Self { tx_id, instance_id }
    }
    pub fn tx_id(&self) -> &str { &self.tx_id }
    pub fn instance_id(&self) -> &str { &self.instance_id }
}

/// 全渠道统一文件变更计划（所有业务模块修改正式实例文件的唯一合法提交载体，P0-2）
#[derive(Debug, Clone)]
pub struct FileMutationPlan {
    pub instance_id: String,
    pub kind: MutationKind,
    pub idempotency_key: Option<String>,
    pub pre_snapshot_id: Option<String>,
    /// 若为副本合并，关联 `clone_id`（事务完成后无论是 DONE 还是回退/故障均立即焚毁，守住 INV-06）
    pub clone_id: Option<String>,
    /// 可选乐观修订号断言（如一键撤回时必须在锁内复核 `current_rev == expected_rev`，守住 P0-1）
    pub expected_rev: Option<i64>,
    /// 可选待覆写可变文件指纹复核表 `rel_path -> Option<sha256>`（与 `HARNESS_SPEC.md` 100% 同构，守住 P0-1）：
    /// - `None`：要求该路径在磁盘上必须仍不存在（防止玩家新建的同名文件被静默覆盖）；
    /// - `Some(sha256)`：要求该路径必须存在且当前 SHA-256 与预期完全吻合。
    pub expected_target_fingerprints: BTreeMap<String, Option<String>>,
    pub ops: Vec<FileMutationOp>,
}

#[derive(Debug, Clone)]
pub struct FileMutationReceipt {
    pub tx_id: String,
    pub instance_id: String,
    pub previous_rev: i64,
    pub after_mutation_rev: i64,
    pub applied_ops: usize,
    pub content_fingerprint: String,
}

#[derive(Debug, Clone)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub root_dir: PathBuf,
    pub config: InstanceConfig,
    /// 单调递增变更版本号（与 SQLite INTEGER 及 HARNESS_SPEC.md i64 一致，值恒 >= 0，守住 INV-08）
    pub mutation_rev: i64,
    pub content_fingerprint: String,
    pub health: InstanceHealthState,
}

/// 持久化运行占用状态（对应 SQLite 第 11 张表 `active_runs`，守住 P0-3）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveRunState {
    Starting,
    Running,
    Exited,
}

#[derive(Debug, Clone)]
pub struct ActiveRunRecord {
    pub run_id: String,
    pub instance_id: String,
    pub is_clone: bool,
    pub clone_id: Option<String>,
    pub state: ActiveRunState,
    pub pid: Option<u32>,
    /// OS 进程创建时间戳（纳秒，防 PID 复用误判）
    pub proc_start_time_ns: Option<i64>,
    pub log_file_path: PathBuf,
    pub started_at_unix_ms: i64,
}

// ── 1. NetClientService DTOs ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod { Get, Post, Put, Head }

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct HttpBytesResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// 跨包流式字节响应（显式约束 `Send + 'static` 以便在 tokio 任务间安全传递）
pub type BoxByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, DmcError>> + Send + 'static>>;

#[derive(Debug, Clone)]
pub struct SanitizedProxyConfig {
    pub enabled: bool,
    pub scheme: String, // "http" | "socks5" | "system" | "direct"
    pub host: Option<String>,
    pub port: Option<u16>,
    pub doh_enabled: bool,
    /// 仅标记是否配了代理账密，绝不暴露明文密码（日志脱敏统一为 `<REDACTED:proxy_auth>`）
    pub has_credentials: bool,
}

// ── 2. DownloadService & DownloadMirror DTOs ─────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadAssetKind {
    Manifest, ClientJar, Library, Asset, Runtime, Mod, LoaderMeta, Tool,
}

#[derive(Debug, Clone)]
pub struct DownloadItem {
    pub logical_url: String,
    pub asset_kind: DownloadAssetKind,
    pub dest_path: PathBuf,
    pub expected_hash: Option<ExpectedHash>,
    pub expected_size: Option<u64>,
    pub allow_mirrors: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadBatchRequest {
    pub task_id: String,
    pub label: String,
    pub items: Vec<DownloadItem>,
    pub concurrency: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct DownloadBatchReport {
    pub task_id: String,
    pub completed_files: usize,
    pub total_bytes: u64,
    pub elapsed_ms: u64,
    pub fallback_count: usize,
}

#[derive(Debug, Clone)]
pub struct MirrorUrlRequest {
    pub original_url: String,
    pub asset_kind: DownloadAssetKind,
}

#[derive(Debug, Clone)]
pub struct RewrittenUrl {
    pub url: String,
    pub extra_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct MirrorLatency {
    pub mirror_id: &'static str,
    pub rtt_ms: u64,
    pub healthy: bool,
}

// ── 3. SnapshotTrashService DTOs ─────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct CreateSnapshotRequest {
    pub instance_id: String,
    pub reason: String,
    pub trigger_source: String, // "gui" | "cli" | "harness" | "wal_pre"
}

#[derive(Debug, Clone)]
pub struct SnapshotSummary {
    pub snapshot_id: String,
    pub instance_id: String,
    pub created_at: String,
    pub mod_count: usize,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct TrashMoveRequest {
    pub source_path: PathBuf,
    pub original_instance_id: String,
    pub original_rel_path: String,
    pub sha256: String,
    pub has_remote_source: bool,
}

#[derive(Debug, Clone)]
pub struct TrashEntryRef {
    pub entry_id: String,
    pub blob_filename: String, // "<sha256>_<ulid>.bin"
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct MissingRollbackFile {
    pub rel_path: String,
    pub sha256: String,
    pub display_name: String,
}

#[derive(Debug, Clone)]
pub struct RollbackPreflightReport {
    pub snapshot_id: String,
    pub from_trash_count: usize,
    pub from_remote_count: usize,
    pub missing_irreplaceable: Vec<MissingRollbackFile>,
    pub can_restore_complete: bool,
}

#[derive(Debug, Clone)]
pub struct RollbackRequest {
    pub instance_id: String,
    pub snapshot_id: String,
    pub allow_skip_missing: bool,
    pub idempotency_key: Option<String>,
    /// 可选：从一键撤回入口发起时传入期望修订号与待覆写文件指纹（`None` 要求路径仍不存在，`Some(sha256)` 要求哈希吻合），由 L0 在写锁内复核（P0-1）
    pub expected_rev: Option<i64>,
    pub expected_target_fingerprints: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone)]
pub struct RollbackResult {
    pub tx_id: String,
    pub snapshot_id: String,
    pub restored_files: usize,
    pub skipped_missing: Vec<String>,
    pub after_mutation_rev: i64,
}

#[derive(Debug, Clone)]
pub struct TrashGcReport {
    pub evicted_entries: usize,
    pub freed_bytes: u64,
    pub remaining_bytes: u64,
    pub preserved_local_only: usize,
}

// ── 4. AuthProvider & ModSourceProvider DTOs ─────────────────────────────────
// 注：LoaderInstaller DTO 已私有化至 `crates/dmc-plugins-mc/src/loader.rs`；
//     JarMetaParser DTO 已私有化至 `crates/dmc-plugins-content/src/inspector.rs`。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind { Offline, Microsoft, Yggdrasil }

#[derive(Debug, Clone)]
pub struct AccountRecord {
    pub id: String,
    pub kind: AuthKind,
    pub username: String,
    pub uuid: String,
    pub yggdrasil_api_url: Option<String>,
    pub cred_key: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone)]
pub enum AuthLoginFlow {
    Completed { account: AccountRecord },
    PendingBrowser { auth_url: String, state_id: String },
    PendingDeviceCode {
        user_code: String,
        verification_uri: String,
        expires_in_sec: u64,
        poll_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct RefreshedAccountSummary {
    pub account_id: String,
    pub username: String,
    pub uuid: String,
    pub refreshed_at: String,
}

#[derive(Debug, Clone)]
pub struct LaunchAuthPayload {
    pub username: String,
    pub uuid: String,
    pub access_token: RedactedSecret,
    pub user_type: String,
    pub extra_jvm_args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind { Mod, ResourcePack, ShaderPack, Modpack }

#[derive(Debug, Clone)]
pub struct ContentSearchQuery {
    pub query: String,
    pub kind: ContentKind,
    pub mc_version: Option<String>,
    pub loader: Option<LoaderKind>,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone)]
pub struct ContentProjectHit {
    pub source_id: String,
    pub project_id: String,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub downloads: u64,
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContentSearchPage {
    pub hits: Vec<ContentProjectHit>,
    pub total_hits: u64,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone)]
pub struct ContentProjectDetail {
    pub hit: ContentProjectHit,
    pub description_md: String,
    pub license: Option<String>,
    pub source_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VersionResolveQuery {
    pub project_id: String,
    pub mc_version: String,
    pub loader: LoaderKind,
}

#[derive(Debug, Clone)]
pub struct ContentVersionFile {
    pub source_id: String,
    pub project_id: String,
    pub version_id: String,
    pub version_number: String,
    pub filename: String,
    pub download_url: Option<String>,
    pub hashes: BTreeMap<String, String>,
    pub size_bytes: u64,
    pub required_dep_project_ids: Vec<String>,
}
```

#### B. L0 固定地基总管家：`InstanceCoordinator`（`crates/dmc-kernel/src/coordinator.rs`，不可热卸载）

```rust
// crates/dmc-kernel/src/coordinator.rs
// 挂在 L0 CoreServices.instances，由 dmc-kernel 唯一持有，全运行期永不热卸载。
// 统一收口：1) 不可伪造写锁令牌签发；2) 持久化运行占用 active_runs；3) 全渠道统一 WAL 文件事务执行与崩溃恢复。
use std::path::PathBuf;
use dmc_protocol::{DmcError, InstanceConfigPatch};
use tokio_util::sync::CancellationToken;
use crate::types::{
    ActiveRunRecord, FileMutationPlan, FileMutationReceipt, InstanceHealthState, InstanceRecord,
    InstanceWriteGuard, TargetScope,
};

pub struct InstanceCoordinator { /* 内部持有 FsPaths、SqlitePool、每实例 AsyncMutex 表与恢复状态表 */ }

impl InstanceCoordinator {
    // ── 1. 实例只读真值与目标路径解析 ──
    pub async fn get_instance(&self, instance_id: &str) -> Result<InstanceRecord, DmcError> { todo!() }
    pub async fn resolve_target_root(&self, target: &TargetScope) -> Result<PathBuf, DmcError> { todo!() }
    pub async fn get_mutation_rev(&self, instance_id: &str) -> Result<i64, DmcError> { todo!() }
    pub async fn get_health_state(&self, instance_id: &str) -> Result<InstanceHealthState, DmcError> { todo!() }

    // ── 2. 唯一合法的不可伪造写锁令牌签发入口（P1-1 & P0-3） ──
    /// 获取目标正式实例独占异步写锁并构造 `InstanceWriteGuard`（私有构造 `InstanceWriteGuard::new` 唯一调用点）：
    /// - 处于恢复期：返回 `INSTANCE_RECOVERING`；
    /// - 处于持久恢复故障态：返回 `RECOVERY_FAILED`；
    /// - SQLite `active_runs` 显示该正式实例存在任何活跃或重启后身份不明的进程：**一律无条件返回 `INSTANCE_BUSY`**
    ///   （不提供旁路开关；CLI `--force` 多开游戏只走独立的 `register_run_starting` 启动登记，绝不需要正式文件写锁）。
    pub async fn acquire_write_lock(
        &self,
        instance_id: &str,
        cancel: CancellationToken,
    ) -> Result<InstanceWriteGuard, DmcError> { todo!() }

    // ── 3. 全渠道统一防断电文件事务执行器（P0-2） ──
    /// 执行 `apply_clone` / `snapshot_rollback` / `batch_mod_mutation` / `single_file_edit` 四类正式实例变更：
    /// 1. 只读预检（不留脏账本）：核验 `guard.instance_id() == plan.instance_id`、`expected_rev`、`expected_target_fingerprints`
    ///    （`None` 须不存在，`Some(sha)` 须吻合，P0-1）及**目标分区剩余磁盘空间预检**（空间不足直接返回 `DISK_FULL`）；
    /// 2. `PREPARING`（先登记后落盘，对齐 `STORAGE_SCHEMA.md` §4.3）：空间预检通过后**先插入 SQLite `instance_transactions(state = 'PREPARING')` 行**，
    ///    再核对旧文件哈希、落盘并 `fsync` 全部暂存文件与 `tx_plan.json`（彻底杜绝暂存期崩溃留下账本查不到的孤立目录）；
    /// 3. `APPLYING`：写 SQLite `APPLYING`（`synchronous = FULL`）→ 句柄锚定防 TOCTOU，在私有 `WalTxContext` 临界区内将旧文件同盘原子移入回收区并落盘新文件 + 父目录 `fsync`/`ReplaceFileW`；
    /// 4. `DONE`：同一 SQLite 事务内原子提交 `DONE`、`command_executions`（含在删除 `tx_plan.json` 前持久化写入 `target_fingerprints_json`）、
    ///    `instances.mutation_rev += 1` 与新 `content_fingerprint`；若带 `clone_id` 则立即焚毁测试副本（INV-06）。
    pub async fn execute_mutation_plan(
        &self,
        guard: &InstanceWriteGuard,
        plan: FileMutationPlan,
        cancel: CancellationToken,
    ) -> Result<FileMutationReceipt, DmcError> { todo!() }

    /// 便捷封装：将 `instance.toml` 局部修补编译为 `MutationKind::SingleFileEdit` 的 `FileMutationPlan`
    /// 并经由 `execute_mutation_plan` 统一落盘与递增 `mutation_rev`。
    pub async fn update_config(
        &self,
        guard: &InstanceWriteGuard,
        patch: InstanceConfigPatch,
        idempotency_key: Option<String>,
        cancel: CancellationToken,
    ) -> Result<FileMutationReceipt, DmcError> { todo!() }

    /// 塔台启动崩溃恢复（P0-2，与 `STORAGE_SCHEMA.md` §4.3 逐字对齐）：
    /// - Phase 0 只读预检：先核验 `tx_plan.json` 与前置快照存在且完整，再逐条检查目标磁盘当前哈希：
    ///   **对磁盘当前哈希 != `old_hash`（确实已被改动、需要还原）的条目，核验 `trash_blob` 或 `pre_snapshot` 备份中存在与 `old_hash` 吻合的恢复源即算通过**
    ///   （若刚切 `APPLYING` 尚未移动首个旧文件就崩溃，原文件仍在位且匹配 `old_hash`，绝不误报缺备份）；
    ///   若任一需还原条目无有效恢复源或磁盘内容为 `unknown_hash`，立即零改动保全现场并落盘 `RECOVERY_FAILED`；
    /// - 逐文件三分恢复：`matches_old_hash`（已在位跳过）/ `matches_new_hash`（安全清理或从 `trash_blob`/`pre_snapshot` 还原）/ `unknown_hash`（严禁覆盖删除，保全现场转 `RECOVERY_FAILED`）。
    pub async fn recover_pending_transactions_on_startup(&self) -> Result<(), DmcError> { todo!() }

    // ── 4. 持久化运行占用协调（SQLite 第 11 张表 `active_runs`，守住 P0-3） ──
    /// `mc.launch` 在 spawn JVM 前调用：先落盘 `state = 'STARTING'` 锁住正式实例写入，消除启动竞态窗口。
    pub async fn register_run_starting(
        &self,
        run_id: &str,
        target: &TargetScope,
        log_file_path: PathBuf,
    ) -> Result<ActiveRunRecord, DmcError> { todo!() }

    /// JVM 拉起成功后立刻回填 OS `pid` 与进程启动时间戳 `proc_start_time_ns`（防 PID 复用）并切为 `RUNNING`。
    pub async fn mark_run_running(
        &self,
        run_id: &str,
        pid: u32,
        proc_start_time_ns: i64,
    ) -> Result<(), DmcError> { todo!() }

    /// 游戏退出后更新为 `EXITED` 并释放对应实例的运行占用。
    pub async fn mark_run_exited(&self, run_id: &str, exit_code: i32) -> Result<(), DmcError> { todo!() }

    pub fn get_run(&self, run_id: &str) -> Option<ActiveRunRecord> { todo!() }
    pub fn list_active_runs(&self, instance_id: &str) -> Vec<ActiveRunRecord> { todo!() }
    pub fn has_active_run(&self, instance_id: &str) -> bool { todo!() }
    /// 返回全局活跃游戏数（塔台 30s 空闲退场与 `DAEMON_BUSY_GAME_RUNNING` 守门依据）
    pub fn active_run_count(&self) -> usize { todo!() }

    /// 塔台启动对账：逐条核验 `active_runs` 中非 `EXITED` 行的 OS 进程存活与启动时间戳；
    /// 确认仍存活或身份无法核清的条目继续维持阻塞态，严禁把空内存表误当空闲而覆写正在玩的实例！
    pub async fn reconcile_active_runs_on_startup(&self) -> Result<(), DmcError> { todo!() }
}
```

#### C. 精简后的 3 个跨包单实例 Service Trait（`crates/dmc-kernel/src/services.rs`）

```rust
// crates/dmc-kernel/src/services.rs
use std::path::{Path, PathBuf};
use async_trait::async_trait;
use dmc_protocol::DmcError;
use tokio_util::sync::CancellationToken;
use crate::types::{
    BoxByteStream, CreateSnapshotRequest, DownloadBatchReport, DownloadBatchRequest,
    DownloadItem, FileMutationPlan, HttpBytesResponse, HttpRequest, InstanceWriteGuard,
    RollbackPreflightReport, RollbackRequest, RollbackResult, SanitizedProxyConfig,
    SnapshotSummary, TrashEntryRef, TrashGcReport, TrashMoveRequest, WalTxContext,
};

// ── 1. NetClientService (由 core.net 提供, Resident) ─────────────────────────
/// 统一 HTTP/HTTPS 出口：自动应用代理、限速、可选 DoH 与合规 User-Agent，
/// 内部按需从 L0 SecurityGateway 读取加密代理账密，错误日志自动脱敏为 `<REDACTED:...>`（INV-05）。
#[async_trait]
pub trait NetClientService: Send + Sync + 'static {
    async fn get_bytes(
        &self,
        req: HttpRequest,
        cancel: CancellationToken,
    ) -> Result<HttpBytesResponse, DmcError>;

    async fn get_json(
        &self,
        req: HttpRequest,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, DmcError>;

    /// 流式响应：供 download.core 大文件分片下载与 dmc-harness SSE 流式对话复用
    async fn send_stream(
        &self,
        req: HttpRequest,
        cancel: CancellationToken,
    ) -> Result<BoxByteStream, DmcError>;

    fn effective_user_agent(&self) -> String;
    /// 返回已脱敏的代理配置快照（绝不含明文密码）
    fn proxy_snapshot(&self) -> SanitizedProxyConfig;
}

// ── 2. DownloadService (由 download.core 提供, Resident) ─────────────────────
/// 多源并发下载总控：100ms 聚合广播 task.progress_batch，强校验哈希，
/// 404/5xx/哈希错秒回退官方源，热关单镜像自动换源，0 源时暂停为 PAUSED_NO_MIRROR（INV-12）。
#[async_trait]
pub trait DownloadService: Send + Sync + 'static {
    async fn download_batch(
        &self,
        batch: DownloadBatchRequest,
        cancel: CancellationToken,
    ) -> Result<DownloadBatchReport, DmcError>;

    async fn download_single(
        &self,
        item: DownloadItem,
        cancel: CancellationToken,
    ) -> Result<PathBuf, DmcError>;

    /// 玩家重开任一下载源后，恢复处于 `PAUSED_NO_MIRROR` 的断点续传任务
    async fn resume_paused_task(
        &self,
        task_id: &str,
        cancel: CancellationToken,
    ) -> Result<DownloadBatchReport, DmcError>;

    fn active_mirror_count(&self) -> usize;
}

// ── 3. SnapshotTrashService (由 core.snapshot 提供, Resident) ────────────────
/// 轻快照 + 本地回收区管理（P0-2 彻底封死绕过 WAL 直写旁路）：
/// - 对普通业务插件**只开放只读、规划、GC 与经 L0 WAL 委托的回滚入口**（`create_snapshot` / `preflight_rollback` /
///   `build_rollback_plan` / `execute_rollback` / `run_trash_gc`）；
/// - 底层直接动正式实例/回收区文件的 `move_to_trash_in_wal` 与 `restore_from_trash_in_wal`
///   强制要求出示仅由 L0 `InstanceCoordinator` 在 WAL 事务临界区内构造的私有 `&WalTxContext` 令牌，
///   编译期彻底封死任何业务插件持 `&InstanceWriteGuard` 绕过 WAL 直接挪动正式文件的漏洞！
#[async_trait]
pub trait SnapshotTrashService: Send + Sync + 'static {
    /// 拍摄只读轻快照（manifest.json + configs.tar.zst），不改动正式实例工作区
    async fn create_snapshot(
        &self,
        req: CreateSnapshotRequest,
        cancel: CancellationToken,
    ) -> Result<SnapshotSummary, DmcError>;

    /// 回滚前完整性预检（只读不改文件）：列明可回收区还原、需联网重下、及绝版缺失文件清单
    async fn preflight_rollback(
        &self,
        instance_id: &str,
        snapshot_id: &str,
    ) -> Result<RollbackPreflightReport, DmcError>;

    /// 仅构建经完整预检的回滚 `FileMutationPlan`（若缺绝版文件且 `allow_skip_missing == false` 立即返回 `ROLLBACK_MISSING_FILES`），不直接动盘
    async fn build_rollback_plan(
        &self,
        guard: &InstanceWriteGuard,
        req: &RollbackRequest,
        cancel: CancellationToken,
    ) -> Result<FileMutationPlan, DmcError>;

    /// 便捷入口：调用 `build_rollback_plan` 并全权委托 L0 `CoreServices.instances.execute_mutation_plan(guard, plan, cancel)` 统一走防断电 WAL 事务落盘
    async fn execute_rollback(
        &self,
        guard: &InstanceWriteGuard,
        req: RollbackRequest,
        cancel: CancellationToken,
    ) -> Result<RollbackResult, DmcError>;

    /// 按 2GB / 14天上限清理回收区：严格优先淘汰 `has_remote_source = 1` 条目，
    /// 并永久豁免一切被 `instance_transactions.state IN ('PREPARING', 'APPLYING', 'RECOVERY_FAILED')` 引用的 `trash_blob`！
    async fn run_trash_gc(&self) -> Result<TrashGcReport, DmcError>;

    // ── 以下两项为 WAL 内部原语：仅限 L0 `InstanceCoordinator` 持私有 `&WalTxContext` 在事务内调用 ──
    /// 同盘原子 rename 移入 `<DataRoot>/trash/blobs/`（业务插件无法构造 `&WalTxContext`，严禁绕过 WAL 直调）
    async fn move_to_trash_in_wal(
        &self,
        wal_ctx: &WalTxContext,
        req: TrashMoveRequest,
    ) -> Result<TrashEntryRef, DmcError>;

    /// 断网优先从本地回收区按 sha256 还原文件（仅限 L0 WAL 事务或崩溃恢复持 `&WalTxContext` 调用）
    async fn restore_from_trash_in_wal(
        &self,
        wal_ctx: &WalTxContext,
        sha256: &str,
        dest_path: &Path,
    ) -> Result<bool, DmcError>;
}
```

#### D. 精简后的 3 个跨包多实现 Extension Trait（`crates/dmc-kernel/src/extensions.rs`）

> **领域内私有扩展归属说明（P1-1）**：`LoaderInstaller`（由 `loader.fabric/neoforge/forge/quilt` 实现，仅 `mc.installer` 消费）固定在 **`crates/dmc-plugins-mc/src/loader.rs`** 内部定义；`JarMetaParser`（由 `jar.meta.fabric/quilt/neoforge/forge` 实现，仅 `jar.inspector` 消费，含 64 MiB / 4,096 条目防解压炸弹预算）固定在 **`crates/dmc-plugins-content/src/inspector.rs`** 内部定义，均不再进入 `dmc-kernel`。

```rust
// crates/dmc-kernel/src/extensions.rs
use std::collections::BTreeMap;
use async_trait::async_trait;
use dmc_protocol::DmcError;
use tokio_util::sync::CancellationToken;
use crate::types::{
    AccountRecord, AuthKind, AuthLoginFlow, ContentProjectDetail, ContentSearchPage,
    ContentSearchQuery, ContentVersionFile, HashAlgo, LaunchAuthPayload, MirrorLatency,
    MirrorUrlRequest, RefreshedAccountSummary, RewrittenUrl, VersionResolveQuery,
};

// ── 1. DownloadMirror (由 download.mirror.mojang / bmclapi 实现, HotSwappable)
/// 下载镜像路由扩展：把官方逻辑 URL 改写为对应镜像地址，并声明礼貌并发上限。
#[async_trait]
pub trait DownloadMirror: Send + Sync + 'static {
    fn id(&self) -> &'static str;
    /// 是否为官方权威源（镜像 404/5xx/哈希不匹配时，download.core 优先回退至 is_official() == true 的源）
    fn is_official(&self) -> bool;
    /// 该源允许的最大并发连接数（如遵守 BMCLAPI 公益站礼貌限流）
    fn max_concurrency(&self) -> usize;
    /// 返回 None 表示本镜像不覆盖此资源类型或域名，调度器自动跳过选下一顺位
    fn rewrite_url(&self, req: &MirrorUrlRequest) -> Option<RewrittenUrl>;
    async fn health_probe(&self, cancel: CancellationToken) -> Result<MirrorLatency, DmcError>;
}

// ── 2. AuthProvider (由 auth.offline / auth.microsoft / auth.yggdrasil 实现) ──
/// 登录认证扩展：所有产出令牌必须立即交由 L0 SecurityGateway 存入 credentials.enc 并入脱敏词典（INV-05）。
#[async_trait]
pub trait AuthProvider: Send + Sync + 'static {
    fn kind(&self) -> AuthKind;

    /// 发起登录流（离线秒建、微软 Auth Code 本地回调 / Device Code 双模式、外置皮肤站 URL 识别）
    async fn begin_login(
        &self,
        params: serde_json::Value,
        cancel: CancellationToken,
    ) -> Result<AuthLoginFlow, DmcError>;

    /// 刷新已保存账号的令牌（启动前按需静默续期）
    async fn refresh_account(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> Result<RefreshedAccountSummary, DmcError>;

    /// 生成启动游戏所需的账号参数（外置登录自动附带 authlib-injector 的 `-javaagent` 参数；
    /// `access_token` 使用 `RedactedSecret` 包装，Debug/Display 永不打印明文，仅输出 `<REDACTED:secret>`）
    async fn prepare_launch_auth(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> Result<LaunchAuthPayload, DmcError>;
}

// ── 3. ModSourceProvider (由 content.modrinth / Phase 2 content.curseforge 实现, HotSwappable)
/// 资源市场源扩展：搜索、看详情、按 (mc_version, loader) 解析精确文件，以及按文件哈希批量查更新。
#[async_trait]
pub trait ModSourceProvider: Send + Sync + 'static {
    fn source_id(&self) -> &'static str;

    async fn search(
        &self,
        query: ContentSearchQuery,
        cancel: CancellationToken,
    ) -> Result<ContentSearchPage, DmcError>;

    async fn get_project(
        &self,
        project_id: &str,
        cancel: CancellationToken,
    ) -> Result<ContentProjectDetail, DmcError>;

    async fn list_versions(
        &self,
        req: VersionResolveQuery,
        cancel: CancellationToken,
    ) -> Result<Vec<ContentVersionFile>, DmcError>;

    /// 支撑 0 AI 批量更新 Mod 与回收区 `has_remote_source` 校验；
    /// 强制返回 `BTreeMap` 保持键顺序确定性（守住 INV-09）；
    /// CurseForge 禁直链条目返回 `ErrorCode::CF_DISTRIBUTION_BLOCKED`。
    async fn lookup_by_hashes(
        &self,
        hashes: &[String],
        algo: HashAlgo,
        cancel: CancellationToken,
    ) -> Result<BTreeMap<String, ContentVersionFile>, DmcError>;
}
```

---

### 8.3 `CommandMeta` 声明式元数据与 `BTreeMap` 确定性注册表（守住 INV-04、INV-09 & INV-10）

**大白话先懂**：每个指令往塔台注册时，除了交干活函数，还必须交一张结构化的 **「指令身份证（`CommandMetaSpec` → 由内核自动注入所属插件 ID 生成 `CommandMeta`）」**。这张身份证同时替三套系统干活，绝不各写一套：
1. **给 AI 大脑（`dmc-harness`）看（读写屏障 + 严格幂等）**：
   * 只把标了 `AgentExposure::CoreTool` 的 ~15–20 个高内聚原语塞进默认工具包；
   * 副作用精确三分：
     * **`ReadOnly`**：只读查询，同一目标上允许 AI 单轮 `tokio` 并发，不打快照、不写幂等表；
     * **`Mutating`**：持久化写操作（如 `mod.install`、`instance.apply_clone`、`workspace.edit_file`、`saves.delete`），内核注册期**强断言 `supports_idempotency == true`**（守住 INV-10，绝不允许漏配），改正式实例前自动打前置快照并递增 `mutation_rev`；
     * **`TransientControl`**：瞬态运行期控制信号（如 `mc.stop`、`harness.cancel`、`ui.set_theme`），不修改实例文件、不打快照也不走 `command_executions` 幂等重放（`supports_idempotency == false`）；
   * 每条指令还必须声明 **`target_key_extractor`**，把本次参数映射成标准目标键 **`"instance:<id>"` / `"clone:<id>"` / `"global"`**——Harness 依据该键实施 **同目标读写屏障**：同一 `target_key` 上连续 `ReadOnly` 可并发，但**严禁同批次把只读与写/控操作交错并发**（按出现顺序分波次屏障串行），不同 `target_key` 之间可安全并行。
2. **给 L0 安全裁判（`SecurityGateway`）看（守住 INV-04，统一越沙盒口径）**：
   * **绝不允许凭命令名静态写死“安全/危险”！** 每条指令必须声明 `risk_extractor`，从本次调用真实 JSON 参数提取目标路径与高危特征交给 L0 动态判 1/2/3 级；
   * **越沙盒口径全项目唯一统一**：
     * **实例内命令**（`workspace.*`、`mod.*`、`instance.*`、`saves.*` 等）：路径一律过 L0 `FsPaths::resolve_in_sandbox`，任何试图逃出目标实例/副本沙盒的路径**直接硬拒 `SANDBOX_VIOLATION`**（绝不升级成 L3 弹窗放行！）；命中正式 `saves/`（大小写不敏感）则强制进入 **Level 3**；
     * **专用宿主机系统路径命令**（如切换 `DataRoot`、从宿主机外部目录导入整合包）：显式标记 `RiskFlags::host_filesystem_operation = true`，走独立宿主机路径校验并强制触发 **Level 3** 真 GUI 60 秒审批。
3. **前缀字节 100% 确定性（守住 INV-09，支撑缓存命中率观测）**：
   * Rust 的 `HashMap` 遍历顺序随机，一旦转成 JSON 会直接击碎服务端前缀缓存。`CommandRegistry` 内部**严禁使用 `HashMap`**，统一使用 **`BTreeMap`** 按指令 `id` 字典序注册；所有 `schemars` 导出的 JSON Schema 递归按 `BTreeMap` 键序规范化后再缓存冻结字节（前缀字节 100% 确定性为硬性单测门禁，云端缓存命中率为按模型/场景分别汇报的观测指标）；
   * 一旦某 AI 会话开始并按内容寻址落盘冻结了 `tools` 字节，中途哪怕玩家热关了某插件，会话里的 `tools` 数组也绝不删改——模型若误调已关闭插件的工具，直接由执行门禁返回标准错误 `PLUGIN_INACTIVE`。

```rust
// crates/dmc-kernel/src/command.rs
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use async_trait::async_trait;
use dmc_protocol::DmcError;
use tokio_util::sync::CancellationToken;
use crate::types::TargetScope;
use crate::{CoreServices, PluginError};

/// 决定该指令是否暴露给内置 AI 工具集（对齐 HARNESS_SPEC.md 瘦身聚合策略）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentExposure {
    /// 仅桌面 GUI 与 CLI 可调，绝不塞进 AI 工具列表（如外观主题、窗口行为、底层插件开关）
    Hidden,
    /// 进入默认精简工具集（~15–20 个高内聚原语），会话创建时冻结排序字节（INV-09）
    CoreTool,
    /// 可选专题工具包（如 Phase 2 `"kubejs"` / `"server_sync"`），按需挂载不污染排错主会话
    OptionalPack(&'static str),
}

/// 副作用三分类（对齐 HARNESS_SPEC.md §10.1，彻底消除 Mutating 与幂等语义冲突，守住 INV-10）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideEffect {
    /// 纯只读查询：同目标上可并发，不打快照、不进 `command_executions`（supports_idempotency == false）
    ReadOnly,
    /// 持久化写操作：内核注册期强断言 `supports_idempotency == true`，
    /// 强制带 `idempotency_key` 写 `command_executions`，同目标读写屏障串行，改正式实例前自动打快照并递增 `mutation_rev`
    Mutating,
    /// 瞬态运行期控制信号（如 mc.stop / harness.cancel / ui.set_theme）：
    /// 不打快照、不进幂等重放表（supports_idempotency == false），同目标仍遵守串行屏障
    TransientControl,
}

/// 高危语义标记（配合目标路径一起输入 L0 SecurityGateway 动态定级，INV-04）
#[derive(Debug, Clone, Default)]
pub struct RiskFlags {
    /// 修改 instance.toml [hooks] -> 至少 Level 2 中危确认
    pub touches_launch_hooks: bool,
    /// 删除正式实例 -> 强制 Level 3 极危（真 GUI 60s 审批）
    pub deletes_formal_instance: bool,
    /// 删除/覆写正式 saves/ -> 强制 Level 3 极危（真 GUI 60s 审批）
    pub modifies_or_deletes_saves: bool,
    /// 仅用于显式声明的「宿主机系统路径级命令」（如切换 DataRoot、导入外部目录）-> 走独立宿主机校验 + Level 3 审批；
    /// 常规实例内命令（workspace.* 等）严禁置 true，越界一律由 `FsPaths::resolve_in_sandbox` 硬拒 `SANDBOX_VIOLATION`！
    pub host_filesystem_operation: bool,
}

/// `risk_extractor` 从真实调用参数中提取出的风控上下文（路径尚未规范化，由 L0 统一规范化校验）
#[derive(Debug, Clone, Default)]
pub struct RiskContext {
    pub target_scope: Option<TargetScope>,
    pub target_paths: Vec<PathBuf>,
    pub flags: RiskFlags,
    pub human_summary: String,
}

/// 动态风控参数提取器：每次调用执行前运行，严禁靠命令名做静态布尔放行（INV-04）
pub type RiskExtractor =
    Arc<dyn Fn(&serde_json::Value) -> Result<RiskContext, DmcError> + Send + Sync>;

/// 标准化目标作用域键提取器：供 Harness 实施「同目标读写屏障」（对齐 HARNESS_SPEC.md §10.1）。
/// 返回值严格限定为以下三种规范格式之一：
/// - `"instance:<instance_id>"`（针对正式实例）
/// - `"clone:<clone_id>"`（针对隔离测试副本）
/// - `"global"`（全局共享状态或跨实例操作）
pub type TargetKeyExtractor =
    Arc<dyn Fn(&serde_json::Value) -> Result<String, DmcError> + Send + Sync>;

/// 经递归 BTreeMap 键序规范化后的 JSON Schema 包装器，保证跨平台序列化字节 100% 稳定（INV-09）
#[derive(Debug, Clone)]
pub struct CanonicalJsonSchema {
    /// 内部所有 JSON Object 均由 `BTreeMap<String, CanonicalValue>` 递归重排并预序列化
    pub canonical_json: Arc<str>,
}

impl CanonicalJsonSchema {
    pub fn from_schemars<T: schemars::JsonSchema>() -> Self { todo!() }
}

/// 插件提交给 `PluginContext::register_command` 的声明规格（不含 `owner_plugin`，杜绝手写错填）
pub struct CommandMetaSpec {
    pub id: &'static str,                    // 点分全局唯一 ID，例如 "mod.install"、"workspace.edit_file"
    pub summary: &'static str,               // 中文用途摘要（GUI / CLI schema / AI Tool description 共用）
    pub agent_exposure: AgentExposure,
    pub side_effect: SideEffect,
    /// 注册期内核铁律断言：`side_effect == SideEffect::Mutating` 时必须为 `true`，
    /// `ReadOnly` / `TransientControl` 时必须为 `false`，违者直接拒绝注册。
    pub supports_idempotency: bool,
    pub params_schema: CanonicalJsonSchema,
    pub result_schema: CanonicalJsonSchema,
    pub risk_extractor: RiskExtractor,
    pub target_key_extractor: TargetKeyExtractor,
}

/// 经内核校验并自动注入 `owner_plugin` 后的不可变指令元数据（三端共用唯一真值）
pub struct CommandMeta {
    pub id: &'static str,
    owner_plugin: &'static str,              // 私有字段：仅由 PluginContext::register_command 自动注入
    pub summary: &'static str,
    pub agent_exposure: AgentExposure,
    pub side_effect: SideEffect,
    pub supports_idempotency: bool,
    pub params_schema: CanonicalJsonSchema,
    pub result_schema: CanonicalJsonSchema,
    pub risk_extractor: RiskExtractor,
    pub target_key_extractor: TargetKeyExtractor,
}

impl CommandMeta {
    pub(crate) fn from_spec(owner_plugin: &'static str, spec: CommandMetaSpec) -> Result<Self, PluginError> {
        let valid_idempotency = match spec.side_effect {
            SideEffect::Mutating => spec.supports_idempotency,
            SideEffect::ReadOnly | SideEffect::TransientControl => !spec.supports_idempotency,
        };
        if !valid_idempotency {
            return Err(PluginError::InvalidCommandMeta {
                command_id: spec.id,
                reason: "SideEffect::Mutating 必须开启 supports_idempotency=true，ReadOnly/TransientControl 必须为 false",
            });
        }
        Ok(Self {
            id: spec.id,
            owner_plugin,
            summary: spec.summary,
            agent_exposure: spec.agent_exposure,
            side_effect: spec.side_effect,
            supports_idempotency: spec.supports_idempotency,
            params_schema: spec.params_schema,
            result_schema: spec.result_schema,
            risk_extractor: spec.risk_extractor,
            target_key_extractor: spec.target_key_extractor,
        })
    }

    pub fn owner_plugin(&self) -> &'static str { self.owner_plugin }
}

/// 经内核传输层/认证层硬打标的调用方角色（严禁轻信客户端口头自报）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerRole {
    /// 通过 OS 对端同包可执行文件真身校验的唯一受信桌面 GUI
    TrustedGui,
    /// 同本机当前登录用户经 `0600` UDS / 当前用户 SID Named Pipe 接入的本地 CLI
    LocalCli,
    /// 塔台内置 AI Harness 调度器
    Harness,
    /// L2 外部插件子进程：由 Daemon 在拉起子进程绑定专属 `stdio`/独立通道时按传输通道硬打标，绝不接受客户端自报
    ExternalPlugin,
}

/// 指令执行上下文（防伪设计：身份字段全部私有，仅 L0/Daemon 通过 `pub(crate)` 构造，业务插件只读严禁篡改）
pub struct CommandExecContext {
    pub req_id: String,
    pub idempotency_key: Option<String>,
    caller_role: CallerRole,
    conn_generation: Option<u64>,
    /// 不可伪造的已认证会话 ID（P1-3）：
    /// - Harness 内置 AI 调工具时由内核强制注入当前活跃 `session_id`，模型工具 Schema 不暴露/不信任传参 `session_id`；
    /// - 经普通本机用户 IPC（`TrustedGui` / `LocalCli`）调 `artifact.read` 时按会话存在性与防路径穿越校验；
    /// - `CallerRole::ExternalPlugin` 一律硬禁读取会话外置产物（返 `SANDBOX_VIOLATION`）。
    authenticated_session_id: Option<String>,
    pub core: Arc<CoreServices>,
}

impl CommandExecContext {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        req_id: String,
        idempotency_key: Option<String>,
        caller_role: CallerRole,
        conn_generation: Option<u64>,
        authenticated_session_id: Option<String>,
        core: Arc<CoreServices>,
    ) -> Self {
        Self {
            req_id,
            idempotency_key,
            caller_role,
            conn_generation,
            authenticated_session_id,
            core,
        }
    }

    pub fn caller_role(&self) -> CallerRole { self.caller_role }
    pub fn conn_generation(&self) -> Option<u64> { self.conn_generation }
    pub fn authenticated_session_id(&self) -> Option<&str> { self.authenticated_session_id.as_deref() }
}

#[async_trait]
pub trait CommandHandler: Send + Sync + 'static {
    async fn execute(
        &self,
        ctx: CommandExecContext,
        params: serde_json::Value,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, DmcError>;
}

/// L0 确定性指令总台：严禁使用 HashMap，全程 BTreeMap 字典序保缓存确定性（INV-09）
pub struct CommandRegistry {
    commands: parking_lot::RwLock<BTreeMap<String, RegisteredCommand>>,
}

impl CommandRegistry {
    /// 导出按指令 `id` 字典序排好、Schema 键序全规范化的 `CoreTool` 工具定义字节，
    /// 供 `dmc-harness` 在会话创建瞬间按内容寻址落盘并冻结进第 1 层静态前缀（INV-09）。
    pub fn export_core_tools_frozen_bytes(&self) -> Arc<[u8]> { todo!() }
}
```

#### 典型指令声明速查示例（Wave 1 照抄样板）

| 指令 `id` | `agent_exposure` | `side_effect` | `supports_idempotency` | `target_key_extractor` 示例 | `risk_extractor` 动态提取与 L0 判级示例 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `jar.inspect` | `CoreTool` | `ReadOnly` | `false` | `"instance:<id>"` 或 `"clone:<id>"` | 提取 `target_scope`，只读扫描 → **Level 1** |
| `artifact.read` | `CoreTool` | `ReadOnly` | `false` | `"global"` | AI 工具仅传 `{ artifact_id, offset_line, limit_lines }`，强绑 `ctx.authenticated_session_id()` 分页读 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`（`CallerRole::ExternalPlugin` 通道或越界直接硬拒 `SANDBOX_VIOLATION`）→ **Level 1** |
| `mod.install` | `CoreTool` | `Mutating` | `true` | `"instance:<id>"` 或 `"clone:<id>"` | 提取 `mods/` 路径：改副本或正式 `mods/`（经 L0 `FileMutationPlan` 落盘）→ **Level 1** |
| `workspace.edit_file` | `CoreTool` | `Mutating` | `true` | `"instance:<id>"` 或 `"clone:<id>"` | 改 `config/` → **Level 1**；改 `instance.toml [hooks]` → **Level 2**；改正式 `saves/` → **Level 3**；任何越出沙盒路径 → **直接硬拒 `SANDBOX_VIOLATION`** |
| `saves.delete` | `Hidden` | `Mutating` | `true` | `"instance:<id>"` | 置 `modifies_or_deletes_saves = true` → 强制 **Level 3**（必须真 GUI 60s 红框审批） |
| `kernel.set_data_root` | `Hidden` | `Mutating` | `true` | `"global"` | 置 `host_filesystem_operation = true` → 独立宿主机路径校验 + **Level 3** |
| `mc.stop` | `CoreTool` | `TransientControl` | `false` | `"instance:<id>"` | 瞬态停机控制信号，不打快照、不进幂等重放表 → **Level 1** |
| `ui.set_theme` | `Hidden` | `TransientControl` | `false` | `"global"` | 纯界面外观瞬态设置，绝不污染 AI 工具集 → **Level 1** |

#### 8.3.1 L0 `SecurityGateway` 与 `EventBus`：L3 审批代次绑定与窄化原值帧（P0-4）

**大白话先懂**：旧版规格有一个隐蔽矛盾——一边规定所有出站 `response/event` 全量脱敏，一边又要求把原始 `approval_nonce` 发给桌面端弹窗；同时如果受信 GUI 断线重连，旧窗口没点完的删档弹窗不能还留着有效。我们用 L0 强类型分流与非秘密审批号 `approval_id` 彻底堵死这些口子：
1. **双入口合流核验同包真身**：无论是 GUI 拉起塔台（通道 A，私密匿名管道传 `gui_session_secret`）还是 CLI 先拉起塔台后 GUI 接入（通道 B），都**必须执行 OS 对端可执行文件真身核验**（确认是同安装包桌面本体，Linux Release 下遇 `/proc/<pid>/exe` 带 ` (deleted)` 直接按 `GUI_AUTH_FAILED` 拒绝）；私密管道仅用于会话绑定，绝不替代真身核验。
2. **连接代次绑定（`conn_generation: u64`）与非秘密 `approval_id`（ULID）**：每次唯一受信 GUI 通过核验接入，塔台分配单调递增的 `conn_generation`。每条 L3 待决审批同时分配公开审计用的非秘密编号 **`approval_id`（ULID）** 与一次性秘密口令 **`approval_nonce`**，在 L0 `SecurityGateway` 内严格绑定 **`(conn_generation, req_id, target_paths, expires_at_unix_ms)`**——只要受信 GUI 断连或重连进入新代次，旧 `conn_generation` 下全部待决审批即刻作废，绝不跨连接误批。
3. **结构化出站分流（唯一窄化原值控制帧）**：L0 `EventBus` 与网络发送器通过枚举强区分——**全系统只有发往唯一受信 GUI 连接的 `security.approval_request` 类型化控制帧允许携带未脱敏的原始 `approval_nonce`**（同帧附带 `approval_id`）；完结通知 **`security.approval_resolved` 彻底不再携带 `approval_nonce`**，改用非秘密 `{ approval_id, req_id, resolution }` 走普通脱敏投影；其余所有普通事件、日志、`tool_result`、Session JSONL、LLM 请求与错误导出包一律只接收经 `SecurityGateway::redact` 清洗的脱敏投影（5 出口 0 泄露，与 [PROTOCOL.md](./PROTOCOL.md) §2.5 及 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) §6.5 100% 统一）。

```rust
// crates/dmc-kernel/src/security_outbound.rs（P0-4 窄化出站分流契约）
use std::path::PathBuf;

/// L0 SecurityGateway 管理的待决 L3 审批记录：严格绑定唯一受信 GUI 连接代次
#[derive(Debug, Clone)]
pub struct PendingL3Approval {
    pub approval_id: String,             // 非秘密公开 ULID（用于 `security.approval_resolved` 与审计日志）
    pub approval_nonce: String,          // 一次性秘密口令：仅在 `TrustedGuiApprovalControl` 下发，绝不落日志/JSONL/resolved
    pub conn_generation: u64,            // 受信 GUI 断连重连后旧代次全部立刻失效
    pub req_id: String,
    pub command_id: String,
    pub target_paths: Vec<PathBuf>,
    pub expires_at_unix_ms: i64,
}

/// L0 EventBus / IPC 发送器强类型出站分流：消除“全局脱敏”与“GUI 须收原值 nonce”的自相矛盾
pub enum OutboundFrame {
    /// 全系统唯一允许携带未脱敏 `approval_nonce` 的窄化控制帧（仅限 `security.approval_request`，不含 `resolved`）：
    /// 路由器强校验目标连接 `conn.gui_trusted && conn.generation == target_conn_generation` 才放行。
    TrustedGuiApprovalControl {
        target_conn_generation: u64,
        raw_approval_request_json: String,
    },
    /// 其余全部出站帧（含 `security.approval_resolved`、response、普通 event、日志、tool_result、JSONL、LLM、错误导出）一律只接脱敏投影
    RedactedProjection(String),
}
```

---

### 8.4 分层热插拔、原子任务准入与防死锁热卸载协议（守住 INV-03 & P1-2）

**大白话先懂**：
* **务实分层（不为不卸载的模块背债）**：Phase 1 只有标记 **`PluginLifecycleMode::HotSwappable`** 的插件（如 `download.mirror.*`、`content.*`、`harness.core`、可选 UI 插槽插件）支持在线热开关并走本节完整逆序卸载流程；核心写/运行服务（`critical: true` / `PluginLifecycleMode::Resident`）在运行期常驻（尝试在线卸载直接返回 `PluginError::ResidentPluginLocked`），配置改动重启生效，彻底避免核心服务被热拔后引发在途 `Arc` 悬挂与状态撕裂。
* **为什么 Tokio 的 `TaskTracker::close()` 不能防新任务混入？（重要避坑）**：在 `tokio_util` 中，`TaskTracker::close()` **只控制“任务数归 0 时 `wait()` 是否返回”，绝不会阻止其他协程在关闭后继续调 `spawn` 塞入新任务！** 因此我们把准入开关 `accepting: bool`、`tracker.track_future(...)` 和 `abort_handles: Vec<AbortHandle>` 锁在**同一把互斥锁**里做原子判定——一旦 `close_admission()` 执行，任何并发 `try_spawn` 都会 100% 原子失败（`PluginError::PluginStopping`），绝不漏进半个新任务。
* **超时强杀后绝不“装作卸载干净”**：如果个别任务连 `AbortHandle::abort()` 都没能在宽限期退出（比如卡在同步阻塞 I/O），内核绝不静默丢弃 `wait()` 结果然后谎称 `DISABLED`，而是把该插件标记为诚实可观测的异常态 **`PluginState::DrainTimedOut { remaining_tasks }`**（禁止立即重开防止双份幽灵任务，从活跃路由摘除，递增 `capabilities_rev` 广播版本化快照让订阅方按最新高版本收敛）。

#### 5 条并发与锁顺序铁律
1. **绝对严禁跨任何 `.await` 持有 `registry`（插件注册表）的读锁或写锁**（强制使用同步短锁 `parking_lot::RwLock`，靠 Rust 编译器 `!Send` 在编译期拦死跨 `.await` 持锁！）；
2. **准入关闸与任务登记必须原子化**：`PluginTaskGroup::try_spawn` 与 `close_admission` 共用同一 `Mutex<TaskGroupInner>`，同时保存 `Vec<AbortHandle>` 供 Drain 超时后真正调用 `handle.abort()`；
3. **超时未清空必须诚实转 `DrainTimedOut`**：`abort_remaining()` 后的宽限等待必须检查 `unit.tasks.is_empty()`，绝不丢弃等待结果谎称干净卸载；
4. **`watch_extensions` 变更回调在双锁之外异步派发 + 版本化快照收敛**：撤销扩展仅将带单调 `ext_rev` 的事件推入独立异步通知通道 `ext_notify_tx`，在释放 `registry` 与 `lifecycle_op_lock` 后派发；前端与订阅方一律按最新高版本号（`capabilities_rev` / `ext_rev`）收敛状态；
5. **`on_dispose` 仅做轻量同步本地收尾，严禁重入 `enable_plugin` / `disable_plugin`**：内核设置 `IN_ON_DISPOSE` 重入防护标志；全局加锁顺序固定为 `① lifecycle_op_lock (tokio::sync::Mutex)` → `② registry (parking_lot::RwLock, 微秒短锁)` → （放锁）→ `③ 业务/L0 锁（InstanceWriteGuard / SQLite）`。

#### 在线热卸载 `HotSwappable` 插件的严格 5 阶段执行流

```text
[阶段 1 · 验 HotSwappable · 算逆拓扑 · 原子 close_admission] ──▶ [阶段 2 · 触发根 Cancel] ──▶ [阶段 3 · 无锁限时 Drain + AbortHandle + 校验 is_empty]
                                                                                                                  │
[阶段 5 · 提交 Disabled/DrainTimedOut/Pending · 递增 capabilities_rev 放锁广播] ◀── [阶段 4 · 严格按登记逆序 LIFO 清理 EffectScope]
```

1. **阶段 1 · 获取串行事务锁 & 短持写锁校验分层并原子关闭任务准入（0 `.await`）**：
   * `let op_guard = self.lifecycle_op_lock.lock().await;`；
   * 短锁 `self.registry.write()`：
     * 若目标插件 `lifecycle == PluginLifecycleMode::Resident` 或 `critical == true`，立刻解锁返回 `PluginError::ResidentPluginLocked`；
     * 沿强依赖图 `requires` 算出**完整逆拓扑停用列表** `deactivate_order = [最下游 HotSwappable 子插件, ..., 目标插件]`（若下游存在意外的 `Resident` 插件直接报错拒绝）；
     * 将清单内插件标为内部过渡态 `Stopping`（路由与 `list_extensions` 立即拒新请求返 `PLUGIN_INACTIVE`），并逐个调用 **`unit.tasks.close_admission()`**（原子置 `accepting = false` 并调 `tracker.close()`）；
     * 取出各插件的根 `CancellationToken`、`PluginTaskGroup` 与 `EffectScope` 清理栈 → **立刻释放 `registry` 写锁！**
2. **阶段 2 · 触发各插件根 `CancellationToken`（无注册表锁）**：
   * 按 `deactivate_order` 逆拓扑逐个调用 `root_token.cancel()`（同步级联取消其扩展子令牌 `ext_token`，热关 `download.mirror.bmclapi` 时瞬间切断 BMCLAPI 在途连接）。
3. **阶段 3 · 无锁限时 Drain + `AbortHandle` 强杀 + 诚实校验是否清空（可 `.await`）**：
   * 在**完全不持有 `registry` 锁**前提下执行 `timeout(DRAIN_TIMEOUT, unit.tasks.wait()).await`（默认 `3_000ms`）；
   * 若超时，记脱敏告警日志并调用 `unit.tasks.abort_remaining()`，再等待 `timeout(ABORT_GRACE, unit.tasks.wait()).await`；
   * **强校验终态**：检查 `let remaining = unit.tasks.remaining_count();`——`remaining == 0` 记为 `DrainOutcome::Clean`，否则记为 `DrainOutcome::TimedOut { remaining_tasks: remaining }`（**绝不静默忽略**）。
4. **阶段 4 · 严格按实际登记顺序逆序（LIFO）执行 `EffectScope` 清理（守住 INV-03）**：
   * 按 `deactivate_order`（最下游 → 目标插件）清理每个插件的 `EffectScope`，单插件内**严格按登记压栈的逆序（LIFO）弹栈撤销**（分类顺序仅作常见示意，内核绝不按类别硬编码重排）；
   * 撤销 Extension 时递增 `ext_rev` 并将 `ExtensionChangeEvent::Removed` 收集到 `pending_ext_notifications`；`on_dispose` 在 `IN_ON_DISPOSE` 重入防护与 `catch_unwind` 包裹下执行。
5. **阶段 5 · 原子提交最终状态（区分 `Disabled` vs `DrainTimedOut`）、递增 `capabilities_rev` 并放锁广播**：
   * 短锁 `self.registry.write()`：
     * 对于 `DrainOutcome::Clean` 的单元：目标插件置为 `PluginState::Disabled`，级联下游置为 `PluginState::Pending`；
     * 对于 `DrainOutcome::TimedOut { remaining_tasks }` 的单元：置为 **`PluginState::DrainTimedOut { remaining_tasks }`**（维持从路由与扩展表摘除、禁止立即重启用，并持续在诊断接口暴露）；
     * 递增单调版本号 `capabilities_rev += 1` 生成确定性 `CapabilitiesSnapshot` → **释放 `registry` 写锁**；
   * 原子写入 `plugins.toml`，释放 `op_guard`（`lifecycle_op_lock`），随后通过独立异步通道 `ext_notify_tx` 派发版本化扩展通知并通过 `EventBus` 广播最新 `kernel.capabilities`（若存在 `DrainTimedOut` 单元则向调用方返回明确的告警/错误结果）。

```rust
// crates/dmc-kernel/src/lifecycle.rs（Wave 0 原子准入与诚实 Drain 精确骨架，P1-2）
use std::future::Future;
use std::time::Duration;
use parking_lot::Mutex;
use tokio::task::AbortHandle;
use tokio_util::task::TaskTracker;
use crate::PluginError;

const DRAIN_TIMEOUT: Duration = Duration::from_millis(3_000);
const ABORT_GRACE: Duration = Duration::from_millis(500);

struct TaskGroupInner {
    accepting: bool,
    abort_handles: Vec<AbortHandle>,
}

/// 插件受管后台任务组（修复 Tokio `TaskTracker::close()` 不拦截新 spawn 的语义陷阱）：
/// 准入开关 `accepting` 与 `tracker.track_future`、`abort_handles` 登记在同一互斥锁内原子绑定。
pub struct PluginTaskGroup {
    tracker: TaskTracker,
    inner: Mutex<TaskGroupInner>,
}

impl PluginTaskGroup {
    pub fn new() -> Self {
        Self {
            tracker: TaskTracker::new(),
            inner: Mutex::new(TaskGroupInner {
                accepting: true,
                abort_handles: Vec::new(),
            }),
        }
    }

    /// 原子准入派发：一旦进入停用期（`accepting == false`），100% 同步拒绝新任务。
    pub fn try_spawn<Fut>(&self, fut: Fut) -> Result<(), PluginError>
    where
        Fut: Future<Output = ()> + Send + 'static,
    {
        let mut guard = self.inner.lock();
        if !guard.accepting {
            return Err(PluginError::PluginStopping);
        }
        // 在持锁期间同步通过 tracker.track_future 创建受管任务，保证 close_admission 后绝无新任务逃逸
        let handle = tokio::spawn(self.tracker.track_future(fut));
        guard.abort_handles.push(handle.abort_handle());
        Ok(())
    }

    /// 原子关闸：同时禁止后续 `try_spawn` 并调用 `tracker.close()` 使 `wait()` 可在归零时返回。
    pub fn close_admission(&self) {
        let mut guard = self.inner.lock();
        guard.accepting = false;
        self.tracker.close();
    }

    pub async fn wait(&self) {
        self.tracker.wait().await;
    }

    pub fn abort_remaining(&self) {
        let mut guard = self.inner.lock();
        for handle in guard.abort_handles.drain(..) {
            handle.abort();
        }
    }

    pub fn remaining_count(&self) -> usize {
        self.tracker.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracker.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    Clean,
    TimedOut { remaining_tasks: usize },
}

pub async fn disable_plugin(&self, target_id: &str) -> Result<DrainOutcome, PluginError> {
    // ① 串行化全部生命周期操作（唯一允许跨 .await 的生命周期锁）
    let op_guard = self.lifecycle_op_lock.lock().await;

    // ── 阶段 1：微秒级短写锁，校验 HotSwappable、算逆拓扑并原子关闸 ──
    let plan: Vec<DeactivateUnit> = {
        let mut reg = self.registry.write();
        reg.ensure_hot_swappable(target_id)?; // Resident / critical 直接返 ResidentPluginLocked
        let reverse_topo_ids = reg.compute_reverse_topo_hot_swappable_dependents(target_id)?;
        let units = reg.mark_stopping_and_take_handles(&reverse_topo_ids);
        for unit in &units {
            unit.tasks.close_admission(); // 原子禁新 spawn + tracker.close()
        }
        units
    }; // ◀── registry 写锁在此处严格释放，绝不跨越任何 .await！

    // ── 阶段 2：按逆拓扑顺序触发根 CancellationToken（同步取消扩展子令牌） ──
    for unit in &plan {
        unit.root_token.cancel();
    }

    // ── 阶段 3：完全无 registry 锁，限时 Drain + AbortHandle 强杀 + 诚实核验残留数 ──
    let mut outcomes: Vec<(&'static str, DrainOutcome)> = Vec::with_capacity(plan.len());
    for unit in &plan {
        if tokio::time::timeout(DRAIN_TIMEOUT, unit.tasks.wait()).await.is_err() {
            tracing::warn!(plugin_id = unit.plugin_id, "plugin drain timeout; aborting remaining tasks");
            unit.tasks.abort_remaining();
            let _ = tokio::time::timeout(ABORT_GRACE, unit.tasks.wait()).await;
        }
        let remaining = unit.tasks.remaining_count();
        let outcome = if remaining == 0 {
            DrainOutcome::Clean
        } else {
            tracing::error!(
                plugin_id = unit.plugin_id,
                remaining_tasks = remaining,
                "plugin entered DrainTimedOut; re-enable blocked until tasks exit or daemon restarts"
            );
            DrainOutcome::TimedOut { remaining_tasks: remaining }
        };
        outcomes.push((unit.plugin_id, outcome));
    }

    // ── 阶段 4：逆拓扑 + 单插件内严格按登记逆序（LIFO）清理 EffectScope ──
    let mut pending_ext_notifications = Vec::new();
    for mut unit in plan {
        while let Some(effect) = unit.effect_scope.pop_lifo() {
            if let Some(notify) = effect.dispose_lifo_isolated(&self.registry) {
                pending_ext_notifications.push(notify);
            }
        }
    }

    // ── 阶段 5：原子提交最终状态（Clean -> Disabled/Pending; TimedOut -> DrainTimedOut）并递增版本快照 ──
    let (capabilities, overall_outcome) = {
        let mut reg = self.registry.write();
        let summary = reg.commit_disable_outcomes(target_id, &outcomes);
        let snap = reg.build_versioned_capabilities_snapshot(); // 递增 capabilities_rev
        (snap, summary)
    }; // ◀── 释放 registry 写锁后再做磁盘持久化

    self.core.config.persist_plugin_enabled(target_id, false).await?;

    // 释放 lifecycle_op_lock 后再异步派发带 ext_rev 的扩展通知并广播版本化能力快照，彻底杜绝自锁
    drop(op_guard);
    for notify in pending_ext_notifications {
        let _ = self.ext_notify_tx.send(notify);
    }
    self.core.events.publish("kernel.capabilities", capabilities);
    Ok(overall_outcome)
}
```
