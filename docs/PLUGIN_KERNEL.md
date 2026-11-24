---
doc_id: plugin-kernel
title: 插件底座与代码结构规格
phase: [1, 3]
audience: [human, agent]
applies_to_crates: [dmc-kernel, dmc-daemon, desktop]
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

### 防混乱铁律（单向依赖）
* `dmc-protocol` 是最底层的“普通话词典”，谁都能用，但它不依赖任何人；
* 四个业务插件包（`infra` / `mc` / `content` / `harness`）之间**尽量不直接互相引用代码**，要找别人帮忙统一通过内核总台（服务接口或统一指令）沟通；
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
* 提供的服务接口（`provide_service`）→ 关闭时自动撤下；
* 注册的指令/AI 工具（`register_command`）→ 关闭时自动注销并通知更新说明书；
* 订阅的广播事件（`on_event`）→ 关闭时自动退订；
* 启动的后台小任务（`spawn_task`）→ 关闭时自动发取消信号让它停手退出；
* 挂在界面的 UI 插槽（`register_ui_slot`）→ 关闭时立刻通知前端拆掉对应界面；
* 自定义收尾（`on_dispose`）→ 比如关文件、释放声卡。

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

[plugins."ui.bgm"]
enabled = false  # 关掉后，首页左下角音乐条立刻消失并释放音频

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
     "active_plugins": ["ui.theme", "ui.bgm", "harness.core", "content.modrinth"],
     "ui_slots": [
       { "slot": "home.left_bottom", "widget_id": "bgm.mini_player", "plugin_id": "ui.bgm", "order": 10 },
       { "slot": "topbar.right", "widget_id": "harness.drawer_toggle", "plugin_id": "harness.core", "order": 20 }
     ]
   }
   ```
2. React 前端提前在界面几个固定位置留好“插槽”（比如顶栏右侧、首页左下角、实例页签栏），只渲染名单里出现的组件。名单里把 `bgm.mini_player` 一删，前端立刻拆掉音乐条并停掉声音，干干净净。

---

## 7. 第三期外部插件口（L2 独立进程扩展）

以后做独立联机插件或社区插件，不需要用 Rust 重新编译整个启动器：外部插件作为独立小进程跑起来，用标准 **JSON-RPC / MCP 协议** 跟塔台握手，报上自己提供哪些指令和界面插槽。塔台给它套一层普通 L1 代理外壳——**它同样受安全门禁和 5 出口脱敏监管，而且万一外部插件自己崩了，只会把代理标为 `FAILED`，绝不会把主启动器带崩**。
