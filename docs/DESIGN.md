---
doc_id: design
title: DeepMinecraft 需求与架构设计总纲（v1.0 实用极简版）
version: v1.0
phase: [1, 2, 3]
audience: [human, agent]
applies_to_crates: [all]
depends_on: []
status: locked
---

# DeepMinecraft 需求与架构设计总纲（v1.0 实用极简版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 下一篇：[软件界面长啥样](./GUI_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **产品红线**：不配 AI 时本身就是 100% 达到 PCL2 完整度的跨平台启动器；配上 AI 后变身深度对齐 `dsh` 的 MC 创作与排错工作台。
> * **极简稳健架构**：4 个干净 Rust 代码包（`dmc-core` 零 AI / `dmc-ai` / `dmc-cli` / `apps/desktop`），桌面端直接内嵌核心并顺手开极简本机 HTTP API 给 `dmc` CLI 用，彻底砍掉独立 Daemon 与重型热卸载微内核。
> * **安全与反悔**：动态三级门禁（无 HTTP 审批口，删正式存档必须由桌面真窗口 60 秒红框确认）+ 物理隔离副本排错 + 轻快照/本地回收区与 `pending_op.json` 防半残。

---

## 1. 我们要做一个什么样的软件？

**DeepMinecraft** 是一款同时支持 **Windows / macOS / Linux** 的现代 Minecraft 启动器，包含两大核心目标：

1. **没有 AI 时，本身就是一款 100% 达到 PCL2 完整度的跨平台启动器（硬红线）**
   * 体积轻巧（目标安装包 **~15–25 MB**）、流畅、颜值高、高度自由定制（主题色、壁纸轮播、自由拼装首页）。
   * **铁律**：安装游戏、多源高速下载、全套登录与 3D 皮肤、中文资源搜索与一键批量更新 Mod、**不用 AI 就能看懂的本地规则崩溃诊断与脱敏报告导出**、**不用 AI 就能一键补齐确定性缺失前置 Mod**、存档备份、个性化换肤——全部必须在**不填 API Key** 的情况下 100% 独立好用（`dmc-core` 编译期零 AI 依赖）。
2. **接入 AI 后，变身专门懂 Minecraft 的「创作与排错工作台」**
   * AI 永远是锦上添花的增幅器，绝不绑架基础功能；深度对齐 **DeepSeek Harness (`dsh`)** 习惯，攻克**从零创作整合包、靠谱推荐与体检 Mod、在隔离副本里自主修通崩溃**三大痛点。

---

## 2. 技术选型（用什么做？）

| 部分 | 选用的技术 | 通俗解释 |
| :--- | :--- | :--- |
| **桌面外壳** | **Tauri v2** | 跨三端、借用系统浏览器内核画界面，安装包小、吃内存少，前端直接调用内嵌 Rust 核心 |
| **核心与 AI 引擎** | **Rust** (4-Crate Workspace + `tokio`) | 性能强不易崩，负责高速下载、拆包体检、进程管理、脱敏加密与 AI 工具调度 |
| **界面画面** | **React 19 + TypeScript + Tailwind CSS** | 新构成主义精密排版、图文 Mod 详情、3D 皮肤预览与流畅微动效 |
| **AI 接入方式** | **OpenAI 兼容接口（自带 API Key）** | 支持 DeepSeek / OpenAI / OpenRouter / 本地 Ollama，可选配第二套轻量模型分流省钱 |
| **本地数据保存** | **单源 `instance.toml` + 4 张 SQLite 表 + JSONL** | 实例配置唯一认 TOML 绝不双源打架；SQLite 只干 0ms 中文 `trigram` 搜索、回收区、运行进程与键值缓存 |

---

## 3. 核心架构：实用极简、安全可控

### 3.1 4 个干净代码包 + 4 个轻接口（取代 40+ 重型微内核）
我们把所有大厂式过度工程砍掉，只保留最稳、编译最快、最适合多 Agent 并行的 **4-Crate 实用极简结构**：
* **`crates/dmc-core/`（纯启动器核心，编译期零 AI 依赖）**：
  * 内部按清晰目录划分 7 个业务子模块：`storage/`、`security/`、`net/`、`auth/`、`java/`、`mc/`、`content/`；
  * 只在真正存在多实现的 4 个扩展点定义普通 Rust `trait`：
    1. `DownloadMirror`（Mojang 官方源 / BMCLAPI 国内镜像）；
    2. `AuthProvider`（离线 / 微软双模式 / 外置 `authlib-injector`）；
    3. `ModLoader`（Vanilla / Fabric / NeoForge / Forge / Quilt）；
    4. `JarMetaParser`（4 大加载器二进制元数据解析）；
  * 其余功能全部用直白模块函数 + `config.toml` 开关控制（如设置页关掉 BMCLAPI 镜像，立刻取消该源在途连接并切回官方源，零死锁、零复杂状态机）。
* **`crates/dmc-ai/`（内置 AI 工作台）**：依赖 `dmc-core`，独立封装 JSONL 日记本、工具管线、思考链回放、压缩与熔断。
* **`crates/dmc-cli/`（轻量命令行 `dmc`）**：依赖 `dmc-core`，面向外部 AI 助手或自动化脚本输出纯 JSON 与标准退出码。
* **`apps/desktop/`（Tauri v2 桌面端 + React 19）**：内嵌 `dmc-core` + `dmc-ai`，并根据 `config.toml` 推送轻量 **UI Slot** 能力给前端（例如关闭 AI 功能后，顶栏右侧 AI 抽屉入口立刻干净隐藏；Phase 3 外部社区扩展直接走标准 **MCP** 协议，不再自研外部进程插件框架）。

### 3.2 桌面内嵌核心 + 轻量本机 CLI API（砍掉第 3 个独立 Daemon 进程）
* **桌面界面 ↔ Rust 核心**：通过 Tauri v2 原生 `invoke` / `emit` 进程内直通，零中间代理、零序列化绕路，**天然就是 100% 真实桌面窗口**。
* **轻量本机 HTTP API 供 `dmc` CLI 联动**：桌面端启动时顺手监听 `127.0.0.1:<随机空闲端口>`，将 `{ port, token, pid }` 原子写入 `<AppDir>/run/api.json`（Unix `0600` / Win 当前用户 DACL）；所有请求校验 `Authorization: Bearer <token>` 并**拒绝带浏览器 `Origin` 头的请求**（防网页 CSRF）。
* **`dmc` CLI 双模式**：桌面开着时转发到本机 HTTP API（界面实时同步）；桌面没开时抢到 `<AppDir>/run/app.lock` 直接调用内嵌 `dmc-core` 干普通活，遇到删正式存档/实例等 L3 极危操作直接拒绝返回 `GUI_NOT_CONNECTED`（退出码 `4`）。
* **多开防撞车 + 高频防卡顿**：允许跨实例多开；运行中的游戏记入 SQLite `active_runs`（含 `pid` 与启动时间戳，软件异常重启仍能识别存活进程阻止误写）；下载进度每 **100ms** 聚合推送、日志全量写盘并每 **50ms** 打包推送（前端 5,000 行环形虚拟滚动）。

```text
   ┌───────────────── 桌面端 GUI (Tauri v2 / React 19) ───────────────────┐
   │  新构成主义单屏工作台 + 推拉式 AI 抽屉 (invoke / emit 进程内直通)       │
   │  ├── 内嵌 crates/dmc-core (零 AI 核心 + 4 张 SQLite 表 + 多开进程池)   │
   │  ├── 内嵌 crates/dmc-ai   (JSONL 日记 / 工具管线 / 思考链 / 熔断)     │
   │  └── 轻量本机 HTTP API (127.0.0.1 + 0600 api.json Token, 无审批口)    │
   └──────────────────────────────▲───────────────────────────────────────┘
                                  │ 本机 HTTP JSON / SSE (桌面未开时直调 dmc-core)
                           ┌──────┴────────┐
                           │   dmc CLI     │ ◀── 外部 AI / 自动化脚本
                           │ (JSON/Schema) │
                           └───────────────┘
```

### 3.3 动态三级安全门禁（物理堵死伪造审批）
按**「做什么操作 + 实际动到哪个路径」**实时判级（实例内命令如 `workspace.*` 试图越出实例目录直接硬拒 `SANDBOX_VIOLATION`，绝不放行）：

| 风险等级 | 常见例子 | 系统怎么处理？ |
| :--- | :--- | :--- |
| **1 级：安全 / 可轻松反悔** | 查询信息、隔离副本内折腾、带快照与回收区保护的常规改配置/换 Mod | **直接放行** |
| **2 级：中危 / 需二次确认** | 修改 `[hooks]` 启动前后命令、大范围覆写关键配置 | 内置 AI 弹确认卡片；外部 `dmc CLI` 返 5 分钟有效的 `confirm_token`（存 SQLite `cache_kv`），问过主人后带口令重发 |
| **3 级：极危 / 删了找不回** | **永久删除/改写正式存档（`saves/`）**、永久删除正式实例、**显式宿主机系统路径操作**（切换 `DataRoot`、外部目录导入） | **必须由桌面端内真人类亲手点击带 60 秒倒计时的红框弹窗确认**：<br>• 桌面未开时 CLI 直拒返回 `GUI_NOT_CONNECTED`（退出码 `4`）；<br>• **物理不可伪造**：本机 HTTP API **根本不提供任何审批确认接口**，批准信号只能来自桌面进程内部真实按钮点击，脚本 100% 无法自批！ |

### 3.4 敏感信息保护：私有加密保存 + 5 出口统一打码
* **本地加密保存（零系统弹窗）**：微软/外置登录令牌、AI API Key、代理账密全存于 `<AppDir>/credentials.enc`（Windows 用当前用户 DPAPI 保护主密钥 + 仅本人 DACL；macOS/Linux 用 `0600` `credentials.key`；载荷走 `HKDF-SHA256` + `XChaCha20-Poly1305`）。
* **5 个出口统一脱敏（`<REDACTED:...>` + `<USER_HOME>`）**：① 游戏运行日志；② 工具返回与外置产物；③ AI 聊天 JSONL；④ LLM 请求；⑤ 崩溃导出 `.zip` 全文件（含 JVM `hs_err_pid*.log`/`crash-reports` 与含 `@` 代理口令结构化遮蔽）。

### 3.5 界面与新构成主义审美定位（Neo-Constructivism × 零整页滚动 × 去 AI 味）
* **新构成主义视觉基因（纸底 × 墨黑 × 单一高纯度信号色）**：借鉴俄国先锋构成主义 / EVA / DeepSeek 构成海报美学，采用温润米白纸底（深色碳墨 / OLED 纯黑）+ 高反差墨黑骨架 + 单一信号色（内置深海钴蓝 / 先锋朱红等预设）+ `1px` 精密结构线、微纸纹肌理与克制几何微符号（`+` 准星、`////` 斜线进度条、镂空大编号 `01/02`），去厚重果冻阴影。
* **精密微倒角 + 单屏零滚动 + 机械阻尼动效**：严格遵守 4 级同心微倒角（`8px / 6px / 4px / 2px`）与 `100vh` 单屏锁高（切页零整页滚动，仅局部列表滚动）；数字/PID/耗时/缓存率强制等宽字体防抖动，运行时各阶段均有清晰工程微标，并在空态/等待/安抚处点缀温柔的 PCL2 式颜文字（设置页可一键关闭）。
* **自然去 AI 味的推拉式助手抽屉**：彻底禁用赛博霓虹紫光、乱闪星星与机器人腔，100% 沿用启动器原生构成结构；平时沿右缘完全隐藏不挡壁纸，用时沿 `1px` 结构线丝滑推出（可一键展开全屏工作台）。

---

## 4. 内置 AI 大脑设计（`crates/dmc-ai`，对齐 `dsh`）

* **只追加 JSONL 日记与极简安全续跑**：所有聊天、思考链、脱敏工具调用按序追加记入 `.jsonl`，支持随时 Resume 与从任意节点 Fork；派发写工具前先 `flush` `tool_call`，闪退重开若发现悬空调用直接补写合成 `INTERRUPTED` **绝不静默重跑**；用户中途取消绝不把已落盘操作篡改为 `CANCELLED`。
* **各管各的主会话 + 临时并行小弟（Phase 2）**：全局与每个实例各有独立主会话；Phase 2 支持临时派并行子 Agent 分头查资料。
* **确定性前缀缓存工程 + `artifact.read` + 适配思考链**：
  * 三段静动分层 + `BTreeMap` 冻结 ~15 核心工具（**前缀字节 100% 稳定**为硬性单测门禁，云端缓存命中率按模型与场景作为顶栏观测指标，核心验收锚定**真实修崩溃成功率、单次成功修复成本与无进展轮数**）；
  * 超 8–12 KB 大产物脱敏外置至 `<DataRoot>/cache/artifacts/<session_id>/`，通过会话强绑定的 **`artifact.read`** 分页回读；
  * 按模型配置 `reasoning_replay_policy`（DeepSeek 思考模式配 `tools` 默认保留历史 `reasoning_content` 防 HTTP 400，且脱敏安全永远优先于原文回放）。
* **闭合边界压缩与防烧钱保护**：75%–80% 高水位仅在工具批完整闭合边界压缩（保留静态前缀 + 最近 4 轮 + 6 项防失忆工作记忆卡）；默认 **60 轮软熔断** + **连续 4 轮原地打转早停**；同目标读写屏障 + 只读并发提速 + 报错自带纠偏线索。

---

## 5. 文件怎么存、怎么做到「大胆折腾也能秒后悔」？

> **📌 前后端命名边界**：为了贴合玩家日常习惯，前端中文界面统一展示为 **「版本」**；而后端所有协议指令（`instance.*`）、数据结构字段（`instance_id`）、数据库与磁盘目录（`instances/`、`instance.toml`）统一保持 **`instance`（实例）** 语义不变。

* **双根目录不爆 C 盘 + 全局只读共享池**：配置、凭据箱、4 表 SQLite 放系统标准 `AppDir`；游戏本体、共享池（`assets/`、`libraries/`、`runtimes/`）、实例、副本和回收区放玩家自选的大容量 `DataRoot`。
* **单源真值 `instance.toml` + 4 张极简 SQLite 表**：每个整合包是独立文件夹，配置与单调递增 `mutation_rev` 唯一以 `instance.toml` 为真值（杜绝双源同步打架）；SQLite 只存中文 `trigram` 搜词表、`trash_entries`、`active_runs`、`cache_kv` 4 张表。
* **轻快照 + 本地回收区 + `pending_op.json` 防半残**：
  * 每次动正式实例前加单实例锁、自动拍几 KB 轻快照并写 `.dmc/pending_op.json`，被替换/删除的旧 Mod 同盘移进 `<DataRoot>/trash/blobs/`（上限 2 GB / 14 天，淘汰优先死保 `has_remote_source = 0` 本地绝版 Mod）；
  * 回滚前先做预检，缺绝版文件立即报 `ROLLBACK_MISSING_FILES` 一字节不动；若改写中途闪退断电，重开检测到 `.dmc/pending_op.json` 锁启动并从前置快照完整还原；
  * 聊天流「↩ 撤回本次修改」仅覆盖**连续归属本轮**的修订段（对照 `instance.toml` 的 `mutation_rev`），中途只要检测到你的手动修改或 CLI 插队立刻停用变灰并提示「可去快照历史恢复」。
* **日常直改 vs 物理隔离测试副本**：小事直改正式实例（带前置快照一键撤回）；修崩溃/试启动/大改走 `<DataRoot>/clones/<clone_id>/` 隔离副本——macOS/Linux 优先 CoW，Windows 与无 CoW 分区直接做**独立文件拷贝**（先验剩余空间，彻底不用 NTFS 硬链接），**绝不拷贝 `saves/` 且默认禁用 `[hooks]`**，应用或丢弃后**用完即焚**（诚实边界：保障文件级防误改与崩溃隔离，非 OS 恶意软件进程沙箱）。副本对比卡片取消勾选任意项后，顶部立刻降级黄色「未经试启动验证」警示。

---

## 6. 功能全景清单（对标 PCL2 完整度 + AI 原生能力）

### 6.1 底座、下载与全套登录
* 代理/限速/可选 DoH（支持切回系统 DNS）、官方源 + BMCLAPI 国内镜像（智能测速、断点续传、哈希校验、关掉 BMCLAPI 立即取消该源连接切回官方源、全关优雅暂停）；
* 全局默认账号 + 单实例专属覆写：离线登录（自定义 UUID/皮肤）、微软正版（浏览器本地回调 + 8 位设备码双模式）、外置登录（`authlib-injector` + LittleSkin 等常见皮肤站预设与拖链即配）、3D 皮肤预览。

### 6.2 Java、游戏安装与全资产管理
* 元数据驱动自动装 Java（覆盖至 **MC 26.1 / Java 25** 及未来版本，Mojang + Adoptium 双源，Apple Silicon ≥1.19 ARM64 / ≤1.18.2 Rosetta 2 兜底）；
* 全版本原版 + 4 大加载器：**Fabric**（勾装 Fabric API）、**NeoForge**、**Forge**、**Quilt**（勾装 QSL）；启动前快速缺损自检补齐、启动直连服、启动后最小化/隐藏、动态内存分配、导出独立启动脚本、快捷开子目录；存档备份还原、资源包/光影/数据包/截图画廊。

### 6.3 无 AI 实用诊断 + AI 创作与排错
* **二进制 Mod 体检（无 AI 100% 可用）**：3 层防炸弹（64 MiB / 4,096 条）Jar-in-Jar 解析、4 种关系边且仅对 `Ordering` 检环；仅当身份/加载器/版本区间唯一核对无歧义时提供 **0 AI 一键补齐前置**；
* **中文资源市场**：0ms 本地 SQLite `trigram` 反查中文译名表、一键批量更新 Mod；Phase 2 扩展六大品类、CurseForge 合规双保险、GitHub Releases 源与详情页缓存翻译；
* **离线崩报 + AI 副本自愈**：15 条 PCL2 级高频离线崩溃规则 + 全文件流式脱敏 `.zip` 错误报告导出；疑难崩溃一键交 AI 在隔离副本修通验货；Phase 2 扩展整合包工坊、服务器整合包自动同步（`DeepMcServerSync`）、存档时光机与跨大版本搬家助手。

### 6.4 个性化与远期预留
* 浅色 / 深色 / **OLED 纯黑** / 跟随系统四档模式、窗口透明度、动效开关、单图/轮播壁纸（Phase 2）、声明式 Bento 自由拼装首页与 AI 拼首页（Phase 2）；
* Phase 3 远期预留：零代码「说话魔改」（`[测试版]`）、标准 **MCP Server** 开放生态、服务器测速/独立联机插件、AI 虚拟玩家扩展口（`agent.player_bridge`）。

---

## 7. 渐进开发计划与首版验收标准

### 第一期（Phase 1 · MVP 首版 —— 按 M1 → M2 → M3 三个可真机运行里程碑推进）

首版按「先玩起来 → 再补齐无 AI 完整体与 CLI → 最后点亮 AI 副本自愈」的节奏推进，每完成一站即可在真机体验：

| 里程碑 | 定位 | 核心交付物 |
| :--- | :--- | :--- |
| **M1** | 能玩 MC 的极简跨平台启动器 | 4-Crate 骨架 + 凭据箱/脱敏 + 官方/BMCLAPI 双源下载 + 三类登录 + Java 25/Rosetta + Vanilla/Fabric/NeoForge 启动与实时日志 + Tauri 基础联调 |
| **M2** | 100% 无 AI 完整好用版 + 简单 CLI | 补齐 Forge/Quilt + 0ms `trigram` 中文搜 Mod + 3 层套娃体检与 0 AI 唯一补前置/批量更新 + 15 条离线崩报与全文件脱敏 ZIP + 轻快照/本地回收区/`pending_op.json` + 存档 L3 红框 + 轻量 `dmc` CLI 与本机 HTTP API |
| **M3** | AI 隔离副本自愈工作台 + 双端打包 | 物理隔离测试副本 + `dmc-ai`（DeepSeek/OpenAI/Ollama、Diff 勾选卡含取消勾选黄条、连续修订段一键撤回、`artifact.read`、60 轮熔断/4 轮早停）+ macOS Apple Silicon & Windows x64 双端总验收与打包 |

#### 首版硬性验收标准（Tier 1，macOS Apple Silicon + Windows x64 实机通过）
* **旅程一（合格现代启动器）**：跑通 3 类登录（公开发版前换官方获批微软 Client ID）、自动装 Java 25 进 **MC 26.1** 与 4 大加载器各进一次游戏并重启复启。
* **旅程二（DeepMinecraft 核心魅力）**：① 无 AI 唯一缺前置一键补齐；② AI 隔离副本（禁钩子）修通崩溃 → 取消勾选降级黄条 → 应用落盘与最新一轮「↩ 撤回」；③ **交错三次写反例**（`AI 10→11`、`CLI/手动 11→12`、`AI 12→13`）验证一键撤回自动停用变灰且玩家修改完好；以**真实修崩溃成功率、单次修复成本、无进展轮数**验收，缓存命中率分模型报告观测值。
* **5 条底线验收**：
  * **A（回滚与预检）**：断网把无来源本地 Mod 替换后从回收区 100% 滚回；淘汰后预检先报 `ROLLBACK_MISSING_FILES` 一字节不动；
  * **B（防半残、不重跑 & 活进程拦截）**：模拟改写中断重启由 `pending_op.json` 完整回退；模拟取消时已落盘项保留 `OK` 与撤回锚点、闪退悬空补 `INTERRUPTED` 不重跑；强杀启动器留活 JVM 再开 CLI 验证 `active_runs` 拦截写入；DeepSeek 与 OpenAI 各验双 User Turn + 并行工具 + 重启续聊；
  * **C（5 出口零泄露）**：带假令牌与含 `@` 代理口令跑崩溃，核查日志、工具/外置产物、JSONL、LLM 请求与真实崩溃导出 `.zip` 全文件均无明文泄露，实测 `credentials.enc` 重开不自锁；
  * **D（不可伪造 L3 审批）**：核查 `api.json` 仅本人可读、带 `Origin` 头被拒、无任何 HTTP 审批口、无桌面端 CLI 删档返退出码 `4`、真实桌面端弹出 60 秒红框确认；
  * **E（关镜像不断流）**：下载中途关 BMCLAPI 立刻切官方源续下；全关暂停、重开续传。

### 第二期（Phase 2 —— 100% 进阶内容生态与服主同步）
* **进阶资源与个性化**：六大在线资源品类（Mod/整合包/资源包/光影/数据包/世界）、CurseForge 合规双保险、GitHub Releases 模组源（`content.github`）、3D 皮肤动作预览、PCL2/HMCL/Prism 一键导入、壁纸轮播、安全声明式 Bento 拖拽自定义首页与 AI 拼首页。
* **创作与服主同步生态**：整合包工坊（蓝图装配/`.mrpack` 导出）、服务器整合包自动同步（`DeepMcServerSync` 混合省流 + 纯自托管双模式）、结构化配置编辑器。
* **进阶 AI 与存档守护**：整合包「跨大版本搬家助手」、懂本地魔改的「整合包百事通 + Spark 卡顿侦探」、「存档时光机」自动滚动备份与坏档急救医生、并行子 Agent（`subagents`）。

### 第三期（Phase 3 —— 高阶魔改与开放生态）
* 零代码「说话魔改」KubeJS/Datapack 辅助创作（**`[测试版]`**）；
* 开放标准 **MCP Server**（供外部写代码 AI 自动化测试 MC Mod，取代自研第三方进程插件框架）；
* 服务器列表测速与独立联机模块、好友联机增量同步蓝图（**`[敬请期待]`**）及 AI 虚拟玩家扩展口预留（`agent.player_bridge`）。

---

## 8. 配套规格文档一览

> 💡 第一次读建议先看 **[总导读与名词小词典（README.md）](./README.md)**。

* **总纲与三期验收**：[DESIGN.md](./DESIGN.md)（本文）
* **软件界面长啥样**：[GUI_SPEC.md](./GUI_SPEC.md)（新构成主义四大页面、推拉 AI 抽屉、4 类卡片与 60s 高危弹窗）
* **AI 怎么干活**：[WORKFLOWS.md](./WORKFLOWS.md)（副本修崩溃、从零做整合包、日常推荐与小改）
* **4-Crate 代码结构**：[PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)（4 个代码包分工、4 个轻 Trait、配置开关与 UI Slot）
* **通信与 `dmc` CLI**：[PROTOCOL.md](./PROTOCOL.md)（Tauri 直通、本机 `127.0.0.1` HTTP API、无 HTTP 审批口与 `dmc` 用法）
* **存储、副本与安全**：[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)（双目录、单源 `instance.toml`、4 表 SQLite、物理副本与 5 出口脱敏）
* **内置 AI 工作台**：[HARNESS_SPEC.md](./HARNESS_SPEC.md)（`dmc-ai` 日记本、思考链回放、确定性前缀、`artifact.read` 与连续撤回）
* **体检算法与离线崩报**：[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md)（3 层防炸弹套娃解析、0 AI 补前置、15 条离线崩溃规则与脱敏 ZIP）
* **国内与跨平台避坑**：[ECOSYSTEM.md](./ECOSYSTEM.md)（微软/外置登录、Java 25/Rosetta、BMCLAPI、双程序同包更新）
* **服务器整合包同步**：[SERVER_SYNC_SPEC.md](./SERVER_SYNC_SPEC.md)（`dmc-server-pack.json` 双模式协议与 `DeepMcServerSync`）
* **Phase 1 开发施工图**：[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)（M1 / M2 / M3 真机渐进里程碑与多 Agent 模块分工）
