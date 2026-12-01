---
doc_id: architecture-map
title: DeepMinecraft 启动器结构与自修改速查手册
audience: [agent, human]
applies_to_crates: [all]
---

# DeepMinecraft 启动器结构与自修改速查手册

> 面向需要快速定位、扩展或自修改本启动器的 AI 助手。所有路径均与当前工作树一一对应；改动前务必遵守文末 **硬红线与验收门禁**。

---

## 1. 4-Crate 依赖拓扑与调用主链路

```text
                      ┌──────────────────────────┐
                      │  apps/desktop/src (UI)   │  React 19 + TS + Vite
                      └────────────┬─────────────┘
                           Tauri invoke / dmc:event
                      ┌────────────▼─────────────┐
                      │ apps/desktop/src-tauri   │  宿主桥接 + 127.0.0.1 HTTP/SSE
                      └─────┬──────────────┬─────┘
                            │              │
              ┌─────────────▼──┐       ┌───▼─────────────┐
              │  crates/dmc-ai │       │  crates/dmc-cli │  (桌面在线走 HTTP, 离线直调 core)
              └───────┬────────┘       └────────┬────────┘
                      └────────────┬────────────┘
                                   ▼
                      ┌──────────────────────────┐
                      │     crates/dmc-core      │  纯启动器内核（零 AI 依赖 · INV-01）
                      └──────────────────────────┘
```

- **命令上行**：前端 `dmcCall`（`apps/desktop/src/api/dmc.ts`）→ Tauri `dmc_call`（`apps/desktop/src-tauri/src/commands.rs`）→ `DesktopBridge`（`crates/dmc-ai/src/desktop_bridge.rs`）按前缀分流：
  - `ai.*` → `crates/dmc-ai/src/desktop_ai_ops.rs`
  - 其余全部 → `CommandDispatcher`（`crates/dmc-core/src/commands/mod.rs`）→ `AppCore`（`crates/dmc-core/src/app/mod.rs`）
- **事件下行**：`EventBus`（`crates/dmc-core/src/events.rs`，广播 `Arc<DmcEventEnvelope>`）→ Tauri `dmc:event`（`src-tauri/src/events.rs`）与本机 `/v1/events` SSE（`src-tauri/src/local_api/sse.rs`）→ 前端分流到低频 `AppContext`（`state/store.tsx`）与高频隔离 `LiveStreamsContext`（`state/liveStreams.ts`）。
- **审批通道**：L3（60s 红框确认）与 AI 交互卡片统一由 `DesktopBridge` 内存审批中心（`crates/dmc-ai/src/desktop_bridge/hubs.rs`）管理，**仅桌面前端 Tauri 专用命令可决议，HTTP API 显式封禁一切审批决议**（`INV-03`）。

---

## 2. 磁盘目录与数据真值（`INV-04` / `INV-05` / `INV-06`）

| 根目录 | 关键路径 | 职责与约束 |
| :--- | :--- | :--- |
| **`<AppDir>`**（应用私有） | `config.toml` | 全局配置（主题、镜像、代理、Java、更新源、持久化 `ms_client_id`） |
| | `credentials.enc` + `credentials.key` | `XChaCha20-Poly1305` 加密凭据库（微软/外置令牌、代理账密、API Key、MCP 密钥） |
| | `app.db` | SQLite WAL（`synchronous=FULL` + 16 MiB cache）：4 业务表（`active_runs` / `cache_kv` / `trash_entries` / `zh_mod_index`）+ 1 FTS5 `zh_mod_fts` |
| | `run/api.json` & `run/drop_staging/` | 本机随机端口 HTTP API Bearer 端点（`0600`）；一次性拖放文件暂存区（TTL 300s / 2 GiB） |
| **`<DataRoot>`**（游戏数据） | `instances/<id>/instance.toml` | **单源真值**（含单调递增 `mutation_rev`）；同目录 `.dmc/` 存快照、日志、`pending_op.json`、`natives` |
| | `pool/` | 跨版本只读共享池（客户端 JAR、依赖库、资源对象、托管 Java、`.dmc-installer-verified/*.sha256`） |
| | `clones/<clone_id>/` | AI 试启动物理隔离副本（不含 `saves/`、默认禁用 `[hooks]`、用完即焚） |
| | `trash/blobs/` | 同盘原子移入的本地回收区（淘汰优先保护 `has_remote_source=0` 本地绝版） |
| | `cache/artifacts/<session_id>/` | AI 超 8–12 KB 工具输出外置产物（强绑定 `session_id`，经 `artifact.read` 分页） |

---

## 3. 各包核心模块地图

### 3.1 `crates/dmc-core/src/`（纯启动器引擎，零 AI）

| 子目录 / 文件 | 职责 | 关键入口文件 |
| :--- | :--- | :--- |
| `types/`、`error.rs`、`events.rs`、`traits.rs` | 全仓 DTO、统一错误码（含 CLI 退出码 0–4）、事件信封与 4 核心 Trait | `types/{config,instance,auth,download,runtime,protocol,loader_content}.rs` |
| `security/` | 加密凭据库、5 出口 `AhoCorasick` 脱敏（含跨行窗与防碰撞 JSON 键）、风控评级、沙盒路径解析 | `redactor/{mod,exits,rules,window}.rs`、`vault/mod.rs`、`risk.rs`、`sandbox.rs` |
| `storage/` | 双根路径、`BoundDir` 无跟随目录句柄（防软链/重解析点 TOCTOU）、`AppDb`、`instance.toml` 锁与事务、快照、回收区、工作区、外置产物 | `dir_handle.rs`、`dir_handle_walk.rs`、`metadata_dir.rs`、`db/{mod,schema,m2_tables}.rs`、`instances/mod.rs`、`snapshots.rs`、`trash.rs`、`workspace.rs`、`artifacts.rs` |
| `net/` | 代理/DoH/限速 HTTP 客户端、官方+BMCLAPI 镜像切换、多线程断点续传与原子暂存校验 | `client.rs`、`mirrors/providers.rs`、`downloader/{mod,transfer,staging,verify,progress}.rs` |
| `auth/` | 离线账号（含 128 KiB 本地 PNG 皮肤）、微软 PKCE/设备码→XBL→XSTS→MC 令牌链、外置 Yggdrasil（authlib-injector） | `manager.rs`、`offline.rs`、`microsoft/{browser,device_code,token_chain}.rs`、`yggdrasil/{login,injector,presets}.rs` |
| `java/` | 本机扫描、MC 26.1/Java 25 + Apple Silicon Rosetta 匹配、Temurin/Mojang 运行时下载安装 | `probe.rs`、`matcher.rs`、`catalog.rs`、`installer.rs` |
| `mc/` | 清单与公共池并发校验、5 大加载器（Vanilla/Fabric/NeoForge/Forge/Quilt）安装与处理器验真、JVM 启动与 50ms 日志流、整合包导入导出、外部 `.minecraft` 迁移、并行存档扫描与 NBT、物理隔离副本 | `pool.rs`、`pool_scan.rs`、`loaders/{vanilla,fabric,neoforge,forge,quilt,installer_runner,installer_cache,installer_verify}.rs`、`launcher/{mod,command,natives,log_stream,script}.rs`、`modpack/{mod,extract,export}.rs`、`external_import.rs`、`saves.rs`、`saves_scan.rs`、`saves_nbt.rs`、`clones/mod.rs` |
| `content/` | 模组清单（2048 条单文件增量 LRU 缓存 + 并行冷扫）、事务安装/更新/0-AI 补前置、图标解析、3 层防炸弹零正则套娃体检、Modrinth+CurseForge 流式聚合搜索与 FTS5 中文词典、15 条离线崩报与脱敏 ZIP | `mods.rs`、`mods_cache.rs`、`mods_apply.rs`、`mods_resolver.rs`、`mods_batch.rs`、`inspector/{mod,cache,graph,zip_index,parsers}.rs`、`search/{aggregate,aggregate_merge,modrinth,curseforge,zh_index}.rs`、`crash/{mod,rules,bundle,log_text}.rs` |
| `app/` | `AppCore` 统一编排层：实例/账号/Java/启动/试跑/二级元数据缓存（`Arc<str>` + 代次防覆盖）/失败待清理队列 | `mod.rs`、`instances.rs`、`accounts.rs`、`accounts_ms.rs`、`launch.rs`、`meta_cache.rs`、`m2_content.rs`、`m2_storage.rs`、`m2_cached.rs`、`m3_clones.rs`、`pending_cleanup.rs` |
| `commands/` | 声明式命令表与 JSON Schema 导出、风控/L3 审批拦截、`call_id` 透传、出口统一脱敏 | `mod.rs`、`schema.rs`、`schema_extra.rs`、`schema_gui.rs`、`handlers_*.rs`、`loader_{install,resolve}.rs`、`path_utils.rs`、`update_feed.rs` |

### 3.2 `crates/dmc-ai/src/`（内置 AI 工作台与桌面桥接）

| 模块 | 职责 | 关键文件 |
| :--- | :--- | :--- |
| 桌面桥接与审批 | 组合 `AppCore`+AI，维护 L3 60s 与 AI 交互卡片一次性审批中心，提供 `ai.*` 命令分发 | `desktop_bridge.rs`、`desktop_bridge/{hubs,requests}.rs`、`desktop_ai_ops.rs`、`desktop_ai_ops/{sessions,harness_ops,plugins_ops,skills_ops,models_fetch}.rs` |
| 日记与恢复 | 只追加 JSONL（排他临时写盘发布封面、无 panic `Drop`、按 `(dev,ino,len,mtime)` 缓存摘要、会话分叉与连续修订段撤回） | `diary.rs`、`diary/{publish,redaction}.rs`、`diary_resume/{reader,summary,fork}.rs`、`undo.rs` |
| 提示词与 LLM 流 | 确定性三段前缀 + `BTreeMap` 冻结工具（`INV-07`）、`ReasoningReplayPolicy`、有界分块读、零拷贝 SSE 解析与脱敏事件流 | `tools.rs`、`tools/definitions.rs`、`prompt.rs`、`prompt/replay.rs`、`llm.rs`、`llm/{prepared,stream_deltas}.rs`、`llm_sse.rs`、`http_read.rs`、`stream_events.rs`、`compaction.rs` |
| 调度与执行 | 60 轮软熔断 / 4 轮早停、Plan/Standard/AutoEdit 权限门禁（外部 MCP 写工具强制确认）、并行读/串行写屏障、隔离副本安装/试启动 | `runtime.rs`、`runtime/{session,context,workflow,compaction_llm}.rs`、`scheduler.rs`、`scheduler/{authorization,barrier,execute,install,launch,mutation,params}.rs` |
| MCP 与 Skills | MCP HTTP（来源绑定密钥、有密钥禁重定向、流式 SSE）与 Stdio（全链路超时/取消/2 MiB 限长）、`SKILL.md` 读写 | `plugins/{mod,storage,bind,runtime_bind,mcp_client,mcp_stdio,mcp_proto,skill_md}.rs` |

### 3.3 `crates/dmc-cli/src/` 与 `apps/desktop/src-tauri/src/`

- **`dmc-cli`**：`main.rs`（CLI 入口与有界可取消输出 `stdout_io.rs`）、`client.rs`（三态探测：在线走本机 HTTP，仅缺端点/连接拒绝降级直调 `dmc-core`）、`local_api.rs`（独立服务模式）、`shortcuts.rs`（常用快捷子命令）。
- **`src-tauri`**：
  - `lib.rs`（初始化 `DesktopState`、拖放监听、本机 HTTP 服务与事件转发）
  - `commands.rs`（Tauri `invoke` 入口：世代防复用 `CallGuard`、`dmc_call`、审批专用入口、外链 URL 规范化白名单）
  - `local_api.rs` & `local_api/sse.rs`（`127.0.0.1` 随机端口 API，拒浏览器 `Origin`/`Sec-Fetch-Site` 头 + 强验 Bearer + 封禁审批命令）
  - `fs_nofollow.rs`、`screenshots.rs`（逐段无跟随打开 + 单缓冲 `base64` 编码）、`drop_tickets.rs` / `drop_stage.rs` / `dropped_files.rs`（一次性拖放票据 + 原路径 L3）。

### 3.4 `apps/desktop/src/`（React 19 + TypeScript 桌面界面）

| 目录 | 职责与核心文件 |
| :--- | :--- |
| `api/` | `dmc.ts`（统一 Tauri/浏览器 mock 传输、`call_id` 追踪、错误规范化）、`types.ts` & `eventTypes.ts`（前后端 DTO 契约）、`mock*.ts`（无 Tauri 浏览器预览桩） |
| `state/` | `store.tsx`（低频核心态 `AppContext` + 稳定回调 `AppActionsContext` + 写后脏重拉 `refreshAll`）、`liveStreams.ts`（20Hz 日志 / 10Hz 进度隔离订阅）、`reducer.ts`（5,000 行日志窗口与退出缓冲回收）、`dataCache.ts`（带每键请求代次的共享缓存）、`prewarm.ts`（三波错峰空闲预热） |
| `components/` | 导航与外壳：`BrandRail.tsx`、`PageSlot.tsx`（静态直载保活）、`WindowChrome.tsx`；首页：`HomePoster.tsx`、`HeroWallpaper.tsx`、`HomeDock.tsx`、`HomeRunRail.tsx`；通用交互：`AccountPopover.tsx` + `useMicrosoftAuthFlow.ts`、`TaskCenter.tsx`、`L3ApprovalModal.tsx`、`GlobalPackDrop.tsx`、`ToastBar.tsx`、`VirtualLogPane.tsx`、`SwSelect.tsx`、`ContextMenu.tsx`、`FirstRunWizard.tsx` |
| `pages/versions/` | 版本库 `VersionLibrary.tsx` + 七页保活工作区 `VersionsPage.tsx`（`ResourcesTab`、`MissingDepsBanner`、`SettingsTab`、`LoaderChangeCard`、`ExportPackPanel`、`SavesTab`、`ShotsTab`、`SnapshotsTab`、`LogsTab`、`NotesTab`） |
| `pages/downloads/` | 七分区保活 `DownloadsPage.tsx`（`CoreTab`、`ContentTab`、`ProjectDrawer`、`ImportPackTab`、`ExternalMcImportPanel` + `installTracker.ts`/`importTracker.ts`） |
| `pages/assistant/` | 项目化多会话 `AssistantPage.tsx`、`SessionSidebar.tsx`、`ChatStream.tsx`、`ChatBlocks.tsx`、`InteractiveCards.tsx`、`ComposerInput.tsx`、`ToolsDrawer.tsx`、`McpPluginsTab.tsx`、`McpEditorForm.tsx`、`SkillsPluginsTab.tsx` |
| `pages/settings/` | `SettingsPage.tsx`（外观 `SettingsAppearance.tsx`、账号 `AccountSection.tsx` + `OfflineSkinPicker.tsx`、AI `AiModelsSection.tsx`、Java `JavaSection.tsx`、网络 `NetworkSection.tsx`、存储 `StorageSection.tsx`、更新 `UpdateCard.tsx`、插件 `PluginsSection.tsx`） |
| `styles/` & `assets/` | `tokens.css`（5 套浅色/OLED 主题 Token + 离线嵌入字体）、`layout.css` / `layout-motion.css`（1672×941 缩放画布、无障碍与隐藏暂停动画）、`shell.css`、`components*.css`、`pages*.css`、`wallpapers/*.ts`（5 套纯矢量分层壁纸） |

---

## 4. 常见自修改定位速查（改什么 → 改哪几个文件）

| 修改目标 | 精确落点清单（按顺序） |
| :--- | :--- |
| **新增/修改一条 Core 命令** | 1. DTO：`dmc-core/src/types/` 或 `commands/schema_extra.rs`<br>2. 业务方法：`dmc-core/src/app/` 对应模块<br>3. 命令注册与分级：`dmc-core/src/commands/schema.rs`（若涉及 `HostPath`/危险操作，同步 `security/risk.rs`）<br>4. 处理器：`dmc-core/src/commands/handlers_*.rs`<br>5. 前端契约与预览桩：`apps/desktop/src/api/{types,dmc,mock*}.ts`（若需任务取消则加进 `AUTO_CALL_ID_COMMANDS` 并透传 `call_id`） |
| **新增/修改一条 `ai.*` 命令** | 1. Schema：`dmc-ai/src/desktop_schema/`<br>2. 路由与实现：`dmc-ai/src/desktop_ai_ops.rs` + 子模块<br>3. 前端调用：`apps/desktop/src/pages/assistant/{sessionActions,pluginActions,turnStream}.ts` 或 `pages/settings/AiModelsSection.tsx` |
| **新增/修改内置 AI 工具** | `dmc-ai/src/tools/definitions.rs`（必须保持 `BTreeMap` 字典序稳定！）→ `scheduler/{params,authorization,execute}.rs` → 必跑 `INV-07` 前缀字节稳定测试 |
| **新增/修改 Tauri 原生命令** | `src-tauri/src/commands.rs`（或专用模块如 `screenshots.rs`/`dropped_files.rs`）→ `src-tauri/src/lib.rs`（`generate_handler!`）→ `apps/desktop/src/api/dmc.ts` |
| **修改启动参数 / 加载器 / 镜像 / 账号** | 启动拼装：`mc/launcher/{command,natives,log_stream}.rs` + `app/launch.rs`；加载器：`mc/loaders/<name>.rs` + `commands/loader_{resolve,install}.rs`；镜像：`net/mirrors/providers.rs`；账号：`auth/{offline,microsoft/*,yggdrasil/*}.rs` + `app/accounts*.rs` |
| **修改前端页面 / 交互 / 主题** | 对应 `apps/desktop/src/pages/<域>/` 与 `styles/`；切记读状态走 `useAppStore()`、高频日志/任务走 `liveStreams.ts` hooks、纯写动作走 `useAppActions()`；写实例后务必调 `syncAfterInstanceMutation` + `refreshAll()` 同步 `mutation_rev` |

---

## 5. 自修改硬红线与合并门禁

1. **8 条全局红线（`AGENTS.md`）**：
   - `INV-01`：`dmc-core` 零 AI 依赖，无 API Key 时启动器 100% 独立可用；
   - `INV-02`：4-Crate 单向依赖；**前端中文展示统一写「版本」**，后端代码/协议/目录保持 **`instance`**；
   - `INV-03`：宿主机显式路径与高危删除必须走桌面内 60s 红框 L3 审批，绝不暴露 HTTP 审批接口；文件读写一律用 `BoundDir` / `open_regular_file_nofollow` / `fs_nofollow` 防软链与 TOCTOU；
   - `INV-04`：所有密钥仅存 `credentials.enc`，5 出口统一 `Redactor` 脱敏（生产路径用 `try_register`），严禁硬编码真实 Client ID / API Key；
   - `INV-05/06`：AI 试跑仅在 `clones/`（不含 `saves/`、禁 `[hooks]`）；正式版本写入必加单实例锁、拍前置快照、旧文件入回收区、维护 `mutation_rev` 与 `pending_op.json`；
   - `INV-07`：AI 工具与提示词前缀字节稳定，超 8–12 KB 产物外置并用会话绑定 `artifact.read`；
   - `INV-08`：Java 匹配覆盖至 MC 26.1 / Java 25 与 Rosetta 2；前端保持 5,000 行日志虚拟滚动与 50ms/100ms 批推。
2. **代码与视觉规范**：
   - 生产文件严格 **`<= 400` 行**、Rust 生产文件顶部带 **`//!` 注释**、测试抽离至独立测试文件、生产代码 **0 非测试 `.unwrap()`**；
   - UI 严守新构成主义规范：**零 `box-shadow` 投影、零 `backdrop-filter` 毛玻璃、4 级微倒角、5 色纯矢量主题 + OLED 纯黑**；`vite.config.ts` 分包保持严格无环 DAG。
3. **每次自修改必跑门禁**：
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   (cd apps/desktop && npm run typecheck && npm run build)
   ```
