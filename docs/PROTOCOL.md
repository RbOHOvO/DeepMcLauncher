---
doc_id: protocol
title: 桌面直通、本机 API 与 CLI 规格（v1.0 精简版）
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design]
status: locked
---

# DeepMinecraft 桌面直通、本机 API 与 `dmc` CLI 规格（v1.0 精简版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[模块架构与核心接口](./PLUGIN_KERNEL.md) · 下一篇：[硬盘文件与数据库](./STORAGE_SCHEMA.md)
>
> **⚡ 30 秒看懂本篇**：
> * **砍掉独立后台进程，桌面端自己就是核心**：React 界面通过 Tauri v2 原生 `invoke` / `emit` 直调进程内 `dmc-core` 与 `dmc-ai`，零序列化绕路、零残留僵尸进程、天然 100% 真窗口。
> * **极简本机 HTTP + 双模式 `dmc` CLI**：桌面端开着时顺手开 `127.0.0.1:<随机端口>`（凭据写进 `0600` 的 `api.json` 并拦死浏览器跨域），CLI 自动转发实现界面实时同步；桌面端没开时 CLI 拿 `app.lock` 直接调内嵌 `dmc-core` 干活。
> * **从根上断绝伪造审批删档**：本机 HTTP API **压根不设任何“同意审批”接口**！删存档/删实例必须由真人在桌面窗口亲手点击 60s 倒计时红框弹窗，一行跨平台进程路径反查代码都不用写。

> [!IMPORTANT]
> **前后端命名边界铁律（玩家看「版本」↔ 代码与协议全用 `instance`）**
> * **大白话**：顺应国内玩家习惯（如 PCL2 / HMCL），桌面中文界面统一把一个整合包隔离目录称为 **「版本」**（如“新建版本”“版本设置”）。
> * **硬性规则**：后端 Rust 模块、指令名（`instance.*`）、JSON 字段（`instance_id`，严格区别于原版游戏号 `mc_version`）、CLI 子命令（`dmc instance ...`）和错误码（`INSTANCE_BUSY`）**100% 保持英文 `instance` 语义不变**。

---

## 1. 三端怎么对话？（告别独立 Daemon，简单又稳当）

### 1.1 桌面界面（React ↔ Rust 进程内直通）
* **调功能**：前端直接调 Tauri v2 `invoke("dmc_call", { command, params })`，进程内直达 `dmc-core` / `dmc-ai`；
* **收推送（Tauri v2 事件名避坑）**：Tauri v2 事件名语法禁止带点号 `.`，因此后端统一调用 **`app.emit("dmc:event", { "topic": "mc.log_batch", "payload": ... })`** 推送（下载每 **100ms** 聚合一次进度、游戏日志每 **50ms** 打包推一批），界面丝滑不卡顿；
* **天然真身**：UI 与 Rust 跑在同一个桌面主进程里，L2 确认卡与 L3 红框弹窗决议只走前端专享进程内 Tauri command，无需跨进程验身黑魔法。

### 1.2 本机轻量 HTTP JSON API（桌面端运行时供 `dmc` CLI 接入）
桌面端（`apps/desktop/src-tauri/src/http_api.rs`）启动并拿到排他锁 `<AppDir>/run/app.lock` 后，在后台用 `axum` 启动一个极简本地 HTTP 服务：
1. **只绑回环随机端口**：监听 `127.0.0.1:0`（系统自动挑空闲端口，局域网设备物理连不上）；
2. **写入 `0600` 凭据文件**：生成 32 字节（64 个 hex 字符）随机口令，将 `ApiEndpointInfo` 原子写入 **`<AppDir>/run/api.json`**（macOS/Linux 强制 `0600`，Windows 设当前登录用户专属 DACL；桌面端正常退出时删除该文件）：
   ```json
   { "port": 54321, "token": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08", "pid": 48150, "version": "0.1.0" }
   ```
3. **三道极简铁门**：
   * 每次请求必须带请求头 `Authorization: Bearer <token>`（常量时间比对，只有本机当前登录用户读得到 `api.json`）；
   * **凡携带 `Origin` 或 `Sec-Fetch-Site` 请求头的浏览器请求一律直接返回 `403 Forbidden`**，彻底防恶意网页本地 CSRF 盲打；
   * **严禁透传内部审批决议命令**：除不设任何独立 HTTP 审批 URL 外，通用 `POST /v1/call` 入口也**显式拦截并拒绝一切“回复审批卡片 / 提交 L3 弹窗决议”类内部 UI 方法**，确保 L3 确认 100% 仅由桌面窗口内人类触发！
4. **总共就 3 个干净端点**：
   * `GET /v1/health`：探活并返回 `{ "ok": true, "version": "0.1.0", "pid": 48150 }`；
   * `POST /v1/call`：执行公开指令 `{ "command": "mod.install", "params": {...}, "confirm_token": null }`；
   * `GET /v1/events?topics=mc.log_batch,task.progress_batch`：标准 **SSE（Server-Sent Events，`data: {"topic":"...","payload":...}\n\n`）** 实时事件流，慢客户端有界队列满时自动合并最新预览帧并在下一帧附带 `dropped_frames` 计数，绝不拖慢主界面。

### 1.3 `dmc` 命令行双模式自动切换（在线转发 vs 离线直调）
当你或外部 AI 敲下一句 `dmc ...` 命令时，CLI 自动按下面两步走：
* **情况 A · 桌面端正开着（读到 `api.json` 且 `/v1/health` 连通）**：
  * `dmc` 把请求通过 HTTP 发给桌面端执行——你装了 Mod 或建了副本，**桌面界面瞬间同步刷新**，两边绝不抢文件锁；
  * 如果命令触发 **3 级极危**（如删存档），桌面窗口立刻弹出**固定 60 秒倒计时**的醒目红框确认窗，HTTP 请求安静挂起等真人点按钮；**因为 HTTP 既无审批端点、`/v1/call` 又硬拒审批决议命令，外部脚本 100% 不可能自批删档！**
* **情况 B · 桌面端没开（无 `api.json` 或连接返回 `ECONNREFUSED`）**：
  * `dmc` 先非阻塞抢占 `<AppDir>/run/app.lock`（Unix `flock` / Windows `LockFileEx`，永不删锁文件本身，防多开 CLI 写坏数据），随后直接调用自身链接的 `dmc-core` 库在本地完成搜 Mod、拆包体检、装整合包或启动游戏；
  * 一旦遇到 **3 级极危删档/删实例** 或仅桌面端承载的 `ai.*` 会话操作，直接返回 `GUI_NOT_CONNECTED`（L3 退出码 `4`），提醒先打开桌面窗口。

---

## 2. 统一指令清单与单一说明书（`dmc-core`）

所有能力统一按 **`领域.动作`** 命名，并用 `schemars` + **`BTreeMap` 确定性字典序**生成唯一一份 JSON Schema 说明书——前端调用、内置 AI 的 ~15 个核心工具（前缀字节 100% 稳定作为单测门禁）和 `dmc schema` 全部共用它：

| 领域 | Phase 1 常用指令 | 运行边界（离线 CLI vs 桌面端） | 里程碑 |
| :--- | :--- | :--- | :---: |
| `config.*` | 读取/更新 `config.toml`（镜像开关、DoH、主题、切换 `DataRoot` 命中 L3）、导出 `config.schema` | 普通项离线直跑；切 `DataRoot` 需桌面端 L3 | M1 |
| `auth.*` | 账号列表、新建离线号、微软双模式登录（PKCE / 设备码）、外置登录、设为默认账号 | 离线直跑（CLI 微软登录走 8 位设备码） | M1 |
| `java.*` | 扫描本机 Java、按版本清单 `javaVersion` 与架构匹配（至 Java 25 / Mac Rosetta 2）、自动下载 | 离线直跑（`dmc-core`） | M1 |
| `mc.*` | 拉取版本清单、装游戏与加载器（M1 原版/Fabric/NeoForge，M2 Forge/Quilt）、`mc.launch`、`mc.stop` | 离线直跑（`dmc-core`） | M1–M2 |
| `instance.*` | 列表/新建、删实例（L3）；M3 建隔离副本 `instance.clone`、`diff_clone`、`apply_clone`、丢弃 | 列表/新建/副本离线直跑；删正式实例需桌面端 L3 | M1 / M3 |
| `snapshot.*` | 查快照列表、手动拍快照、完整性预检并回滚 `snapshot.rollback` | 离线直跑（`dmc-core`） | M2 |
| `saves.*` | 存档列表、一键备份、还原、删除正式存档（强制命中 L3 极危！） | 列表/备份/还原离线直跑；删存档需桌面端 L3 | M2 |
| `jar.*` | 3 层套娃拆包体检 `jar.inspect`（依赖、冲突、`Ordering` 加载环与待确认项） | 离线直跑（`dmc-core`） | M2 |
| `content.*` | 聚合搜资源 `content.search`（SQLite `trigram` 0ms 中文反查）、看详情、查匹配版本 | 离线直跑（`dmc-core`） | M2 |
| `mod.*` | 列表、安装、批量启停、0 AI 补唯一确定性前置、批量更新、移除（进回收区） | 离线直跑（`dmc-core`） | M2 |
| `log.*` / `crash.*` | 按 `run_id` 读脱敏日志 `log.read`（M1）、15 条离线规则崩报与全脱敏 ZIP 导出 `crash.analyze`（M2） | 离线直跑（`dmc-core`） | M1–M2 |
| `workspace.*` | 实例沙盒内读写改搜玩家内容文件（禁改 `instance.toml`/`.dmc/` 账本，越界硬拒 `SANDBOX_VIOLATION`） | 离线直跑（`dmc-core`） | M2–M3 |
| `artifact.read` | 分页读取超 8–12 KB 外置大产物（AI 工具只暴露 `{ artifact_id, offset_line, limit_lines }` 强绑会话） | 离线直跑（校验 `session_id` 防穿越） | M3 |
| `ai.*` | 会话列表、发消息、取消生成 `ai.cancel`、分叉 `ai.fork`（注：审批决议仅限桌面 UI 内部调用，`/v1/call` 硬拒） | 需桌面端运行（依赖 `dmc-ai` 工作台） | M3 |

---

## 3. 统一返回格式与核心错误码（`crates/dmc-core/src/error.rs`）

```rust
// dmc-core 统一请求/响应与错误骨架（Tauri invoke、本机 HTTP API、CLI 本地直调三处完全同构）
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CallRequest {
    pub command: String,
    #[serde(default)]
    pub params: serde_json::Value,
    pub confirm_token: Option<String>, // 2 级中危 5 分钟一次性确认口令（L3 固定 60s 仅限桌面弹窗，无口令绕过）
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DmcError {
    pub code: ErrorCode,
    pub message: String,       // 人话原因（已过 5 出口脱敏）
    pub retryable: bool,       // 是否允许稍后直接重试
    pub hint: Option<String>,  // 给玩家与 AI 的下一步操作建议
}
```

```json
// 成功返回
{
  "ok": true,
  "result": {
    "instance_id": "inst_fabric_121",
    "installed_file": "mods/fabric-api-0.102.0+1.21.1.jar",
    "snapshot_id": "snap_01JXYZ...",
    "mutation_rev": 14
  }
}

// 失败返回（方便人类看懂、AI 自主纠偏）
{
  "ok": false,
  "error": {
    "code": "INSTANCE_BUSY",
    "message": "正式实例 inst_fabric_121 正在运行游戏 (run_id=run_8a3f)，不能直接修改文件。",
    "retryable": true,
    "hint": "请先调 instance.clone 创建隔离副本测试，或等游戏退出后再修改。"
  }
}
```

| 错误码 (`code`) | 大白话含义 | 下一步怎么办？ |
| :--- | :--- | :--- |
| `INVALID_PARAMS` | 参数缺项、格式不对或确认口令无效/过期 | 对照 `dmc schema` 修正参数后重试 |
| `NOT_FOUND` | 找不到对应的指令、实例、快照或游戏进程 | 先查列表核对 ID 是否正确 |
| `NETWORK_ERROR` | 网络断连、超时或上游接口暂时抽风 | 检查网络/代理，稍后重试（`retryable: true`） |
| `HASH_MISMATCH` | 下载文件的 SHA1/SHA256 指纹与官方不符 | 已丢弃坏包并切源重试；若仍失败请排查网络劫持 |
| `DISK_FULL` | 磁盘剩余空间不够下载或拷贝测试副本 | 清理空间/回收区，或把 `DataRoot` 换到大容量盘 |
| `AUTH_FAILED` | 登录失败、令牌过期或该微软号未购买正版 MC | 按 `hint` 人话提示重新登录或检查 Xbox 档案 |
| `CREDENTIALS_INSECURE_PERMISSIONS` | 凭据或密钥文件（`credentials.key` / `credentials.enc`）权限过宽、属主不符或为软链 | 拒绝加载凭据防泄密；按提示修复权限（如 Unix `chmod 600`） |
| `INSTANCE_BUSY` | 该实例正挂着游戏（含重启识别的存活 JVM）或有未恢复的 `pending_op.json` | 改走 `instance.clone` 副本操作，或等游戏关闭/完成恢复 |
| `CLONE_BASE_CONFLICT` | AI 修副本期间，原正式实例被手动改过了 | 展示冲突文件，让玩家选覆盖还是重新诊断 |
| `ROLLBACK_MISSING_FILES` | 回滚预检发现：有本地绝版 Mod 已被回收区淘汰 | 一字节未动，让玩家选放弃回滚或跳过缺项恢复其余文件 |
| `DEP_CONFLICT` | Mod 版本互相冲突或加载顺序成环 | 按体检关系图更换版本或禁用冲突 Mod |
| `PAUSED_NO_MIRROR` | 全部下载源都被手动关掉了 | 重新开启官方源或 BMCLAPI 即可续传 |
| `SANDBOX_VIOLATION` | 实例内命令试图读写实例文件夹外面的路径或越界软链 | **直接硬拒（绝不走弹窗放行）**，仅限实例目录内操作 |
| `CONFIRMATION_REQUIRED` | 命中 **2 级中危**，需要主人二次确认 | 向主人展示风险，拿到同意后带 `--confirm-token` 重发 |
| `GUI_NOT_CONNECTED` | CLI 离线时命中 **3 级极危**（或调用仅桌面端支持的 `ai.*`），桌面软件没开 | 提醒主人先打开 DeepMinecraft 桌面端再执行 |
| `APPROVAL_DENIED` / `APPROVAL_TIMEOUT` | 主人在弹窗点了「拒绝」，或 **固定 60 秒** 倒计时走完没人点 | 立刻停手尊重决定（若超时后主人仍想执行，需重新发起新请求） |
| `CANCELLED` / `INTERRUPTED` | 用户主动点取消（`Ctrl+C`），或上次闪退导致工具未跑完 | 已落盘项保留 `OK`；闪退标 `INTERRUPTED` **严禁自动盲目重跑** |

---

## 4. 动态三级风险门禁怎么把关？

每次写操作前，`dmc-core::security` 按 **「命令 + 实际目标路径」** 动态判级（实例内命令越出实例目录一律直接硬拒 `SANDBOX_VIOLATION`）：

* **1 级低危**（只读查询、在 `clones/` 隔离副本内折腾、正式实例常规装/启停 Mod 且自动拍好前置快照）：直接执行。
* **2 级中危**（例如修改 `instance.toml` 的 `[hooks]` 启动前/退出后脚本）：
  * **内置 AI**：暂停该工具，在聊天流弹确认卡片，玩家点同意后继续；
  * **`dmc` CLI**：算出规范化参数哈希，生成 5 分钟有效的一次性口令存入 SQLite **`cache_kv`** 表（`key = "confirm:<token>"`），返回 `CONFIRMATION_REQUIRED`（退出码 `3`）；外部 AI 请示主人后带 `--confirm-token <T>` 重发同一命令，原子校验并删掉口令后放行。
* **3 级极危**（删/覆写正式 `saves/` 存档〔忽略大小写〕、删除正式实例、切换 `DataRoot` 等显式宿主机目录操作）：
  * **必须由真人在桌面端点击硬性固定 60 秒倒计时的醒目红框弹窗**（写清发起渠道如 `外部 CLI`、目标存档路径与不可逆风险；60 秒有效期由服务端写死，任何客户端参数均不可延长）；
  * 点「确认」才动手；桌面端未开返 `GUI_NOT_CONNECTED`，点「拒绝」返 `APPROVAL_DENIED`，满 60 秒未点自动收起弹窗并返 `APPROVAL_TIMEOUT`（CLI 退出码均为 `4`）。

---

## 5. 防卡顿实时事件频道（Tauri `emit("dmc:event")` 与 `/v1/events` SSE 同源）

> **Tauri v2 事件名约定**：Tauri 前端统一 `listen("dmc:event", ...)`，外层事件固定为合法名称 `"dmc:event"`，内层 JSON 信封为 `{ "topic": "<频道名>", "payload": { ... } }`（与 `/v1/events` SSE 输出完全同构）。

| 内层 `topic` | 节流与防卡策略 | `payload` 推送内容 |
| :--- | :--- | :--- |
| `task.progress_batch` | 每 **100ms** 聚合推送一次最新进度汇总（绝不按单包刷屏） | 各活跃任务的已完成字节、总字节、实时网速、已完成文件数与状态 |
| `mc.log_batch` | 全量日志 100% 落盘；每 **50ms** 打包最多 200 行（前端配 5,000 行环形虚拟滚动） | `run_id`、批次号、`dropped_frames` / 跳过预览行数、已脱敏日志行列表 |
| `mc.process_state` | 游戏启动、运行、正常退出或崩溃瞬间立即推送 | `run_id`、`instance_id`、当前状态与退出码 `exit_code` |
| `ai.stream_delta` | 流式实时推送 | AI 思考片段、正文回复、工具执行起止、Diff 勾选卡与撤回锚点 |
| `app.capabilities` | `config.toml` 功能开关变更时立即推送 | 当前启用的 `features` 与前端 `ui_slots` 插槽清单（如显隐顶栏 AI 工作台按钮） |

---

## 6. `dmc` 命令行速查（纯 JSON 输出，外部 AI 直接能调）

原则：**标准输出（`stdout`）永远只吐干净合法的 JSON**，方便外部 Agent 与 `jq` 直接解析；普通提示文字只走 `stderr`。按下 `Ctrl+C` 时优雅取消在途任务。

```bash
# 万能指令（新增任何内部命令都零改动可用）
dmc schema [--command <id>]                              # 导出全部或单个指令的确定性 JSON Schema
dmc call <command_id> --json '<json>'                    # 调用任意指令（桌面开着走 HTTP，没开走本地直调）
dmc call <command_id> --json '<json>' --confirm-token T  # 携带 2 级中危确认口令重发
dmc call <command_id> --json '<json>' --timeout 120      # 仅控制 CLI 本地等待长任务的总超时秒数（绝不延长 L3 弹窗固定的 60s 有效期）
dmc events [--topic <t1,t2>]                             # 持续监听桌面端 SSE 事件流（每行一条 JSON）

# 高频顺手短命令
dmc instance list | create | clone | diff | apply | discard
dmc launch <instance_id> [--force]
dmc stop <run_id>
dmc inspect <instance_id>                                # 输出 3 层套娃 Mod 关系图体检 JSON
dmc log <run_id> [--tail 200]                            # 读取已脱敏游戏日志与存活状态
```

**退出码约定**：`0` 成功 · `1` 运行/业务出错（看 `error.code`） · `2` 参数格式错误（`INVALID_PARAMS`） · `3` 需 2 级二次确认（`CONFIRMATION_REQUIRED`） · `4` 3 级极危未过（桌面端未开 / 被拒绝 / 超时）。

---

## 7. 五出口全局脱敏与聊天日记白名单

* 所有存储在 `<AppDir>/credentials.enc` 的登录令牌、API Key 与代理账密，在 **① 游戏日志 ② 工具返回结果 ③ 会话日记 `.dmc/sessions/*.jsonl` ④ 发往大模型的请求 ⑤ 崩溃导出 `.zip` 全文件** 这 5 个出口前，一律经 `dmc-core::security` 自动替换为 `<REDACTED:...>`（含 `@` 代理密码按最后一个 `@` 整段遮蔽，导出包用户目录替换为 `<USER_HOME>`）；
* 聊天日记 `.jsonl` 严格走字段白名单（仅记脱敏对话、按模型策略保留的思考链、工具名/参数/结果摘要、用量与快照撤回锚点），**绝不写入原始 `--accessToken`、`api.json` 口令或未脱敏环境变量**。
