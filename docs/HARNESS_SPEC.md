---
doc_id: harness-spec
title: 内置 AI 工作台（dmc-ai）运行时规格（v1.0）
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-ai, desktop]
depends_on: [design, protocol, storage-schema]
status: locked
---

# DeepMinecraft 内置 AI 工作台（`dmc-ai`）运行时规格

导航：[文档索引](./README.md) · 上一篇：[存储与安全规格](./STORAGE_SCHEMA.md) · 下一篇：[体检与离线崩报规格](./INSPECTOR_CRASH_SPEC.md)

> 命名边界：前端界面展示「版本」；`dmc-ai` 工具参数、JSONL 事件与文件路径统一使用 `instance`（`instance_id`）。

## 1. 项目化多会话模型与提示词预设

### 1.1 三类 Project 作用域

`dmc-ai` 将每个实例、启动器本体及跨版本统筹视图统一建模为 **Project**，每个 Project 下可独立创建、置顶、重命名、搜索、归档、恢复、分叉与导出多条会话：

| Project 类型 | 标识 | 存储路径 | 默认上下文 |
| :--- | :--- | :--- | :--- |
| 管理所有 | `project = "all"` | `<AppDir>/global_sessions/all/<session_id>.jsonl` | 全部实例摘要、活跃进程与镜像状态 |
| 启动器本体 | `project = "launcher"` | `<AppDir>/global_sessions/launcher/<session_id>.jsonl` | `config.toml`（已脱敏）、Java 清单、多账号摘要与下载源 |
| 单版本项目 | `project = "instance:<instance_id>"` | `<DataRoot>/instances/<instance_id>/.dmc/sessions/<session_id>.jsonl` | 该实例 `instance.toml`、`.dmc/PROJECT.md` 与最新体检摘要 |

* 会话元数据记录 `pinned: bool`、`archived: bool`、`title: String`、`preset_id: Option<String>`、`parent_session_id: Option<String>`。
* Phase 2 支持临时只读并行子 Agent（`subagents`）分头查证多类模组或大日志，只向主会话返回结构化结论。

### 1.2 提示词预设（Prompt Presets）

对齐 DeepSeek Harness 习惯，支持内置与自定义提示词预设，可通过预设栏选择或输入 `/<cmd>` 触发：

* **内置预设**：`/crash`（崩溃诊断）、`/conflict`（模组排冲）、`/perf`（帧率与内存调优）、`/pack`（整合包构筑）、`/migrate`（跨版本迁移检查）。
* **自定义预设**：用户可新建、编辑、删除自定义预设（`{ id, name, cmd, system_template }`），持久化于 `<AppDir>/presets.toml`。
* **缓存友好注入**：激活预设时不破坏第 1 层冻结静态前缀，而是将预设指令作为第 2 层会话初始化块或当前 User Turn 的结构化前缀注入。

## 2. 只追加 JSONL 记录与安全续跑

所有对话、思考链、工具调用与卡片交互按时间顺序追加写入 `.jsonl`，不改写历史行，落盘前全部经过 5 出口脱敏（`<REDACTED:...>` / `<USER_HOME>`）。

| 事件类型 | 核心字段 |
| :--- | :--- |
| `session_meta` | `session_id`、`project`、`title`、`pinned`、`archived`、`preset_id`、`forked_from` |
| `user_input` | `text`、关联 `run_id`（可选） |
| `assistant_reasoning` | `reasoning_content`、耗时 |
| `assistant_text` | 正文、本步 Token 用量 |
| `tool_call` | `call_id`、`call_index`、`tool_name`、已脱敏入参 |
| `tool_result` | `call_id`、`status`（`OK`/`ERROR`/`INTERRUPTED`/`APPROVAL_DENIED`/`APPROVAL_TIMEOUT`/`CANCELLED`）、已脱敏摘要或外置引用 |
| `compaction` | 6 项工作记忆卡检查点（恢复时从此检查点往后加载） |
| `feedback_requested` | 审批卡、蓝图确认卡、副本 Diff 对比卡载荷 |
| `feedback_resolved` | `decision`（`approved`/`denied`/`timeout`/`cancelled`/`interrupted`）与用户勾选项 |
| `turn_snapshot_ref` | `{ snapshot_id, instance_id, base_rev, last_rev, interrupted_by_external_write, target_fingerprints }` |

### 续跑（Resume）与分叉（Fork）规则

为严格满足 OpenAI / DeepSeek 接口「每个 `tool_call_id` 必须紧跟唯一对应 `role: "tool"` 结果」的约束：

1. **写前先 `flush`**：收到 `tool_calls` 后，先按原始下标 `0..k-1` 追加全部 `tool_call` 并 `flush()`，再开始执行工具。
2. **闪退悬空绝不重跑**：重启读取最近 `compaction` 之后的记录时，若末尾存在无对应 `tool_result` 的 `tool_call`，绝不自动重跑写工具，而是按原序补写合成 `tool_result(status = "INTERRUPTED", synthetic = true)`（若有未决 `feedback_requested`，先补写 `feedback_resolved(decision = "interrupted")`）：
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
         "message": "上次操作因进程异常退出而中断，当前状态未知，未自动重跑。",
         "hint": "先调用只读查询工具核对当前实例与文件状态，再决定下一步。"
       }
     }
   }
   ```
3. **历史分叉**：在任意历史节点分叉时，复制此前 JSONL 前缀生成新会话并锁定旧的已应用撤回锚点。

## 3. 多模型兼容与 `ReasoningReplayPolicy`

支持 OpenAI 兼容接口（DeepSeek / OpenAI / OpenRouter / Ollama），流式解析正文、思考链与工具调用，并可选配轻量模型处理压缩与简介翻译。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningReplayPolicy {
    /// DeepSeek Thinking Mode / deepseek-reasoner 配 tools 时自动采用 PreserveAcrossTurnsWithTools
    Auto,
    /// 携带 tools 时跨 User Turn 回传先前各轮 reasoning_content（避免 DeepSeek HTTP 400）
    PreserveAcrossTurnsWithTools,
    /// 仅在当前 User Turn 的多轮工具调用内回传，跨轮剥离
    CurrentUserTurnOnly,
    /// 不回传思考链
    Omit,
}
```

* **安全优先**：若思考链命中 5 出口脱敏且改写原文会破坏供应商回放校验，禁止回传未脱敏原文，直接基于脱敏摘要开启新上下文。

## 4. 确定性前缀与 `artifact.read`

* **门禁与指标分离**：第 1 层静态前缀与 `BTreeMap` 排序后的 `tools` JSON 字节 100% 确定性为单元测试门禁；产品核心验收以**真实修崩溃成功率、单次修复成本、无进展轮数**为准；`prompt_cache_hit_tokens` / `cached_tokens` 作为观测指标展示于助手边栏。

### 4.1 三段静动分层

1. **第 1 层（绝对冻结）**：静态系统规则 + 经 `BTreeMap` 递归键序规范化的 ~15 核心工具定义（点分名双射编码为 OpenAI 合规名，如 `instance.clone` ↔ `instance__clone`）。会话内不增删、不重排 `tools` 数组。
   ```rust
   pub struct FrozenTools {
       pub tools_json: Arc<[u8]>,
       pub tool_to_cmd: BTreeMap<String, String>,
       pub cmd_to_tool: BTreeMap<String, String>,
   }
   ```
2. **第 2 层（会话冻结）**：会话启动瞬间的硬件摘要、Project 元信息（如 `instance.toml` / `.dmc/PROJECT.md`）与初始预设指令，本会话内不回头改写。
3. **第 3 层（尾部纯追加）**：用户消息、工具调用结果、新建 `clone_id` 与尾部目标进度只追加在末尾。

### 4.2 大产物外置与 `artifact.read`

* 单次工具输出超过 **8–12 KB** 时，经 5 出口脱敏写入 `<DataRoot>/cache/artifacts/<session_id>/<artifact_id>.txt`，上下文仅保留结构化摘要、`artifact_id` 与总行数。
* 内置只读工具 `artifact.read(artifact_id, offset_line, limit_lines)` 的 Schema 禁止模型传入 `session_id`，由 `dmc-ai` 运行时强绑定当前会话 ID 并校验单段文件名合法性，杜绝跨会话读取与路径穿越。

## 5. 闭合边界压缩与熔断

* **记忆压缩（Compaction）**：上下文达 `75%–80%` 水位（或用户点击「压缩记忆」）时，仅在所有 `tool_call`/`tool_result` 1-to-1 闭合的批次边界触发；保持第 1 层前缀不变、保留最近 4 轮完整原文（对齐 User Turn 边界），将更早历史浓缩为含 6 项字段的工作记忆卡（当前项目、活跃副本、活跃进程、核心问题与体检结论、已尝试且失败的方案、下一步计划）。
* **熔断与早停**：默认 60 轮软熔断（触顶暂停等待用户决定续期或总结）；连续 4 轮相同工具、相同参数、相同错误码时提前中止并请示用户。

## 6. 核心工具调度、取消真态与连续撤回

### 6.1 工具集与并发屏障

暴露 ~15 个高内聚原语：`instance.list/clone/diff_clone/apply_clone/discard_clone`、`jar.inspect`、`crash.analyze`、`content.search`、`mod.list/install/toggle/remove`、`mc.launch/stop`、`log.read`、`workspace.read/edit/search`、`artifact.read`、`goal.update`。

* **结构化预消化**：`crash.analyze` 置顶根因与嫌疑 `.jar`；`jar.inspect` 输出问题优先视图，健康 Mod 压成单行 `id@version`；错误返回附带纠偏 `hint`。
* **同目标读写屏障**：同一批 `tool_calls` 按目标（`instance:<id>` / `clone:<id>` / `global`）分流；跨目标并发，同目标连续只读并发，遇写操作强制串行屏障；整批就绪后严格按 `call_index = 0..k-1` 原序写入 JSONL。

### 6.2 取消与审批拒签的真实落盘状态

用户取消生成或 L2/L3 审批被拒/超时时：
1. 先向 JSONL 写入 `feedback_resolved(decision = "cancelled" | "denied" | "timeout")` 并 `flush()`；
2. 已落盘或正在收尾的写操作必须等待结账并如实记录 `status: "OK"` 及 `turn_snapshot_ref`，禁止篡改为 `CANCELLED`；
3. 尚未开始、被拒或超时的项补写合法合成状态（`CANCELLED` / `APPROVAL_DENIED` / `APPROVAL_TIMEOUT`），按 `call_index` 原序落盘。

### 6.3 连续修订段「↩ 撤回」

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

* 每次对正式实例成功写入，`instance.toml` 的 `mutation_rev` 原子 `+1`。
* 同轮连续修改需满足 `before_rev == turn_ref.last_rev` 才合并指纹并推进 `last_rev`；一旦检测到外部写者插队（如 `AI 10→11`、`手动/CLI 11→12`、`AI 12→13`），置 `interrupted_by_external_write = true` 永久失效该轮撤回。
* 后端权威判定：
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
* 执行撤回时在单实例写锁内再次核对 `current_rev == last_rev` 及所有目标文件指纹与存否状态；若玩家在启动器外直接修改了目标文件，立即拒撤、不动原盘并提示前往快照历史恢复。

## 7. 工具执行 6 道检查

1. **参数 Schema 校验**：不合法直接返回字段错误与合法枚举。
2. **动态三级风控**：按命令与规范化实际路径判级；实例内越界直接拒 `SANDBOX_VIOLATION`；L1 放行、L2 确认卡、L3 桌面 60 秒红框弹窗。
3. **写前落盘与屏障调度**：先 `flush` `tool_call`，再按同目标屏障执行（改正式实例自动拍快照递增 `mutation_rev`）。
4. **5 出口脱敏**：统一替换为 `<REDACTED:...>` 与 `<USER_HOME>`。
5. **超限外置**：超 8–12 KB 落盘 `cache/artifacts/<session_id>/`。
6. **原序写日记与推流**：按 `call_index` 落盘 `tool_result` 与 `turn_snapshot_ref` 并实时推送桌面端。
