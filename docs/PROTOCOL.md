---
doc_id: protocol
title: 桌面直通、本机 API 与 CLI 规格
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design]
status: locked
---

# DeepMinecraft 桌面直通、本机 API 与 `dmc` CLI 规格（v1.0）

> 导航：[总目录](./README.md) · 上一篇：[模块架构与核心接口](./PLUGIN_KERNEL.md) · 下一篇：[存储与数据库](./STORAGE_SCHEMA.md)

> [!IMPORTANT]
> **前后端命名边界**：桌面中文界面统一将单个隔离游戏环境称为 **「版本」**（如「新建版本」「版本设置」「版本助手」）；后端 Rust 模块、指令名（`instance.*`）、JSON 字段（`instance_id`，区别于原版游戏号 `mc_version`）、CLI 子命令（`dmc instance ...`）和错误码（`INSTANCE_BUSY`）统一保持英文 `instance` 语义不变。

---

## 1. 通信拓扑（桌面直通 + 本机 HTTP + 双模式 CLI）

### 1.1 桌面前端（React ↔ Rust 进程内直通）

* **命令调用**：前端调用 Tauri v2 `invoke("dmc_call", { command, params })`，进程内直达 `dmc-core` / `dmc-ai`。
* **事件推送**：因 Tauri v2 事件名禁止包含 `.`，后端统一通过 **`app.emit("dmc:event", { "topic": "mc.log_batch", "payload": ... })`** 推送（下载每 **100ms** 聚合一次进度，游戏日志每 **50ms** 打包推一批）。
* **审批通道隔离**：前端与 Rust 同进程运行，L2 确认卡片与 L3 60s 红框弹窗决议仅走前端进程内专用 Tauri command，不暴露至外部 HTTP。

### 1.2 本机 HTTP JSON API（供 `dmc` CLI 联动）

桌面端（`apps/desktop/src-tauri/src/http_api.rs`）启动并获取排他锁 `<AppDir>/run/app.lock` 后，在后台用 `axum` 启动本地 HTTP 服务：

1. **回环随机端口**：绑定 `127.0.0.1:0`，仅本机可访问。
2. **私密凭据文件**：生成 32 字节（64 hex 字符）随机口令，原子写入 **`<AppDir>/run/api.json`**（macOS/Linux 权限 `0600`，Windows 设当前登录用户专属 DACL；桌面端正常退出时删除）：
   ```json
   { "port": 54321, "token": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "pid": 48150, "version": "0.1.0" }
   ```
3. **三道安全门禁**：
   * 所有请求必须携带 `Authorization: Bearer <token>`（常量时间比对）；
   * 携带 `Origin` 或 `Sec-Fetch-Site` 请求头的浏览器请求一律返回 `403 Forbidden`，阻断本地 CSRF；
   * **无 HTTP 审批接口**：不提供任何审批 URL，且 `POST /v1/call` 显式拦截并拒绝一切内部审批决议命令，保证 L3 确认仅由桌面窗口内人类完成。
4. **3 个端点**：
   * `GET /v1/health`：返回 `{ "ok": true, "version": "0.1.0", "pid": 48150 }`；
   * `POST /v1/call`：执行公开指令 `{ "command": "mod.install", "params": {...}, "confirm_token": null }`；
   * `GET /v1/events?topics=mc.log_batch,task.progress_batch`：标准 **SSE（`data: {"topic":"...","payload":...}\n\n`）** 事件流；慢客户端有界队列满时合并最新预览帧并在下一帧附带 `dropped_frames` 计数。

### 1.3 `dmc` CLI 双模式路由

* **在线模式（桌面端运行中：`api.json` 有效且 `/v1/health` 连通）**：
  * `dmc` 将请求转发给桌面端本机 HTTP API，桌面 UI 实时同步状态，无文件锁竞争；
  * 命中 **L3 极危**（如删正式存档）时，桌面窗口弹出固定 **60 秒倒计时**红框确认弹窗，HTTP 请求挂起等待人工决议。
* **离线模式（桌面端未运行：无 `api.json` 或连接 `ECONNREFUSED`）**：
  * `dmc` 非阻塞抢占 `<AppDir>/run/app.lock`（Unix `flock` / Windows `LockFileEx`，不删除锁文件本身），随后直调内嵌 `dmc-core` 完成操作；
  * 命中 **L3 极危** 或调用仅桌面端承载的 `ai.*` 指令时，直接返回 `GUI_NOT_CONNECTED`（L3 退出码 `4`）。

---

## 2. 统一指令清单与确定性 Schema（`dmc-core`）

指令统一按 **`领域.动作`** 命名，由 `schemars` + **`BTreeMap` 字典序**生成唯一 JSON Schema，供前端、内置 AI ~15 个冻结工具（前缀字节稳定门禁）与 `dmc schema` 共享：

| 领域 | Phase 1 核心指令 | 运行边界（离线 CLI vs 桌面端） | 里程碑 |
| :--- | :--- | :--- | :---: |
| `config.*` | 读取/更新 `config.toml`（镜像开关、DoH、主题色/纯黑、动效减弱、切换 `DataRoot` 命中 L3）、导出 `config.schema` | 普通项离线直跑；切 `DataRoot` 需桌面端 L3 | M1 |
| `auth.*` | 多账号列表（支持同渠道多账号并存）、新增/删除/切换离线、微软双模式（PKCE / 设备码）、外置登录账号、设为全局默认或实例绑定账号 | 离线直跑（CLI 微软登录走 8 位设备码） | M1 |
| `java.*` | 扫描本机 Java、按版本清单 `javaVersion` 与架构匹配（至 Java 25 / Mac Rosetta 2）、自动下载 | 离线直跑（`dmc-core`） | M1 |
| `mc.*` | 拉取版本清单、安装游戏与加载器（M1 原版/Fabric/NeoForge，M2 Forge/Quilt）、`mc.launch`、`mc.stop` | 离线直跑（`dmc-core`） | M1–M2 |
| `instance.*` | 列表/新建/重命名/配置、删实例（L3）；M3 建隔离副本 `instance.clone`、`diff_clone`、`apply_clone`、丢弃 | 列表/新建/副本离线直跑；删正式实例需桌面端 L3 | M1 / M3 |
| `snapshot.*` | 查快照列表、手动拍快照、完整性预检并回滚 `snapshot.rollback` | 离线直跑（`dmc-core`） | M2 |
| `saves.*` | 存档列表、备份、还原、删除正式存档（强制命中 L3） | 列表/备份/还原离线直跑；删存档需桌面端 L3 | M2 |
| `jar.*` | 3 层套娃拆包体检 `jar.inspect`（依赖、冲突、`Ordering` 加载环与待确认项） | 离线直跑（`dmc-core`） | M2 |
| `content.*` | 聚合搜资源 `content.search`（SQLite `trigram` 0ms 中文反查）、看详情、查匹配版本 | 离线直跑（`dmc-core`） | M2 |
| `mod.*` | 列表、安装、批量启停、0 AI 补唯一确定性前置、批量更新、移除（进回收区） | 离线直跑（`dmc-core`） | M2 |
| `log.*` / `crash.*` | 按 `run_id` 读脱敏日志 `log.read`（M1）、15 条离线规则崩报与全脱敏 ZIP 导出 `crash.analyze`（M2） | 离线直跑（`dmc-core`） | M1–M2 |
| `workspace.*` | 实例沙盒内读写改搜玩家内容文件（禁改 `instance.toml`/`.dmc/` 账本，越界硬拒 `SANDBOX_VIOLATION`） | 离线直跑（`dmc-core`） | M2–M3 |
| `artifact.read` | 分页读取超 8–12 KB 外置大产物（AI 工具仅暴露 `{ artifact_id, offset_line, limit_lines }` 强绑会话） | 离线直跑（校验 `session_id` 防穿越） | M3 |
| `ai.*` | Project 级会话列表/新建/置顶/重命名/归档/恢复/搜索/分叉/导出、提示词预设管理、发消息、取消 `ai.cancel`（注：审批决议仅限桌面 UI 内部调用，`/v1/call` 硬拒） | 需桌面端运行（依赖 `dmc-ai`） | M3 |

---

## 3. 统一返回格式与核心错误码（`crates/dmc-core/src/error.rs`）

```rust
// Tauri invoke、本机 HTTP API、CLI 本地直调三处同构
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CallRequest {
    pub command: String,
    #[serde(default)]
    pub params: serde_json::Value,
    pub confirm_token: Option<String>, // L2 5 分钟一次性口令（L3 固定 60s 仅限桌面弹窗，无口令绕过）
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DmcError {
    pub code: ErrorCode,
    pub message: String,       // 已过 5 出口脱敏的错误说明
    pub retryable: bool,       // 是否允许重试
    pub hint: Option<String>,  // 下一步处理建议
}
```

```json
// 成功响应
{
  "ok": true,
  "result": {
    "instance_id": "inst_fabric_121",
    "installed_file": "mods/fabric-api-0.102.0+1.21.1.jar",
    "snapshot_id": "snap_01JXYZ...",
    "mutation_rev": 14
  }
}

// 错误响应
{
  "ok": false,
  "error": {
    "code": "INSTANCE_BUSY",
    "message": "正式实例 inst_fabric_121 正在运行游戏 (run_id=run_8a3f)，拒绝直接修改文件。",
    "retryable": true,
    "hint": "请先调用 instance.clone 创建隔离副本测试，或待游戏退出后重试。"
  }
}
```

| 错误码 (`code`) | 含义 | 处理建议 |
| :--- | :--- | :--- |
| `INVALID_PARAMS` | 参数缺失、格式错误或确认口令无效/过期 | 对照 `dmc schema` 修正参数后重试 |
| `NOT_FOUND` | 找不到对应的指令、实例、快照或游戏进程 | 核对目标 ID 后重试 |
| `NETWORK_ERROR` | 网络断连、超时或上游服务异常 | 检查网络/代理后重试（`retryable: true`） |
| `HASH_MISMATCH` | 下载文件的 SHA1/SHA256 校验失败 | 已丢弃坏包并切源重试；若持续失败需排查网络劫持 |
| `DISK_FULL` | 磁盘剩余空间不足以下载或拷贝副本 | 清理空间/回收区，或迁移 `DataRoot` |
| `AUTH_FAILED` | 登录失败、令牌过期或微软账号未拥有正版 MC | 按 `hint` 重新登录或核对 Xbox 档案 |
| `CREDENTIALS_INSECURE_PERMISSIONS` | 凭据或密钥文件（`credentials.key` / `credentials.enc`）权限过宽、属主不符或为软链 | 拒绝加载凭据；修复权限（如 Unix `chmod 600`） |
| `INSTANCE_BUSY` | 实例正有存活 JVM（含未核实的 `STARTING` 进程）或未恢复的 `pending_op.json` | 改用 `instance.clone` 副本操作，或等游戏退出/恢复完成 |
| `CLONE_BASE_CONFLICT` | 修改副本期间原正式实例已发生变化 | 展示冲突文件，由用户决定覆盖或重新诊断 |
| `ROLLBACK_MISSING_FILES` | 回滚预检发现部分本地无源 Mod 已被回收区淘汰 | 未改动目标目录；由用户选择放弃或跳过缺失项恢复 |
| `DEP_CONFLICT` | Mod 版本冲突或加载顺序成环 | 按体检依赖图更换版本或禁用冲突 Mod |
| `PAUSED_NO_MIRROR` | 全部下载源均被关闭 | 重新开启官方源或 BMCLAPI 即可续传 |
| `SANDBOX_VIOLATION` | 实例内命令企图访问实例目录外路径或越界软链 | **直接硬拒（不走弹窗放行）**，操作限制在实例目录内 |
| `CONFIRMATION_REQUIRED` | 命中 **L2 中危**，需二次确认 | 展示风险并获取用户确认后携 `--confirm-token` 重发 |
| `GUI_NOT_CONNECTED` | CLI 离线时命中 **L3 极危**或调用 `ai.*`，但桌面端未运行 | 先打开 DeepMinecraft 桌面端再执行 |
| `APPROVAL_DENIED` / `APPROVAL_TIMEOUT` | 用户在弹窗点击「拒绝」，或 **固定 60 秒**倒计时结束未确认 | 立即中止；超时后需重新发起请求 |
| `CANCELLED` / `INTERRUPTED` | 用户主动取消（`Ctrl+C`），或上次进程闪退导致工具未闭合 | 已落盘项保留 `OK`；闪退项标 `INTERRUPTED`，**严禁静默重跑** |

---

## 4. 动态三级风险门禁

每次写操作前，`dmc-core::security` 按 **「命令 + 实际目标路径」** 动态定级（实例内命令越界一律硬拒 `SANDBOX_VIOLATION`）：

* **L1 低危**（只读查询、在 `clones/` 隔离副本内修改、正式实例常规装/启停 Mod 且已自动拍前置快照）：直接执行。
* **L2 中危**（如修改 `instance.toml` 的 `[hooks]` 启动前/退出后脚本）：
  * **内置 AI**：暂停工具并在聊天流展示确认卡片，用户同意后继续；
  * **`dmc` CLI**：计算规范化参数哈希，生成 5 分钟有效的一次性口令存入 SQLite `cache_kv`（`key = "confirm:<token>"`），返回 `CONFIRMATION_REQUIRED`（退出码 `3`）；获取用户同意后携带 `--confirm-token <T>` 重发同一命令，原子校验并消费口令后放行。
* **L3 极危**（删/覆写正式 `saves/` 存档〔忽略大小写〕、删除正式实例、切换 `DataRoot` 等显式宿主机目录操作）：
  * **必须由真人在桌面端点击固定 60 秒倒计时红框弹窗**（写明发起渠道、目标路径与不可逆后果；60 秒有效期由服务端写死，客户端参数不可延长）；
  * 点击「确认」后执行；桌面端未开返回 `GUI_NOT_CONNECTED`，点击「拒绝」返回 `APPROVAL_DENIED`，满 60 秒未操作自动收起并返回 `APPROVAL_TIMEOUT`（CLI 退出码均为 `4`）。

---

## 5. 实时事件频道（Tauri `emit("dmc:event")` 与 `/v1/events` SSE 同源）

Tauri 前端统一 `listen("dmc:event", ...)`，外层事件固定为 `"dmc:event"`，内层 JSON 信封 `{ "topic": "<频道名>", "payload": { ... } }` 与 `/v1/events` SSE 完全一致：

| 内层 `topic` | 节流与背压策略 | `payload` 内容 |
| :--- | :--- | :--- |
| `task.progress_batch` | 每 **100ms** 聚合推送最新进度汇总 | 活跃任务的已完成字节、总字节、实时速率、已完成文件数与状态 |
| `mc.log_batch` | 全量日志 100% 落盘；每 **50ms** 打包最多 200 行（前端 5,000 行环形虚拟滚动） | `run_id`、批次号、`dropped_frames` / 跳过预览行数、已脱敏日志行 |
| `mc.process_state` | 启动、运行、正常退出或崩溃瞬间推送 | `run_id`、`instance_id`、当前状态与 `exit_code` |
| `ai.stream_delta` | 流式推送 | 思考片段、正文回复、工具起止、Diff 勾选卡与撤回锚点 |
| `app.capabilities` | `config.toml` 功能开关变更时推送 | 当前启用的 `features` 与前端 `ui_slots`（如显隐左侧导轨 `04 助手` 与首页版本助手按钮） |

---

## 6. `dmc` CLI 规范

`stdout` 仅输出合法 JSON，便于外部脚本与 Agent 解析；可读提示统一走 `stderr`。`Ctrl+C` 触发在途任务优雅取消。

```bash
# 通用指令
dmc schema [--command <id>]                              # 导出全部或单个指令的确定性 JSON Schema
dmc call <command_id> --json '<json>'                    # 调用任意指令（在线转发 HTTP / 离线直调）
dmc call <command_id> --json '<json>' --confirm-token T  # 携带 L2 确认口令重发
dmc call <command_id> --json '<json>' --timeout 120      # 仅控制 CLI 本地等待长任务总超时（不延长 L3 60s 弹窗）
dmc events [--topic <t1,t2>]                             # 监听桌面端 SSE 事件流（每行一条 JSON）

# 常用短命令
dmc instance list | create | clone | diff | apply | discard
dmc launch <instance_id> [--force]
dmc stop <run_id>
dmc inspect <instance_id>                                # 输出 3 层套娃 Mod 体检 JSON
dmc log <run_id> [--tail 200]                            # 读取已脱敏游戏日志与进程状态
```

**退出码**：`0` 成功 · `1` 运行/业务错误（见 `error.code`） · `2` 参数错误（`INVALID_PARAMS`） · `3` 需 L2 二次确认（`CONFIRMATION_REQUIRED`） · `4` L3 极危未通过（桌面未开 / 被拒绝 / 超时）。

---

## 7. 五出口全局脱敏与会话日记白名单

* 存储于 `<AppDir>/credentials.enc` 的登录令牌、API Key 与代理账密，在 **① 游戏日志 ② 工具返回结果与外置产物 ③ 会话日记 `.dmc/sessions/*.jsonl` ④ LLM 请求 ⑤ 崩溃导出 `.zip` 全文件** 5 个出口前，均经 `dmc-core::security` 替换为 `<REDACTED:...>`（含 `@` 代理口令按最后一个 `@` 结构化遮蔽，崩溃包用户主目录匿名化为 `<USER_HOME>`）。
* 会话日记 `.jsonl` 严格采用字段白名单（仅记录脱敏对话、按策略保留的思考链、工具名/参数/结果摘要、用量与快照撤回锚点），禁止写入原始 `--accessToken`、`api.json` 口令或未脱敏环境变量。
