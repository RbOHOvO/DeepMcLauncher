---
doc_id: harness-spec
title: 内置 AI 大脑（dmc-ai）运行时规格（v1.0 精简版）
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-ai, desktop]
depends_on: [design, protocol, storage-schema]
status: locked
---

# DeepMinecraft 内置 AI 工作台（`dmc-ai`）运行时规格

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[硬盘文件与数据库](./STORAGE_SCHEMA.md) · 下一篇：[体检算法与离线崩报](./INSPECTOR_CRASH_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **精简独立包 `dmc-ai`**：依赖 `dmc-core`，不影响无 AI 完整可用红线；全篇采用只追加 JSONL 日记本，支持断点续跑与历史分叉。
> * **聪明又省钱**：~15 个 `BTreeMap` 确定性核心工具 + 三段静动分层（前缀字节稳定为单测门禁，缓存率为观测指标，修崩溃成功率为核心标准）+ `artifact.read` 大产物分页回读 + 按模型适配思考链回放（DeepSeek 配工具不报 HTTP 400）。
> * **极简安全闭合**：放弃繁重的 SQLite 幂等账本与重型恢复状态机——派发写工具前先 `flush` JSONL，闪退悬空直接补写合成 `INTERRUPTED` **绝不静默重跑**；取消不篡改已落盘项；连续修订段「↩ 撤回」遇中途手改自动停用变灰。

> **📌 命名边界**：前端中文界面统一展示为 **「版本」**；`dmc-ai` 内部工具参数、JSONL 事件与文件目录统一保持 **`instance`（`instance_id`）** 语义不变。

---

## 1. 会话分组（各管各的主会话 + Phase 2 临时小弟）

* **全局主会话**（`<AppDir>/global_sessions/<session_id>.jsonl`）：负责从零建整合包、跨实例整理或全局咨询。
* **实例主会话**（`<DataRoot>/instances/<instance_id>/.dmc/sessions/<session_id>.jsonl`）：直连模型，开聊自动带入该实例的 `instance.toml` 与 `.dmc/PROJECT.md`，快且省 Token。
* **临时并行小弟（`subagents`，Phase 2）**：查多类 Mod 或同时读日志和配置时临时派出，只汇报结论不撑爆主上下文。

---

## 2. 只追加聊天「日记本」（JSONL）与极简安全续跑

所有对话、思考过程、工具调用与卡片交互按时间顺序追加写入 `.jsonl`，**绝不篡改历史行**，落盘前全部经 5 出口脱敏（敏感串统一替换为 `<REDACTED:...>`，路径替换为 `<USER_HOME>`）。

| 事件名 | 通俗说明 | 核心字段 |
| :--- | :--- | :--- |
| `session_meta` | 日记封面 | `session_id`、作用域（`global` / `instance_id`）、来源分叉点 |
| `user_input` | 玩家发的话 | 文本内容（或“一键修复”附带的 `run_id`） |
| `assistant_reasoning` | AI 思考过程 | `reasoning_content` 与耗时（界面对齐 `dsh` 可折叠轨迹） |
| `assistant_text` | AI 回复正文 | 正文与本步 Token 用量 |
| `tool_call` | AI 调用工具 | `call_id`、`call_index`、`tool_name`、已脱敏入参 |
| `tool_result` | 工具返回结果 | `call_id`、`status`（`OK`/`ERROR`/`INTERRUPTED`/`APPROVAL_DENIED`/`APPROVAL_TIMEOUT`/`CANCELLED`）、已脱敏摘要或外置引用 |
| `compaction` | 记忆压缩检查点 | 6 项工作记忆卡片（旧行保留，恢复时从此行往后读） |
| `feedback_requested` | 弹给玩家的卡片 | 审批卡、蓝图确认卡、副本 Diff 对比卡 |
| `feedback_resolved` | 玩家操作决定 | `decision`（`approved`/`denied`/`timeout`/`cancelled`/`interrupted`）与勾选项 |
| `turn_snapshot_ref` | 本轮快捷撤回锚点 | `{ snapshot_id, instance_id, base_rev, last_rev, interrupted_by_external_write, target_fingerprints }` |

### 极简安全续跑（Resume）与历史分叉（Fork）
OpenAI / DeepSeek 接口有一条铁律：一条 `assistant` 消息发出的每一个 `tool_call_id`，紧随其后必须有且仅有一条对应的 `role: "tool"` 结果，漏掉 1 个就会报 **HTTP 400** 导致整条对话卡死。我们用最简单、零漏洞的规则守住它：

1. **派发写工具前先 `flush` JSONL**：收到 `tool_calls` 后先按原始下标 `0..k-1` 写入全部 `tool_call` 并 `flush()`，再开始执行工具。
2. **闪退重启绝不静默重跑**：重开软件读取最近一条 `compaction` 之后的日记，如果末尾挂着没有对应 `tool_result` 的悬空 `tool_call`，**绝不尝试自动重跑写操作**——直接按原始顺序补写一条合法合成 `tool_result`（`status: "INTERRUPTED"`）：
   ```json
   {
     "type": "tool_result",
     "call_id": "call_03",
     "status": "INTERRUPTED",
     "synthetic": true,
     "content": {
       "ok": false,
       "error": {
         "code": "INTERRUPTED",
         "message": "上次操作因软件异常退出而中断，当前状态未知（未自动重跑）。",
         "hint": "请先调用只读查询工具核对当前实例与文件状态，再决定下一步。"
       }
     }
   }
   ```
   （若有未决的 `feedback_requested` 则先补写 `feedback_resolved(decision = "interrupted")`。）这样无需维护复杂的 SQLite 幂等对账表，照样 100% 合法可续聊、绝不误重复写入！
3. **历史分叉（Fork）**：在轨迹视图选任意历史节点点「从这里分叉」，直接复制此前 JSONL 前缀生成新平行会话。

---

## 3. 多模型兼容与 `ReasoningReplayPolicy`（不炸 DeepSeek 400）

* **OpenAI 兼容全通吃**：支持 DeepSeek / OpenAI / OpenRouter / 本地 Ollama 自定义网址与模型名，流式解析正文、思考链和工具调用（兼容 `<think>...</think>`）；可选配第二套便宜快模型（`lightweight`）做压缩和简介翻译。
* **按模型适配思考链回放策略（`config.toml` 模型配置项 `reasoning_replay_policy`）**：
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum ReasoningReplayPolicy {
      /// 默认：DeepSeek Thinking Mode / deepseek-reasoner 带 tools 时自动走 PreserveAcrossTurnsWithTools
      Auto,
      /// 携带 tools 时跨 User Turn 完整回传先前各轮 reasoning_content（防 DeepSeek HTTP 400）
      PreserveAcrossTurnsWithTools,
      /// 仅在当前 User Turn 的多轮工具调用内回传，跨轮剥离
      CurrentUserTurnOnly,
      /// 不回传思考链（常规非推理模型）
      Omit,
  }
  ```
* **脱敏安全永远优先于原文回放**：若某段思考链命中 5 出口脱敏网关（含 `<REDACTED:...>`）且改写原文会破坏供应商回放校验，绝不回传原始敏感文本，直接从已脱敏摘要开启新上下文。

---

## 4. 确定性前缀缓存工程 + `artifact.read` 大产物分页回读

大模型的 KV Cache / 硬盘缓存要求从 Token 0 开始完全一致。我们明确区分 **硬性工程门禁** 与 **验收/观测指标**：
* **硬性单元测试门禁**：第 1 层静态前缀与 `BTreeMap` 排序后的 `tools` JSON 字节 **100% 确定性稳定**；
* **核心产品验收标准**：**真实修崩溃成功率、单次成功修复成本、无进展轮数**（叠加单次 Token 预算）；
* **观测指标**：读取 API 返回的 `prompt_cache_hit_tokens` / `cached_tokens`，在顶栏展示实时水位与缓存命中观测（如 `上下文 32% · 缓存 94%`），按模型与场景分别统计。

### 4.1 三段静动分层与静态 `tools`
1. **第 1 层（绝对冻结）**：静态 System Prompt（安全/副本铁律 + MC 专属经验插槽）+ 经 **`BTreeMap` 字典序规范化** 的 ~15 个精简核心工具（点分名按双射编码为 OpenAI 合规名，如 `instance.clone` ↔ `instance__clone`）。整场会话内**绝不增删或重排 `tools` 数组**——若某功能中途被玩家在设置页关闭，仅在执行门禁返回错误提示，不动前缀定义。
   ```rust
   pub struct FrozenTools {
       /// BTreeMap 键序递归规范化后的静态 OpenAI `tools` JSON 字节（会话内只读）
       pub tools_json: Arc<[u8]>,
       /// 双向映射：例 "instance__clone" <-> "instance.clone"（OpenAI 仅允许 [a-zA-Z0-9_-]）
       pub tool_to_cmd: BTreeMap<String, String>,
       pub cmd_to_tool: BTreeMap<String, String>,
   }
   ```
2. **第 2 层（会话冻结）**：开聊瞬间的本机硬件摘要、初始 `instance.toml` 与 `.dmc/PROJECT.md`，本会话内永不回头修改。
3. **第 3 层（尾部纯追加）**：对话轮次、新建的 `clone_id`、工具返回与尾部目标进度卡片永远只追加在最末尾，已入队的历史 `tool_result` 永不原地改写。

### 4.2 超 8–12 KB 大产物外置 + 会话绑定 `artifact.read`
* 工具输出超过 **8–12 KB**（如万行游戏日志或上百个 Mod 原始清单）时，第一时间完成 `<REDACTED:...>` 脱敏并写入 **`<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`**；
* 上下文中的 `tool_result` 只放「结构化摘要 + `artifact_id` + 总行数」，极大延缓上下文膨胀；
* **会话授权分页回读工具 `artifact.read`**：外置目录位于实例沙盒之外，普通 `workspace.read` 无法访问；因此内置核心只读工具 **`artifact.read(artifact_id, offset_line, limit_lines)`**——工具 Schema **禁止模型传 `session_id`**，由 `dmc-ai` 运行时自动强绑定当前会话 ID 并校验 `artifact_id` 合法性（严禁跨会话与路径穿越），模型按需精准翻页不空转！

---

## 5. 闭合边界记忆压缩（Compaction）与防烧钱熔断

* **75%–80% 高水位压缩**：**仅在所有 `tool_call`/`tool_result` 1-to-1 闭合的批次边界触发**；第 1 层静态前缀纹丝不动，原样保留最近 4 轮完整原文（对齐到完整 User Turn 边界），旧历史浓缩为强制包含 6 项的工作记忆卡片（当前实例、活跃副本、活跃游戏进程、核心问题与最新体检结论、**已试过且失败的方案清单**、下一步计划），并追加 `compaction` 检查点。
* **60 轮软熔断**：单次任务默认最多连续调 60 轮工具（可在设置调整或设 Token 预算），触顶暂停弹卡片供玩家选「再给 30 轮继续」或「到此为止并总结」。
* **连续 4 轮原地打转早停**：连续 4 轮调相同工具、传相同参数、报相同错误码，不等 60 轮立刻提前停手请示玩家。

---

## 6. 核心工具、并发屏障、取消真态与连续修订段「↩ 撤回」

### 6.1 ~15 个高内聚核心工具与 5 项实战增强
不把全部底层接口散装塞给模型，只暴露 ~15 个强原语：`instance.list/clone/diff_clone/apply_clone/discard_clone`、`jar.inspect`、`crash.analyze`、`content.search`、`mod.list/install/toggle/remove`、`mc.launch/stop`、`log.read`、`workspace.read/edit/search`、`artifact.read`、`goal.update`。配合 5 项增强让模型更准更快：
1. **Rust 结构化预消化**：`crash.analyzer` 置顶根因与嫌疑 `.jar`；`jar.inspector` 输出「问题优先 + 健康 Mod 单行紧凑视图」；
2. **报错自带纠偏线索**：搜不到 Mod 时顺手返回中文词典 Top 3 候选 `slug`，参数错直接标出必填项与合法值；
3. **尾部目标进度（`goal.update`）**：长任务进度卡只追加在末尾，防跑偏且 0 破坏缓存；
4. **保留失败轨迹**：不删失败尝试，避免原地反复踩同一坑；
5. **只读并发 + 同目标读写屏障**：同一轮多个 `tool_calls` 按目标（`instance:<id>` / `clone:<id>` / `global`）调度——跨目标互不阻塞；**同一目标上连续只读工具走 `tokio` 并发，遇到写操作严格串行屏障（严禁同目标只读与写操作并发交错）**；内存槽位暂存结果，待本批全部就绪后**严格按 `call_index = 0..k-1` 原始发射序落盘 JSONL 并送入下一轮 LLM**。

### 6.2 取消与审批被拒：绝不把已落盘操作写成 `CANCELLED`
当玩家点击「取消生成」，或 L2 确认卡 / L3 60 秒红框弹窗被拒绝或超时时：
1. 先向 JSONL 写入 `feedback_resolved(decision = "cancelled" | "denied" | "timeout")` 并 `flush()`；
2. 取消信号仅作用于**尚未开始、等待审批或可安全中断的项**；凡**已经完成落盘（或正在收尾写入）的写操作，必须等其结账并按内核真实结果如实保留 `status: "OK"` 与对应的 `turn_snapshot_ref`**，绝不篡改为 `CANCELLED`；
3. 其余未执行、被拒或超时的项补写合法合成 `CANCELLED` / `APPROVAL_DENIED` / `APPROVAL_TIMEOUT`，按 `call_index` 原序写完并 `flush()`，确保会话 100% 闭合可随时续聊。

| `tool_result.status` | `synthetic` | 说明与模型后续指引 |
| :--- | :--- | :--- |
| `OK` | `false` | 执行成功（含取消批次中已完成落盘的项，如实保留撤回锚点） |
| `ERROR` | `false` | 业务失败（附纠偏线索 `hint` 给模型自纠或转告玩家） |
| `INTERRUPTED` | `true` | 闪退重开时悬空调用的合成闭合态，绝不自动重跑，先只读查实状态 |
| `APPROVAL_DENIED` / `APPROVAL_TIMEOUT` | `true` | 玩家拒绝 L2/L3 审批，或 L3 60 秒红框弹窗超时撤回 |
| `CANCELLED` | `true` | 用户点「取消生成」且该项尚未开始执行，或被前序失败级联中止 |

### 6.3 连续修订段「↩ 撤回本次修改」（对照 `instance.toml` 的 `mutation_rev` + 锁内指纹核对）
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
    "config/create-client.toml": "sha256:4e074085...",
    "mods/old-conflict.jar": null
  }
}
```
* **连续归并 + 遇外人立刻断锚**：每个正式实例的唯一真值 `instance.toml` 维护单调递增 `mutation_rev`（每次成功改写 `+1`）。本轮 AI 首次改写正式实例（如 `10 → 11`）时记录 `base_rev = 10, last_rev = 11`、前置 `snapshot_id` 与本轮变动目标路径的写后指纹 `target_fingerprints`（`Some(sha256)` 校验文件存在且内容吻合，`None`/`null` 校验已删除路径仍不存在）；若本轮 AI 再次改写该实例，**必须先校验 `before_rev == turn_ref.last_rev`**——连续则扩展 `last_rev` 并合并指纹，**一旦中途检测到任何外部写者插队**（例如 `AI 10→11`、`玩家或 CLI 11→12`、`AI 12→13`），立刻置 **`interrupted_by_external_write = true`** 永久切断本轮一键撤回！
* **后端权威判定 + 锁内目标指纹复核**：
  ```rust
  pub fn can_undo_turn(
      turn_ref: &TurnSnapshotRef,
      instance_mutation_rev: u64,
      instance_busy: bool,
      has_pending_op: bool,
  ) -> bool {
      !turn_ref.interrupted_by_external_write
          && turn_ref.last_rev == instance_mutation_rev
          && !instance_busy
          && !has_pending_op
  }
  ```
  一旦失效，前端按钮立刻变灰并提示：**「中途检测到你的手动修改，为防误删已停用一键撤回，可去快照历史恢复」**；**真正点击撤回时，必须在单实例写锁内先复核 `current_rev == last_rev`，并复用副本指纹比对逐一核对将被覆盖/删除的全部目标路径的文件指纹与新增/删除状态**——若玩家绕过启动器用记事本在外部手改了配置文件（哪怕 `mutation_rev` 没变）导致指纹不符，立刻停用一键撤回、一字节不动并提示去快照历史恢复；全部复核通过后才走轻快照回滚（带回收区缺失预检 `ROLLBACK_MISSING_FILES`）。

---

## 7. 每次调工具必走的 6 道安检门
1. **参数校验**：未过 JSON Schema 直接返回字段提示与合法枚举让模型自纠；
2. **动态三级风控**：按「操作 + 实际路径」判定——实例内越界直接拒 `SANDBOX_VIOLATION`；L1 放行、L2 弹确认卡、L3 删正式存档/实例必须由桌面端内真人类点 60s 红框弹窗；
3. **写前落盘 + 屏障执行**：写操作先 `flush` `tool_call`，按同目标读写屏障调用 `dmc-core`（动正式实例前自动拍快照递增 `mutation_rev`）；
4. **5 出口脱敏**：结果统一替换为 `<REDACTED:...>` 与 `<USER_HOME>`；
5. **大产物外置**：超 8–12 KB 落盘 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`，上下文仅进摘要与 `artifact_id`；
6. **按序记日记 + 推界面**：整批按 `call_index` 原序落盘 `tool_result` 与 `turn_snapshot_ref` 并 `flush()`，实时推给桌面端展示。
