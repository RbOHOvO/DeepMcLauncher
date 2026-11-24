---
doc_id: readme
title: 设计文档总导航与名词词典
phase: [1, 2, 3]
audience: [human, agent]
applies_to_crates: [all]
depends_on: []
status: locked
---

# DeepMinecraft 设计文档总导航（README）

> 欢迎来到 **DeepMinecraft** 的设计蓝图中心！这里共有 **11 份分工清晰的规格文档**，全部采用**「高中生一眼读懂的大白话 + 程序员直接照着写的精确参数」**风格。
> 🤖 **如果你是参与开发的 AI Agent**：请先阅读仓库根目录的 **[AGENTS.md](../AGENTS.md)**（12 条跨模块红线 + 按战线最小必读清单），再按需加载本目录对应文档。

---

## 1. 用 3 句话看懂 DeepMinecraft

1. **没有 AI 时，它本身就是一款跨平台、100% 达到 PCL2 完整度的高颜值启动器**：支持 Windows / macOS / Linux，覆盖全部主流加载器、三类登录、0 延迟中文搜 Mod、不用 AI 就能看懂的离线崩溃分析、不用 AI 就能一键补齐缺失前置，以及壁纸、自由拼装首页。
2. **接入 AI 后，它变身深度对齐 DeepSeek Harness (`dsh`) 的 MC 创作与排错工作台**：AI 不只在聊天框嘴上说说，而是能先克隆一个**隔离测试副本**自己修、自己试启动看日志，验通后再把干净的对比卡片摆在你面前点「应用」或「丢弃」，绝不弄坏你的正式存档。
3. **底层像乐高积木，又像机场塔台**：一切功能拆成可开关的插件；电脑里永远只有 1 个轻量后台塔台（单内核 Daemon）统一伺候桌面窗口、内置 AI 和外部命令行（`dmc CLI`），并把 DeepSeek 缓存命中率优化到 **90%–97%+**（省下近 10 倍 API 费用）。

---

## 2. 按你的目的，挑这几篇读最快

### 🎮 如果你想快速看懂产品长啥样、好不好用
1. 先读 **[DESIGN.md](./DESIGN.md)**（总纲与三期规划，5 分钟看清全局）
2. 再看 **[GUI_SPEC.md](./GUI_SPEC.md)**（页面草图、按钮位置与各种卡片长啥样）
3. 顺手看 **[WORKFLOWS.md](./WORKFLOWS.md)**（修崩溃、做整合包、推荐 Mod 的真实一步步体验）

### 🤖 如果你最关心 AI 怎么干活、怎么省钱变聪明
1. **[HARNESS_SPEC.md](./HARNESS_SPEC.md)**（对齐 `dsh` 的日记本、DeepSeek 思考链铁律、90%+ 缓存优化、防失忆压缩与 60 轮熔断）
2. **[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md)**（套娃 Mod 体检算法、15 条 PCL2 级离线崩溃规则与给 AI 看的紧凑视图）

### 🛠️ 如果你是准备动工的开发者 / 多 Agent 战线成员
先读 **[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)** 认领你的波次和代码领地，然后只看你对应的那两份规格：
* **Wave 0（底座与协议）**：[PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md) + [PROTOCOL.md](./PROTOCOL.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **战线 A（网络/下载/登录/回收区）**：[ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **战线 B（Java 25/五大核心/副本与防断电事务）**：[ECOSYSTEM.md](./ECOSYSTEM.md) + [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)
* **战线 C（套娃体检/中文搜索/离线崩报）**：[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md) + [ECOSYSTEM.md](./ECOSYSTEM.md)
* **战线 D（内置 AI 大脑）**：[HARNESS_SPEC.md](./HARNESS_SPEC.md) + [WORKFLOWS.md](./WORKFLOWS.md) + [PROTOCOL.md](./PROTOCOL.md)
* **战线 E（桌面界面 GUI）**：[GUI_SPEC.md](./GUI_SPEC.md) + [PROTOCOL.md](./PROTOCOL.md) + [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)
* **Phase 2 服务器同步生态**：[SERVER_SYNC_SPEC.md](./SERVER_SYNC_SPEC.md)

---

## 3. 全部 11 份文档完整地图

| 序号 | 文档 | 一句话说清它讲什么 | 阶段 |
| :--- | :--- | :--- | :--- |
| 01 | **[DESIGN.md](./DESIGN.md)** | 全项目总纲：定位、架构、安全红线、全功能清单与三期验收标准 | 全局 |
| 02 | **[GUI_SPEC.md](./GUI_SPEC.md)** | 软件界面：PCL2 顶栏首页、Modrinth 实例页、AI 抽屉/全屏与 4 类卡片 | P1 / P2 |
| 03 | **[WORKFLOWS.md](./WORKFLOWS.md)** | 三条核心 AI 工作流：副本修崩溃、从零做整合包、日常推荐与小改 | P1 / P2 |
| 04 | **[PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)** | 插件与代码结构：9 个 Rust 包分工、5 状态机、倒序清理与前端插槽 | P1 |
| 05 | **[PROTOCOL.md](./PROTOCOL.md)** | 三端通信协议：本地通道、真假 GUI 防冒充、错误码与 `dmc` 命令行 | P1 |
| 06 | **[STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)** | 硬盘与数据库：两套目录、回收区、零拷贝副本、防断电事务与 10 张表 | P1 |
| 07 | **[HARNESS_SPEC.md](./HARNESS_SPEC.md)** | 内置 AI 大脑：日记本、幂等防重跑、DeepSeek 思考链与 90%+ 缓存优化 | P1 / P2 |
| 08 | **[INSPECTOR_CRASH_SPEC.md](./INSPECTOR_CRASH_SPEC.md)** | 体检与崩报算法：套娃 Jar-in-Jar、虚拟环境节点、15 条离线崩溃规则 | P1 |
| 09 | **[ECOSYSTEM.md](./ECOSYSTEM.md)** | 国内与跨平台避坑：微软/外置登录、Java 25/Rosetta、BMCLAPI、三程序同步更新 | P1 |
| 10 | **[SERVER_SYNC_SPEC.md](./SERVER_SYNC_SPEC.md)** | 服务器整合包自动同步协议 + 配套服务端同步工具 `DeepMcServerSync` | P2 |
| 11 | **[ROADMAP_PHASE1.md](./ROADMAP_PHASE1.md)** | Phase 1 开发施工图：Wave 0–3 多 Agent 并行分工与验收门禁 | P1 |

---

## 4. 高中生秒懂：文档里的「技术黑话小词典」

遇到不熟的英文词，来这里扫一眼就懂：

| 黑话 / 英文 | 大白话翻译 | 生活类比 |
| :--- | :--- | :--- |
| **实例（`instance`）↔ 版本** | 前后端命名边界：前端中文界面统一展示为「版本」，后端协议/数据结构/SQLite/磁盘目录统一保持 `instance` 语义不变 | 像同一家店门口挂的**中文招牌（「版本」）**与后厨系统的**标准编号（`instance_id`）**：玩家看得顺口，前后端接口绝不混名 |
| **Daemon（单内核塔台）** | 在后台统一干活的单个核心程序 | 像**机场塔台**：全场只要 1 座塔台，但能同时指挥很多架 MC 飞机起降，没飞机时自动下班不占内存 |
| **L0 / L1 / L2 插件** | 把软件按稳定程度拆成的三层积木 | **L0** 是水电地基（焊死不能拆）；**L1** 是普通家具积木（随时开关）；**L2** 是外接小电器（崩了也不拖累房子） |
| **UI Slot（前端插槽）** | 界面上提前留好的空位 | 像游戏里的**装备栏**：后端开了 AI 助手插件（`harness.core`）或自定义首页壁纸插件（`ui.wallpaper`），界面对应位置就长出抽屉入口或壁纸层；关了插件就立刻消失 |
| **Local Socket / NDJSON** | 电脑内部程序间传话的私密管道 + 一行一条 JSON | 像写字楼里的**内部电话线**，每次只说一句格式规整的话，外部程序和脚本一听就懂 |
| **CoW（写时复制）** | 瞬间克隆文件但先不占双倍硬盘，改的时候再分开 | 像**共享草稿纸**：没涂改前共用同一张纸，真要写字那秒才悄悄给你换一张新纸 |
| **WAL 崩溃恢复事务** | 改多个文件前先把账本记进数据库，断电重启照账本还原 | 像**搬家先列清单再搬箱子**：搬到一半停电了，来电后照清单把东西摆回原位，绝不丢东西 |
| **幂等键（Idempotency Key）** | 给每次写操作贴一张唯一编号小纸条 | 像**快递单号**：哪怕网断了重发一次请求，仓库一看单号已经发过货，绝不会重复发两件 |
| **Prefix Cache（前缀缓存）** | 大模型记住对话前面一模一样的几万字，直接打 1 折复用 | 像**背课文接龙**：只要前五段一字不改，老师就不用你从头背，直接接着第六段往下背，又快又省钱 |
| **Compaction（记忆压缩）** | 对话太长快塞满脑容量时，把旧聊天浓缩成一张记忆卡 | 像**考前整理错题本**：把厚厚一叠卷子浓缩成一页核心要点，原卷子依然锁在柜子里没扔 |
| **Jar-in-Jar（套娃 Mod）** | 一个 Mod 的 `.jar` 肚子里还打包了其他小前置 `.jar` | 像**俄罗斯套娃**：比如 `fabric-api.jar` 肚子里藏着 50 多个小模块，体检时必须把肚子剖开看才不误报 |
| **DoH（加密查号台）** | 走加密 HTTPS 通道查网址 IP，防止运营商查号台指错路 | 像**绕开老旧路牌直接用加密导航**，直连微软、Modrinth 和 GitHub 更稳更快 |
| **SQLite FTS5** | 本地数据库自带的超快文字搜索引擎 | 像书本最后自带的**拼音索引表**，搜“机械动力”不到 2 毫秒就能翻出英文原名 |
| **Sidecar（三程序同包）** | 把桌面端、塔台、命令行打进同一个安装包一起更新 | 像**三件套礼盒**：每次换新版本一起换，绝不会出现新遥控器配旧电视机的情况 |
