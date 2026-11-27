---
doc_id: plugin-kernel
title: 代码架构、核心模块与扩展接口规格
phase: [1, 3]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 代码架构、核心模块与扩展接口（v1.0）

> 导航：[总目录](./README.md) · 上一篇：[AI 工作流](./WORKFLOWS.md) · 下一篇：[通信协议与 CLI](./PROTOCOL.md)

> [!IMPORTANT]
> **前后端命名边界**：前端中文界面统一展示 **「版本」**（如「新建版本」「版本设置」「版本助手」）；后端所有 Rust 模块、结构体、指令名（`instance.*`）、目录路径（`instances/<instance_id>/`）与字段（`instance_id`、`mutation_rev`）一律保持 `instance` 语义不变，避免与 Minecraft 游戏版本号 `mc_version`（如 `"1.21.1"`、`"26.1"`）混淆。

---

## 1. 4-Crate Cargo Workspace 目录结构

整个仓库划分为 4 个职责清晰的代码包，便于编译隔离与多 Agent 按子目录并行开发：

```text
deep-mc-launcher/
├── Cargo.toml                  # Cargo Workspace 配置
├── crates/
│   ├── dmc-core/               # 1. 核心引擎库（零 AI 依赖，编译期保证 INV-01）
│   │   └── src/
│   │       ├── lib.rs          # 核心门面 AppCore 与公共类型导出
│   │       ├── error.rs        # 统一错误类型 DmcError 与标准 ErrorCode
│   │       ├── storage/        # 双根目录路径、config.toml、instance.toml 真值、4 表 SQLite、轻快照/回收区、隔离副本
│   │       ├── security/       # 沙盒路径规范化校验、credentials.enc 加密箱、5 出口脱敏器、动态三级风控
│   │       ├── net/            # HTTP/代理/DoH 客户端、100ms 节流多源下载器、DownloadMirror（官方 / BMCLAPI）
│   │       ├── auth/           # 多渠道多账号总管 + AuthProvider（离线 / 微软双模式 / 外置 Yggdrasil）
│   │       ├── java/           # 元数据驱动 Java 探测与安装（覆盖至 Java 25 / Mac Rosetta 2）
│   │       ├── mc/             # 版本清单、共享池、ModLoader（5 大核心）、实例管理、多开启动与 50ms 日志流
│   │       └── content/        # JarMetaParser（4 大解析 + 3 层套娃体检）、中文 FTS、Modrinth、0 AI 补前置、15 类离线崩报
│   ├── dmc-ai/                 # 2. 内置 AI 工作台（单向依赖 dmc-core）
│   │   └── src/                # Project 级会话管理、提示词预设、JSONL 日记、BTreeMap 确定性工具集、artifact.read、思考链适配回放、压缩、熔断、撤回锚点
│   └── dmc-cli/                # 3. 轻量命令行工具 `dmc`（单向依赖 dmc-core）
│       └── src/                # 桌面端运行时转发本机 HTTP API，未运行时抢占 app.lock 直调内嵌 dmc-core
└── apps/
    └── desktop/                # 4. Tauri v2 桌面端 + React 19 界面
        ├── src-tauri/          # 内嵌 dmc-core + dmc-ai + 本机 HTTP JSON API（供 dmc CLI 连接）
        └── src/                # React 19 + Tailwind CSS 新构成主义 5 页界面
```

### 单向依赖边界（INV-01 & INV-02）

```text
          ┌──────────────▶ dmc-core（零 AI 依赖，100% 传统启动器能力）◀──────────────┐
          │                            ▲                                              │
       dmc-ai                          │                                           dmc-cli
          │                            │                                      (直调或走本机 HTTP)
          └──────────────▶ apps/desktop/src-tauri（桌面内嵌核心 + 本机 HTTP）◀────────┘
```

* **`dmc-core` 零 AI 依赖**：`crates/dmc-core/Cargo.toml` 严禁引入 `dmc-ai` 或任何大模型 SDK，在编译期保证无 AI 场景下全部核心功能独立可用。
* **`dmc-ai` 与 `dmc-cli` 互不依赖**：二者仅单向依赖 `dmc-core`。
* **桌面端唯一总装**：`apps/desktop/src-tauri` 在进程内持有 `Arc<AppCore>` 与 `Arc<AiWorkbench>`，React 前端经 Tauri 原生 `invoke`/`emit` 直连 Rust，不部署独立守护进程。

---

## 2. 4 个核心扩展 Trait

仅对真实存在多实现且需统一调度的 4 个扩展点定义 Rust `trait`，其余能力以普通模块由 `AppCore` 直接持有，避免微内核生命周期状态机、动态 `TypeMap` 与锁顺序复杂性。

| Trait 名称 | 所在模块 | Phase 1 内置实现 | 调度方 |
| :--- | :--- | :--- | :--- |
| **`DownloadMirror`** | `dmc_core::net::mirror` | `MojangMirror`（官方源）、`BmclapiMirror`（国内加速） | `dmc_core::net::Downloader` |
| **`AuthProvider`** | `dmc_core::auth` | `OfflineAuth`、`MicrosoftAuth`、`YggdrasilAuth` | `dmc_core::auth::AuthManager` |
| **`ModLoader`** | `dmc_core::mc::loader` | `VanillaLoader`、`FabricLoader`、`NeoForgeLoader`、`ForgeLoader`、`QuiltLoader` | `dmc_core::mc::Installer` |
| **`JarMetaParser`** | `dmc_core::content::parser` | `FabricParser`、`QuiltParser`、`NeoForgeParser`、`ForgeParser` | `dmc_core::content::Inspector` |

> **统一错误与凭据约定**：4 个 Trait 与 `dmc-core` 全部对外方法统一返回 `Result<T, DmcError>`（定义于 `dmc-core/src/error.rs`，字段 `{ code, message, retryable, hint }`，与 [PROTOCOL.md](./PROTOCOL.md) 一致）；所有敏感令牌包装为 `RedactedSecret`（`Debug`/`Display` 恒输出 `<REDACTED:secret>`）。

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

> **`AppCore` 统一入口**：`dmc_core::AppCore` 持有 `paths`、`config`、`db`、`security`、`net`、`downloader`、`auth`、`java`、`instances`（含每实例写锁 `HashMap<String, Arc<Mutex<()>>>` 与 `active_runs` 查活）、`launcher`、`snapshots`、`inspector`、`crash_analyzer`。Tauri 命令、`dmc-ai` 工具与 `dmc-cli` 直接调用强类型 Rust 方法。

---

## 3. 运行时配置开关与下载源热切（`config.toml` + `CancellationToken`）

所有设置项持久化于 `<AppDir>/config.toml`（写入临时文件并原子 `rename`），内存中以 `RwLock<AppConfig>` 实时更新：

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

[ui]
theme_color = "cobalt"   # cobalt | emerald | purple | vermilion
dark_mode = false        # false = 棉纸浅色 | true = OLED 纯黑
reduce_motion = false

[features]
ai_workbench = true      # 关闭后隐藏左侧导轨 04 助手与首页版本助手入口，不消耗任何 AI 资源
```

### 下载中途关闭 BMCLAPI 不断流机制（INV-08）

`Downloader` 为每个镜像维护独立的 `CancellationToken`（`BTreeMap<&'static str, CancellationToken>`）：
1. 用户关闭 `network.mirrors.bmclapi.enabled` 时，写入 `config.toml` 并调用 `downloader.set_mirror_enabled("bmclapi", false)`；
2. 该方法立即触发 `bmclapi` 的 `CancellationToken::cancel()`，仅中止正在连接 BMCLAPI 的在途 HTTP 请求，不影响其他镜像连接；
3. 被中止的未完成任务立即放回调度队列，由剩余活跃镜像（如 `mojang`）继续断点续传；
4. 当活跃源数量降为 `0` 时，保留 `.part` 临时文件并将任务暂停为 `PAUSED_NO_MIRROR`，重新开启任意源即可继续下载。

---

## 4. 前后端能力清单（轻量 UI Slot）与 Phase 3 MCP 扩展

### 4.1 轻量 UI Slot

功能开关变更时，后端通过 Tauri 事件 `dmc:event`（`topic: "app.capabilities"`）推送能力清单：

```json
{
  "features": {
    "ai_workbench": true
  },
  "ui_slots": [
    { "slot": "nav.rail", "widget_id": "ai.workbench_page", "order": 40 },
    { "slot": "home.actions", "widget_id": "ai.version_assistant_btn", "order": 20 }
  ]
}
```

前端在预留锚点（`nav.rail`、`home.actions`、`home.hero_wallpaper`、`version.tabs`、`settings.sections`）按清单渲染对应入口。关闭 `ai_workbench` 后，相关插槽移出清单，前端立即卸载组件并回退至纯启动器界面。

### 4.2 Phase 3 外部扩展：标准 MCP 协议

Phase 3 接入联机工具、KubeJS 辅助或其他外部扩展时，统一采用标准 **MCP（Model Context Protocol）** 外部工具接入，继续受 `dmc_core::security` 沙盒边界与 5 出口脱敏约束，外部进程异常不影响主启动器。

---

## 5. 多 Agent 并行开发目录归属

并行编码（详见 [ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)）严格按目录独占写入：

| 模块领地 | 独占写入目录 | 必读规格文档 |
| :--- | :--- | :--- |
| **存储与安全底座** | `crates/dmc-core/src/storage/`, `crates/dmc-core/src/security/` | [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) + 本篇 |
| **网络下载与多账号登录** | `crates/dmc-core/src/net/`, `crates/dmc-core/src/auth/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + 本篇 |
| **Java 25 与 MC 5 核心运行** | `crates/dmc-core/src/java/`, `crates/dmc-core/src/mc/` | [ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) + 本篇 |
| **体检、中文搜与离线崩报** | `crates/dmc-core/src/content/` | [INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md) |
| **内置 AI 工作台** | `crates/dmc-ai/` | [HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md) |
| **轻量 CLI 与本机 API** | `crates/dmc-cli/`, `apps/desktop/src-tauri/src/http_api.rs` | [PROTOCOL.md](./PROTOCOL.md) + 本篇 |
| **桌面 GUI（React 19）** | `apps/desktop/src/` | [GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) |

> **公共门面协调**：根目录 `Cargo.toml`、`crates/dmc-core/src/lib.rs` 与 `error.rs` 由主控 Agent 统一合并修改；各模块暴露清晰子模块接口并通过 `cargo test --workspace` 独立验证。
