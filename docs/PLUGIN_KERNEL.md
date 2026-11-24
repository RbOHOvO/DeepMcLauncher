---
doc_id: plugin-kernel
title: 代码架构、核心模块与扩展接口规格
phase: [1, 3]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 代码架构、核心模块与扩展接口（v1.0 精简版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[AI 怎么干活](./WORKFLOWS.md) · 下一篇：[通信接口与 CLI](./PROTOCOL.md)
>
> **⚡ 30 秒看懂本篇**：
> * **4 包极简分工**：整个项目只有 4 个 Rust/前端代码包（`dmc-core` / `dmc-ai` / `dmc-cli` / `apps/desktop`）；`dmc-core` 零 AI 代码，编译期硬保不配 AI 也能 100% 玩转全部启动器功能。
> * **模块 + 4 个轻接口 + 配置开关**：砍掉重型微内核与热卸载状态机，只保留 4 个真正有多实现的普通 Rust `trait`；开关镜像/AI/DoH 直接改 `config.toml`，下载中途关 BMCLAPI 几行代码取消令牌切回官方源，零死锁。
> * **桌面内嵌核心 + 远期 MCP**：Tauri 桌面端直调 Rust 核心并顺手暴露轻量本机 HTTP API 给 `dmc` CLI；Phase 3 第三方扩展直接走标准 MCP 协议。

> [!IMPORTANT]
> **前后端命名边界（全项目统一）**：
> 前端中文界面按国内玩家习惯将单个整合包/游戏环境展示为 **「版本」**（如「新建版本」「版本管理」）；但**后端所有 Rust 模块、结构体、指令名（`instance.*`）、目录路径（`instances/<instance_id>/`）与字段（`instance_id`、`mutation_rev`）一律保持 `instance` 语义不变**，避免与 Minecraft 官方游戏版本号 `mc_version`（如 `"1.21.1"`、`"26.1"`）混淆。

---

## 1. 4 个代码包怎么分？（Cargo Workspace 目录树）

不再把代码拆成 9 个包或 40 多个独立插件，而是整理成 **4 个职责分明的包**，编译飞快、一眼看清每个文件在哪，也天然支持多 Agent 按子目录并行开发：

```text
deep-mc-launcher/
├── Cargo.toml                  # Cargo Workspace 总配置
├── crates/
│   ├── dmc-core/               # 1. 核心引擎库（零 AI 依赖！编译期硬保 INV-01 无 AI 完整可用）
│   │   └── src/
│   │       ├── lib.rs          # 核心门面 AppCore 与公共类型导出
│   │       ├── error.rs        # 统一错误类型 DmcError 与标准 ErrorCode
│   │       ├── storage/        # 双根目录路径、config.toml、instance.toml 真值、4 表 SQLite、轻快照/回收区、隔离副本
│   │       ├── security/       # 沙盒路径规范化校验、credentials.enc 加密箱、5 出口脱敏器、动态三级风控
│   │       ├── net/            # HTTP/代理/DoH 客户端、100ms 节流多源下载器、DownloadMirror（官方 / BMCLAPI）
│   │       ├── auth/           # 账号总管 + AuthProvider（离线 / 微软双模式 / 外置 Yggdrasil）
│   │       ├── java/           # 元数据驱动 Java 探测与安装（覆盖至 Java 25 / Mac Rosetta 2）
│   │       ├── mc/             # 版本清单、共享池、ModLoader（5 大核心）、实例管理、多开启动与 50ms 日志流
│   │       └── content/        # JarMetaParser（4 大解析 + 3 层套娃体检）、中文 FTS、Modrinth、0 AI 补前置、15 类离线崩报
│   ├── dmc-ai/                 # 2. 内置 AI 工作台（单向依赖 dmc-core）
│   │   └── src/                # JSONL 日记、BTreeMap 确定性工具集、artifact.read、思考链适配回放、压缩、熔断、撤回锚点
│   └── dmc-cli/                # 3. 轻量命令行工具 `dmc`（单向依赖 dmc-core）
│       └── src/                # 桌面开着调本机 HTTP API，桌面没开抢 app.lock 直调内嵌 dmc-core
└── apps/
    └── desktop/                # 4. Tauri v2 桌面端 + React 19 界面
        ├── src-tauri/          # 内嵌 dmc-core + dmc-ai + 轻量本机 HTTP JSON API（供 dmc CLI 连接）
        └── src/                # React 19 + Tailwind CSS 新构成主义界面
```

### 单向依赖铁律（守住 INV-01 & INV-02）

```text
          ┌──────────────▶ dmc-core（零 AI 依赖，100% 传统启动器能力）◀──────────────┐
          │                            ▲                                              │
       dmc-ai                          │                                           dmc-cli
          │                            │                                      (直调或走本机 HTTP)
          └──────────────▶ apps/desktop/src-tauri（桌面内嵌核心 + 本机 HTTP）◀────────┘
```

* **`dmc-core` 零 AI 依赖**：`crates/dmc-core/Cargo.toml` 严禁引入 `dmc-ai` 或任何大模型 SDK，从编译期保证不配 AI 时全部传统功能 100% 独立可用；
* **`dmc-ai` 与 `dmc-cli` 互不引用**：两者只单向依赖 `dmc-core`；
* **桌面端唯一总装**：`apps/desktop/src-tauri` 直接在进程内持有 `Arc<AppCore>` 与 `Arc<AiWorkbench>`，React 前端通过 Tauri 原生 `invoke`/`emit` 直通 Rust，彻底告别独立守护进程与复杂的进程反查代码。

---

## 2. 为什么不用微内核？（清晰模块 + 4 个轻接口）

**大白话先懂**：一个桌面启动器，真正存在“多家不同实现、需要统一调度”的地方其实只有 **4 处**（下载源、登录方式、模组加载器、JAR 元数据解析器）。用 4 个最普通的 Rust `trait` 把变化关进各自文件里，其余功能直接用清晰模块 + `AppCore` 结构体持有即可——代码量砍掉 70%，没有生命周期状态机、没有动态 `TypeMap`、没有锁顺序死锁，高中生和 AI Agent 都能一眼读懂。

### `dmc-core` 锁定的 4 个核心扩展 Trait

| Trait 名称 | 所在模块 | Phase 1 内置实现 | 谁来统一调度？ |
| :--- | :--- | :--- | :--- |
| **`DownloadMirror`** | `dmc_core::net::mirror` | `MojangMirror`（官方源）、`BmclapiMirror`（国内加速） | `dmc_core::net::Downloader` |
| **`AuthProvider`** | `dmc_core::auth` | `OfflineAuth`、`MicrosoftAuth`、`YggdrasilAuth` | `dmc_core::auth::AuthManager` |
| **`ModLoader`** | `dmc_core::mc::loader` | `VanillaLoader`、`FabricLoader`、`NeoForgeLoader`、`ForgeLoader`、`QuiltLoader` | `dmc_core::mc::Installer` |
| **`JarMetaParser`** | `dmc_core::content::parser` | `FabricParser`、`QuiltParser`、`NeoForgeParser`、`ForgeParser` | `dmc_core::content::Inspector` |

> **统一错误约定**：4 个 Trait 与 `dmc-core` 全部对外方法统一返回 `Result<T, DmcError>`（定义在 `dmc-core/src/error.rs`，字段为 `{ code, message, retryable, hint }`，与 [PROTOCOL.md](./PROTOCOL.md) 保持 100% 一致）；所有敏感令牌统一包装为 `RedactedSecret`（`Debug`/`Display` 恒输出 `<REDACTED:secret>`）。

```rust
// ── 1. 下载镜像接口（crates/dmc-core/src/net/mirror.rs） ────────────────────
pub trait DownloadMirror: Send + Sync {
    fn id(&self) -> &'static str;                   // "mojang" | "bmclapi"
    fn is_official(&self) -> bool;                  // 404/5xx/哈希错时优先回退官方源
    fn max_concurrency(&self) -> usize;             // 遵守 BMCLAPI 礼貌并发上限
    /// 返回 None 表示该镜像不覆盖此资源，自动顺延下一个活跃源
    fn rewrite_url(&self, original_url: &str, kind: AssetKind) -> Option<String>;
}

// ── 2. 登录认证接口（crates/dmc-core/src/auth/mod.rs） ──────────────────────
#[async_trait::async_trait]
pub trait AuthProvider: Send + Sync {
    fn kind(&self) -> AuthKind;                     // Offline | Microsoft | Yggdrasil
    async fn begin_login(&self, params: LoginParams, cancel: CancellationToken)
        -> Result<LoginFlow, DmcError>;
    async fn refresh(&self, account: &AccountMeta, cancel: CancellationToken)
        -> Result<AccountMeta, DmcError>;
    /// 返回启动参数；令牌经 `dmc_core::security` 加密存入 credentials.enc 并立即入脱敏词典
    async fn prepare_launch_auth(&self, account: &AccountMeta, cancel: CancellationToken)
        -> Result<LaunchAuthPayload, DmcError>;
}

// ── 3. 模组加载器安装接口（crates/dmc-core/src/mc/loader/mod.rs） ─────────────
#[async_trait::async_trait]
pub trait ModLoader: Send + Sync {
    fn kind(&self) -> LoaderKind;                   // Vanilla | Fabric | NeoForge | Forge | Quilt
    async fn list_versions(&self, mc_version: &str, cancel: CancellationToken)
        -> Result<Vec<LoaderVersion>, DmcError>;
    /// 下载运行库进 <DataRoot>/pool/libraries/，返回启动参数补丁及推荐前置（如 fabric-api / qsl）
    async fn install(&self, req: LoaderInstallReq, ctx: &InstallCtx, cancel: CancellationToken)
        -> Result<LoaderProfilePatch, DmcError>;
}

// ── 4. JAR 只读元数据解析接口（crates/dmc-core/src/content/parser.rs） ───────
/// 同步 CPU 接口：由 Inspector 在并行池调用，严禁解压整个 .jar 到硬盘；
/// Inspector 统一强制 3 层套娃递归与单树 64 MiB / 4,096 条防解压炸弹预算。
pub trait JarMetaParser: Send + Sync {
    fn loader_kind(&self) -> LoaderKind;
    fn can_parse(&self, zip: &dyn ReadOnlyZipIndex) -> bool;
    fn parse(&self, zip: &dyn ReadOnlyZipIndex) -> Result<ParsedJarMeta, DmcError>;
}
```

> **关于 `AppCore` 统一入口**：`dmc_core::AppCore` 内部直接持有 `paths`、`config`、`db`、`security`、`net`、`downloader`、`auth`、`java`、`instances`（含每实例写锁 `HashMap<String, Arc<Mutex<()>>>` 与 `active_runs` 查活）、`launcher`、`snapshots`、`inspector`、`crash_analyzer`。外部调用方（Tauri 命令、`dmc-ai` 工具、`dmc-cli`）直接调强类型 Rust 方法，省去一切字符串动态反射。

---

## 3. 配置开关怎么做到“秒切不翻车”？（`config.toml` + 轻量取消令牌）

不需要为开关功能设计插件卸载框架——所有玩家可在设置页切换的选项统一存在 `<AppDir>/config.toml`（原子写临时文件 + `rename` 落盘），内存用 `RwLock<AppConfig>` 实时刷新：

```toml
# <AppDir>/config.toml 节选（与设置页实时双向同步）
schema_version = 1
data_root = "/Users/player/DeepMinecraftData"

[network]
doh_enabled = false
mirror_priority = ["bmclapi", "mojang"]

[network.mirrors.bmclapi]
enabled = true

[network.mirrors.mojang]
enabled = true

[features]
ai_workbench = true      # 关闭后隐藏顶栏助手入口，不消耗任何 AI 资源
fun_kaomoji = true       # 趣味颜文字开关
paper_grain = true       # 纸感微噪点开关
```

### 下载中途关闭 BMCLAPI 怎么做到不断流？（守住 INV-08）
下载器 `Downloader` 为每个镜像维护一把独立的 `CancellationToken`（存在一个极轻的 `BTreeMap<&'static str, CancellationToken>` 里）：
1. 玩家在设置页关闭 `network.mirrors.bmclapi.enabled` → 写入 `config.toml` 并调用 `downloader.set_mirror_enabled("bmclapi", false)`；
2. 该方法立即触发 `bmclapi` 的 `CancellationToken::cancel()`：**只有正在连 BMCLAPI 的在途 HTTP 请求立刻中止**，正在连官方源的请求毫发无损；
3. 被中止的未完成分片/文件立刻被调度器重新放回队列，交由剩余活跃镜像（如 `mojang` 官方源）继续断点续传；
4. 只有当全部下载源都被关闭（活跃源数量为 `0`）时，保留 `.part` 临时碎片并将任务优雅暂停为 `PAUSED_NO_MIRROR`，重开任意源即可一键续传。

---

## 4. 前后端能力联动（轻量 UI Slot）与 Phase 3 扩展（MCP）

### 4.1 轻量 UI Slot（前端按配置开关显隐）
当玩家在设置页开关某个界面能力（例如关闭内置 AI 工作台，或 Phase 2 开启自定义首页壁纸）时，桌面端通过 Tauri 事件 `app:capabilities` 推送一张极简清单：

```json
{
  "features": {
    "ai_workbench": true,
    "custom_wallpaper": false
  },
  "ui_slots": [
    { "slot": "topbar.right", "widget_id": "ai.drawer_toggle", "order": 10 }
  ]
}
```

React 前端只在预留锚点（如 `topbar.right`、`home.background`、`instance.tabs`、`settings.sections`）按清单渲染对应组件——`ai_workbench` 一关，`ai.drawer_toggle` 立刻从清单移出，前端卸载组件，界面回到 100% 纯净无 AI 启动器形态。

### 4.2 Phase 3 生态扩展：直接拥抱标准 MCP 协议
不再自研重型外部进程插件代理框架。未来需要接入联机工具、KubeJS 辅助工具或社区第三方扩展时，直接支持标准 **MCP（Model Context Protocol）** 外部工具接入（同样受 `dmc_core::security` 沙盒边界与 5 出口脱敏保护，外部进程崩溃不影响主启动器）。

---

## 5. 多 Agent 并行开发领地边界（防撞车规则）

进入编码后（详见 [ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md) 的 M1 / M2 / M3 里程碑），并行 Agent 严格按模块目录划分独占领地，严禁互相越界改文件：

| 并行模块领地 | 独占写入目录 | 必读规格文档 |
| :--- | :--- | :--- |
| **存储与安全底座** | `crates/dmc-core/src/storage/`, `crates/dmc-core/src/security/` | [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) + 本篇 |
| **网络下载与三类登录** | `crates/dmc-core/src/net/`, `crates/dmc-core/src/auth/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + 本篇 |
| **Java 25 与 MC 5 核心运行** | `crates/dmc-core/src/java/`, `crates/dmc-core/src/mc/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) + 本篇 |
| **体检、中文搜与离线崩报** | `crates/dmc-core/src/content/` | [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) |
| **内置 AI 工作台** | `crates/dmc-ai/` | [HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md) |
| **轻量 CLI 与本机 API** | `crates/dmc-cli/`, `apps/desktop/src-tauri/src/http_api.rs` | [PROTOCOL.md](./PROTOCOL.md) + 本篇 |
| **桌面 GUI（React 19）** | `apps/desktop/src/` | [GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) |

> **公共门面防冲突**：根目录 `Cargo.toml`、`crates/dmc-core/src/lib.rs` 与 `error.rs` 由主控 Agent 统一合并修改；每个模块对外暴露干净子模块 API，单测通过 `cargo test --workspace` 即可独立验绿。
