---
doc_id: readme
title: 设计文档总导航与名词词典（v1.0 精简版）
phase: [1, 2, 3]
audience: [human, agent]
applies_to_crates: [all]
depends_on: []
status: locked
---

# DeepMinecraft 设计文档总导航（README）

> 欢迎来到 **DeepMinecraft** 的设计蓝图中心！这里共有 **13 份分工清晰的规格文档**，全部采用**「高中生一眼读懂的大白话 + 程序员直接照着写的精确参数」**风格。
> 🤖 **如果你是参与开发的 AI Agent**：请先阅读根目录的 **[AGENTS.md](../AGENTS.md)**（8 条硬红线 + 4-Crate 模块路由表），再按需加载本目录对应文档。

---

## 1. 用 3 句话看懂 DeepMinecraft

1. **没有 AI 时，它本身就是一款跨平台、100% 达到 PCL2 完整度的高颜值启动器**：支持 Windows / macOS / Linux，覆盖 5 大加载器、三类登录、0 延迟中文搜 Mod、不用 AI 就能看懂的离线崩溃分析、不用 AI 就能一键补齐缺失前置，以及壁纸、自由拼装首页（`dmc-core` 零 AI 依赖）。
2. **接入 AI 后，它变身深度对齐 DeepSeek Harness (`dsh`) 的 MC 创作与排错工作台**：AI 不只嘴上说说，而是先建一个**物理隔离测试副本**自己修、自己试启动看日志，验通后甩出干净的对比卡片让你点「应用」或「丢弃」，绝不弄坏你的正式存档。
3. **底层极简稳健，4 个代码包打天下**：桌面端直接内嵌 Rust 核心（无需额外后台 Daemon），顺手开一个本机加密 Token 的轻量 HTTP 接口给 `dmc` 命令行用；实例配置单源存 `instance.toml`，SQLite 只留 4 张核心表，好写、好测、极难出 Bug。

---

## 2. 按你的目的，挑这几篇读最快

### 🎮 如果你想快速看清产品与体验
1. 先读 **[DESIGN.md](./DESIGN.md)**（总纲与 M1–M3 规划，5 分钟看清全局）
2. 再看 **[GUI_SPEC.md](./GUI_SPEC.md)**（新构成主义单屏页面、推拉 AI 抽屉与 4 类卡片）
3. 顺手看 **[WORKFLOWS.md](./WORKFLOWS.md)**（副本修崩溃、做整合包、日常推荐一步步流程）

### 🛠️ 如果你是准备动工的开发者 / Agent
先读 **[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)** 认领 M1 / M2 / M3 模块，再只看你负责那两篇：
* **核心存储与安全（`dmc-core/{storage,security}`）**：[PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **下载/登录/Java/启动（`dmc-core/{net,auth,java,mc}`）**：[ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **体检/中文搜/崩报（`dmc-core/content`）**：[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md)
* **轻量命令行（`dmc-cli`）**：[PROTOCOL.md](./PROTOCOL.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **内置 AI（`dmc-ai`）**：[HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md)
* **桌面界面（`apps/desktop`）**：[GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) + [FRONTEND_BRIDGE.md](./FRONTEND_BRIDGE.md)

---

## 3. 全部 13 份文档完整地图

| 序号 | 文档 | 一句话说清它讲什么 | 阶段 |
| :--- | :--- | :--- | :--- |
| 01 | **[DESIGN.md](./DESIGN.md)** | 全项目总纲：定位、4-Crate 极简架构、安全红线、功能清单与 M1–M3 验收 | 全局 |
| 02 | **[GUI_SPEC.md](./GUI_SPEC.md)** | 软件界面：新构成主义单屏布局、推拉 AI 抽屉、4 类卡片与 60s 高危弹窗 | P1 / P2 |
| 03 | **[WORKFLOWS.md](./WORKFLOWS.md)** | 三条核心 AI 工作流：副本修崩溃、从零做整合包、日常推荐与小改 | P1 / P2 |
| 04 | **[PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)** | 代码结构与模块边界：4 个 Rust 包、4 个多实现 Trait、配置开关与 UI 插槽 | P1 |
| 05 | **[PROTOCOL.md](./PROTOCOL.md)** | 通信与命令行：Tauri 直通、本机 `127.0.0.1` HTTP API、不可伪造 L3 与 `dmc` CLI | P1 |
| 06 | **[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)** | 存储与安全：双根目录、单源 `instance.toml`、4 表 SQLite、物理副本与 5 出口脱敏 | P1 |
| 07 | **[HARNESS_SPEC.md](./HARNESS_SPEC.md)** | 内置 AI（`dmc-ai`）：JSONL 日记、思考链回放、确定性前缀、`artifact.read` 与连续撤回 | P1 / P2 |
| 08 | **[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md)** | 体检与崩报算法：3 层防炸弹套娃解析、0 AI 补前置、15 条离线崩溃规则与脱敏 ZIP | P1 |
| 09 | **[ECOSYSTEM.md](./ECOSYSTEM.md)** | 国内与跨平台避坑：微软/外置登录、Java 25/Rosetta、BMCLAPI、双程序同包更新 | P1 |
| 10 | **[SERVER_SYNC_SPEC.md](./SERVER_SYNC_SPEC.md)** | 服务器整合包自动同步协议 + 配套服务端同步工具 `DeepMcServerSync` | P2 |
| 11 | **[SAVE_GIT_SPEC.md](./SAVE_GIT_SPEC.md)** | 区块级类 Git 存档时光机（SaveGit）：`.mca` 零解压切片、64 MiB Packfile、平行分支与坏档单区块三件套手术 | P2 |
| 12 | **[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)** | Phase 1 施工图：M1 / M2 / M3 三个真机渐进里程碑与多 Agent 模块分工 | P1 |
| 13 | **[FRONTEND_BRIDGE.md](./FRONTEND_BRIDGE.md)** | 前端联调对接手册：Tauri v2 最小胶水、82 条后端指令清单、7 个实时事件与 TypeScript 契约 | P1 |

---

## 4. 高中生秒懂：文档里的「技术黑话小词典」

| 黑话 / 英文 | 大白话翻译 | 生活类比 |
| :--- | :--- | :--- |
| **实例（`instance`）↔ 版本** | 前后端命名边界：前端中文界面统一展示为「版本」，后端代码/协议/目录统一保持 `instance` 语义不变 | 像店门口的**中文招牌（「版本」）**与后厨系统的**标准编号（`instance_id`）**：玩家看得顺口，接口绝不混名 |
| **4-Crate 模块划分** | 把代码分成核心引擎、AI、命令行、桌面界面 4 个独立包 | 像手机的**主板 / 摄像头 / 遥控器 / 外壳**，核心主板完全不含 AI，互不拖累、编译飞快 |
| **Tauri 直通 + 本机 HTTP API** | 界面直接调用内嵌 Rust 函数；命令行通过本机加密 Token 网页接口连桌面端 | 桌面窗口是**屋里直接说话**，命令行是**凭门禁卡按门铃**（且门铃绝不能遥控批准删档） |
| **UI Slot（前端插槽）** | 界面上按配置开关显隐的功能空位 | 像游戏里的**装备栏**：在设置里打开 AI 助手或自定义壁纸就长出对应界面，关了就立刻消失 |
| **CoW / 独立拷贝副本** | Mac 借系统秒级写时复制、Win 直接拷贝出不含存档的物理测试副本 | 像**复印一份草稿卷子**随便涂改试错，考完（应用/丢弃）直接把草稿纸撕掉，原卷毫发无损 |
| **`pending_op.json` 防半残** | 改正式实例前先打轻快照并挂个「施工中」牌子，断电重开见牌子就自动恢复原状 | 像**装修前先拍复原照并在门口挂牌**：停电中断了，来电一看牌子还在就照照片恢复干净 |
| **Prefix Cache（前缀缓存）** | 固定开头的系统指令和工具列表一字不改，让大模型复用算过的开头省钱提速 | 像**背课文接龙**：前五段一字不改，老师就不用你从头背，直接接着第六段往下背 |
| **Compaction（记忆压缩）** | 对话快满脑容量时，在工具全部交差后把旧聊天浓缩成一张 6 项记忆卡 | 像**考前整理错题本**：把厚厚一叠卷子浓缩成一页要点，原卷子依然锁在日记本里没扔 |
| **Jar-in-Jar（套娃 Mod）** | 一个 Mod 的 `.jar` 肚子里还打包了其他小前置 `.jar` | 像**俄罗斯套娃**：比如 `fabric-api.jar` 肚子里藏着 50 多个小模块，体检必须剖开看才不误报 |
| **DoH（加密查号台）** | 走加密 HTTPS 通道查网址 IP，防止网络劫持或连不上 | 像**绕开老旧路牌直接用加密导航**，直连微软、Modrinth 和 GitHub 更稳更快 |
| **SQLite FTS5 `trigram`** | 本地数据库自带的三字切分全文搜索引擎 | 像书末的**中文片段索引表**，搜“动力”不到 2 毫秒就能翻出“机械动力（Create）” |
| **`artifact.read` 外置产物** | 把超 8–12 KB 的长日志存进独立文件，只给 AI 摘要和翻页钥匙 | 像**附件文件夹**：聊天里只递一页目录，AI 需要查第 500 行报错时自己按页翻看，不撑爆记忆 |
| **双程序同包更新** | 把桌面端与 `dmc` CLI 打包在一起同步升级 | 像**两件套礼盒**：每次换新版本一起换，有游戏在玩时先静默下好，等退出本局再无缝切换 |
| **SaveGit（区块级 Packfile 时光机）** | 把 `.mca` 按单个区块去重存进 64 MiB 大包文件的类 Git 存档系统 | 像**游戏存档的无限撤回相册**：只拍变化的那几十块，省下 95% 空间，还能开平行分支或精准救单个坏档区块 |
