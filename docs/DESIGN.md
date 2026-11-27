---
doc_id: design
title: DeepMinecraft 需求与架构设计总纲（v1.0）
version: v1.0
phase: [1, 2, 3]
audience: [human, agent]
applies_to_crates: [all]
depends_on: []
status: locked
---

# DeepMinecraft 需求与架构设计总纲

导航：[文档索引](./README.md) · 下一篇：[界面与交互规格](./GUI_SPEC.md)

## 1. 产品定位

**DeepMinecraft** 是面向 Windows / macOS / Linux 的跨平台 Minecraft 启动器，包含两层边界清晰的能力：

1. **无 AI 完整启动器（硬约束）**：
   * 目标安装包体积约 `15–25 MB`。
   * 不填写 API Key 时，安装游戏、多源下载、多渠道多账号登录、中文搜索、批量更新、15 条离线崩溃规则、脱敏报告导出、确定性缺失前置补齐与存档保护均独立可用。`dmc-core` 在编译期不包含任何 AI 依赖。
2. **可选内置 AI 工作台**：
   * 对齐 DeepSeek Harness 交互习惯，按项目（`管理所有` / `启动器本体` / 各版本）管理多会话，支持提示词预设、兼容模组检索、隔离副本试启动排错与结构化 Diff 确认。

## 2. 技术栈

| 模块 | 技术选型 | 职责 |
| :--- | :--- | :--- |
| 桌面壳 | Tauri v2 | 跨平台系统 WebView 容器，进程内直连 Rust 核心 |
| 核心与 AI 引擎 | Rust（4-Crate Workspace + `tokio`） | 下载、元数据拆包体检、进程管理、加密脱敏与工具调度 |
| 前端界面 | React 19 + TypeScript + Tailwind CSS | 新构成主义单屏界面、可动矢量壁纸与虚拟滚动列表 |
| 模型接入 | OpenAI 兼容协议（BYOK） | 支持 DeepSeek / OpenAI / OpenRouter / Ollama 及轻量模型分流 |
| 本地存储 | `instance.toml` + SQLite（4 业务表 + 1 FTS5）+ JSONL | 实例配置单源真值；SQLite 负责中文索引、回收区、运行进程与键值缓存 |

## 3. 核心架构

### 3.1 4-Crate 单向依赖与 4 个扩展 Trait

* `crates/dmc-core/`：纯启动器核心（零 AI 依赖），内部划分为 `storage/`、`security/`、`net/`、`auth/`、`java/`、`mc/`、`content/`，仅在 4 个多实现边界定义 Trait：
  1. `DownloadMirror`（Mojang 官方源 / BMCLAPI）
  2. `AuthProvider`（离线 / 微软正版双模式 / 外置 `authlib-injector`）
  3. `ModLoader`（Vanilla / Fabric / NeoForge / Forge / Quilt）
  4. `JarMetaParser`（Fabric / Quilt / NeoForge / Forge 元数据解析）
* `crates/dmc-ai/`：内置 AI 工作台，单向依赖 `dmc-core`。
* `crates/dmc-cli/`：命令行工具 `dmc`，单向依赖 `dmc-core`，标准输出仅输出 JSON。
* `apps/desktop/`：Tauri v2 桌面端 + React 19，内嵌 `dmc-core` 与 `dmc-ai`，按 `config.toml` 推送轻量 UI Slot 显隐清单。Phase 3 外部扩展采用标准 MCP 协议，不自研外部进程插件框架。

### 3.2 桌面内嵌核心 + 本机轻量 HTTP API

* **桌面端 ↔ 核心**：通过 Tauri v2 `invoke` / `emit("dmc:event")` 进程内通信，不引入独立 Daemon 进程。
* **本机 HTTP API**：桌面端监听 `127.0.0.1:<随机空闲端口>`，将 `{ port, token, pid, version }` 原子写入 `<AppDir>/run/api.json`（Unix `0600` / Windows 当前用户 DACL）。校验 `Authorization: Bearer <token>` 并拒绝携带 `Origin` / `Sec-Fetch-Site` 头的浏览器请求。
* **`dmc` CLI 双模式**：桌面端运行时转发到本机 HTTP API，界面实时同步；桌面端未运行时抢占 `<AppDir>/run/app.lock` 直调内嵌 `dmc-core`，遇到 L3 操作返回 `GUI_NOT_CONNECTED`（退出码 `4`）。
* **多开与节流**：允许跨版本及同版本多开，活跃进程登记在 `active_runs`（含 `pid` 与启动时间，防止重启后误改脱管进程）；下载进度每 `100ms` 聚合推送，日志全量落盘并每 `50ms` 批量推送（前端 5,000 行环形虚拟滚动）。

```text
   ┌───────────────── 桌面端 GUI (Tauri v2 / React 19) ───────────────────┐
   │  左侧 5 页主导航 + 单屏工作台 (invoke / emit 进程内直通)              │
   │  ├── 内嵌 crates/dmc-core (零 AI 核心 + 4 表 SQLite + 多开进程池)    │
   │  ├── 内嵌 crates/dmc-ai   (项目多会话 / 提示词预设 / 思考链 / 熔断)  │
   │  └── 本机 HTTP API (127.0.0.1 + 0600 api.json Token，无审批端点)     │
   └──────────────────────────────▲───────────────────────────────────────┘
                                  │ 本机 HTTP JSON / SSE（桌面未开时直调 dmc-core）
                           ┌──────┴────────┐
                           │   dmc CLI     │ ◀── 外部 Agent / 脚本
                           └───────────────┘
```

### 3.3 动态三级风险门禁

按「命令 + 规范化实际路径」实时判级。实例内命令越出实例根目录一律返回 `SANDBOX_VIOLATION`。

| 风险等级 | 覆盖范围 | 处理方式 |
| :--- | :--- | :--- |
| L1 低危 | 只读查询、隔离副本内修改、带前置快照与回收区保护的常规 Mod/配置修改 | 直接放行 |
| L2 中危 | 修改 `[hooks]` 启动前后命令、大范围覆写关键配置 | 内置助手弹确认卡片；CLI 返回 5 分钟有效的一次性 `confirm_token`（存 `cache_kv`，退出码 `3`） |
| L3 极危 | 删除/覆写正式 `saves/` 存档（忽略大小写）、删除正式实例、显式宿主机路径操作（切换 `DataRoot` 等） | 必须在桌面端内由人工点击固定 60 秒倒计时的红框弹窗确认。桌面未开时 CLI 返回 `GUI_NOT_CONNECTED`（退出码 `4`）；HTTP API 不提供任何审批接口，无法被脚本自批 |

### 3.4 凭据加密与 5 出口脱敏

* **凭据箱**：所有微软/外置登录令牌、API Key 与代理账密存入 `<AppDir>/credentials.enc`（Windows 用当前用户 DPAPI + 仅本人 DACL 保护主密钥；macOS/Linux 用 `0600` `credentials.key`；载荷使用 `HKDF-SHA256` + `XChaCha20-Poly1305`）。
* **5 出口统一脱敏**：① 游戏日志 ② 工具结果与外置产物 ③ Session JSONL ④ LLM 请求 ⑤ 崩溃导出 `.zip` 全文件（含 JVM `hs_err_pid*.log` 与 `crash-reports`）输出前均替换为 `<REDACTED:...>` 与 `<USER_HOME>`，代理 URL 按最后一个 `@` 遮蔽含 `@` 的口令。

### 3.5 界面与视觉定位

详见 [GUI_SPEC.md](./GUI_SPEC.md)：

* **视觉体系**：新构成主义 × 瑞士工业网格。4 种信号色风格（钴蓝海洋鲸鱼 / 翠绿苦力怕 / 末影紫末地 / 朱红下界）搭配独立深色模式（OLED 纯黑）开关，每种风格配备不同构图方向的可移动纯矢量分层壁纸。
* **壳层布局**：左侧固定 `124px` 竖向主导航（`01 首页 / 02 版本 / 03 下载 / 04 助手 / 05 设置`）+ 首页底部 `192px` 启动控制栏。全窗 `100vh` 零整页滚动，仅局部列表滚动；数字与指标统一 `IBM Plex Mono` `tabular-nums`；所有下拉菜单使用自定义 DOM 组件避免缩放偏移。
* **去 AI 味**：不使用霓虹光晕、通用星星图标与模糊阴影，助手作为独立主工作区融入同一视觉系统。

## 4. 内置 AI 工作台（`crates/dmc-ai`）

* **项目化多会话与提示词预设**：每个版本、`启动器本体` 与 `管理所有` 均为独立 Project，支持多会话置顶、内联重命名、归档恢复、搜索、分叉、导出 Markdown 与上下文压缩，并提供内置与自定义提示词预设（支持 `/` 快捷指令）。
* **只追加 JSONL 与安全续跑**：写工具派发前先 `flush` `tool_call`；异常退出重开时对悬空调用补写合成 `INTERRUPTED`，绝不静默重跑；取消操作不篡改已完成落盘的 `OK` 结果与撤回锚点。
* **前缀确定性与外置产物**：三段静动分层 + `BTreeMap` 规范化 ~15 核心工具（前缀字节确定性为单元测试门禁，核心产品验收锚定修崩溃成功率、单次修复成本与无进展轮数）；超 8–12 KB 输出脱敏外置到 `<DataRoot>/cache/artifacts/<session_id>/`，经会话强绑定的 `artifact.read` 分页回读；按模型配置 `reasoning_replay_policy`（脱敏优先于原文回放）。
* **压缩与熔断**：75%–80% 水位仅在工具批完整闭合边界触发压缩（保留静态前缀 + 最近 4 轮 + 6 项工作记忆卡）；默认 60 轮软熔断与连续 4 轮同错早停。

## 5. 存储模型、隔离副本与回滚保护

> 前后端命名边界：前端中文界面统一展示「版本」；后端命令、字段、目录统一保持 `instance` 语义不变。

* **双根目录**：轻量配置、凭据箱与 `app.db` 存于 `AppDir`；共享资源池（`assets/`、`libraries/`、`runtimes/`）、`instances/`、`clones/` 与 `trash/blobs/` 存于玩家自选大容量 `DataRoot`（须同卷避免跨盘移动失败）。
* **单源真值**：每个实例以 `instance.toml`（含单调递增 `mutation_rev`）为唯一真值；SQLite 仅保留 `zh_mod_index`（+ `zh_mod_fts`）、`trash_entries`、`active_runs`、`cache_kv`。
* **写入与恢复**：正式实例改写前持单实例锁、核查 `active_runs`、生成前置轻快照并写入 `.dmc/pending_op.json`；旧 Mod 同盘移入 `trash/blobs/`（上限 2 GB / 14 天，淘汰优先保留 `has_remote_source = 0` 本地无源 Mod）；回滚前预检，缺文件报 `ROLLBACK_MISSING_FILES` 且不动原盘。
* **连续撤回**：AI 聊天「↩ 撤回」仅在 `before_rev == last_rev` 的连续修订段有效，并在写锁内复核目标文件指纹；外部手改或 CLI 插队后立即失效并提示转去快照历史恢复。
* **物理隔离副本**：位于 `<DataRoot>/clones/<clone_id>/`。macOS/Linux 优先 CoW（失败回退拷贝），Windows 直接独立文件拷贝（先验剩余空间，禁用 NTFS 硬链接）；绝不复制 `saves/`，默认禁用 `[hooks]`，应用或丢弃后立刻删除。安全边界为文件级与崩溃隔离，不替代 OS 进程防毒沙箱。

## 6. 功能清单

* **基础与账号**：代理/限速/可选 DoH、官方源 + BMCLAPI（关源立即取消该源在途连接并切官方源续传）；**支持同渠道与跨渠道同时登录多个账号**（多个微软正版、多个外置 `authlib-injector` 皮肤站账号、多个离线账号），全局默认切换 + 单版本覆写，无框双层像素头颅同步。
* **Java 与核心**：按版本清单动态匹配 Java（覆盖至 MC 26.1 / Java 25，Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2）；Vanilla / Fabric / NeoForge / Forge / Quilt 5 大核心安装与启动；三模式内存（自动配置 / 跟随全局 / 手动）与 G1GC 开关；快捷打开 8 类版本子目录、截图画廊、快照与脱敏日志。
* **诊断与市场**：3 层防炸弹（64 MiB / 4,096 条）Jar-in-Jar 体检（仅对 `Ordering` 边检环）、唯一匹配 0 AI 补前置、0ms `trigram` 中文搜与多维筛选、批量更新、15 条离线崩溃规则与全文件脱敏 ZIP。
* **Phase 2 / Phase 3**：六大资源品类扩展、CurseForge 兼容双保险、GitHub Releases 源、整合包导入与工坊、`DeepMcServerSync` 服主同步、`SaveGit` 区块级存档时光机、并行子 Agent、标准 MCP Server 接入。

## 7. Phase 1 里程碑与验收标准

| 里程碑 | 核心交付 |
| :--- | :--- |
| **M1** | 4-Crate 骨架、`config.toml`、`credentials.enc`、5 出口脱敏、SQLite 4+1 DDL、官方+BMCLAPI 切源、多渠道多账号登录、Java 25/Rosetta、Vanilla/Fabric/NeoForge 启动与实时日志、Tauri 基础界面 |
| **M2** | 补齐 Forge/Quilt、0ms `trigram` 中文搜、3 层套娃体检与 0 AI 补前置/批量更新、15 条离线崩报与脱敏 ZIP、轻快照/回收区/`pending_op.json`、L3 红框弹窗、轻量 `dmc` CLI 与本机 HTTP API |
| **M3** | 物理隔离测试副本、`dmc-ai`（多项目多会话、提示词预设、思考链回放、Diff 卡与连续撤回、`artifact.read`、60 轮熔断/4 轮早停）、macOS Apple Silicon + Windows x64 双端验收与打包 |

### 首版硬验收清单（macOS Apple Silicon + Windows x64）

1. **基础启动链路**：跑通微软/外置/离线多账号并行切换、自动安装 Java 25 启动 MC 26.1 与 5 大加载器复启。
2. **排查与撤回链路**：验证 0 AI 补唯一前置；AI 隔离副本（禁钩子）修通崩溃、取消勾选降级黄条与最新轮撤回；交错三次写反例（`AI 10→11`、`手动/CLI 11→12`、`AI 12→13`）确认撤回按钮变灰且玩家修改完好。
3. **五项底线反例**：
   * **回收区与预检**：断网从回收区滚回无源本地 Mod；淘汰后预检返回 `ROLLBACK_MISSING_FILES` 且一字节不动。
   * **半残恢复与活进程拦截**：改写中断重开由 `pending_op.json` 恢复；取消时已落盘项保留 `OK`，闪退悬空补 `INTERRUPTED` 不重跑；强杀启动器留活 JVM（含 `STARTING` 窗口）验证 `active_runs` 拒写；DeepSeek 与 OpenAI 各过双 User Turn + 并行工具 + 重启续聊。
   * **五出口零泄露**：含 `@` 代理密码与真实崩溃导出 `.zip`（含 `hs_err_pid*.log`）全文件零明文泄露；Windows `credentials.enc` 重开不自锁。
   * **不可伪造 L3 审批**：`api.json` `0600`、拒 `Origin`、无 HTTP 审批口、离线 CLI 删档返回退出码 `4`、桌面端弹 60 秒红框确认。
   * **关镜像续传**：下载中途关闭 BMCLAPI 立刻切回官方源续传；全关暂停为 `PAUSED_NO_MIRROR`，重开续传。
