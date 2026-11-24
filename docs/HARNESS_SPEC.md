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
> * **深度对齐 `dsh` 与多模型思考链**：只追加日记本支持断点续跑（先刷盘再记幂等账本防重跑、取消绝不篡改已落盘操作）和历史分叉；按模型/供应商配置 `ReasoningReplayPolicy`（DeepSeek 思考模式配工具时完整保留历史 `reasoning_content` 防 HTTP 400）。
> * **确定性前缀工程 + 可回读大产物**：三段静动分层 + `BTreeMap` 内容寻址冻结工具字节（硬性字节稳定门禁）+ 8–12 KB 大产物外置并通过 `artifact.read` 会话授权分页回读；云端缓存命中率作为分模型/分场景的观测指标，以**真实修崩溃成功率、单次成功修复成本、无进展轮数**为核心验收。
> * **让模型更聪明还不烧钱**：精简 ~15–20 个高内聚工具、Rust 预消化体检单、报错带纠偏线索、同目标读写屏障并发、闭合批次边界压缩与 60 轮软熔断 / 4 轮原地打转早停。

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
| `turn_snapshot_ref` | 本轮快捷撤回锚点 | 绑定连续修订段 `{ snapshot_id, instance_id, base_rev, last_rev, interrupted_by_external_write, target_fingerprints }`，遇跨写者插队立刻切断一键撤回（详见第 10.3 节） |

### 崩溃重启续跑（防重跑）& 历史分叉（Fork）
* **断点续跑（Resume）与防崩溃重跑**：
  * 平时重开软件，系统从日记本里最近一条 `compaction` 往后读，瞬间还原全部聊天和卡片。
  * **万一卡在最倒霉的瞬间崩了**（比如内核其实已经把副本应用成功了，但程序还没来得及把结果写进日记本就闪退了）：重开后发现日记末尾挂着没闭合的 `tool_call`，系统立刻拿着唯一编号 **`idempotency_key = "<会话ID>:<调用ID>"`** 去查数据库里的 `command_executions` 账本——
    * 账本写着 `SUCCEEDED` → 直接取回已脱敏结果和 `snapshot_id` 补进日记，卡片准确显示「已完成 + ↩ 撤回」；
    * 账本停在 `RUNNING` 或查无记录 → **绝不自作聪明再跑一遍**，自动补写一条合法的合成 `tool_result`（`status: "INTERRUPTED"`）闭合该 `tool_call_id`（防止续聊时大模型报 HTTP 400），并明确提示模型先查实当前状态再决定下一步（完整 4 场景闭合状态机见第 10.2 节）。
* **历史分叉（Fork）**：修一个疑难崩溃时，你可以在轨迹视图里选中历史里的任意一步点「从这里分叉」，系统把这一步之前的日记抄一份新建平行会话，方便你让 AI 换一套思路再试一次。

---

## 3. 兼容各家模型 & 按供应商适配思考链回放策略

* **OpenAI 兼容接口全通吃**：支持自定义网址和模型名（DeepSeek / OpenAI / OpenRouter / 本地 Ollama），流式解析思考链、正文和工具调用，同时兼容部分本地模型的 `<think>...</think>` 标签。
* **按供应商/模型自动选择思考链回放策略（`ReasoningReplayPolicy`）**：
  * 不同模型厂商对历史 `reasoning_content` 的接口协议并不相同，**绝不能写死“跨 User Turn 一律剥离”**——例如 DeepSeek 官方 Thinking Mode 规范明确要求，当请求携带 `tools` 时，后续轮次必须完整回传先前各轮的 `reasoning_content`，盲目剥离会直接触发 **HTTP 400**！
  * 因此 Harness 按 `(provider, model, api_mode, protocol_version)` 自动匹配 **`ReasoningReplayPolicy`**，并与 SQLite `ai_profiles.reasoning_replay_policy`（`'auto' | 'preserve_across_turns_with_tools' | 'current_user_turn_only' | 'omit'`）完全对应（精确枚举与规则见第 10.2.4 节）：
    1. **自动匹配（`'auto'`，默认）**：DeepSeek 思考模式配工具自动解析为 **`PreserveAcrossTurnsWithTools`**（`'preserve_across_turns_with_tools'`），跨 User Turn 完整回传先前各轮的 `reasoning_content`，杜绝第二轮续聊炸 400；
    2. **仅当前轮回传（`'current_user_turn_only'` / `CurrentUserTurnOnly`）** / **不回传（`'omit'` / `Omit`）**：分别适配支持跨轮剥离的模型与常规非推理模型；
  * **脱敏安全永远优先于原文回放**：如果某段思考链触发了 L0 凭据脱敏（命中 `<REDACTED:...>`）且改写原文会破坏供应商签名/回放校验，**严禁为了凑协议而回传未脱敏原文**，必须立刻截断原文回放，改为从已脱敏摘要开启新上下文。
* **界面呈现对齐 `dsh`**：思考链和每一步工具的入参/出参都作为清晰的轨迹节点展示，随时可看可折叠。
* **双模型省钱分流**：默认填一个模型就能开箱即用；进阶玩家可以在设置里配第二个便宜快模型（`lightweight`），专门负责做记忆压缩、翻译简介和跑简单检索小弟，主模型（`primary`）只干动脑子的重活。

---

## 4. 确定性前缀缓存工程与大产物按需回读

DeepSeek 的硬盘上下文缓存（Context Caching）和主流大模型的 KV Cache 都有一条铁律：**「从第 0 个字开始，必须一字不差完全一样」**（Prefix Exact Match）。只要开头改了一个字或字段顺序抖动了一下，前面几万字的缓存就会瞬间报废。为了在客户端侧做到极致稳定，同时避免把不受客户端控制的云端命中率当成脆弱红线，我们明确区分 **硬性工程门禁** 与 **观测指标**：

* **硬性单元测试门禁**：第 1 层静态前缀与 `FrozenToolCatalog` 序列化字节 **100% 确定性稳定**（跨轮次、跨重启、跨插件开关、跨 Fork 不抖动 1 字节）。
* **核心产品验收指标**：以**真实修崩溃成功率、单次成功修复成本、无进展轮数**（叠加单次 Token 预算上限）作为 Phase 1 核心验收门禁；**云端缓存命中率**（如 `上下文 32% · 缓存 94%`）改为按模型与场景分别报告的**观测指标**（因服务端 KV 淘汰、输出占比和压缩后有效前缀不受客户端单方决定）。

### 4.1 严格「三段静动分层」（绝对不把会变的东西塞在开头）
1. **第 1 层：绝对冻结层（Token 0 起点，整场会话纹丝不动）**
   * 纯静态 System Prompt（身份、安全红线、MC 排错方法论）+ **静态工具定义数组 `tools`**；
   * **禁止塞进这一层的东西**：实时时间戳、会变化的 `clone_id`、当前已装 Mod 数量或随时变化的实例状态。
2. **第 2 层：会话冻结层（开聊那一刻拍板，本会话内永不回头改）**
   * 开聊瞬间的电脑芯片/内存概况、初始 `instance.toml` 摘要与初始 `.dmc/PROJECT.md`，作为会话开头的固定背景消息；后续就算修改了实例配置，也绝不回头改这条旧消息！
3. **第 3 层：纯追加动态层（永远只往最末尾写）**
   * 建出的新 `clone_id`、刚改完的配置变化、当前时间、新的工具返回，全部作为**新消息追加在对话最尾部**，前面已经算过缓存的几万字纹丝不动。

### 4.2 确定性序列化与静态工具集（消灭 Rust `HashMap` 隐形杀手）
* Rust 默认的 `HashMap` 转 JSON 时键的顺序是**随机的**，会悄悄把缓存砸成 0%！因此发给大模型的所有 `tools` 列表与 JSON Schema 强制用 **`BTreeMap` 按字典序死排序**，并按内容寻址持久化到 `<AppDir>/tool_catalogs/<tools_sha256>.json`；
* 同一场会话内**绝不在中途动态增删或重排 `tools` 数组**（哪怕玩家在设置页热关了某个插件，也绝不动已冻结的 `tools` 定义，而是在执行门禁层返回 `PLUGIN_INACTIVE` 给模型，详见第 10.1 节）；
* 已经发给过模型的历史 `tool_result` **绝不回头原地修改或事后二次截断**（截断和外置必须在第一次入队前就一次性做好）。

### 4.3 大产物外置 + `artifact.read` 会话授权分页回读
* 单次工具吐出超过 **8–12 KB** 的大文件（比如几万行游戏日志或 200 个 Mod 的原始清单）时，**第一时间完成 `<REDACTED:...>` 脱敏并落盘成只读临时文件**，统一存入按会话隔离的目录：
  **`<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`**（详见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md)）；
* 塞进聊天上下文的 `tool_result` 只保留「结构化摘要 + `artifact_id` + 总行数 + 回读提示」，避免 3 轮就把上下文塞爆触发压缩；
* **解决“实例沙盒外无法回读”盲区**：因为外置目录位于实例文件夹之外，普通 `workspace.read_file` 会将其拦截为 `SANDBOX_VIOLATION`；因此内置核心只读工具 **`artifact.read`**（`AgentExposure::CoreTool`、`SideEffect::ReadOnly`）——其暴露给大模型的工具参数 Schema **严格只包含 `{ artifact_id, offset_line, limit_lines }`**（绝不接受模型自填 `session_id`），由 Harness 在派发内核指令时通过私有不可伪造的 **`CommandExecContext::authenticated_session_id()`** 自动强绑定当前会话 ID，只允许分页读取本会话名下的 `<artifact_id>.txt`（校验 `artifact_id` 仅含合法字符防路径穿越，严禁跨会话读取），当摘要遗漏关键报错堆栈时模型可精准翻页查阅而不空转！

### 4.4 实时观测指标与顶栏监控（对齐 `dsh-context`）
* 每次 API 返回后自动读取 `usage.prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`（OpenAI 为 `cached_tokens`），记录进事件日志，并在 AI 抽屉与全屏工作台顶栏展示 **实时上下文水位圆环 + 本会话缓存命中率观测值（如 `上下文 32% · 缓存 94%`）**，按模型与任务类型单独汇总成本与命中观测，一旦异常掉缓存一眼可见。

---

## 5. 聊久了怎么压缩记忆还「绝不失忆」？（Compaction）

因为做了大产物外置与 `artifact.read` 分页回读，平时很少需要压缩；直到真正逼近高水位（上下文占用达到 **75%–80%**）才批量压缩一次：
1. **严格闭合批次边界铁律**：Compaction **只允许在所有 `tool_call` / `tool_result` 完整 1-to-1 闭合的批次边界触发**，严禁在工具批执行中途、悬空审批期或未闭合的 `assistant` 工具消息之后强行压缩；
2. **保住第 1 层静态缓存**：压缩只替换旧对话历史区，**第 1 层的 System Prompt + Tools Schema 纹丝不动**，压缩完第一轮依然能复用静态前缀；
3. 原始日记本一行都不删，只在末尾新加一条 `compaction` 检查点；
4. **最近 4 轮完整原文原样保留**（若第 4 轮边界落在工具调用链中间，自动向前/向后对齐至最近一个完整闭合的 User Turn 边界），保证手头正在干的事衔接丝滑；
5. **强制留存「工作记忆卡片」**，逼着压缩摘要必须清清楚楚填好下面 6 项，防止 AI 压缩完像金鱼一样把刚才试过的坑全忘光：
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
5. **大产物外置与按需回读**：单次输出超过 **8–12 KB** 时立刻脱敏落盘至 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`，上下文只进「结构化摘要 + `artifact_id` + 总行数」（落盘后不再回头修改），模型按需调 `artifact.read` 分页查阅；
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
| | `AgentExposure::CoreTool` | 纳入默认会话的 **~15–20 个核心工具集**（实例/副本、拆包体检、崩溃分析、Mod 搜索与管理、试启动/停机/日志、沙盒文件读写、外置产物分页回读 **`artifact.read`**〔模型入参仅 `{ artifact_id, offset_line, limit_lines }`，禁止模型自填 `session_id`，由 Harness 经内核私有只读 `CommandExecContext::authenticated_session_id()` 强绑当前会话〕、目标进度等） |
| | `AgentExposure::OptionalPack(pack)` | 默认排错会话**不注入**；仅当创建指定专题工作流会话并显式启用 `pack`（如 Phase 2 的 `"modpack_authoring"`、`"server_sync"`）时，在**创建会话瞬间**一次性并入冻结菜单 |
| **`side_effect`** | `SideEffect::ReadOnly` | 无状态只读查询（含 `artifact.read`）：同一 `target_key` 上相邻的多个只读调用可走 `tokio` **自动并发执行**；不申请实例写锁、不打前置快照、不写 `command_executions` |
| | `SideEffect::Mutating` | 持久化写操作，**严格要求 `supports_idempotency == true`**，强制触发 4 条保护：<br>① **同目标读写屏障**：在所属 `target_key` 上独占串行，严禁与同目标的只读或写操作并发交错；<br>② **先刷盘再派发**：向内核派发前必须先将 `tool_call` 写入 JSONL 并执行 `flush() + sync_data()`（防崩溃留下无日记对应的孤立账本）；<br>③ **强制幂等落账**：注入 `idempotency_key = "<session_id>:<call_id>"` 写入 SQLite `command_executions`（守住 INV-10）；<br>④ **统一走 L0 事务与自动快照**：目标为正式实例（非 `<DataRoot>/clones/` 副本）时一律经由 L0 不可卸载的 `InstanceCoordinator` 提交 `FileMutationPlan`，自动打前置快照并记录写前/写后版本（`before_rev`、`after_mutation_rev`）与变更文件指纹 |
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
3. **先整批闭合与撤回锚点同批刷盘，再发起下一轮请求（续跑前持久化铁律）**：全部 $k$ 条 `tool_result` 按 `call_index = 0..k-1` 顺序写入 JSONL，并**在同一 JSONL 批次内写出对应的 `turn_snapshot_ref`（含最新 `base_rev`/`last_rev`/`interrupted_by_external_write`/`target_fingerprints`）**，随后**在发起下一轮 LLM 请求或允许追加新 `role: "user"` 消息之前，必须对会话 JSONL 执行一次批次级 `flush() + sync_data()`**，杜绝模型已基于新结果继续推进而本批 `tool_result` 或撤回锚点却因断电丢失；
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
       │                       [全部 k 项就绪]               先落盘 `feedback_resolved` + `flush()/sync_data()`
       │                              │                                                    │
       ▼ (异常闪退后 Resume)           │                                                    ▼
[CRASH_RECONCILE] ────────────────────┴──────▶ [1-to-1 闭合器：按 0..k-1 写 `tool_result` + 同批写 `turn_snapshot_ref`]
  (查 `command_executions` 账本 + 核验 `turn_snapshot_ref` 齐备，绝不重跑)     │
                                                                             ▼  整批 `jsonl.flush() + sync_data()`
                                                                    [ALL_CLOSED（100% 可合法发起下轮 LLM / 续聊）]
```

#### 2. 四种核心场景的精确处理契约

##### 场景 1 · 崩溃恢复且 `command_executions.status == 'SUCCEEDED'`（含 `turn_snapshot_ref` 遗漏补齐）
* **触发条件**：软件异常退出后重开，Resume 扫描最后一条 `compaction` 之后的日记本，同时核查两类窗口：
  1. 存在未闭合的 `tool_call`，且按 `idempotency_key = "<session_id>:<call_id>"` 查询 SQLite `command_executions` 命中 `status == 'SUCCEEDED'`；
  2. **本轮已有 `Mutating` 的 `tool_result(status: "OK")` 落盘，但崩溃恰好卡在 `tool_result` 与 `turn_snapshot_ref` 之间导致锚点缺失或未更新到最新 `after_mutation_rev`**。
* **强制处理**：
  1. **绝不重跑命令**；直接从对应 `command_executions` 行同步读取已脱敏的 **`result_json`**、**`snapshot_id`**、**`instance_id`**、**`after_mutation_rev`** 与 **`target_fingerprints_json`**（已在 WAL `DONE` 提交删除 `tx_plan.json` **之前**持久化落库，见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 4.3 & 5.3 节）；
  2. 对尚无 `tool_result` 的项，补写一条 `tool_result` 事件进 JSONL（`status: "OK"`，可附审计字段 `recovered_from_ledger: true`）；
  3. 无论 `tool_result` 是本次补写还是崩溃前已落盘，只要账本中 `snapshot_id` 与 `after_mutation_rev` 非空且本轮尚未配齐/同步该次写入对应的 `turn_snapshot_ref`，Resume 必须按第 10.3 节连续修订段规则从账本幂等重建/更新 `turn_snapshot_ref`——其中 **`target_fingerprints` 直接从 `command_executions.target_fingerprints_json` 反序列化为 `BTreeMap<String, Option<String>>`**（绝不依赖已被清理的 `tx_plan.json` 或可变 `result_json`），同时完成 `base_rev`、`last_rev = after_mutation_rev` 与 `interrupted_by_external_write` 连续性判定，随后在同一批次执行 `jsonl.flush() + sync_data()`，杜绝任何「已落盘成功却丢撤回锚点或丢指纹」窗口。

##### 场景 2 · 崩溃恢复且 `command_executions.status` 为 `FAILED` / `ROLLED_BACK` / `RUNNING` 或查无记录
* **触发条件**：Resume 发现未闭合的 `tool_call`，查询 `command_executions` 为 `FAILED`、`ROLLED_BACK`、`RUNNING`，或查无记录（包括不入写账本的 `ReadOnly` / `TransientControl` 工具，或来不及入账就崩溃的 `Mutating` 工具）。
* **强制处理**：
  1. **严禁静默重跑**（死守 INV-10）；
  2. 若查得账本为 **`FAILED`** 或 **`ROLLED_BACK`**：直接读取账本已脱敏的 **`error_json`** 字段，忠实补写对应 `tool_result`（`status: "ERROR"`，`recovered_from_ledger: true`，完整保留原始错误码、原因与纠偏提示；若为 `ROLLED_BACK` 同时明确说明操作已安全回滚）；
  3. 若查得账本仍停在 **`RUNNING`**（上次塔台在工具执行半路异常退出；若涉及 WAL 事务，塔台启动期已先自动完成 `instance_transactions` 全量预检与回退恢复）或**查无记录**：先将遗留 `RUNNING` 行更新为终止态，随后检查日记本是否已落盘该批次的取消决定 `feedback_resolved(decision = "cancelled")`——
     * 若取消决定**尚未落盘**即发生强杀：诚实补写合成 `tool_result`（`status: "INTERRUPTED"`）：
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
     * 若日记本已落盘 **`feedback_resolved(decision = "cancelled")`**（说明取消决定已先刷盘持久化再发生强杀）：未提交的待决项按场景 3 准确闭合为 `status: "CANCELLED"`（而已提交项仍按场景 1 保留 `OK` 与 `turn_snapshot_ref`）；
  4. 若 Resume 阶段发现悬空未决的 `feedback_requested`（且无已落盘的 `feedback_resolved`），先补写 `feedback_resolved`（`decision: "interrupted"`），再补写对应 `INTERRUPTED` 合成结果并执行批次级 `flush() + sync_data()`。

##### 场景 3 · L2/L3 审批挂起被拒、60s 超时，或中途点击「取消生成」（严禁把已落盘操作写成 `CANCELLED`！）
* **触发条件**：
  * L2 确认卡片或 L3 红框弹窗等待期间，用户点「拒绝」（`APPROVAL_DENIED`）；
  * L3 审批弹窗等待满 `approval_timeout_sec`（默认 60s）无人操作（`APPROVAL_TIMEOUT`）；
  * 思考流、等待审批或工具执行中途，玩家在 GUI 点「取消生成」或外部发来 IPC `cancel` 帧（`CANCELLED`）。
* **核心防失真红线（P0-6）**：
  * **取消只作用于“尚未开始执行”或“仍在等待审批/可安全中断”的项，绝对禁止把已经提交落盘（`SUCCEEDED`）或已进入 WAL `APPLYING` 阶段的写操作篡改写成 `CANCELLED`！** 否则磁盘已真改、玩家和模型却以为被取消，下一轮必然发生重复写入或数据错乱。
* **严格闭合与落盘时序（缺一不可）**：
  1. **先持久化取消/审批决定**：用户点击取消（或拒绝/超时）时，Harness **必须先向 JSONL 追加写入 `feedback_resolved`（如 `decision: "cancelled" | "denied" | "timeout"`）并立刻执行 `jsonl.flush() + sync_data()`**，确认用户决定落盘后再中止待决项——由此建立清晰崩溃边界：**“取消决定落盘后重启”**未提交项恢复为 `CANCELLED`，**“取消指令尚未落盘前即强杀”**未提交项诚实恢复为 `INTERRUPTED`；
  2. 触发当前回合的 `CancellationToken`，仅中断尚未开始的任务、等待审批的挂起项与可安全取消的在途只读任务；**对同一批次中已提交或已进入 `APPLYING` 阶段的项，必须等待其结账并读取内核/`command_executions` 权威终态**；
  3. 逐项按 **`call_index = 0..k-1` 原始发射顺序**在同一 JSONL 批次内落盘所有 `tool_result` 与对应的 `turn_snapshot_ref`：
     * **已提交成功项（SQLite `command_executions.status == 'SUCCEEDED'`，含等结账成功的 `APPLYING` 项）** → **如实保留 JSONL `tool_result.status == "OK"`，并同批落盘对应的 `turn_snapshot_ref` 撤回锚点**（绝不改写成 `CANCELLED`！）；
     * 已正常失败/回滚项 → 如实保留 `status: "ERROR"` 及脱敏错误信息；
     * 审批被拒那一项 → 补写合成 `status: "APPROVAL_DENIED"`（错误码 `APPROVAL_DENIED`）；
     * 审批超时那一项 → 补写合成 `status: "APPROVAL_TIMEOUT"`（错误码 `APPROVAL_TIMEOUT`）；
     * 尚未开始或被安全中止的其余项（含因前置写操作被拒/取消而被级联中止的后续未执行项） → 补写合成 `status: "CANCELLED"`（错误码 `CANCELLED`）；
  4. 执行批次级 **`jsonl.flush() + sync_data()`**，随后推送本轮结束事件。此时无论正常续聊还是取消落盘后强杀重启，已提交项在账本（`SUCCEEDED`）与日记（`OK` + `turn_snapshot_ref`）中均 100% 一致，未执行项闭合为 `CANCELLED`，玩家随时输入下一句话都能合法续聊。

##### 场景 4 · 单轮多 `tool_calls` 的同目标读写屏障与确定性顺序铁律
当单条 assistant 消息一口气发射 `[c_0, c_1, ..., c_{k-1}]` 时：
1. **按 `target_key` 分波次的读写屏障调度（严禁同目标读写交错）**：
   * 先通过每个命令的 `CommandMeta::target_key_extractor(params)` 计算出目标键（`"instance:<id>"` / `"clone:<id>"` / `"global"`）；
   * **跨目标并行**：指向不同 `target_key` 的任务互不阻塞（例如在 `clone:cln_1` 安装 Mod 的同时，去 `global` 调 `content.search` 查资料可以并发）；
   * **同目标分波次隔离**：对同一个 `target_key`，按 `call_index = 0..k-1` 原始出现顺序切分执行波次：
     * 连续相邻的多个 `SideEffect::ReadOnly` 归入同一个**只读并行波次**，走 `tokio` 并发执行（受单会话最大并发数限制，默认 6）；
     * 凡遇到 `SideEffect::Mutating` 或 `SideEffect::TransientControl`，它单独构成一个**独占屏障波次**——必须等该 `target_key` 之前所有波次全部结束才启动，且必须等它彻底完成，才放行该 `target_key` 之后的下一个只读波次或写操作！
     * 典型例：同一轮对 `clone:cln_1` 先发 `mod.install`（`Mutating`）再发 `jar.inspect`（`ReadOnly`）时，**严禁并发交错**，必须等 `mod.install` 落盘后再执行 `jar.inspect`，保证体检看到的是安装后的最新状态；
2. **内存槽位暂存 + 原始发射序与撤回锚点同批落盘屏障**：
   * 尽管并发波次中 `c_2` 可能比 `c_0` 早 100ms 跑完，Harness 仅在内存固定长度数组 `slots[call_index]` 中暂存其已脱敏（`<REDACTED:...>`）并完成 8–12 KB 外置截断（落盘 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`）的最终结果（期间可通过 `harness.stream_delta` 实时推送进度微标给界面，不卡体感）；
   * 待 `0..k-1` 全部槽位填充完毕（包含正常结果、已提交项权威终态与场景 3 的合成结果）后，**严格按照 `call_index = 0, 1, ..., k-1` 的原始发射顺序**依次写入 JSONL `tool_result`，并在**同一批次内写出本轮更新后的 `turn_snapshot_ref`**，随后**在发起下一轮 LLM 请求前强制执行一次批次级 `jsonl.flush() + sync_data()`**，再以完全相同的顺序构造 `role: "tool"` 消息数组送入下一轮 LLM 请求；
   * 一旦落盘入队，**永不重排、永不原地改写或二次截断**，确保重放、断点恢复与前缀缓存字节级 100% 确定。

#### 3. `tool_result.status` 与错误码速查表（对齐 `PROTOCOL.md`）
| `tool_result.status` | `synthetic` | 对应 `error.code` | 含义与模型后续指引 |
| :--- | :--- | :--- | :--- |
| `OK` | `false` | — | 正常执行成功（对应 SQLite `command_executions.status == 'SUCCEEDED'`，含崩溃恢复补齐与取消批次中已提交/结账的项） |
| `ERROR` | `false` | 业务错误码（如 `PLUGIN_INACTIVE` / `INSTANCE_BUSY`） | 正常执行但业务失败，模型按 `hint` 纠偏或转告玩家 |
| `INTERRUPTED` | `true` | `INTERRUPTED` | 上次进程异常中断（或取消决定尚未落盘前即强杀）状态未知，**严禁直接盲目重跑**，先只读核对状态 |
| `APPROVAL_DENIED` | `true` | `APPROVAL_DENIED` | 玩家拒绝了 L2/L3 审批，停手尊重决定 |
| `APPROVAL_TIMEOUT` | `true` | `APPROVAL_TIMEOUT` | L3 弹窗 60s（或自定义时长）超时自动撤回 |
| `CANCELLED` | `true` | `CANCELLED` | 玩家取消决定已持久化落盘且该项尚未提交，或同批次级联中止的未执行项 |

#### 4. `ReasoningReplayPolicy` 多供应商思考链回放与脱敏优先契约（P0-7）
```rust
/// 按 `(provider, model, api_mode, protocol_version)` 确定的思考链回放策略
/// 精确对齐 SQLite `ai_profiles.reasoning_replay_policy` 列的 4 个枚举值：
/// 'auto' | 'preserve_across_turns_with_tools' | 'current_user_turn_only' | 'omit'
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningReplayPolicy {
    /// `'auto'`（默认）：按 `ModelReplayKey` 自动选择最安全的供应商协议策略
    Auto,
    /// `'preserve_across_turns_with_tools'`：携带 `tools` 时跨 User Turn 完整回传先前各轮的 `reasoning_content`
    /// （DeepSeek Thinking Mode / deepseek-reasoner 配工具默认解析结果，防第二轮报 HTTP 400）
    PreserveAcrossTurnsWithTools,
    /// `'current_user_turn_only'`：仅在当前 User Turn 的多轮工具调用内回传，跨入新 User Turn 后剥离旧轮思考链
    CurrentUserTurnOnly,
    /// `'omit'`：不向模型回传思考链（常规非推理模型，或仅保留于本地 JSONL 供人类查看）
    Omit,
}

pub struct ModelReplayKey {
    pub provider: String,                 // "deepseek" | "openai" | "openrouter" | "ollama" | "custom"
    pub model_id: String,                 // 如 "deepseek-reasoner" / "deepseek-chat" / "gpt-..."
    pub api_mode: String,                 // "chat_completions" | "thinking_mode" | ...
    pub protocol_version: Option<String>, // 可选上游协议版本标签（如 "2025-12"），随供应商协议演进精准分流
    pub has_tools: bool,
}
```
* **默认映射规则（对齐 `STORAGE_SCHEMA.md` `ai_profiles.reasoning_replay_policy`）**：
  * `ai_profiles.reasoning_replay_policy` 默认值为 **`'auto'`**，运行期依据 `ModelReplayKey` 解析：
    * DeepSeek Thinking Mode / `deepseek-reasoner` 且 `has_tools == true` → 自动解析为 **`PreserveAcrossTurnsWithTools`**（`'preserve_across_turns_with_tools'`）；
    * OpenAI 兼容常规模型 / 无 `reasoning_content` 字段模型 → 自动解析为 **`Omit`**（`'omit'`）；兼容 `<think>` 或支持跨轮剥离的模型可按档案设为 **`CurrentUserTurnOnly`**（`'current_user_turn_only'`）；
  * 支持在 `ai_profiles.reasoning_replay_policy` 中显式覆写为 `'auto' | 'preserve_across_turns_with_tools' | 'current_user_turn_only' | 'omit'` 任一值，随上游模型协议升级零改代码切换。
* **脱敏安全永远优先于原文回放**：若某条历史 `assistant_reasoning` 在写入前命中了 L0 凭据脱敏（存在 `<REDACTED:...>` 替换），且与供应商对原文/签名回放的要求冲突时，**绝不为了兼容协议而回传原始敏感文本**——直接触发安全截断，基于已脱敏的工作记忆摘要开启新上下文。
* **Compaction 闭合边界**：压缩只可在所有 `tool_call`/`tool_result` 1-to-1 闭合的批次边界执行，确保压缩后发送给任何供应商的消息历史始终合法。

---

### 10.3 连续修订段「↩ 撤回」权威锚点与锁内指纹复核（守住 INV-08 · P0-1）

**大白话**：想象一个致命陷阱——AI 先装了个 Mod 把版本号从 `10` 改到 `11`，紧接着你在中途用命令行或界面手动改了个配置把版本号推到 `12`，然后同一轮里 AI 又改了一下变 `13`。如果只看最后版本号是不是 `13`，点一次「↩ 撤回本次修改」就会把你第 `12` 次手动修改一锅端删掉！所以新铁律非常简单：**只有同一实例上一段连续、中间没插过任何外人的本轮修改，才能合并成一键撤回**；只要中途检测到任何其他写者插队，按钮立刻变灰停用并明确告诉你原因；真点撤回时，还要在写锁里再核对一遍版本号和待覆写文件的指纹，确保 100% 不误删你的手动改动！

#### 1. `turn_snapshot_ref` 连续修订段事件精确契约
```json
{
  "type": "turn_snapshot_ref",
  "turn_id": "turn_01JXYZ...",
  "snapshot_id": "snap_01JXYZ...",
  "instance_id": "inst_01JXYZ...",
  "base_rev": 10,
  "last_rev": 11,
  "interrupted_by_external_write": false,
  "target_fingerprints": {
    "mods/create-1.21.1.jar": "sha256:9f86d081...",
    "config/create-client.toml": "sha256:4e074085..."
  },
  "created_at": "2026-11-24T12:34:56Z"
}
```
* **核心字段契约**：`{ snapshot_id, instance_id, base_rev, last_rev, interrupted_by_external_write, target_fingerprints }`：
  * `base_rev`：本轮首次改写该正式实例**之前**的 `instances.mutation_rev`（对应 `snapshot_id` 拍摄时刻）；
  * `last_rev`：本轮连续修订段最后一次成功写入**之后**的 `instances.mutation_rev`；
  * `interrupted_by_external_write`：布尔标记，一旦本轮写入序列中途被任何其他写者（GUI / CLI / 外部手改）打断即永久置为 `true`；
  * `target_fingerprints`：类型为 **`BTreeMap<String, Option<String>>`**（对齐 `PLUGIN_KERNEL.md` 的 `expected_target_fingerprints`），记录本轮实际新增/修改/删除的受管相对路径及其写后指纹（`Some("sha256:...")` 表示文件须仍存在且哈希吻合；`None` / JSON `null` 表示该路径须仍不存在，防止玩家删除后又手工新建同名文件被静默覆盖）。
* **同轮多次写入的连续性校验与断锚规则（守死 P0-1）**：
  1. 本轮首次成功改写某正式实例（例如 `before_rev = 10 → after_rev = 11`）：建立 `turn_snapshot_ref`，锚定本次自动拍摄的 `snapshot_id`，设 `base_rev = 10, last_rev = 11, interrupted_by_external_write = false`，记录 `target_fingerprints`；
  2. 同一 User Turn 内 AI 再次成功改写同一正式实例（本次事务写前版本为 `before_rev`，写后版本为 `after_rev`）：**先强校验连续性 `before_rev == turn_ref.last_rev`**：
     * **连续（`before_rev == turn_ref.last_rev`）**：说明中间无任何外部写者介入，安全归并更新 `last_rev = after_rev` 并合并最新 `target_fingerprints`；
     * **断续（`before_rev != turn_ref.last_rev`，例如 `AI 10→11`、`CLI 11→12`、`AI 12→13`）**：**立即将 `interrupted_by_external_write = true` 落盘，永久切断本轮一键撤回！** 绝不允许用本轮的 `snapshot_id` 跨过外部写者一并回滚；前端按钮立即置灰并显示清晰提示：**「中途检测到你的手动修改，为防误删已停用一键撤回，可去快照历史恢复」**；
* **副本操作不触碰 `mutation_rev`**：AI 在隔离副本 `<DataRoot>/clones/<clone_id>/` 内反复试错不会递增正式实例的 `mutation_rev`，也不写 `turn_snapshot_ref`；只有当玩家在变更对比卡片点「应用到正式实例」并经 L0 `InstanceCoordinator` 完成 `apply_clone` WAL 事务后，才以正式实例的 `base_rev`/`last_rev` 与变更指纹落盘 `turn_snapshot_ref`。

#### 2. 两阶段权威校验：UI 展示初筛 + 锁内执行复核（对齐 `STORAGE_SCHEMA.md` & `PLUGIN_KERNEL.md`）
前端展示每张带 `turn_snapshot_ref` 的历史卡片时，是否可点击「↩ 撤回本次修改」**完全以后端权威计算的 `can_undo` 为准**，且真正点击执行撤回时必须在 L0 `InstanceWriteGuard` 内二次复核版本号与待覆写文件指纹：

```rust
use dmc_kernel::types::InstanceHealthState;

pub enum UndoDisabledReason {
    /// 本轮多次写入中途检测到其他写者插队（interrupted_by_external_write == true）
    InterruptedByExternalWrite,
    /// 实例在本轮结束后又产生了新改动（turn_ref.last_rev != instance.mutation_rev）
    StaleRevision,
    /// 待覆写的可变文件当前磁盘指纹与本轮写后记录不符（检测到玩家手改）
    TargetFingerprintMismatch,
    /// 实例当前正在运行游戏中（含 `active_runs` 对账到的存活脱管 JVM）
    InstanceBusy,
    /// 实例正处于断电 WAL 崩溃恢复中（`INSTANCE_RECOVERING`）
    InstanceRecovering,
    /// 实例上次自动崩溃恢复失败，需人工介入修复（`RECOVERY_FAILED`）
    InstanceRecoveryFailed,
    /// 对应快照已被手动清理
    SnapshotMissing,
}

/// 阶段一：后端展示态权威判定（唯一真值源：SQLite `instances.mutation_rev` 与 `InstanceHealthState`）
pub fn evaluate_can_undo(
    turn_ref: &TurnSnapshotRef,
    instance_mutation_rev: i64,
    is_busy: bool,
    instance_health: &InstanceHealthState, // Ready | Recovering | RecoveryFailed { .. }
    snapshot_exists: bool,
) -> (bool, Option<UndoDisabledReason>) {
    if turn_ref.interrupted_by_external_write {
        return (false, Some(UndoDisabledReason::InterruptedByExternalWrite));
    }
    if turn_ref.last_rev != instance_mutation_rev {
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

* **阶段二（点击撤回时的 L0 锁内二次复核）**：
  1. 向 L0 `InstanceCoordinator` 申请目标实例唯一不可伪造的 `InstanceWriteGuard`（同时核验 `InstanceHealthState::Ready` 与 `active_runs` 无存活进程）；
  2. 在持有 `InstanceWriteGuard` 期间，再次校验 `!turn_ref.interrupted_by_external_write` 且 **`current_rev == turn_ref.last_rev`**；
  3. 逐一计算 `turn_ref.target_fingerprints` 中即将被覆盖/删除的可变文件（尤其是允许玩家外部手改的 `config/`、`defaultconfigs/`、`kubejs/`、`instance.toml` 等）的当前磁盘 SHA-256，与记录指纹精确比对；若发现任一文件不匹配，立刻中止撤回并返回 `TargetFingerprintMismatch`（一字节不动，引导玩家前往「快照历史」页核对后决定）；
  4. 全部复核通过后，提交 `snapshot_rollback` `FileMutationPlan` 给 L0 `InstanceCoordinator` 执行（走回收区预检 `ROLLBACK_MISSING_FILES` + WAL 事务），回滚成功后 `mutation_rev` 原子 `+1`，旧卡片按钮自然置灰防二次误点。
