---
doc_id: harness-spec
title: 内置 AI 大脑（Harness）运行时与缓存优化规格
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-harness, desktop]
depends_on: [design, plugin-kernel, protocol, storage-schema]
status: locked
---

# DeepMinecraft 内置 AI 大脑（Harness）运行时规格（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[硬盘文件与数据库](./STORAGE_SCHEMA.md) · 下一篇：[体检算法与离线崩报](./INSPECTOR_CRASH_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **深度对齐 `dsh` 与 DeepSeek**：只追加日记本支持断点续跑（带幂等键防重跑）和历史分叉；严格遵守 DeepSeek `reasoning_content` 同轮回传、跨轮剥离铁律。
> * **省钱近 10 倍的 90%+ 缓存优化**：三段静动分层 + `BTreeMap` 死排序 + 8–12 KB 大产物外置落盘 + 顶栏实时显示缓存命中率。
> * **让模型更聪明还不烧钱**：精简 ~15–20 个高内聚工具、Rust 预消化体检单、报错带纠偏线索、只读并发、75%–80% 防失忆压缩与 60 轮软熔断 / 4 轮原地打转早停。

---

## 1. 对话怎么分组？（各管各的主会话 + 临时并行小弟）

* **各管各的独立主会话（Phase 1）**：
  * **全局主会话**（存在 `<AppDir>/global_sessions/`）：聊新建整合包、跨实例整理、全局设置或拼首页；
  * **实例主会话**（存在每个实例的 `.dmc/sessions/`）：直连模型，自动带上这个实例的配置和 `PROJECT.md`，不用绕路给全局 AI 转话，又快又省钱。
* **临时并行小弟（`subagents`，Phase 2）**：
  * 遇到可以同时分头干的大活（比如同时去查 4 类 Mod 或同时读日志和翻配置文件），主会话可以临时派出几个并行子 Agent 分头查资料，干完只把结论报上来，干完就散，不把主会话的脑容量塞满。

---

## 2. 只追加的聊天「日记本」（JSONL）与断点续跑、历史分叉

AI 干的每一件事，都按时间顺序一行行追加写进 `.jsonl` 文本文件里，**绝不偷偷篡改历史记录**，而且写入前全部经过 5 出口打码（统一替换为 `<REDACTED:...>` 占位符），绝不留明文令牌。

### 日记本里只记这 10 种干净事件
| 事件名 | 通俗说明 | 记下什么内容？ |
| :--- | :--- | :--- |
| `session_meta` | 日记封面 | 会话编号、属于全局还是哪个实例、是不是从别的日记分叉来的、冻结工具目录指纹 `tools_sha256`（对应 `<AppDir>/tool_catalogs/<tools_sha256>.json`） |
| `user_input` | 玩家发的话 | 你的文字（或点“一键修复”自动带的崩溃运行号） |
| `assistant_reasoning` | AI 的思考过程 | 对齐 `dsh` 和 DeepSeek 的 `reasoning_content` 思考链及耗时 |
| `assistant_text` | AI 最终回复你的话 | 回复正文与本步 Token 消耗 |
| `tool_call` | AI 要调用工具 | 工具名/`command_id`、唯一调用号 `call_id`、同轮发射下标 `call_index`、打码后的参数 |
| `tool_result` | 工具返回的结果 | 对应 `call_id`、结果状态（含异常合成态）、已打码并一次性外置截断的返回内容 |
| `compaction` | 记忆压缩检查点 | 压缩后的工作记忆卡片（旧行仍留着，以后只从这里往后读） |
| `feedback_requested` | 弹给玩家的卡片 | 审批卡片、蓝图确认卡、副本对比卡的内容 |
| `feedback_resolved` | 玩家点的按钮 | 你点了同意、拒绝、超时取消，还是选了哪几项 |
| `turn_snapshot_ref` | 本轮快捷撤回锚点 | 绑定 `{ snapshot_id, instance_id, after_rev }`，对齐 `instances.mutation_rev` 判定撤回有效性（详见第 10.3 节） |

### 崩溃重启续跑（防重跑）& 历史分叉（Fork）
* **断点续跑（Resume）与防崩溃重跑**：
  * 平时重开软件，系统从日记本里最近一条 `compaction` 往后读，瞬间还原全部聊天和卡片。
  * **万一卡在最倒霉的瞬间崩了**（比如内核其实已经把副本应用成功了，但程序还没来得及把结果写进日记本就闪退了）：重开后发现日记末尾挂着没闭合的 `tool_call`，系统立刻拿着唯一编号 **`idempotency_key = "<会话ID>:<调用ID>"`** 去查数据库里的 `command_executions` 账本——
    * 账本写着 `SUCCEEDED` → 直接取回已脱敏结果和 `snapshot_id` 补进日记，卡片准确显示「已完成 + ↩ 撤回」；
    * 账本停在 `RUNNING` 或查无记录 → **绝不自作聪明再跑一遍**，自动补写一条合法的合成 `tool_result`（`status: "INTERRUPTED"`）闭合该 `tool_call_id`（防止续聊时大模型报 HTTP 400），并明确提示模型先查实当前状态再决定下一步（完整 4 场景闭合状态机见第 10.2 节）。
* **历史分叉（Fork）**：修一个疑难崩溃时，你可以在轨迹视图里选中历史里的任意一步点「从这里分叉」，系统把这一步之前的日记抄一份新建平行会话，方便你让 AI 换一套思路再试一次。

---

## 3. 兼容各家模型 & 对齐 DeepSeek 思考链的铁律

* **OpenAI 兼容接口全通吃**：支持自定义网址和模型名（DeepSeek / OpenAI / OpenRouter / 本地 Ollama），流式解析思考链、正文和工具调用，同时兼容部分本地模型的 `<think>...</think>` 标签。
* **DeepSeek 推理模型（`deepseek-reasoner`）的黄金协议**：
  1. **同一轮连环调工具期间**：AI 思考 → 调工具 1 → 看结果 → 再思考 → 调工具 2，这中间产生的 `reasoning_content` **必须原封不动回传给 DeepSeek**，保证它的推理脉络不断裂，发挥 100% 实力；
  2. **你发下一句新消息之后**：上一轮的旧思考链自动从发给模型的请求里剥离掉（日记本里依然完整留着给你看），省下大量 Token 钱。
* **界面呈现对齐 `dsh`**：思考链和每一步工具的入参/出参都作为清晰的轨迹节点展示，随时可看可折叠。
* **双模型省钱分流**：默认填一个模型就能开箱即用；进阶玩家可以在设置里配第二个便宜快模型（`lightweight`），专门负责做记忆压缩、翻译简介和跑简单检索小弟，主模型（`primary`）只干动脑子的重活。

---

## 4. 极致缓存命中优化（目标：90%–97%+，API 省钱近 10 倍）

DeepSeek 的硬盘上下文缓存（Context Caching）和主流大模型的 KV Cache 都有一条铁律：**「从第 0 个字开始，必须一字不差完全一样」**（Prefix Exact Match）。只要开头改了一个字或字段顺序抖动了一下，后面几万字的缓存就会瞬间报废。为了把命中率拉满，我们立下 **4 条缓存铁律**：

### 4.1 严格「三段静动分层」（绝对不把会变的东西塞在开头）
1. **第 1 层：绝对冻结层（Token 0 起点，整场会话纹丝不动）**
   * 纯静态 System Prompt（身份、安全红线、MC 排错方法论）+ **静态工具定义数组 `tools`**；
   * **禁止塞进这一层的东西**：实时时间戳、会变化的 `clone_id`、当前已装 Mod 数量或随时变化的实例状态。
2. **第 2 层：会话冻结层（开聊那一刻拍板，本会话内永不回头改）**
   * 开聊瞬间的电脑芯片/内存概况、初始 `instance.toml` 摘要与初始 `.dmc/PROJECT.md`，作为会话开头的固定背景消息；后续就算修改了实例配置，也绝不回头改这条旧消息！
3. **第 3 层：纯追加动态层（永远只往最末尾写）**
   * 建出的新 `clone_id`、刚改完的配置变化、当前时间、新的工具返回，全部作为**新消息追加在对话最尾部**，前面已经算过缓存的几万字纹丝不动。

### 4.2 确定性序列化与静态工具集（消灭 Rust `HashMap` 隐形杀手）
* Rust 默认的 `HashMap` 转 JSON 时键的顺序是**随机的**，会悄悄把缓存砸成 0%！因此发给大模型的所有 `tools` 列表与 JSON Schema 强制用 **`BTreeMap` 按字典序死排序**，并缓存已序列化好的静态字节；
* 同一场会话内**绝不在中途动态增删或重排 `tools` 数组**（哪怕玩家在设置页热关了某个插件，也绝不动已冻结的 `tools` 定义，而是在执行门禁层返回 `PLUGIN_INACTIVE` 给模型，详见第 10.1 节）；
* 已经发给过模型的历史 `tool_result` **绝不回头原地修改或事后二次截断**（截断和外置必须在第一次入队前就一次性做好）。

### 4.3 大产物外置（Artifact Offloading，大幅延缓上下文膨胀）
* 单次工具吐出超过 **8–12 KB** 的大文件（比如几万行游戏日志或 200 个 Mod 的原始清单）时，**第一时间落盘成只读临时文件**（存放于 `<DataRoot>/cache/artifacts/`，详见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)）；
* 塞进聊天上下文的 `tool_result` 只保留「关键摘要 + 文件路径 + 总行数」（已过 5 出口脱敏，敏感串统一替换为 `<REDACTED:...>`），避免 3 轮就把上下文塞爆触发压缩，让前缀缓存可以连续命中几十轮不中断。

### 4.4 实时缓存命中率监控（对齐 `dsh-context`）
* 每次 API 返回后自动读取 `usage.prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`（OpenAI 为 `cached_tokens`），记录进事件日志，并在 AI 抽屉与全屏工作台顶栏展示 **实时上下文水位圆环 + 缓存命中率（如 `上下文 32% · 缓存 94%`）**，一旦异常掉缓存一眼可见。

---

## 5. 聊久了怎么压缩记忆还「绝不失忆」？（Compaction）

因为做了大产物外置，平时很少需要压缩；直到真正逼近高水位（上下文占用达到 **75%–80%**）才批量压缩一次：
1. **保住第 1 层静态缓存**：压缩只替换旧对话历史区，**第 1 层的 System Prompt + Tools Schema 纹丝不动**，压缩完第一轮依然能命中大段静态前缀缓存；
2. 原始日记本一行都不删，只在末尾新加一条 `compaction` 检查点；
3. **最近 4 轮完整原文原样保留**，保证手头正在干的事衔接丝滑；
4. **强制留存「工作记忆卡片」**，逼着压缩摘要必须清清楚楚填好下面 6 项，防止 AI 压缩完像金鱼一样把刚才试过的坑全忘光：
   * 当前操作哪个正式实例（`active_instance_id`）；
   * 当前正在用哪个隔离副本（`active_clone_id`）；
   * 还有哪些游戏进程在跑（`active_run_ids`）；
   * 现在要解决的核心问题与最新 Mod 体检结论；
   * **已经试过并且失败的方案清单**（防止原地重复踩坑！）；
   * 下一步打算干什么。

---

## 6. 5 项定向增强：让模型在 MC 场景明显「变聪明」

1. **工具清单「瘦身聚合」（~15–20 个高内聚原语）**：
   * 不把 40 多个插件的 80 个零碎命令全倒进模型的 `tools` 里（既省 Token 又防模型挑花眼）。把高频动作合成为强原语——例如 `log.read` 一次直接返回「进程存活状态 + 退出码 + 是否有崩溃报告 + 精选脱敏日志尾段」，1 次顶 4 次；纯外观设置类命令不塞进默认排错会话工具集。
2. **Rust 先做「结构化预消化」（把十万字天书算成一页体检单）**：
   * **`crash.analyzer`**：Rust 本地规则先在 10 毫秒内提炼出「崩溃类型 + 最底层 `Caused by` 根因链 + 命中的 Mixin 类归属哪个 `.jar`」置顶，再附精选上下文；
   * **`jar.inspector`**：默认输出 **「问题优先视图」**——把缺前置、版本冲突、加载顺序环、未知包摆在最前面，其余 190 个健康 Mod 压成紧凑单行 `id@ver`，信息密度提升 10 倍，模型一眼锁死病因。
3. **报错自带「纠偏导航」（Actionable Error）**：
   * 报错不只吐错误码，而是顺手给出下一步建议与候选线索——比如搜 Mod 名字拼错找不到时，用本地中文词典模糊匹配出前 3 个最相近的 `slug` 一并回传；参数错直接标出缺哪个必填项和合法枚举值，一轮自纠错成功率大幅提升。
4. **尾部「目标进度复述」防长程跑偏（对齐 `dsh` `goal`，0 破坏缓存）**：
   * 装 80 个 Mod 或跑几十轮复杂排错时，允许 AI 维护一份轻量「当前计划与已完成勾选」，以工具结果形式**追加在上下文最末尾**（紧贴注意力最集中的位置，又不改前面前缀、完全不破坏缓存）。
5. **只读工具自动并行执行 + 保留失败轨迹**：
   * 当模型单轮一次发出多个独立只读 `tool_calls`（比如同时查 5 个 Mod 版本、同时读日志和 `PROJECT.md`）时，Harness 用 `tokio` **自动并发执行**，排错和查包耗时砍半（写同一实例的操作严格串行保安全）；
   * **绝不偷偷删掉失败的尝试记录**（Keep Failed Traces），让模型清清楚楚记得“刚才那条路试过崩了”，彻底减少原地绕圈。

---

## 7. 60 轮软熔断 + 连续 4 轮原地打转早停（守住你的钱包）

* **宽松默认 60 轮软熔断**：单次大任务默认允许 AI 最多连续调 **60 轮** 工具（照顾大型整合包长程装配和排错，可在设置页自己改上限，也能设单次 Token 预算）；
* **到了上限不发脾气直接炸掉**：暂停循环并弹一张进度卡片，告诉你跑了多少步、花了多少 Token、干到哪儿了，让你一键选 **「再给 30 轮继续」** 或 **「到此为止并总结」**；
* **原地打转早停保护**：如果 AI 连续 **4 轮** 调完全相同的工具、传完全相同的参数、报完全相同的错误码，不等到 60 轮立刻提前喊停请示你，绝不空转烧余额。

---

## 8. AI 每次调工具必走的 6 道安检门

1. **查参数对不对**：没过 JSON Schema 校验？直接把哪里写错了+合法候选人话回传给 AI 让它自己改；
2. **过三级风险门禁**：1 级直接放行（若改正式实例先自动打快照记下撤回锚点）；2 级弹确认卡；3 级弹最高级红框弹窗；你点了拒绝就优雅告诉 AI 别干了；
3. **带幂等号进内核执行**：写操作统一挂上 `idempotency_key` 记入数据库账本（同实例写操作串行，独立只读操作可并行）；
4. **过 5 出口脱敏网关**：先把结果里可能藏着的令牌密码与隐私路径全打码（统一替换为 `<REDACTED:...>` 与 `<USER_HOME>`）；
5. **大产物外置与预消化**：单次输出超过 **8–12 KB** 时立刻落盘成只读临时文件，上下文只进「结构化摘要 + 文件路径 + 总行数」（落盘后不再回头修改）；
6. **记进日记本 + 实时推到屏幕**，然后把结果喂给 AI 决定下一步。

---

## 9. 提示词组装顺序（严格对齐缓存三段分层，MC 经验段留白待特化）

代码里按严格缓存友好顺序拼装，具体面向 Minecraft 的神级经验提示词留到后面专项打磨：
1. **【绝对冻结层】** 基础身份与安全/副本铁律 + **MC 专属经验段（留白待特化）** + 经 `BTreeMap` 死排序的静态精简 `tools` 清单；
2. **【会话冻结层】** 开聊瞬间快照的电脑硬件、实例初始配置与初始 `PROJECT.md`；
3. **【尾部追加层】** 历史对话轮次、工具结果、状态变化增量与末尾目标进度卡片。

---

## 10. Wave 0 运行时精确契约（多 Agent 照抄施工版）

> **📌 命名边界约定**：前端中文界面面向玩家统一展示为 **「版本」**；但 `dmc-harness` 内部状态机、JSONL 日记本事件、AI Tool 参数与 SQLite 字段统一保持 **`instance`（`instance_id`）** 语义不变，避免跨层改名引入漂移。

### 10.1 Command → AI Tool 映射与会话冻结规则（对齐 `PLUGIN_KERNEL.md`）

**大白话**：启动器里几十个插件一共有七八十条内部指令，如果一股脑全塞给大模型，既白花 Token 钱又容易让模型挑花眼。所以我们让每个内核指令自带一张“身份标签”（`CommandMeta`），只把最常用的 ~15–20 个核心工具打包装进默认菜单。开聊那一刻，这份菜单就**塑封锁死**——哪怕聊到一半玩家去设置页关掉了某个插件，菜单一页也不能撕（撕了前缀缓存立刻清零），等 AI 真点到那道菜时，由执行门禁礼貌回一句 `PLUGIN_INACTIVE` 就行。

#### 1. `CommandMeta` 驱动的工具筛选与调度契约
Harness 启动新会话时，从内核 `CommandRegistry` 读取所有已注册命令的 `CommandMeta`（定义见 [PLUGIN_KERNEL.md](./PLUGIN_KERNEL.md)），严格按以下元数据决定**是否暴露**、**如何并发与加屏障**以及**是否记幂等账本**：

| `CommandMeta` 字段 | 枚举值 / 产出 | Harness 运行时行为（强制契约） |
| :--- | :--- | :--- |
| **`agent_exposure`** | `AgentExposure::Hidden` | **永不暴露**给 AI（如纯 UI 设置、凭据读写、内部健康检查等） |
| | `AgentExposure::CoreTool` | 纳入默认会话的 **~15–20 个核心工具集**（实例/副本、拆包体检、崩溃分析、Mod 搜索与管理、试启动/停机/日志、沙盒文件读写、目标进度等） |
| | `AgentExposure::OptionalPack(pack)` | 默认排错会话**不注入**；仅当创建指定专题工作流会话并显式启用 `pack`（如 Phase 2 的 `"modpack_authoring"`、`"server_sync"`）时，在**创建会话瞬间**一次性并入冻结菜单 |
| **`side_effect`** | `SideEffect::ReadOnly` | 无状态只读查询：同一 `target_key` 上相邻的多个只读调用可走 `tokio` **自动并发执行**；不申请实例写锁、不打前置快照、不写 `command_executions` |
| | `SideEffect::Mutating` | 持久化写操作，**严格要求 `supports_idempotency == true`**，强制触发 4 条保护：<br>① **同目标读写屏障**：在所属 `target_key` 上独占串行，严禁与同目标的只读或写操作并发交错；<br>② **先刷盘再派发**：向内核派发前必须先将 `tool_call` 写入 JSONL 并执行 `flush() + sync_data()`（防崩溃留下无日记对应的孤立账本）；<br>③ **强制幂等落账**：注入 `idempotency_key = "<session_id>:<call_id>"` 写入 SQLite `command_executions`（守住 INV-10）；<br>④ **正式实例自动快照**：目标为正式实例（非 `<DataRoot>/clones/` 副本）时先打前置快照，成功后在账本同步记入 `snapshot_id` 与写后新 `after_mutation_rev` |
| | `SideEffect::TransientControl` | 非持久化瞬态控制指令（如 `mc.launch`、`mc.stop`、`goal.update` 等）：不写 `command_executions` 幂等重放账本、不打快照、不递增 `instances.mutation_rev`；但在所属 `target_key` 上同样作为**顺序控制屏障**（防止同批次“先停机再改文件”或“先启动再读日志”乱序并发） |
| **`target_key_extractor`** | `"instance:<id>"` / `"clone:<id>"` / `"global"` | 从单次调用参数提取标准化目标键，驱动 Harness 的**同目标分波次读写屏障**（详见第 10.2 节场景 4） |

> 配合 `CommandMeta::risk_extractor`：每次工具调用执行前，由 L0 `SecurityGateway` 按「命令 + 提取出的实际目标路径」动态判定（实例内命令越界直接硬拒 `SANDBOX_VIOLATION`，仅显式宿主机路径操作及删正式存档/实例进入 L3，守住 INV-04），Harness 不得绕过或自行做静态放行。

#### 2. 确定性序列化、内容寻址落盘与会话期 `tools` 冻结（守住 INV-09）
```rust
/// 会话创建瞬间生成的不可变工具快照（整场会话生命周期内只读，永不改写）
pub struct FrozenToolCatalog {
    /// 经 BTreeMap 字典序 + Canonical JSON 递归排序后预序列化好的 OpenAI `tools` 数组字节
    /// 发往 LLM 时直接原样嵌入第 1 层静态前缀，保证字节级 100% 稳定
    pub frozen_tools_json: Arc<[u8]>,
    /// `frozen_tools_json` 的 SHA-256 指纹，写入 `session_meta` 并作为内容寻址落盘文件名
    pub tools_sha256: String,
    /// OpenAI 合规工具名 → 内核点分 command_id 映射（如 "instance__clone" -> "instance.clone"）
    /// （OpenAI/DeepSeek function.name 仅允许 [a-zA-Z0-9_-]，注册期强验 command_id 不含 "__"）
    pub tool_to_command: BTreeMap<String, String>,
    /// 内核点分 command_id → OpenAI 合规工具名反向映射（与 `tool_to_command` 构成严格双射）
    pub command_to_tool: BTreeMap<String, String>,
    /// 供 Harness 调度器本地读取的轻量元数据快照（不参与发往 LLM 的序列化）
    pub dispatch_meta: BTreeMap<String, ToolDispatchMeta>,
}

pub struct ToolDispatchMeta {
    pub command_id: String,
    pub side_effect: SideEffect,       // ReadOnly | Mutating | TransientControl
    pub supports_idempotency: bool,    // Mutating 时必须为 true
}
```

* **确定性排序与内容寻址持久化（跨重启/升级 100% 字节级还原）**：
  1. 会话创建时，所有入选工具按 `command_id` 字典序装入 `BTreeMap`，每个工具由 `schemars` 生成的 JSON Schema 经递归 `BTreeMap` 键排序规范化后序列化为 `frozen_tools_json`，计算 `tools_sha256` 并同时构建严格双射表 `tool_to_command` / `command_to_tool`；
  2. **按内容寻址持久化落盘**：创建会话时立即将 `frozen_tools_json` 原子写入 **`<AppDir>/tool_catalogs/<tools_sha256>.json`**（先写 `.tmp` + `fsync` + 原子 `rename`，若同 SHA-256 文件已存在则跳过重写天然去重），并在日记本 `session_meta` 事件中写入 `tools_sha256` 引用；
  3. **重启 Resume / 升级 / Fork 原样还原**：软件重启、插件被增删开关、甚至软件版本更新后，只要打开或分叉（`harness.session_fork`）历史会话，Harness 直接读取 `<AppDir>/tool_catalogs/<tools_sha256>.json` 并核验 SHA-256，**100% 字节级还原原始 `tools` 数组**与双向映射表（绝不重新从当前活跃插件列表拼接），守死 INV-09 前缀缓存！（仅当该目录文件被外部物理误删时，记录告警并按当前活跃工具集重建并开启新缓存前缀起点。）
* **中途热关插件的处理铁律（绝不破坏前缀缓存）**：
  1. 会话运行期间，即使 `kernel.capabilities` 广播玩家在设置页关闭了某个插件（或其下游插件级联进入 `PENDING`），Harness **绝对禁止**删减、禁用或重排当前会话的 `frozen_tools_json`；
  2. 若模型随后仍尝试调用对应工具，Harness 在执行门禁（调用 `CommandRegistry`）收到 `PLUGIN_INACTIVE` 后，直接把结构化错误作为正常 `tool_result` 返回给模型：
     ```json
     {
       "ok": false,
       "error": {
         "code": "PLUGIN_INACTIVE",
         "message": "指令 content.github 所属插件当前未启用或前置依赖未就绪。",
         "retryable": false,
         "hint": "请提示玩家在「设置 → 插件管理」中重新开启对应插件，或改用当前活跃的其他工具完成任务。"
       }
     }
     ```
  3. 仅当玩家**新建会话**时，才基于当下最新活跃插件列表重新构建新的 `FrozenToolCatalog` 并按新 SHA-256 落盘。

---

### 10.2 多并发 `tool_call` 1-to-1 闭合与崩溃/中断/审批挂起状态机（守住 INV-10）

**大白话**：OpenAI 和 DeepSeek 的聊天接口有一条硬死规矩——AI 在一条回复里一口气喊了 3 个工具干活（比如同时查日志、体检 Mod、装前置），你紧接着就**必须按顺序交回全部 3 份结果回执**。哪怕中途程序闪退、你在审批弹窗点了拒绝、等 60 秒超时，或者你按了「取消生成」，也必须给没交差的每个工具补一张“已中断/已拒绝/已取消”的合法回执。只要漏掉哪怕 1 个 `tool_call_id`，下次玩家一说话，大模型服务端就会直接甩回 **HTTP 400**，整条聊天记录当场卡死报废！

#### 1. API 1-to-1 闭合协议不变量与刷盘顺序铁律
对任意一条发出 `tool_calls = [c_0, c_1, ..., c_{k-1}]` 的 `role: "assistant"` 消息：
1. **先落盘刷盘，再派发写操作（派发前持久化铁律）**：收到 LLM 返回的 `tool_calls` 后，Harness 必须先将 `assistant_reasoning` / `assistant_text` 与全部 `tool_call` 事件（含 `call_id`、`call_index`、`command_id` 与经 `<REDACTED:...>` 脱敏的参数）按 `call_index = 0..k-1` 写入 JSONL；**在向内核派发任何 `SideEffect::Mutating` 工具之前，必须对会话 JSONL 文件句柄执行 `flush() + sync_data()` 确认落盘**，彻底杜绝崩溃时在 SQLite `command_executions` 留下无 JSONL `tool_call` 对应的孤立记录；
2. 紧随其后**必须存在且仅存在 $k$ 条 `role: "tool"` 消息**，其 `tool_call_id` 严格 1-to-1 覆盖 `c_0.id .. c_{k-1}.id`；
3. **先整批闭合刷盘，再发起下一轮请求（续跑前持久化铁律）**：全部 $k$ 条 `tool_result` 按 `call_index = 0..k-1` 顺序写入 JSONL 后、**在发起下一轮 LLM 请求或允许追加新 `role: "user"` 消息之前，必须对会话 JSONL 执行一次批次级 `flush() + sync_data()`**，杜绝模型已基于新结果继续推进而本批 `tool_result` 却因断电丢失导致重放错位；
4. 发往 LLM 的 `role: "tool"` 消息顺序与 JSONL 落盘顺序必须严格一致（按 `call_index = 0..k-1` 原始发射顺序排列）。

```text
[LLM 返回 assistant + tool_calls(0..k-1)]
       │
       ▼  1) 按 0..k-1 原始顺序写入 JSONL `tool_call` 事件
       ▼  2) 含 Mutating 工具前强制执行 `jsonl.flush() + sync_data()`
[CALLS_RECORDED]
       │
       ├──(按 target_key 分波次屏障调度：同目标只读并发 / 写与瞬态控制独占串行)──▶ [DISPATCHING]
       │                                                                               │
       │                              ┌──(命中 L2/L3 风险)──▶ 写 `feedback_requested` ─▶ [WAITING_FEEDBACK]
       │                              │                                                    │
       │                              │                   (拒绝 / 60s超时 / 取消生成) ──────┤
       │                              ▼                                                    ▼
       │                       [全部 k 项就绪]                                  先写 `feedback_resolved`
       │                              │                                                    │
       ▼ (异常闪退后 Resume)           │                                                    ▼
[CRASH_RECONCILE] ────────────────────┴──────▶ [1-to-1 闭合器：按 0..k-1 原序写 `tool_result`]
  (查 `command_executions` 账本，绝不重跑)                          │
                                                                 ▼  整批 `jsonl.flush() + sync_data()`
                                                        [ALL_CLOSED（100% 可合法发起下轮 LLM / 续聊）]
```

#### 2. 四种核心场景的精确处理契约

##### 场景 1 · 崩溃恢复且 `command_executions.status == 'SUCCEEDED'`
* **触发条件**：软件异常退出后重开，Resume 扫描最后一条 `compaction` 之后的日记本，发现存在未闭合的 `tool_call`，且按 `idempotency_key = "<session_id>:<call_id>"` 查询 SQLite `command_executions` 命中 `status == 'SUCCEEDED'`。
* **强制处理**：
  1. **绝不重跑命令**；直接从该账本行同步读取已脱敏的 **`result_json`**、**`snapshot_id`**、**`instance_id`** 与 **`after_mutation_rev`**（见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 5 节表 10）；
  2. 补写一条 `tool_result` 事件进 JSONL（`status: "OK"`，可附审计字段 `recovered_from_ledger: true`）；
  3. 若账本中 `snapshot_id` 与 `after_mutation_rev` 非空且本轮尚未写入对应 `turn_snapshot_ref`，直接以 `{ snapshot_id, instance_id, after_rev: after_mutation_rev }` **100% 精确重建 `turn_snapshot_ref`**（严格使用账本落盘时的 `after_mutation_rev` 而非盲取当前表值，确保重启后若又发生外部改动，旧撤回按钮依然准确失效），随后刷新并 `sync_data()`，界面准确恢复「已完成 + ↩ 撤回」状态。

##### 场景 2 · 崩溃恢复且 `command_executions.status` 为 `FAILED` / `ROLLED_BACK` / `RUNNING` 或查无记录
* **触发条件**：Resume 发现未闭合的 `tool_call`，查询 `command_executions` 为 `FAILED`、`ROLLED_BACK`、`RUNNING`，或查无记录（包括不入写账本的 `ReadOnly` / `TransientControl` 工具，或来不及入账就崩溃的 `Mutating` 工具）。
* **强制处理**：
  1. **严禁静默重跑**（死守 INV-10）；
  2. 若查得账本为 **`FAILED`** 或 **`ROLLED_BACK`**：直接读取账本已脱敏的 **`error_json`** 字段，忠实补写对应 `tool_result`（`status: "ERROR"`，`recovered_from_ledger: true`，完整保留原始错误码、原因与纠偏提示；若为 `ROLLED_BACK` 同时明确说明操作已安全回滚）；
  3. 若查得账本仍停在 **`RUNNING`**（上次塔台在工具执行半路异常退出；若涉及 WAL 事务，塔台启动期已先自动完成 `instance_transactions` 回退恢复）或**查无记录**：先将遗留 `RUNNING` 行更新为终止态，并向 JSONL 补写一条**合法合成 `tool_result`**（`status: "INTERRUPTED"`）：
     ```json
     {
       "type": "tool_result",
       "call_id": "call_03",
       "call_index": 2,
       "command_id": "mod.install",
       "status": "INTERRUPTED",
       "synthetic": true,
       "content": {
         "ok": false,
         "error": {
           "code": "INTERRUPTED",
           "message": "上次工具执行因程序异常中断，当前落盘状态未知（系统未自动重跑）。",
           "hint": "请先调用只读查询工具（如 mod.list / instance.list / jar.inspect）核对实际状态，再决定下一步操作。"
         }
       }
     }
     ```
  4. 同样在 Resume 阶段若发现悬空未决的 `feedback_requested`，先补写一条 `feedback_resolved`（`resolution: "interrupted"`），再补写对应 `INTERRUPTED` 合成结果。

##### 场景 3 · L2/L3 审批挂起被拒、60s 超时，或中途点击「取消生成」
* **触发条件**：
  * L2 确认卡片或 L3 红框弹窗等待期间，用户点「拒绝」（`APPROVAL_DENIED`）；
  * L3 审批弹窗等待满 `approval_timeout_sec`（默认 60s）无人操作（`APPROVAL_TIMEOUT`）；
  * 思考流、等待审批或工具执行中途，玩家在 GUI 点「取消生成」或外部发来 IPC `cancel` 帧（`CANCELLED`）。
* **严格闭合步骤（缺一不可）**：
  1. 若存在未决的 `feedback_requested`，**必须先向 JSONL 追加写入 `feedback_resolved`**（标明 `resolution: "denied" | "timeout" | "cancelled"`）；
  2. 触发当前回合的 `CancellationToken`，立即中断尚未开始的任务及可取消的在途只读任务（已进入 WAL `APPLYING` 阶段的原子事务等待自然收尾，避免强杀留下半残状态）；
  3. 为本轮 assistant 消息中**所有尚未闭合的 `tool_call_id`**（一个不漏！）逐一补写对应的合法合成 `tool_result`：
     * 被拒那一项 → `status: "APPROVAL_DENIED"`（错误码 `APPROVAL_DENIED`）；
     * 超时那一项 → `status: "APPROVAL_TIMEOUT"`（错误码 `APPROVAL_TIMEOUT`）；
     * 取消生成时的全部未闭合项，以及同批次中因前置写操作被拒/超时而被级联中止的后续未执行项 → `status: "CANCELLED"`（错误码 `CANCELLED`）；
  4. 推送本轮结束事件。所有 `tool_call_id` 100% 闭合后，玩家紧接着发任何新消息都能无缝合法续聊。

##### 场景 4 · 单轮多 `tool_calls` 的同目标读写屏障与确定性顺序铁律
当单条 assistant 消息一口气发射 `[c_0, c_1, ..., c_{k-1}]` 时：
1. **按 `target_key` 分波次的读写屏障调度（严禁同目标读写交错）**：
   * 先通过每个命令的 `CommandMeta::target_key_extractor(params)` 计算出目标键（`"instance:<id>"` / `"clone:<id>"` / `"global"`）；
   * **跨目标并行**：指向不同 `target_key` 的任务互不阻塞（例如在 `clone:cln_1` 安装 Mod 的同时，去 `global` 调 `content.search` 查资料可以并发）；
   * **同目标分波次隔离**：对同一个 `target_key`，按 `call_index = 0..k-1` 原始出现顺序切分执行波次：
     * 连续相邻的多个 `SideEffect::ReadOnly` 归入同一个**只读并行波次**，走 `tokio` 并发执行（受单会话最大并发数限制，默认 6）；
     * 凡遇到 `SideEffect::Mutating` 或 `SideEffect::TransientControl`，它单独构成一个**独占屏障波次**——必须等该 `target_key` 之前所有波次全部结束才启动，且必须等它彻底完成，才放行该 `target_key` 之后的下一个只读波次或写操作！
     * 典型例：同一轮对 `clone:cln_1` 先发 `mod.install`（`Mutating`）再发 `jar.inspect`（`ReadOnly`）时，**严禁并发交错**，必须等 `mod.install` 落盘后再执行 `jar.inspect`，保证体检看到的是安装后的最新状态；
2. **内存槽位暂存 + 原始发射序落盘屏障**：
   * 尽管并发波次中 `c_2` 可能比 `c_0` 早 100ms 跑完，Harness 仅在内存固定长度数组 `slots[call_index]` 中暂存其已脱敏（`<REDACTED:...>`）并完成 8–12 KB 外置截断（落盘 `<DataRoot>/cache/artifacts/`）的最终结果（期间可通过 `harness.stream_delta` 实时推送进度微标给界面，不卡体感）；
   * 待 `0..k-1` 全部槽位填充完毕（包含正常结果与场景 3 的合成结果）后，**严格按照 `call_index = 0, 1, ..., k-1` 的原始发射顺序**依次写入 JSONL `tool_result`，随后**在发起下一轮 LLM 请求前强制执行一次批次级 `jsonl.flush() + sync_data()`**，再以完全相同的顺序构造 `role: "tool"` 消息数组送入下一轮 LLM 请求；
   * 一旦落盘入队，**永不重排、永不原地改写或二次截断**，确保重放、断点恢复与前缀缓存字节级 100% 确定。

#### 3. `tool_result.status` 与错误码速查表（对齐 `PROTOCOL.md`）
| `tool_result.status` | `synthetic` | 对应 `error.code` | 含义与模型后续指引 |
| :--- | :--- | :--- | :--- |
| `OK` | `false` | — | 正常执行成功（含崩溃恢复从账本补齐的成功结果） |
| `ERROR` | `false` | 业务错误码（如 `PLUGIN_INACTIVE` / `INSTANCE_BUSY`） | 正常执行但业务失败，模型按 `hint` 纠偏或转告玩家 |
| `INTERRUPTED` | `true` | `INTERRUPTED` | 上次进程异常中断状态未知，**严禁直接盲目重跑**，先只读核对状态 |
| `APPROVAL_DENIED` | `true` | `APPROVAL_DENIED` | 玩家拒绝了 L2/L3 审批，停手尊重决定 |
| `APPROVAL_TIMEOUT` | `true` | `APPROVAL_TIMEOUT` | L3 弹窗 60s（或自定义时长）超时自动撤回 |
| `CANCELLED` | `true` | `CANCELLED` | 玩家点击「取消生成」或同批次级联中止 |

---

### 10.3 最新一轮「↩ 撤回」权威锚点与 `mutation_rev` 对齐（守住 INV-08）

**大白话**：为了防止你三天后手滑点一条旧聊天卡片上的「↩ 撤回」，把后来新装的 Mod 一锅端，我们绝不让前端靠“这是不是最后一条消息”来瞎猜按钮能不能点。相反，我们在数据库里给每个正式实例配了一块**只增不减的里程表（`instances.mutation_rev`）**——不管谁（GUI、CLI、AI、合并副本或回滚快照）成功改了一次正式实例，里程表就 `+1`。AI 每次改完把当时的新里程记在日记本里；只要后来又发生过任何新改动，里程表一跳，旧卡片的撤回按钮就立刻权威失效变灰！

#### 1. `turn_snapshot_ref` 事件精确契约
```json
{
  "type": "turn_snapshot_ref",
  "turn_id": "turn_01JXYZ...",
  "snapshot_id": "snap_01JXYZ...",
  "instance_id": "inst_01JXYZ...",
  "before_rev": 12,
  "after_rev": 13,
  "created_at": "2026-11-24T12:34:56Z"
}
```
* **权威三元组**：`{ snapshot_id, instance_id, after_rev }`（`before_rev` 仅用于审计展示）；
* **同轮多次写正式实例的归并规则**：若 AI 在同一个 User Turn 内连续对同一正式实例做了多次修改（例如装了 2 个 Mod 又改了 1 项配置），该轮的 `turn_snapshot_ref` 锚定**本轮首次改动该正式实例前拍摄的 `snapshot_id`**，并将 `after_rev` 更新为**本轮最后一次成功写入后的 `instances.mutation_rev`**，确保点一次「↩ 撤回本次修改」能整轮干干净净退回原点；
* **副本操作不触碰 `mutation_rev`**：AI 在隔离副本 `<DataRoot>/clones/<clone_id>/` 内反复试错不会递增正式实例的 `mutation_rev`，也不写 `turn_snapshot_ref`；只有当玩家在变更对比卡片点「应用到正式实例」并完成 `instance.apply_clone` WAL 事务后，才以正式实例的新 `mutation_rev` 落盘 `turn_snapshot_ref`。

#### 2. 后端权威判定公式（对齐 `STORAGE_SCHEMA.md`）
前端展示每张带 `turn_snapshot_ref` 的历史卡片时，是否可点击「↩ 撤回本次修改」**完全以后端权威计算的 `can_undo` 为准**，严禁前端自行推测：

```rust
use dmc_kernel::types::InstanceHealthState;

pub enum UndoDisabledReason {
    /// 实例后续已产生新改动（turn_ref.after_rev != instance.mutation_rev）
    StaleRevision,
    /// 实例当前正在运行游戏中
    InstanceBusy,
    /// 实例正处于断电 WAL 崩溃恢复中（`INSTANCE_RECOVERING`）
    InstanceRecovering,
    /// 实例上次自动崩溃恢复失败，需人工介入修复（`RECOVERY_FAILED`）
    InstanceRecoveryFailed,
    /// 对应快照已被手动清理
    SnapshotMissing,
}

/// 后端权威判定（唯一真值源：SQLite `instances.mutation_rev` 与 `InstanceHealthState`）
pub fn evaluate_can_undo(
    turn_ref: &TurnSnapshotRef,
    instance_mutation_rev: i64,
    is_busy: bool,
    instance_health: &InstanceHealthState, // Ready | Recovering | RecoveryFailed { .. }
    snapshot_exists: bool,
) -> (bool, Option<UndoDisabledReason>) {
    if turn_ref.after_rev != instance_mutation_rev {
        return (false, Some(UndoDisabledReason::StaleRevision));
    }
    match instance_health {
        InstanceHealthState::Recovering => {
            return (false, Some(UndoDisabledReason::InstanceRecovering));
        }
        InstanceHealthState::RecoveryFailed { .. } => {
            return (false, Some(UndoDisabledReason::InstanceRecoveryFailed));
        }
        InstanceHealthState::Ready => {}
    }
    if is_busy {
        return (false, Some(UndoDisabledReason::InstanceBusy));
    }
    if !snapshot_exists {
        return (false, Some(UndoDisabledReason::SnapshotMissing));
    }
    (true, None)
}
```

* **核心等式**：`can_undo = (turn_ref.after_rev == instance.mutation_rev)`（叠加 `InstanceHealthState::Ready` 健康门禁——恢复中 `Recovering` 与恢复失败 `RecoveryFailed` 均禁用撤回——以及非运行中与快照存在性保护）；
* **全路径联动**：任何入口（GUI 手动装删 Mod、改配置、`dmc CLI`、AI 新一轮直改、`instance.apply_clone`、甚至点击「↩ 撤回」自身执行的 `snapshot.rollback`）成功写入正式实例时，都在 `STORAGE_SCHEMA.md` 事务内将 `instances.mutation_rev` 原子 `+1`；旧卡片按钮随之自动置灰失效，既防误删后续改动，也防重复点撤回；若玩家希望退回更早的历史状态，统一前往「快照历史」页执行带预检的 `snapshot.rollback`。
