---
doc_id: protocol
title: 三端统一通信协议与 CLI 规格
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-protocol, dmc-daemon, dmc-cli, dmc-harness, desktop]
depends_on: [design, plugin-kernel]
status: locked
---

# DeepMinecraft 三端统一通信协议与 CLI 规格（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[积木底座与代码结构](./PLUGIN_KERNEL.md) · 下一篇：[硬盘文件与数据库](./STORAGE_SCHEMA.md)
>
> **⚡ 30 秒看懂本篇**：
> * **同一套普通话**：桌面端、内置 AI 和外部 `dmc` 命令行共用一套本地通道（NDJSON）与自动生成的 JSON Schema 说明书。
> * **堵死伪造审批后门**：塔台绝不轻信客户端自称“我是 GUI”，通过私密启动秘钥 + 操作系统底层查真身程序路径校验，彻底防脚本冒充自批删档。
> * **防卡顿 + 机器友好**：下载 100ms 报进度、日志 50ms 打包发；`dmc` 输出纯 JSON 且退出码 `0/1/2/3/4` 一目了然。

---

## 1. 怎么连上单内核塔台（Local Socket）？

### 1.1 本地连接地址（只允许电脑当前登录用户自己连）
* **macOS / Linux**：使用本地套接字文件（权限 `0600`，别人连不上）
  * macOS：`~/Library/Application Support/DeepMinecraft/run/daemon.sock`
  * Linux：`$XDG_RUNTIME_DIR/deep-minecraft/daemon.sock`（没有则放 `~/.local/state/deep-minecraft/daemon.sock`）
* **Windows**：使用命名管道（权限锁死只认当前 Windows 登录用户）
  * `\\.\pipe\DeepMinecraft-<当前用户唯一哈希>`

### 1.2 自动拉起、握手与「真假 GUI」防冒充校验
1. 桌面软件或 `dmc` 命令行启动时，先试着连上面的本地通道；
2. 如果塔台还没醒，就顺手在后台把它悄悄拉起来，等它就绪（最多等 5 秒）；
3. 连上后第一句话先“握手（`hello`）”，报上自己的身份（`gui` / `cli` / `external_plugin`）、程序版本号（`app_version`）和协议版本号（`protocol_version`）：
   * **版本自愈协商**：若客户端发现后台塔台版本较旧且当前无游戏/长任务运行，自动发 `kernel.shutdown_for_update` 请旧塔台退场并拉起新版塔台无缝重连；若旧塔台正挂着游戏且主协议版本不兼容，返回明确错误 `DAEMON_VERSION_MISMATCH` 提示等游戏退出后自动切换（详见 [ECOSYSTEM.md](./ECOSYSTEM.md) 第 7 节）；
4. **防冒充铁门（堵死恶意脚本自批删档的后门）**：
   * 塔台**绝对不相信**客户端口头自称“我是桌面 GUI”！
   * **情况 A（桌面端亲手拉起塔台）**：桌面端拉起塔台时，通过只有父子进程能看见的私密管道塞给塔台一串随机暗号（`gui_session_secret`），握手时对暗号才认你是真 GUI；
   * **情况 B（命令行先拉起塔台，玩家后来才打开桌面端）**：塔台直接问操作系统底层（macOS `LOCAL_PEERPID` / Linux `SO_PEERCRED` / Windows `GetNamedPipeClientProcessId`）查对方进程到底跑的是硬盘上哪个程序，**确认它确实是同目录安装的 DeepMinecraft 桌面本体**，才授信！
   * 核验不过直接打回 `GUI_AUTH_FAILED`；同一时间塔台只认**唯一一个受信桌面窗口**有资格批准 3 级删档。
5. **闲时自动下班**：当没有桌面端连着、没有命令行连着、没在下载、也没在运行 MC 游戏，安静满 **30 秒** 后，塔台自己存好数据退出，绝不占后台资源。（2 级中危确认令牌存在数据库里，塔台重启也不丢。）

### 1.3 聊天格式：一行一条 JSON（NDJSON）
通道里发的每条消息都是一行标准的 UTF-8 JSON（结尾换行 `\n`），任何编程语言和外部 AI 工具都能一行行轻松读取。消息只有三种：**请求（`request`）**、**回复（`response`）**、**广播事件（`event`）**。

---

## 2. 统一的指令起名规则与「自写说明书」

所有功能都叫 **`领域.动作`**（全小写点分，跟 `dsh` 工具习惯一致）：

| 领域 | 常见指令举例（Phase 1 核心） |
| :--- | :--- |
| `kernel.*` | 心跳检测、拉取全部能力与插槽、插件列表与开关、导出全量指令说明书 `kernel.schema` |
| `auth.*` | 查账号列表、建离线号、发起微软登录、外置登录、设为全局默认账号 |
| `java.*` | 扫描本机 Java、按 MC 版本匹配合适 Java、自动下载安装 Java |
| `mc.*` | 拉取版本清单、装游戏与加载器、启动游戏 `mc.launch`、停机 `mc.stop`、查正在跑的游戏 |
| `instance.*` | 列表/新建/删除实例、建副本 `instance.clone`、算对比 `instance.diff_clone`、合并 `instance.apply_clone`、丢弃副本 |
| `snapshot.*` | 查快照列表、手动打快照、预检并回滚 `snapshot.rollback` |
| `saves.*` | 存档列表、一键备份、还原、删除存档（命中 3 级极危！） |
| `jar.*` | 拆包体检 `jar.inspect`（返回关系图：依赖 / 冲突 / 加载顺序环 / `unknown`） |
| `content.*` | 聚合搜资源 `content.search`（自动走 0ms 中文反查）、看详情、解析精确版本 |
| `mod.*` | 列表、安装、批量启停、批量查更新、移除（进回收区） |
| `log.*` / `crash.*` | 按 `run_id` 读脱敏日志与存活状态 `log.read`、离线规则崩溃诊断 `crash.analyze` |
| `workspace.*` | 实例沙盒内读文件、改文件、搜索关键字、列目录 |
| `harness.*` | 会话列表、发消息给 AI、取消生成、回复审批卡片、从历史某步分叉 `harness.session_fork` |

每个指令注册时会自动用 `schemars` 生成一份标准 JSON Schema 说明书（入参格式、出参格式、中文解释），**桌面端、内置 AI 和 `dmc schema` 全部共用这一份**，绝不会出现“界面改了参数、CLI 或 AI 没同步”的毛病。

---

## 3. 请求/回复信封与「让 AI 能看懂的错误码」

```json
// 发出的请求
{
  "type": "request",
  "req_id": "r_01JXYZ...",
  "command": "mod.install",
  "params": { "instance_id": "inst_fabric_121", "project_id": "fabric-api" },
  "meta": {
    "caller": "cli",
    "idempotency_key": "sess_01:call_03",   // 写操作防崩溃重跑的唯一编号
    "confirm_token": null,                  // 2 级二次确认口令
    "approval_timeout_sec": 60              // 3 级等待 GUI 弹窗确认的最长秒数
  }
}

// 失败时的回复（专门写清楚原因和下一步建议，方便 AI 自己纠错）
{
  "type": "response",
  "req_id": "r_01JXYZ...",
  "ok": false,
  "error": {
    "code": "INSTANCE_BUSY",
    "message": "正式实例 inst_fabric_121 正在运行中 (run_id=run_8a3f)，不能直接修改。",
    "retryable": true,
    "hint": "可以先调 instance.clone 建一个隔离测试副本操作，或等游戏关掉。",
    "details": { "instance_id": "inst_fabric_121", "run_id": "run_8a3f" }
  }
}
```

### 核心错误码速查
| 错误码 | 大白话含义 | 下一步该怎么办？ |
| :--- | :--- | :--- |
| `INVALID_PARAMS` | 传的参数缺项或格式不对 | 对照提示改参数重试 |
| `COMMAND_NOT_FOUND` / `PLUGIN_INACTIVE` | 没这个指令，或者对应插件被关了/在等前置 | 查 `kernel.schema` 或先开启对应插件 |
| `INSTANCE_BUSY` | 玩家正在玩这个正式实例 | 改走 `instance.clone` 副本测试，或等游戏关闭 |
| `INSTANCE_RECOVERING` | 上次写入中途断电，塔台正在自动恢复旧实例 | 等几秒恢复完再操作 |
| `CLONE_BASE_CONFLICT` | AI 修副本期间，正式实例被别人改过了 | 把冲突文件列给玩家，选覆盖还是重诊 |
| `ROLLBACK_MISSING_FILES` | 回滚前检查发现：有绝版本地 Mod 已被回收区淘汰 | 还没动任何文件，先告知玩家选放弃还是跳过缺项 |
| `SANDBOX_VIOLATION` | 想读写实例文件夹外面的电脑文件 | 禁止越界，只能在当前实例目录内操作 |
| `CONFIRMATION_REQUIRED` | 命中 **2 级中危**，需要二次确认 | 把风险说明拿给主人确认，再带上 `confirm_token` 重发 |
| `GUI_NOT_CONNECTED` | 命中 **3 级极危**，但桌面软件没开，没人能点弹窗 | 提醒主人先打开 DeepMinecraft 桌面窗口再试 |
| `GUI_AUTH_FAILED` | 没通过系统进程真身校验，不认你是真桌面窗口 | 拒绝伪造审批 |
| `DAEMON_VERSION_MISMATCH` | 新版客户端撞上正挂着游戏的旧主版本塔台 | 提示玩家退出当前游戏后自动切换新版塔台 |
| `APPROVAL_TIMEOUT` | 3 级弹窗等满 60 秒没人点，已自动撤回 | 通知超时，按需重发或加长 `--timeout` |
| `APPROVAL_DENIED` | 主人在弹窗点了「拒绝」 | 停手，尊重决定 |
| `PAUSED_NO_MIRROR` | 玩家把全部下载源插件都关了（0 活跃源） | 提示重开任一下载源后一键续传 |
| `DEP_CONFLICT` | Mod 之间版本打架或加载顺序成环 | 按关系图调整 Mod 版本或删冲突项 |
| `CF_DISTRIBUTION_BLOCKED` | CurseForge 独家 Mod 禁止直链（Phase 2） | 走浏览器打开 + 监听系统下载目录自动收编 |

---

## 4. 2 级与 3 级安全确认怎么走完一圈？

每次准备写数据前，地基里的裁判会按「命令 + 实际动到的路径」自动判级：

* **2 级中危（比如改启动钩子）**：
  * 走**内置 AI**：暂停这次工具，在聊天框弹确认卡片，点同意就继续；
  * 走 **`dmc` 命令行**：塔台把一个 5 分钟有效的一次性口令 `confirm_token` 存进 SQLite，立刻回传 `CONFIRMATION_REQUIRED`（CLI 返回码 `3`）。外部 AI 问过主人后，带着 `--confirm-token` 重发一模一样的命令即可放行。
* **3 级极危（比如删正式存档、删正式实例）**：
  * **无论谁发的，都必须找唯一通过真身验证的桌面 GUI 弹窗**；没开 GUI 直接拒（CLI 返回码 `4`）；
  * 塔台生成一个一次性防重放码 `approval_nonce`，向桌面端推送醒目红框弹窗（写明谁发起的，如 `外部 CLI / Agent (pid 48210)`、要删哪个存档、以及 **60 秒倒计时**）；
  * 桌面端把用户的点击连同 `approval_nonce` 发回塔台：同意就干活，拒绝或 60 秒超时就自动撤回弹窗并给 CLI 返回拒绝/超时（返回码 `4`）。

---

## 5. 防卡顿广播事件（下载进度 & 刷屏日志）

| 频道名 | 怎么防卡顿？ | 发什么内容？ |
| :--- | :--- | :--- |
| `task.progress_batch` | 每 **100 毫秒** 打包发一次最新进度汇总（不按单个小包发） | 各任务已完成字节、总字节、网速、已完成文件数 |
| `mc.log_batch` | 全量日志 100% 写盘；界面每 **50 毫秒** 打包发一批（最多 200 行，暴雪刷屏时跳过中间预览帧并报跳过行数） | `run_id`、序号、跳过预览数、已打码日志行列表 |
| `mc.process_state` | 状态一变立刻发 | 哪个实例启动了、正在跑、正常退出了还是崩溃了 |
| `harness.stream_delta` | 实时打字机流式推送 | AI 的思考过程、正文回复、工具起止与卡片 |
| `kernel.capabilities` | 插件开关一变立刻发 | 最新活跃插件名单与前端 UI 插槽列表 |
| `security.approval_*` | 最高优先级立刻发 | 3 级红框审批请求或超时撤回通知 |

---

## 6. `dmc` 命令行怎么用？（给外部 AI 与脚本的纯接口）

原则：**标准输出（`stdout`）永远只吐干净的 JSON**，方便外部 AI 直接解析；排查用的普通文字只走错误输出（`stderr`）。

### 通用万能指令（以后加了任何新插件，命令行零改动直接能用）
```bash
dmc schema [--command <id>]                              # 导出全部或单个指令的 JSON 说明书
dmc call <command_id> --json '<json>'                    # 调用任意内核功能
dmc call <command_id> --json '<json>' --confirm-token T  # 带 2 级二次确认口令重发
dmc call <command_id> --json '<json>' --timeout 120      # 自定义 3 级等弹窗确认的秒数
dmc events [--topic <t1,t2>]                             # 持续一行行监听内核事件
dmc daemon status | stop                                 # 看塔台状态或让它优雅关闭
```

### 常用顺手短命令（内部直接转发到同名指令）
```bash
dmc instance list | create | clone | diff | apply | discard
dmc launch <instance_id> [--force]
dmc stop <run_id>
dmc inspect <instance_id>                                # 输出 Mod 关系图体检 JSON
dmc log <run_id> [--tail 200]                            # 查看打码后的日志与存活状态
```

### 退出码一目了然
* `0`：成功；
* `1`：运行或业务出错（看 JSON 里的 `error.code`）；
* `2`：参数写错了（没过 Schema 校验）；
* `3`：命中 **2 级中危**，请外部 AI 二次确认后带口令重发；
* `4`：命中 **3 级极危**，但桌面端没开 / 被主人拒绝 / 等 60 秒超时了。

---

## 7. AI 工具与聊天日记白名单

* 内置 AI 拿到的工具说明书，直接从内核总台拉取，零重复维护；
* 写进聊天日记本 `.dmc/sessions/*.jsonl` 的字段严格走白名单（只记脱敏后的对话、思考链、工具名/参数/结果、用量和快照编号），**绝不把原始启动命令里的 `--accessToken` 或原始环境变量写进日记**。
