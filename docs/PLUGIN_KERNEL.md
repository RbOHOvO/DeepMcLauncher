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
> * **9 包硬隔离**：逻辑上拆成 40+ 细粒度积木插件，物理上整理成 9 个 Rust 代码包（Cargo Crate），编译快且天生适合多 Agent 并行。
> * **三层积木 + 倒序打扫**：L0 水电地基焊死、L1 业务插件支持 5 状态机与逆序零残留清理、L2 外部进程崩了不拖垮主内核。
> * **热关不翻车**：下载中途关掉单镜像自动换源续下（全关才暂停）；后端一关插件，前端对应 UI 插槽同步消失。
> * **Wave 0 精确契约锁定（第 8 节）**：单实例服务 vs 多实现扩展、10 个跨包抽象 Trait、`CommandMeta` 声明式风控/缓存元数据与防死锁热卸载锁顺序全部定死，编码直接照抄。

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
* 四个业务插件包（`infra` / `mc` / `content` / `harness`）之间**严禁直接互相引用内部实现**，跨包协作一律通过 `dmc-kernel` 注册的 10 个抽象 Service/Extension Trait（见第 8.2 节）或统一 Command 网关沟通；
* `dmc-cli` 和桌面壳 `src-tauri` 都是极轻的“遥控器”，只引用词典包连塔台，所以命令行启动只要几毫秒，桌面壳和业务核心也彻底解耦。

---

## 2. 三层插件机制怎么运作？

### 2.1 第 0 层：固定地基（L0 `CoreServices`，焊死在底座里）
文件系统、数据库这种永远不可能被关掉的水电煤气，直接打包成一个强类型结构体传给每个插件，省去无意义的动态查找：

| 地基组件 | 管什么事？ |
| :--- | :--- |
| `fs: FsPaths` | 管系统目录和用户自选大硬盘的路径，同时守住沙盒边界（防乱删实例外的文件） |
| `db: SqlitePool` | 数据库连接池、自动建表升级、中文全文字段检索 |
| `config: ConfigStore` | 读写全局设置与 `plugins.toml`，保证写坏不丢原文件 |
| `events: EventBus` | 内部广播喇叭 + 对外（桌面端/CLI）节流打包的事件频道 |
| `commands: CommandRegistry` | 统一指令总台（自动生成 JSON Schema 说明书，三端共用） |
| `security: SecurityGateway` | **动态三级风险裁判** + **`0600` 本地加密凭据箱** + **5 出口全局打码脱敏器** |

### 2.2 第 1 层：可插拔业务积木（L1 `Plugin`，对齐 `dsh` / Cordis）
每个业务插件就像一块带说明书的积木，只要实现下面这个统一接口就能挂进内核：

```rust
pub struct PluginMeta {
    pub id: &'static str,              // 身份证号，例如 "loader.fabric"、"content.modrinth"
    pub display_name: &'static str,    // 给人看的名字
    pub category: PluginCategory,      // 分类：底座 / 登录 / 运行时 / 内容 / AI / 界面
    pub critical: bool,                // true = 必选核心（设置页锁住不让误关）；false = 玩家可自由开关
    pub inject: InjectSpec,            // 依赖清单：需要哪些前置插件
}

pub struct InjectSpec {
    pub requires: &'static [&'static str], // 强依赖：名单里缺一个就先等着；上线后如果有人关了，我也自动挂起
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
4. **防手滑保护**：核心必选插件（`critical: true`，如实例管理、游戏启动、下载总控）在设置页里带一把小锁，不能关，防止玩家把启动器关瘫痪。
5. **正在下载时手动关掉镜像怎么办？**
   * 如果你在装整合包中途关掉一个镜像（比如 `download.mirror.bmclapi`）：该镜像正在连的网络立刻掐断，没下完的文件**无缝重新排队到剩下的可用源（如官方源）接着下**，整个整合包安装不会失败；
   * 只有当你把**全部**下载源都关掉（一个源都不剩）时，任务才会优雅暂停成 **`PAUSED_NO_MIRROR`**（下了一半的碎片保留不丢），等你重开任意一个下载源就能一键续传。

---

## 4. 第一期核心插件依赖关系图

```text
[L0 固定地基: 路径 / SQLite / 配置 / 事件 / 指令总台 / 安全与脱敏]
   │
   ├──▶ core.net ──▶ download.core ◀──(镜像)── download.mirror.mojang / bmclapi
   │                      │
   ├──▶ auth.core ◀── auth.offline / auth.microsoft / auth.yggdrasil
   │
   ├──▶ java.probe ──▶ java.installer (按版本元数据动态装 Java，含 Java 25 / Rosetta)
   │
   ├──▶ core.snapshot (轻快照 + 本地回收区) ──▶ instance.core (纯净实例 + 零拷贝副本 + WAL 合并)
   │                                               │
   ├──▶ workspace (实例沙盒内读写搜索) ◀────────────┤
   │                                               ▼
   ├──▶ mc.manifest + mc.pool ──▶ mc.installer ◀── loader.fabric / neoforge / forge / quilt
   │                                  │
   │                                  ▼
   ├──▶ log.stream ◀─────────── mc.launch / mc.stop (多开进程池 + run_id + 实例锁)
   │        │
   │        ▼
   │    crash.analyzer (无 AI 离线规则诊断 + 给 AI 浓缩堆栈)
   │
   ├──▶ jar.inspector ◀── jar.meta.fabric / quilt / forge / neoforge
   │        │
   ├──▶ content.zh_index ──▶ content.hub ◀── content.modrinth (+ Phase 2: CurseForge)
   │                             │
   │                             ▼
   │                        mod.manager (批量启停/更新/0 AI 补前置/安全替换)
   │
   └──▶ harness.core (内置 AI 大脑: 日记本 / 工具管线 / 循环 / 压缩 / 熔断 / 卡片)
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

1. 每当有插件开启或关闭，内核就给桌面端广播一次 **`kernel.capabilities`**：
   ```json
   {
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
> 前端中文界面按国内 MC 玩家习惯将单个独立游戏环境/整合包展示为 **「版本」**（如「新建版本」「版本管理」）；但 **后端全部代码——包括所有插件 ID（`instance.core`）、Service Trait（`InstanceDirectoryService`）、指令名（`instance.*`）、目录路径（`instances/<instance_id>/`）与数据库列（`instance_id`、`instances.mutation_rev`）——一律严格保持 `instance` 语义不变**，避免与 Minecraft 官方游戏版本号 `mc_version`（如 `"1.21.1"`、`"26.1"`）混淆。

本节把 Wave 0（`dmc-kernel`）与 Wave 1（4 个业务插件包）之间必须对齐的底层接口一次锁死。每一小节先用大白话讲清“为什么要这么设计”，再给出可直接照抄进 `crates/dmc-kernel/` 的 Rust 契约骨架。

### 8.1 单实例服务 vs 多实现扩展点（守住 INV-03 & INV-12）

**大白话先懂**：内核把插件提供的能力分成截然不同的两类，绝不混为一谈：
* **单实例服务（Singleton Service）= 全城唯一的“总管局”**：比如全塔台只能有一个 `DownloadService`（下载总控）和一个 `InstanceDirectoryService`（实例总管）。提供方在 `apply()` 中调 `ctx.provide_singleton::<dyn DownloadService>(svc)` 挂牌；其他插件先在 `InjectSpec::requires` 声明强依赖，再通过 `ctx.get_singleton::<dyn DownloadService>()` 拿总管句柄。若有两个插件抢注同一单实例类型，内核直接报错 `PluginError::DuplicateSingleton`。
* **多实现扩展点（Extension Point）= 可同时挂牌排队的“多门店联盟”**：比如 `DownloadMirror` 可同时挂 `download.mirror.bmclapi (priority = 100)` 与 `download.mirror.mojang (priority = 10)`；`JarMetaParser` 可同时挂 Fabric / Quilt / NeoForge / Forge 4 家。插件通过 `ctx.register_extension::<dyn DownloadMirror>(priority, ext)` 登记，内核返回绑定到该插件 `EffectScope` 的句柄，并始终按 **`(priority 降序, plugin_id 字典序升序)`** 排好队（支持被 `plugins.toml` 里的 `priority` 覆写）。
* **热关单镜像为什么不会误杀其他下载源？（独立 `CancellationToken` + 回调）**：
  * 依赖方向规定：**扩展插件强依赖总管插件**（如 `download.mirror.bmclapi` 的 `requires` 为 `["download.core"]`），**严禁反向依赖**；因此关闭单个镜像绝不会把 `download.core` 级联挂起。
  * 内核会为每一次 `register_extension` 单独派发一把 **专属取消令牌 `ext_token`**（它是该插件根 `CancellationToken` 的子令牌）。`download.core` 给每个发往 BMCLAPI 的在途 HTTP 请求都挂上 `entry.cancel_token.child_token()`。
  * 玩家在下载中途关掉 `download.mirror.bmclapi` 时：① 内核只触发 BMCLAPI 的 `ext_token.cancel()`，正在连 BMCLAPI 的连接立刻掐断，而正在连官方源的连接毫发无损；② 内核摘除该条目后，通过独立异步通知通道在释放 `registry` 与 `lifecycle_op_lock` **锁外**派发 `ExtensionChangeEvent::Removed { plugin_id, remaining_count }` 回调；③ `download.core` 立刻把被掐断的未完成文件重新排队给剩余活跃源继续断点续传；仅当 `remaining_count == 0` 时保留 `.part` 碎片并将任务优雅暂停为 `PAUSED_NO_MIRROR`（守住 INV-12）。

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

/// 扩展点动态增删通知（由内核通过独立异步通知通道在释放 `registry` 与 `lifecycle_op_lock` 锁外派发，彻底杜绝回调重入死锁）
#[derive(Debug, Clone)]
pub enum ExtensionChangeEvent {
    Added {
        plugin_id: &'static str,
        priority: i32,
        active_count: usize,
    },
    Removed {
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
pub struct PluginContext { /* 内部持有 CoreServices、plugin_id、根 CancellationToken、EffectScope 等 */ }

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

    // ── 3. 指令、事件、后台任务、UI 插槽与自定义收尾 ──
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
    /// 派生受管后台任务：内核同步登记进本插件的 `TaskTracker` 并留存 `AbortHandle`，供停用 Drain 限时等待与超时强杀。
    pub fn spawn_task<Fut>(&mut self, name: &'static str, fut: Fut)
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

### 8.2 跨包抽象 Trait 清单（守住 INV-02：4 大业务 Crate 零直接互引）

**大白话先懂**：`dmc-plugins-infra`、`dmc-plugins-mc`、`dmc-plugins-content`、`dmc-harness` 这四个业务代码包的 `Cargo.toml` 里**禁止互相依赖**。需要跨包干活时（比如装 Mod 时既要调下载、又要拿实例写锁递增 `mutation_rev`、还要把旧 Mod 移进回收区），全部只面向下面锁死在 `dmc-kernel` 里的 **10 张标准合约（5 个单实例 Service + 5 个多实现 Extension）** 编程。这样 Wave 1 的 5 条并行 Agent 战线互不卡脖子，还能用纯内存 Mock 跑完 100% 单元测试。

| 类别 | Trait 名称 | 提供 / 实现方（所属 Crate） | 主要消费方 | 核心错误码映射（`dmc_protocol::DmcError`） |
| :--- | :--- | :--- | :--- | :--- |
| **单实例** | `NetClientService` | `core.net` (`infra`) | `download.core`, `auth.*`, `content.*`, `harness` | `NETWORK_ERROR`, `CANCELLED` |
| **单实例** | `DownloadService` | `download.core` (`infra`) | `mc.installer`, `loader.*`, `java.installer`, `mod.manager` | `PAUSED_NO_MIRROR`, `CANCELLED`, `HASH_MISMATCH`, `DISK_FULL` |
| **单实例** | `SnapshotTrashService` | `core.snapshot` (`infra`) | `instance.core`, `mod.manager`, `workspace`, `harness` | `ROLLBACK_MISSING_FILES`, `INSTANCE_RECOVERING`, `RECOVERY_FAILED`, `SANDBOX_VIOLATION` |
| **单实例** | `InstanceDirectoryService` | `instance.core` (`mc`) | `mc.launch`, `workspace`, `jar.inspector`, `mod.manager`, `harness` | `INSTANCE_BUSY`, `INSTANCE_RECOVERING`, `RECOVERY_FAILED`, `SANDBOX_VIOLATION` |
| **单实例** | `ProcessRegistryService` | `mc.launch` (`mc`) | `instance.core`, `log.stream`, `crash.analyzer`, `dmc-daemon` | `INSTANCE_BUSY`, `PROCESS_NOT_FOUND` |
| **扩展点** | `DownloadMirror` | `download.mirror.mojang` / `bmclapi` (`infra`) | `download.core` | `NETWORK_ERROR`, `CANCELLED` |
| **扩展点** | `AuthProvider` | `auth.offline` / `microsoft` / `yggdrasil` (`infra`) | `auth.core`, `mc.launch` | `AUTH_FAILED`, `CANCELLED` |
| **扩展点** | `LoaderInstaller` | `loader.fabric` / `neoforge` / `forge` / `quilt` (`mc`) | `mc.installer` | `NETWORK_ERROR`, `PAUSED_NO_MIRROR`, `DEP_CONFLICT` |
| **扩展点** | `JarMetaParser` | `jar.meta.fabric` / `quilt` / `neoforge` / `forge` (`content`) | `jar.inspector` | `INVALID_JAR_META`（交由体检器归类三分） |
| **扩展点** | `ModSourceProvider` | `content.modrinth` / Phase 2 `curseforge` (`content`) | `content.hub`, `mod.manager` | `NETWORK_ERROR`, `CF_DISTRIBUTION_BLOCKED` |

> **统一错误与 DTO 归属契约**：
> * **统一错误类型**：全部跨包 Trait 的失败返回一律使用 **`dmc_protocol::DmcError`**（含 `code: ErrorCode`、`message`、`retryable`、`hint`、`details`，与 [PROTOCOL.md](./PROTOCOL.md) §4.2 全量错误码逐项对齐），严禁透传原始裸字符串或未脱敏凭据；全局脱敏占位符一律统一为 **`<REDACTED:...>`**（如 `<REDACTED:secret>`、`<REDACTED:token>`）。
> * **跨包 DTO 归属边界**：
>   * **`dmc_protocol`**：跨进程 IPC 协议共享结构体与枚举（`DmcError`、`ErrorCode`、`InstanceConfig`、`InstanceConfigPatch`、`LoaderKind`、`EventEnvelope`、`UiSlotRegistration`、`CapabilitiesSnapshot`），均实现 `Serialize + Deserialize + Send + Sync + 'static`；
>   * **`dmc_kernel::types`**：进程内跨包 Trait 参数/返回值与能力令牌（含 `InstanceWriteGuard`、`RedactedSecret`、`TargetScope`、`HashAlgo`、`BoxByteStream` 及下文全部 DTO），所有值类型均强制满足 **`Send + Sync + 'static`**（流对象 `BoxByteStream` 满足 `Send + 'static`）。

#### 0. 跨包共享 DTO 与能力令牌（`crates/dmc-kernel/src/types.rs`）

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

// ── 通用作用域、哈希、脱敏包装与写锁能力令牌 ──────────────────────────────────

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

/// 正式实例独占写锁能力令牌（定义于 `dmc-kernel::types`，彻底消除 `SnapshotTrashService` 反向依赖 `InstanceDirectoryService` 的环）
/// 仅由 `InstanceDirectoryService::acquire_write_lock`（或测试夹具）持有对应实例互斥锁后构造。
pub struct InstanceWriteGuard {
    instance_id: String,
    _permit: OwnedMutexGuard<()>,
}

impl InstanceWriteGuard {
    pub fn from_permit(instance_id: String, permit: OwnedMutexGuard<()>) -> Self {
        Self { instance_id, _permit: permit }
    }
    pub fn instance_id(&self) -> &str { &self.instance_id }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceHealthState {
    Ready,
    /// WAL 崩溃恢复期间锁死启动与写入，返回 `INSTANCE_RECOVERING`
    Recovering,
    /// 持久化故障态：当 `tx_plan.json`/回收区 blob/快照物理损坏导致自动恢复失败时落盘并回报 `RECOVERY_FAILED`
    RecoveryFailed { tx_id: String, reason: String },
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

// ── 4. InstanceDirectoryService & ProcessRegistryService DTOs ────────────────

#[derive(Debug, Clone)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub root_dir: PathBuf,
    pub config: InstanceConfig,
    /// 单调递增变更版本号：每次正式实例写入成功 +1，用于判定最新一轮「↩ 撤回」有效性（INV-08）
    pub mutation_rev: i64,
    pub health: InstanceHealthState,
}

#[derive(Debug, Clone)]
pub struct InstanceMutationReceipt {
    pub instance_id: String,
    pub previous_rev: i64,
    pub new_mutation_rev: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLifecycleState {
    Starting,
    Running,
    Exited { exit_code: i32 },
    Crashed { exit_code: i32 },
}

#[derive(Debug, Clone)]
pub struct RunningProcessInfo {
    pub run_id: String,
    pub instance_id: String,
    pub clone_id: Option<String>,
    pub pid: u32,
    pub state: ProcessLifecycleState,
    pub started_at_unix_ms: i64,
    pub log_file_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ProcessStopResult {
    pub run_id: String,
    pub stopped: bool,
    pub exit_code: Option<i32>,
}

// ── 5. AuthProvider / LoaderInstaller / JarMetaParser / ModSourceProvider DTOs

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

#[derive(Debug, Clone)]
pub struct LoaderVersionInfo {
    pub loader_version: String,
    pub mc_version: String,
    pub stable: bool,
    pub released_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoaderInstallRequest {
    pub mc_version: String,
    pub loader_version: String,
    pub pool_dir: PathBuf,
    pub java_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct InstalledLoaderProfile {
    pub loader: LoaderKind,
    pub loader_version: String,
    pub main_class: String,
    pub libraries: Vec<PathBuf>,
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
    pub recommended_companion_mods: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepEdgeKind { Depends, Optional, Conflicts, OrderingBefore, OrderingAfter }

#[derive(Debug, Clone)]
pub struct ParsedDepEdge {
    pub target_mod_id: String,
    pub kind: DepEdgeKind,
    pub version_range: String,
}

#[derive(Debug, Clone)]
pub struct ParsedModEntry {
    pub mod_id: String,
    pub version: String,
    pub display_name: Option<String>,
    pub provides: Vec<String>,
    pub edges: Vec<ParsedDepEdge>,
}

#[derive(Debug, Clone)]
pub struct ParsedJarMeta {
    pub loader: LoaderKind,
    pub mods: Vec<ParsedModEntry>,
    pub nested_jar_paths: Vec<String>,
    pub top_level_packages: Vec<String>,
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

#### A. 5 个核心单实例 Service Trait（`crates/dmc-kernel/src/services.rs`）

```rust
// crates/dmc-kernel/src/services.rs
use std::path::{Path, PathBuf};
use async_trait::async_trait;
use dmc_protocol::{DmcError, InstanceConfigPatch};
use tokio_util::sync::CancellationToken;
use crate::types::{
    BoxByteStream, CreateSnapshotRequest, DownloadBatchReport, DownloadBatchRequest,
    DownloadItem, HttpBytesResponse, HttpRequest, InstanceMutationReceipt, InstanceRecord,
    InstanceWriteGuard, ProcessStopResult, RollbackPreflightReport, RollbackRequest,
    RollbackResult, RunningProcessInfo, SanitizedProxyConfig, SnapshotSummary, TargetScope,
    TrashEntryRef, TrashGcReport, TrashMoveRequest,
};

// ── 1. NetClientService (由 core.net 提供) ───────────────────────────────────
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

// ── 2. DownloadService (由 download.core 提供) ───────────────────────────────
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

// ── 3. SnapshotTrashService (由 core.snapshot 提供) ──────────────────────────
/// 轻快照 + 同盘原子回收区总控：优先保本地绝版 Mod（has_remote_source = 0），
/// 回滚前强制预检（缺文件一字节不动返回 ROLLBACK_MISSING_FILES），写盘走 WAL 事务（INV-07）。
///
/// 【零循环依赖铁律】写方法全部显式接收由调用方获取的 `&InstanceWriteGuard` 能力令牌，
/// 并直接通过 L0 `CoreServices.db` 在 WAL `DONE` 事务内原子递增 `instances.mutation_rev`，
/// 因此 `core.snapshot` **绝对不依赖** `InstanceDirectoryService`（严格保持 §4 单向依赖图）。
#[async_trait]
pub trait SnapshotTrashService: Send + Sync + 'static {
    async fn create_snapshot(
        &self,
        req: CreateSnapshotRequest,
        cancel: CancellationToken,
    ) -> Result<SnapshotSummary, DmcError>;

    /// 同盘原子 rename 移入 `<DataRoot>/trash/blobs/`（Windows 杀软短占自动指数退避重试）；
    /// 必须出示目标正式实例的 `&InstanceWriteGuard` 并校验 `guard.instance_id() == req.original_instance_id`。
    async fn move_to_trash(
        &self,
        guard: &InstanceWriteGuard,
        req: TrashMoveRequest,
    ) -> Result<TrashEntryRef, DmcError>;

    /// 断网优先从本地回收区按 sha256 0ms 还原文件至目标正式实例（未命中返回 Ok(false)）；
    /// 必须出示目标正式实例的 `&InstanceWriteGuard` 能力令牌。
    async fn restore_from_trash(
        &self,
        guard: &InstanceWriteGuard,
        sha256: &str,
        dest_path: &Path,
    ) -> Result<bool, DmcError>;

    /// 回滚前完整性预检（只读不改文件）：列明可回收区还原、需联网重下、及绝版缺失文件清单
    async fn preflight_rollback(
        &self,
        instance_id: &str,
        snapshot_id: &str,
    ) -> Result<RollbackPreflightReport, DmcError>;

    /// 执行 WAL 事务回滚；必须出示目标实例 `&InstanceWriteGuard`；
    /// 若缺绝版文件且 `req.allow_skip_missing == false`，立即返回 `ErrorCode::ROLLBACK_MISSING_FILES`（一字节不动）；
    /// 成功提交 `DONE` 时在同一 SQLite 事务内原子使 `instances.mutation_rev += 1`。
    async fn execute_rollback(
        &self,
        guard: &InstanceWriteGuard,
        req: RollbackRequest,
        cancel: CancellationToken,
    ) -> Result<RollbackResult, DmcError>;

    /// 按 2GB / 14天上限清理回收区，严格优先淘汰 `has_remote_source = 1` 条目
    async fn run_trash_gc(&self) -> Result<TrashGcReport, DmcError>;
}

// ── 4. InstanceDirectoryService (由 instance.core 提供) ──────────────────────
/// 实例目录真值、配置原子读写、单调递增 `mutation_rev` 与每实例写锁总管。
/// 通过类型系统强制要求调用方先持有 `&InstanceWriteGuard` 才能更新配置或递增版本号（守住 INV-08）。
#[async_trait]
pub trait InstanceDirectoryService: Send + Sync + 'static {
    /// 读取实例真值（以 `instance.toml` 为准并带当前 SQLite `mutation_rev` 与健康状态）
    async fn get_instance(&self, instance_id: &str) -> Result<InstanceRecord, DmcError>;

    /// 解析正式实例或隔离副本的规范化根路径（供 workspace / jar.inspector / mod.manager 透明复用）
    async fn resolve_target_root(&self, target: &TargetScope) -> Result<PathBuf, DmcError>;

    /// 获取该正式实例的独占异步写锁（同实例写串行，不同实例可并发），返回 `InstanceWriteGuard` 能力令牌。
    /// - 实例处于 WAL 恢复期：返回 `INSTANCE_RECOVERING`；
    /// - 实例处于持久恢复故障态：返回 `RECOVERY_FAILED`；
    /// - 正式实例正运行游戏且 `allow_while_running == false`：返回 `INSTANCE_BUSY`。
    async fn acquire_write_lock(
        &self,
        instance_id: &str,
        allow_while_running: bool,
        cancel: CancellationToken,
    ) -> Result<InstanceWriteGuard, DmcError>;

    /// 严格按 `STORAGE_SCHEMA.md` §2.3 三步写前预递增协议原子更新 `instance.toml`：
    /// 1. 写盘前先在 SQLite `BEGIN IMMEDIATE` 预递增 `instances.mutation_rev += 1`（闭合崩溃窗口，守住 INV-08）；
    /// 2. 经 `fs_atomic` 原子落盘 `instance.toml`（临时文件 `sync_all` + 原子替换 + 父目录 `fsync`/`ReplaceFileW`）；
    /// 3. 重算受管目录树轻量指纹 `content_fingerprint` 并同步刷新 SQLite `instances` 元数据列。
    async fn update_config(
        &self,
        guard: &InstanceWriteGuard,
        patch: InstanceConfigPatch,
    ) -> Result<InstanceMutationReceipt, DmcError>;

    /// 常规正式实例写操作（`mod.manager` / `workspace` 等）**写盘前**必须先调用本方法：
    /// 在 SQLite `BEGIN IMMEDIATE` 事务中原子预递增 `instances.mutation_rev = mutation_rev + 1` 并返回新版本号
    /// （类型与 SQLite `INTEGER` 及 `HARNESS_SPEC.md` `instance_mutation_rev: i64` 统一，值恒 `>= 0`），
    /// 确保即使在落盘瞬间断电，旧聊天撤回卡片也已立即失效（守住 INV-08，闭合单文件崩溃窗口）。
    async fn pre_bump_mutation_rev(
        &self,
        guard: &InstanceWriteGuard,
    ) -> Result<i64, DmcError>;

    /// 常规正式实例文件通过 `fs_atomic` 落盘**完成后**调用：
    /// 重算受管目录树（`instance.toml`、`mods/`、`config/` 等）轻量指纹 `content_fingerprint` 并提交入 SQLite `instances`，
    /// 与 `STORAGE_SCHEMA.md` §2.3 启动对账巡检形成闭环。
    async fn commit_content_fingerprint(
        &self,
        guard: &InstanceWriteGuard,
    ) -> Result<(), DmcError>;

    async fn get_mutation_rev(&self, instance_id: &str) -> Result<i64, DmcError>;
    async fn get_health_state(&self, instance_id: &str) -> Result<InstanceHealthState, DmcError>;
    async fn is_recovering(&self, instance_id: &str) -> Result<bool, DmcError>;
}

// ── 5. ProcessRegistryService (由 mc.launch 提供) ────────────────────────────
/// 多开游戏进程注册表：以独立 `run_id` 追踪全部脱管 JVM 子进程，
/// 供 `log.read`、`crash.analyzer`、`InstanceDirectoryService` 与塔台 30s 空闲自退/更新协调查询。
#[async_trait]
pub trait ProcessRegistryService: Send + Sync + 'static {
    /// 按 `run_id` 查询进程存活状态、退出码与脱敏日志路径（`log.read` / `crash.analyzer` 核心依赖）
    fn get_run(&self, run_id: &str) -> Option<RunningProcessInfo>;

    /// 按 `instance_id` 列出该实例当前全部存活进程（多开支持与 `INSTANCE_BUSY` 判定依据）
    fn list_by_instance(&self, instance_id: &str) -> Vec<RunningProcessInfo>;

    /// 快速判定某正式实例是否有存活游戏进程
    fn has_active_process(&self, instance_id: &str) -> bool;

    /// 返回全局存活游戏进程总数（塔台 30s 空闲退场与 `kernel.shutdown_for_update` 守门依据）
    fn active_run_count(&self) -> usize;

    /// 优雅关闭或强制终止指定 `run_id` 的游戏进程
    async fn stop_run(
        &self,
        run_id: &str,
        force_kill: bool,
        cancel: CancellationToken,
    ) -> Result<ProcessStopResult, DmcError>;
}
```

#### B. 5 个多实现 Extension Trait（`crates/dmc-kernel/src/extensions.rs`）

```rust
// crates/dmc-kernel/src/extensions.rs
use std::collections::BTreeMap;
use async_trait::async_trait;
use dmc_protocol::{DmcError, LoaderKind};
use tokio_util::sync::CancellationToken;
use crate::types::{
    AccountRecord, AuthKind, AuthLoginFlow, ContentProjectDetail, ContentSearchPage,
    ContentSearchQuery, ContentVersionFile, HashAlgo, InstalledLoaderProfile,
    LaunchAuthPayload, LoaderInstallRequest, LoaderVersionInfo, MirrorLatency,
    MirrorUrlRequest, ParsedJarMeta, RefreshedAccountSummary, RewrittenUrl,
    VersionResolveQuery,
};

// ── 1. DownloadMirror (由 download.mirror.mojang / bmclapi 等实现) ───────────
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

// ── 3. LoaderInstaller (由 loader.fabric / neoforge / forge / quilt 实现) ────
/// 模组加载器安装扩展：把各家差异完全关在各自插件里，向外输出统一的运行清单补丁。
#[async_trait]
pub trait LoaderInstaller: Send + Sync + 'static {
    fn loader_kind(&self) -> LoaderKind;

    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> Result<Vec<LoaderVersionInfo>, DmcError>;

    /// 通过 `DownloadService` 把依赖库拉进 `<DataRoot>/pool/libraries/` 并执行必要处理器，
    /// 返回启动参数补丁及推荐伴生前置提示（如 Fabric -> `fabric-api`，Quilt -> `qsl`）。
    async fn install(
        &self,
        req: LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> Result<InstalledLoaderProfile, DmcError>;
}

// ── 4. JarMetaParser (由 jar.meta.fabric / quilt / neoforge / forge 实现) ────
/// 只读 ZIP 索引接口：严禁把几百 MB 的 .jar 解压到硬盘，仅按文件名读取几 KB 元数据（INV-11）。
pub trait ReadOnlyZipIndex: Send + Sync {
    fn contains_entry(&self, entry_path: &str) -> bool;
    fn read_entry_bytes(&self, entry_path: &str, max_bytes: usize) -> Result<Vec<u8>, DmcError>;
    /// 列举 .class 顶层包名，供 crash.analyzer 堆栈反查高度嫌疑 Mod
    fn collect_top_level_packages(&self) -> Vec<String>;
}

/// 同步 CPU 解析扩展（由 `jar.inspector` 在并行线程池中调用）：
/// 解析单层 .jar 元数据并返回内嵌套娃路径 `nested_jar_paths`，由总管递归展开最多 3 层并建图。
pub trait JarMetaParser: Send + Sync + 'static {
    fn loader_kind(&self) -> LoaderKind;
    /// O(1) 快速嗅探（如是否存在 `fabric.mod.json`、`META-INF/neoforge.mods.toml` 等）
    fn can_parse(&self, zip: &dyn ReadOnlyZipIndex) -> bool;
    /// 解析出 Mod 条目（含 `provides` 别名与 `Depends/Optional/Conflicts/Ordering` 四类边）及内嵌子包路径
    fn parse(&self, zip: &dyn ReadOnlyZipIndex) -> Result<ParsedJarMeta, DmcError>;
}

// ── 5. ModSourceProvider (由 content.modrinth / Phase 2 content.curseforge 实现)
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
3. **保住 90%+ 前缀缓存（守住 INV-09）**：
   * Rust 的 `HashMap` 遍历顺序随机，一旦转成 JSON 会把前缀缓存砸成 0%。`CommandRegistry` 内部**严禁使用 `HashMap`**，统一使用 **`BTreeMap`** 按指令 `id` 字典序注册；所有 `schemars` 导出的 JSON Schema 递归按 `BTreeMap` 键序规范化后再缓存冻结字节；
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

pub struct CommandExecContext {
    pub req_id: String,
    pub caller: String, // "gui" | "cli" | "harness" | "external_plugin"
    pub idempotency_key: Option<String>,
    pub core: Arc<CoreServices>,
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
| `mod.install` | `CoreTool` | `Mutating` | `true` | `"instance:<id>"` 或 `"clone:<id>"` | 提取 `mods/` 路径：改副本或正式 `mods/` → **Level 1**（正式实例自动打快照） |
| `workspace.edit_file` | `CoreTool` | `Mutating` | `true` | `"instance:<id>"` 或 `"clone:<id>"` | 改 `config/` → **Level 1**；改 `instance.toml [hooks]` → **Level 2**；改正式 `saves/` → **Level 3**；任何越出沙盒路径 → **直接硬拒 `SANDBOX_VIOLATION`** |
| `saves.delete` | `Hidden` | `Mutating` | `true` | `"instance:<id>"` | 置 `modifies_or_deletes_saves = true` → 强制 **Level 3**（必须真 GUI 60s 红框审批） |
| `kernel.set_data_root` | `Hidden` | `Mutating` | `true` | `"global"` | 置 `host_filesystem_operation = true` → 独立宿主机路径校验 + **Level 3** |
| `mc.stop` | `CoreTool` | `TransientControl` | `false` | `"instance:<id>"` | 瞬态停机控制信号，不打快照、不进幂等重放表 → **Level 1** |
| `ui.set_theme` | `Hidden` | `TransientControl` | `false` | `"global"` | 纯界面外观瞬态设置，绝不污染 AI 工具集 → **Level 1** |

---

### 8.4 热卸载与级联 `PENDING` 的并发锁顺序铁律（防死锁零残留）

**大白话先懂**：写异步 Rust 最隐蔽的两颗死锁炸弹分别是——
1. **攥着注册表写锁去 `.await` 等插件收尾**：只要正在收尾的子任务顺手读一下注册表，主协程攥写锁等子任务、子任务等读锁，瞬间死锁；
2. **攥着生命周期大锁去同步执行插件的扩展监听回调或允许 `on_dispose` 重入开关插件**：回调里只要触发一次启停插件，就会立刻在 `lifecycle_op_lock` 上自我卡死！

**根治铁律：拆锁 + 锁外异步通知 + 严禁 `on_dispose` 重入**，立下 5 条绝不违背的并发纪律：
1. **绝对严禁跨任何 `.await` 持有 `registry`（插件注册表）的读锁或写锁**（强制使用同步短锁 `parking_lot::RwLock`，靠 Rust 编译器 `!Send` 在编译期拦死跨 `.await` 持锁！）；
2. **Drain 前必须先 `close()` 任务追踪器，并独立保存 `Vec<AbortHandle>`**：`tokio_util::task::TaskTracker` 的 `wait()` 只有在调用 `close()` 关闭准入后才会返回，且它本身不提供 `abort_all()`——因此每个插件必须用 `PluginTaskGroup` 同时保存 `TaskTracker` 与 `Vec<AbortHandle>`，超时后遍历 `AbortHandle::abort()` 真正强杀卡死任务；
3. **`watch_extensions` 变更回调严禁在 `registry` 或 `lifecycle_op_lock` 锁内同步执行**：撤销扩展时仅将 `(watchers, ExtensionChangeEvent::Removed)` 投递到内核专属的**独立异步通知通道（`ext_notify_tx`）**，由独立后台协程在**完全不持有 `registry` 与 `lifecycle_op_lock`** 的上下文中派发给订阅方（如 `download.core`）；
4. **`on_dispose` 必须为轻量同步本地收尾（关文件句柄、关本地端口监听等），绝对禁止重入 `enable_plugin` / `disable_plugin` 或阻塞等待 `lifecycle_op_lock`**（内核在执行 `on_dispose` 前置线程/任务局部标志 `IN_ON_DISPOSE`，若发现非法重入直接报错拒绝防自锁）；
5. **全局统一加锁顺序（Lock Hierarchy）**：
   `① lifecycle_op_lock (tokio::sync::Mutex, 可跨 .await 串行化启停事务)` → `② registry (parking_lot::RwLock, 微秒级纯内存短锁)` → （放锁）→ `③ 业务级锁（如 InstanceWriteGuard / SQLite）`。严禁反向加锁。

#### 禁用插件与级联 `PENDING` 的严格 5 阶段执行流

```text
[阶段 1 · 短写锁算逆拓扑 & close 准入] ──▶ [阶段 2 · 触发根 Cancel] ──▶ [阶段 3 · 无锁限时 Drain + AbortHandle]
                                                                                          │
[阶段 5 · 短写锁提交、放锁落盘广播] ◀──────────── [阶段 4 · 严格按登记逆序 LIFO 清理 EffectScope]
```

1. **阶段 1 · 获取串行事务锁 & 短持写锁计算逆拓扑清单并关闭任务准入（0 `.await`）**：
   * `let op_guard = self.lifecycle_op_lock.lock().await;`（保证同一时刻只有一个启/停/重算事务在跑）；
   * 短锁 `self.registry.write()`：
     * 若目标插件 `critical == true`，立刻解锁并返回 `PluginError::CriticalPluginLocked`；
     * 沿强依赖图 `requires` 算出**完整逆拓扑停用列表** `deactivate_order = [最下游子插件, ..., 中间依赖插件, 目标插件]`（保证永远先停下游、后停上游）；
     * 将 `deactivate_order` 中所有活跃插件标记为内部过渡态 `Stopping`（指令网关与 `list_extensions` 立即可见，对新请求直接拒回 `PLUGIN_INACTIVE`），同时调用每个插件的 `tasks.close()` 阻止 Drain 期间再派生新后台任务；
     * 从注册表取出各插件的根 `CancellationToken`、`PluginTaskGroup`（含 `TaskTracker` 与 `Vec<AbortHandle>`）和 `EffectScope` 清理栈；
   * **立刻释放 `registry` 写锁！**
2. **阶段 2 · 触发各插件根 `CancellationToken`（无注册表锁）**：
   * 按 `deactivate_order` 逆拓扑顺序逐个调用 `root_token.cancel()`；
   * 该插件注册的所有多实现扩展独立令牌 `ext_token` 作为 child token 自动同步取消（热关 `download.mirror.bmclapi` 时瞬间切断 BMCLAPI 在途连接，其余下载源不受任何影响）。
3. **阶段 3 · 释放锁并限时等待在途任务收尾（Drain，可 `.await`）**：
   * 在**完全不持有 `registry` 锁**的前提下，按 `deactivate_order` 对每个插件（其 `tasks.close()` 已在阶段 1 完成）执行 `tokio::time::timeout(DRAIN_TIMEOUT, unit.tasks.wait()).await`（默认 `3_000ms`）；
   * 若超时仍未退出，记录脱敏告警日志并调用 `unit.tasks.abort_remaining()` 遍历全部已保存的 `AbortHandle` 强制终止，随后做短暂宽限等待确认收尾。
4. **阶段 4 · 严格按实际登记顺序逆序（LIFO）执行 `EffectScope` 清理（守住 INV-03）**：
   * 按 `deactivate_order`（最下游 → 目标插件）依次清理每个插件的 `EffectScope`；
   * **唯一清理顺序准则**：单个插件内部**严格按照各资源在 `apply()` 中实际登记的逆序（LIFO）逐项弹栈撤销**（例如按常见登记习惯通常依次撤下后登记的 `on_dispose`、UI Slot、事件监听、Command、Extension、Singleton 服务，但该列举仅作示意，内核不按资源类别硬编码重排，严格忠于登记压栈逆序！）；
   * 撤销 Extension 时，短锁从扩展列表摘除该条目并收集待发事件，推入 `pending_ext_notifications`（供独立异步通道在 `lifecycle_op_lock` 之外派发，绝不在锁内同步调用订阅者）；
   * 每条清理回调在 `IN_ON_DISPOSE` 重入防护与 `std::panic::catch_unwind` 包裹下执行，即便某个插件的 `on_dispose` 异常 panic 也绝不中断剩余 LIFO 清理，保证零残留。
5. **阶段 5 · 原子更新最终状态、释放锁、投递异步扩展通知并广播 `kernel.capabilities`**：
   * 短锁 `self.registry.write()`：将目标插件置为 `PluginState::Disabled`，将其所有被级联停用的强依赖下游置为 `PluginState::Pending`，并生成按字典序稳定的 `CapabilitiesSnapshot`（`active_plugins` 字典序、`ui_slots` 按 `(slot, order, plugin_id)` 排序）→ **释放 `registry` 写锁**；
   * 原子写入 `plugins.toml`（临时文件 `fsync` + 父目录 `fsync` / `ReplaceFileW`）；
   * 释放 `op_guard`（`lifecycle_op_lock`），紧接着将 `pending_ext_notifications` 送入独立异步扩展通知通道（唤醒 `download.core` 等订阅者在完全无生命周期锁的环境中切源或转 `PAUSED_NO_MIRROR`），并通过 L0 `EventBus` 广播最新 `kernel.capabilities`。

```rust
// crates/dmc-kernel/src/lifecycle.rs（Wave 0 并发锁与 Drain 精确骨架）
use std::time::Duration;
use parking_lot::Mutex;
use tokio::task::AbortHandle;
use tokio_util::task::TaskTracker;

const DRAIN_TIMEOUT: Duration = Duration::from_millis(3_000);
const ABORT_GRACE: Duration = Duration::from_millis(500);

/// 插件受管后台任务组：同时维护 `TaskTracker` 与显式 `Vec<AbortHandle>`，
/// 确保 `close()` 先于 `wait()` 且超时后能真正强杀卡死任务。
pub struct PluginTaskGroup {
    tracker: TaskTracker,
    abort_handles: Mutex<Vec<AbortHandle>>,
}

impl PluginTaskGroup {
    pub fn close(&self) {
        self.tracker.close();
    }

    pub async fn wait(&self) {
        self.tracker.wait().await;
    }

    pub fn abort_remaining(&self) {
        for handle in self.abort_handles.lock().drain(..) {
            handle.abort();
        }
    }
}

pub async fn disable_plugin(&self, target_id: &str) -> Result<(), PluginError> {
    // ① 串行化全部生命周期操作（唯一允许跨 .await 的生命周期锁）
    let op_guard = self.lifecycle_op_lock.lock().await;

    // ── 阶段 1：微秒级短写锁，算逆拓扑清单、关路由闸门并 close 任务准入 ──
    let plan: Vec<DeactivateUnit> = {
        let mut reg = self.registry.write();
        reg.ensure_mutable_non_critical(target_id)?;
        let reverse_topo_ids = reg.compute_reverse_topo_dependents(target_id);
        let units = reg.mark_stopping_and_take_handles(&reverse_topo_ids);
        for unit in &units {
            unit.tasks.close(); // 必须在 wait() 之前关闭准入！
        }
        units
    }; // ◀── registry 写锁在此处严格释放，绝不跨越任何 .await！

    // ── 阶段 2：按逆拓扑顺序触发根 CancellationToken（同步取消扩展子令牌） ──
    for unit in &plan {
        unit.root_token.cancel();
    }

    // ── 阶段 3：完全无 registry 锁，限时等待在途任务收尾，超时走 AbortHandle 强杀 ──
    for unit in &plan {
        if tokio::time::timeout(DRAIN_TIMEOUT, unit.tasks.wait()).await.is_err() {
            tracing::warn!(plugin_id = unit.plugin_id, "plugin drain timeout; aborting remaining tasks");
            unit.tasks.abort_remaining();
            let _ = tokio::time::timeout(ABORT_GRACE, unit.tasks.wait()).await;
        }
    }

    // ── 阶段 4：逆拓扑 + 单插件内严格按登记逆序（LIFO）清理 EffectScope ──
    // 注意：on_dispose 在重入防护 + catch_unwind 下仅做本地同步清理；
    // 扩展移除事件先收集到 pending_ext_notifications，严禁在锁内同步回调！
    let mut pending_ext_notifications = Vec::new();
    for mut unit in plan {
        while let Some(effect) = unit.effect_scope.pop_lifo() {
            if let Some(notify) = effect.dispose_lifo_isolated(&self.registry) {
                pending_ext_notifications.push(notify);
            }
        }
    }

    // ── 阶段 5：原子提交最终状态（目标 DISABLED，下游 PENDING）并落盘 ──
    let capabilities = {
        let mut reg = self.registry.write();
        reg.commit_disabled_and_cascade_pending(target_id);
        reg.build_capabilities_snapshot()
    }; // ◀── 释放 registry 写锁后再做磁盘持久化

    self.core.config.persist_plugin_enabled(target_id, false).await?;

    // 释放 lifecycle_op_lock 后，再通过独立异步通道派发扩展变更通知并广播能力快照，彻底杜绝自锁
    drop(op_guard);
    for notify in pending_ext_notifications {
        let _ = self.ext_notify_tx.send(notify);
    }
    self.core.events.publish("kernel.capabilities", capabilities);
    Ok(())
}
```
