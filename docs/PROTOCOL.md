---
doc_id: protocol
title: 三端统一通信协议与 CLI 规格
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-protocol, dmc-daemon, dmc-cli, dmc-harness, desktop]
depends_on: [design]
status: locked
---

# DeepMinecraft 三端统一通信协议与 CLI 规格（易读版 + 精确契约）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[积木底座与代码结构](./PLUGIN_KERNEL.md) · 下一篇：[硬盘文件与数据库](./STORAGE_SCHEMA.md)
>
> **⚡ 30 秒看懂本篇**：
> * **同一套普通话**：桌面端、内置 AI 和外部 `dmc` 命令行共用一套本地全双工通道（NDJSON）与自动生成的 JSON Schema 说明书。
> * **单塔台防撞车 + 堵死伪造审批后门**：`daemon.lock` 排他锁 + 残留套接字先探活再清理，杜绝双开打架；通过父子私密暗号 + 操作系统内核反查真实程序路径（Release 编译期焊死白名单），彻底防恶意脚本冒充 GUI 自批删档。
> * **慢客户端不拖垮全局 + 机器友好**：单连接独立有界队列分级背压（刷屏预览可合并并报 `dropped_frames`，关键帧绝不静默丢包）；`dmc` 标准输出纯 JSON，退出码 `0/1/2/3/4` 一目了然。

> [!IMPORTANT]
> **前后端命名边界铁律（玩家看「版本」↔ 协议全用 `instance`）**
> * **大白话**：顺应国内 Minecraft 玩家习惯（如 PCL2 / HMCL），桌面前端中文界面统一把一个独立整合包/游戏隔离目录向玩家展示为 **「版本」**（如“新建版本”“版本设置”）。
> * **硬性协议契约**：所有后端代码与三端 IPC 通信层——包括指令名（`instance.*`，如 `instance.list`、`instance.clone`）、JSON 字段名（`instance_id`，与代表 MC 原版游戏号的 `mc_version` 严格区分）、CLI 子命令（`dmc instance ...`）以及标准错误码（`INSTANCE_BUSY`、`INSTANCE_RECOVERING`）——**100% 统一保持英文 `instance` 语义不变**，严禁在协议或 Schema 中混造 `version_id` 指代实例。

---

## 1. 怎么连上单内核塔台？（本地通道、防撞车锁与真假 GUI 核验）

### 1.1 本地连接地址与单实例锁文件（只允许当前登录用户自己连）

* **macOS / Linux**：使用 Unix Domain Socket（套接字权限 `0600`，运行目录权限 `0700`，同机其他用户连不上）
  * **macOS**：`~/Library/Application Support/DeepMinecraft/run/daemon.sock`（同目录配 `daemon.lock`）
  * **Linux**：优先 `${XDG_RUNTIME_DIR}/deep-minecraft/daemon.sock`；无该环境变量时回退至 `~/.local/state/deep-minecraft/daemon.sock`（同目录配 `daemon.lock`）
* **Windows**：使用当前登录用户专属命名管道 + 本地排他锁文件
  * **Named Pipe**：`\\.\pipe\DeepMinecraft-<当前用户 SID SHA256 前 16 位>`（显式设置 `SECURITY_ATTRIBUTES` DACL，仅限当前进程 Token User SID 可读写，拒绝其他本地账户与网络匿名访问）
  * **锁文件**：`%APPDATA%\DeepMinecraft\run\daemon.lock`

### 1.2 单实例拉起防撞车与残留 `daemon.sock`「先探活再清理」规则

**大白话**：假如你双击打开桌面软件的同一毫秒，外部脚本刚好也敲了 `dmc instance list`，两边发现塔台没醒，同时去拉起后台塔台——怎么保证不会跑起两个塔台抢数据库，也不会把正在干活的真塔台插座拔掉？靠**先抢文件锁、再探活清死尸**：

1. **锁死运行目录**：`dmc-daemon` 启动第一步先创建/校验运行目录（Unix 强制 `chmod 0700` 且校验目录 `uid == geteuid()`，不符立即报错中止，防符号链接抢注）。
2. **先抢 `daemon.lock` 排他锁（未拿锁前严禁触碰 `daemon.sock`）**：
   * 打开 `<RunDir>/daemon.lock`（不存在则以 `0600` 创建），**任何时候都严禁 `unlink` 删除 `daemon.lock` 文件本身**（防止新旧进程锁在不同 inode 上造成双主脑裂）；
   * **Unix (macOS / Linux)**：调用非阻塞 `flock(lock_fd, LOCK_EX | LOCK_NB)`；
   * **Windows**：调用非阻塞 `LockFileEx(lock_handle, LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY, 0, 1, 0, &overlapped)`；
   * **败者零破坏退让**：若抢锁返回 `EWOULDBLOCK` / `ERROR_LOCK_VIOLATION`，说明已有另一个塔台赢下抢占——当前进程**不改任何文件、不碰 `daemon.sock`，立即以退出码 `0` 安静退出**。胜出者在整个生命周期内保持 `lock_fd` 打开；万一塔台崩溃或被 `SIGKILL`，操作系统内核会自动释放文件锁。
3. **Unix 疑似残留 `daemon.sock`「先探活、仅 `ECONNREFUSED` 才清理」铁律**：
   * 拿到 `daemon.lock` 后，若磁盘上已存在 `daemon.sock`（通常是上次断电留下的死文件），**绝对禁止无脑直接删除**！必须按顺序执行：
     1. 对该 `daemon.sock` 发起一次 `200ms` 超时的本地 `UnixStream::connect` 探活；
     2. 若连接**成功**：说明仍有活塔台在线监听，当前进程立即放弃启动并报错退出，**绝不误删活塔台套接字**；
     3. 仅当连接返回 **`ECONNREFUSED`**（内核确认无任何进程监听该套接字）且校验该路径确实是 Socket 类型（`FileType::is_socket()`）时，才执行 `unlink(daemon.sock)` 清理残留；
     4. 在已锁死 `0700` 的运行目录内执行 `bind(daemon.sock)` 并确保套接字文件权限为 `0600`。
   * **Windows 管道防重名抢注**：服务端创建首个管道实例时必须携带 `FILE_FLAG_FIRST_PIPE_INSTANCE`，若管道名已被占用则直接失败退出。
4. **客户端自动拉起与退避重连**：
   * 桌面端或 `dmc` CLI 首次连接失败（`ENOENT` / `ECONNREFUSED` / 管道不存在）时，以独立后台进程（Detached）拉起同包内的 `dmc-daemon`，随后按指数退避重试连接（`20ms → 40ms → 80ms → 160ms ...`，总等待上限 **5 秒**），连上后首帧立刻发 `hello` 握手。
5. **闲时 30 秒自动下班**：当满足「0 活跃客户端连接 + 0 下载/事务任务 + 0 运行中 MC 游戏」且持续安静满 **30 秒** 后，塔台刷盘并优雅退出，零后台常驻负担（2 级确认口令 `confirm_tokens` 持久化在 SQLite 中，塔台重启也不丢）。

### 1.3 「真假 GUI」防冒充双通道与 OS 进程真身路径规范化（守死 INV-04）

**大白话**：任何本地脚本都能往管道里发一句 `"role": "gui"` 谎称自己是桌面窗口！如果塔台信了，恶意脚本就能自己给自己点“同意删除存档”。所以塔台**绝不轻信客户端自报的身份和 `client_pid`**，连安装在同一个文件夹里的 `dmc` 命令行想冒充桌面窗口也会被当场识破：

1. **双通道核验规则（仅对 `hello.role == "gui"` 执行；其他角色 `gui_trusted` 恒为 `false`）**：
   * **通道 A · 父子进程私密管道暗号（桌面端亲手拉起塔台）**：桌面端拉起 `dmc-daemon` 子进程时，生成 32 字节（64 个 hex 字符 / 256 bit）CSPRNG 随机串 `gui_session_secret`，**仅允许通过父子进程继承的私密匿名管道 / 私有文件描述符传递**（Unix 为匿名 `pipe` fd、Windows 为显式句柄白名单继承的匿名管道；子进程启动首步单次读完后立即关闭该管道句柄），**严禁通过命令行参数 `argv` 或子进程环境变量 `env` 传递**（彻底封死同用户其他进程通过 `ps eww`、`/proc/<pid>/environ` 等接口窃取密钥的旁路，守死 INV-04）；握手时执行**常量时间比对（constant-time eq）**，并同时读取 OS `peer_pid` 记入安全审计日志。
   * **通道 B · OS 内核态反查对端真身路径（CLI 先拉起塔台、桌面端后连入或重连时）**：塔台直接调用操作系统内核 API 获取连接对端真实的进程 PID 与磁盘可执行文件路径，两边统一规范化后与期望的桌面主程序路径严格比对：

| 操作系统 | 内核态身份反查 API | 路径规范化与防坑细则（两侧均对 `dmc-daemon` 自身 `current_exe()` 做同等规范化） |
| :--- | :--- | :--- |
| **macOS** | `getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID)` + 校验 `peer_uid == geteuid()` → `proc_pidpath(peer_pid)` | 对双方路径执行 `std::fs::canonicalize()`，彻底消解 macOS 系统软链差异（如 `/var/...` ↔ `/private/var/...`、`/tmp` ↔ `/private/tmp`）。 |
| **Linux** | `getsockopt(fd, SOL_SOCKET, SO_PEERCRED)` 拿 `(pid, uid, gid)` + 强制校验 `uid == geteuid()` → `read_link("/proc/<pid>/exe")` | **剥离热更新后缀**：若桌面二进制刚被更新替换，内核返回的链接目标末尾会带 `" (deleted)"`，须先精确剥离尾部 `" (deleted)"` 后再对路径/父目录做 `canonicalize()` 规范化比对。 |
| **Windows** | `GetNamedPipeClientProcessId(pipe, &pid)` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `QueryFullProcessImageNameW` | 统一规范化路径并剥离扩展长度前缀 `\\?\`（若为 `\\?\UNC\server\share` 则还原为 `\\server\share`），统一反斜杠 `\` 后执行 **Unicode 大小写不敏感比对**。 |

2. **正式打包（Release）vs 开发调试态（Debug）白名单编译期硬隔离**：
   * **正式发布态（`#[cfg(not(debug_assertions))]`）—— 零环境变量后门**：
     * 白名单**唯一锁定**与当前 `dmc-daemon` 同包绑定的桌面 GUI 主程序可执行文件（注意：同目录下的 `dmc` / `dmc.exe` 命令行因文件名不是桌面主程序，同样绝不会通过 GUI 白名单）：
       * **macOS (`.app` Sidecar)**：`<App>.app/Contents/MacOS/DeepMinecraft`（对应同目录 `dmc-daemon`）；
       * **Windows（同安装目录）**：`<InstallDir>\DeepMinecraft.exe`（对应同目录 `dmc-daemon.exe`）；
       * **Linux（同安装目录）**：`<InstallDir>/deep-minecraft`（或打包约定的同目录主程序 `DeepMinecraft`）。
     * **编译期彻底剔除后门**：Release 构建下不读取任何可放宽白名单的环境变量或配置项，杜绝通过篡改环境变量绕过 L3 审批校验。
   * **开发与测试态（仅 `#[cfg(debug_assertions)]` 编译生效）**：
     * 允许同一 Cargo 编译产物目录（如 `target/debug/` 或 `target/<triple>/debug/`）下的桌面端调试二进制通过核验；
     * 允许通过显式测试环境变量 `DMC_DEV_TRUSTED_GUI_BIN=<绝对路径>` 指定自动化测试桩以运行 Wave 2 防冒充与 L3 审批集成测试，命中时强制在 `daemon.log` 输出 `WARN [DEV-ONLY] trusted GUI override active`。
3. **核验失败与唯一受信窗口席位**：
   * 凡自称 `"role": "gui"` 却未通过上述核验者，塔台立即在 `hello_ack` 返回 `ok: false` 与错误码 **`GUI_AUTH_FAILED`**，记录告警日志并当场关闭连接；
   * 同一时刻全局最多只允许 **1 个活跃连接** 持有 `gui_trusted = true`（若旧 GUI 连接已半开断线则平滑移交席位给新通过真身校验的 GUI 连接），杜绝多窗口抢批或幽灵审批。

### 1.4 三程序跨版本握手自愈（新壳撞旧塔台怎么无缝换班？）

客户端与塔台在 `hello` / `hello_ack` 中互报 `app_version` 与 `protocol_version`（格式 `"<major>.<minor>"`，如 `"1.0"`；主版本 `major` 不同代表不兼容，次版本 `minor` 向后兼容）：
* **旧塔台空闲（`busy == false`）**：新桌面端或新 `dmc` CLI 发现 `daemon_version != app_version` 时，自动调用 `kernel.shutdown_for_update` 请旧塔台存盘退场，紧接着自动拉起同目录新版塔台重连，全程零感知无缝切换；
* **旧塔台正忙（`busy == true`，如玩家正在打游戏）**：若 `protocol_version` 主版本相同，允许兼容连入并在界面轻提示“新版后台将在本局游戏退出后自动切换”；若主版本不兼容，握手直接返回 `DAEMON_VERSION_MISMATCH` 提示玩家先正常退出当前游戏再完成切换，**绝不强杀正在运行的 Minecraft 进程**（详见 [ECOSYSTEM.md](./ECOSYSTEM.md) 第 7 节）。

---

## 2. 聊天格式与全套 IPC 控制帧精确契约（NDJSON）

### 2.1 传输编码与帧总览

* **编码格式与超长/违例帧处置**：每条消息是一行 UTF-8 编码的紧凑 JSON，以单个换行符 `\n` 结尾（NDJSON / JSON Lines）。入站读取器使用有界流式限长（`take(4 MiB + 1)`），单行最大长度硬限制为 **`4 MiB`**：
  * 当遇到**无合法 `req_id` 可挂载**的连接级致命协议错误——包括单行超过 `4 MiB`（`FRAME_TOO_LARGE`）、顶层 JSON 语法损坏（`INVALID_PARAMS`）、或在尚未完成 `hello` 握手前抢先发送其他任何帧（`INVALID_PARAMS`）——塔台立即停读后续入站字节，向对端回写一条标准 **`protocol_error`** 帧（带 `200ms` 写超时刷盘）、在 `daemon.log` 记录 `WARN` 并**立即强制关闭连接**。
* **多态标签**：所有帧均以顶层 `"type"` 字段作为判别标签（Rust `dmc-protocol` 使用 `#[serde(tag = "type")]`；注意带点号的帧名 `"security.approval_reply"` 须显式标注 `#[serde(rename = "security.approval_reply")]`）。
* **脱敏纪律**：`gui_session_secret`、`confirm_token`、`approval_nonce` 及各类凭据在 `daemon.log` 与全部脱敏出口中一律替换为统一占位符 **`<REDACTED:...>`**（如 `<REDACTED:SECRET>`、`<REDACTED:TOKEN>`），严禁明文落盘（守住 INV-05）。

| 方向 | `type` 值 | 用途一句话说明 |
| :--- | :--- | :--- |
| **Client → Daemon** | `hello` | 连接建立后的**必发首帧**，完成身份、版本与 GUI 真身核验（未握手前发其他帧回 `protocol_error` 并断连） |
| **Client → Daemon** | `request` | 调用任意注册在内核里的业务指令（如 `mod.install`、`instance.list`） |
| **Client → Daemon** | `subscribe` | 按频道名订阅广播事件（支撑 GUI 按需监听与 `dmc events --topic`） |
| **Client → Daemon** | `unsubscribe` | 退订不再需要的广播事件频道 |
| **Client → Daemon** | `cancel` | 按 `target_req_id` 请求取消本连接正在执行的慢操作（如下载或 AI 生成） |
| **Client → Daemon** | `security.approval_reply` | **仅限唯一受信 GUI** 回传 3 级极危弹窗的用户点击结果（同意/拒绝） |
| **Daemon → Client** | `hello_ack` | 握手回包：告知塔台版本、是否授予 `gui_trusted` 及初始活跃插件/UI 插槽快照 |
| **Daemon → Client** | `response` | 对应 `request` / `subscribe` / `unsubscribe` / `cancel` / `security.approval_reply` 的一求一答结果 |
| **Daemon → Client** | `event` | 服务端主动推送的广播事件（进度、日志、进程状态、AI 流式增量、插件能力变更、3 级审批请求） |
| **Daemon → Client** | `protocol_error` | 连接级致命协议错误通知（超 `4 MiB`、非法 JSON、握手前抢发帧等无可用 `req_id` 场景，发完立即断连） |

```json
// Daemon → Client：连接级致命协议错误示例（无可用 req_id，发完立即关闭连接）
{
  "type": "protocol_error",
  "error": {
    "code": "FRAME_TOO_LARGE",
    "message": "单行 NDJSON 帧超过 4 MiB 安全上限，连接已终止。",
    "retryable": false,
    "hint": "请拆分大参数或改走本地文件路径引用，切勿在 IPC 帧内直接内联大体积内容。",
    "details": { "max_bytes": 4194304 }
  }
}
```

---

### 2.2 握手帧：`hello` 与 `hello_ack`

```json
// Client → Daemon：连上通道后的第一句话
{
  "type": "hello",
  "role": "gui",
  "app_version": "0.1.0",
  "protocol_version": "1.0",
  "gui_session_secret": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
  "client_pid": 48150
}

// Daemon → Client：握手通过回包（顺手捎回当前插件与 UI 插槽初始快照，前端首屏无需多发一轮请求）
{
  "type": "hello_ack",
  "ok": true,
  "daemon_version": "0.1.0",
  "protocol_version": "1.0",
  "daemon_pid": 48192,
  "busy": false,
  "gui_trusted": true,
  "capabilities": {
    "active_plugins": ["ui.theme", "harness.core", "content.modrinth", "download.mirror.bmclapi"],
    "ui_slots": [
      {
        "slot": "topbar.right",
        "widget_id": "harness.drawer_toggle",
        "plugin_id": "harness.core",
        "order": 10
      }
    ]
  },
  "error": null
}
```

| 帧类型 | 字段名 | Rust / JSON 类型 | 必填 | 精确契约说明 |
| :--- | :--- | :--- | :---: | :--- |
| `hello` | `role` | `"gui" \| "cli" \| "external_plugin"` | 是 | 客户端角色声明；仅 `"gui"` 会进入真身校验流程 |
| `hello` | `app_version` | `String` | 是 | 客户端构建版本号（SemVer，如 `"0.1.0"`） |
| `hello` | `protocol_version` | `String` | 是 | IPC 协议版本号（`"<major>.<minor>"`，Phase 1 固定为 `"1.0"`） |
| `hello` | `gui_session_secret` | `Option<String>` | 否 | 父进程桌面端经私密匿名管道注入的一次性随机密钥（64 个 hex 字符 / 256 bit）；CLI 或后连入的 GUI 传 `null` 或省略 |
| `hello` | `client_pid` | `u32` | 是 | 客户端自报进程号（**仅供审计日志对比，安全授信一律以 OS 内核反查 `peer_pid` 为准**） |
| `hello_ack` | `ok` | `bool` | 是 | `true` 握手放行；`false` 握手被拒（发完此帧后塔台立即关闭该连接） |
| `hello_ack` | `daemon_version` | `String` | 是 | 塔台自身构建版本号（即使 `ok=false` 也必返回，供客户端诊断版本冲突） |
| `hello_ack` | `protocol_version` | `String` | 是 | 塔台支持的协议版本号 |
| `hello_ack` | `daemon_pid` | `u32` | 是 | 塔台进程 PID |
| `hello_ack` | `busy` | `bool` | 是 | 塔台当前是否挂有运行中的 MC 游戏或关键事务（决定客户端能否自动热重启换新塔台） |
| `hello_ack` | `gui_trusted` | `bool` | 是 | 是否通过真身核验并获得全局唯一 L3 极危审批权（`cli` / `external_plugin` 恒为 `false`） |
| `hello_ack` | `capabilities` | `Option<KernelCapabilities>` | 条件 | `ok=true` 时必有，结构与 `kernel.capabilities` 事件完全一致（含 `active_plugins` 与 `ui_slots`） |
| `hello_ack` | `error` | `Option<DmcError>` | 条件 | `ok=false` 时必有（典型错误码：`GUI_AUTH_FAILED`、`DAEMON_VERSION_MISMATCH`） |

---

### 2.3 订阅与退订帧：`subscribe` 与 `unsubscribe`

**大白话**：平时跑一句 `dmc instance list` 查完就走，不需要塔台把每秒几十条的游戏日志硬塞给你；只有桌面界面打开日志页、或者跑 `dmc events --topic mc.log_batch` 时，才举手说“我要听这个频道”。

```json
// Client → Daemon：按需订阅事件频道
{
  "type": "subscribe",
  "req_id": "r_sub_01",
  "topics": ["mc.process_state", "mc.log_batch", "task.progress_batch"]
}

// Client → Daemon：退订不再看的频道（例如关掉了日志面板）
{
  "type": "unsubscribe",
  "req_id": "r_unsub_01",
  "topics": ["mc.log_batch"]
}

// Daemon → Client：标准 response 确认当前该连接已生效的完整订阅集合（消除先发启动指令漏收首帧的竞态）
{
  "type": "response",
  "req_id": "r_sub_01",
  "ok": true,
  "result": {
    "topics": ["kernel.capabilities", "mc.log_batch", "mc.process_state", "security.approval_request", "security.approval_resolved", "task.progress_batch"]
  }
}
```

* **匹配语法**：`topics: Vec<String>` 支持精确频道名（如 `"mc.log_batch"`）、领域前缀通配（如 `"mc.*"`）以及全量公开频道通配 `"*"`（供不带 `--topic` 的 `dmc events` 使用）。
* **安全隔离硬规则**：
  1. 唯一 `gui_trusted == true` 的桌面连接在握手成功后，塔台**默认自动为其订阅** `kernel.capabilities`、`security.approval_request` 与 `security.approval_resolved`，且 **`security.approval_*` 禁止被 `unsubscribe` 退订**（防前端误退订导致 3 级审批弹窗失效）；
  2. 任何 `gui_trusted == false` 的连接（包括订阅了 `"*"` 或显式请求 `"security.approval_request"` 的 CLI/脚本），塔台过滤器**一律静默剔除 `security.approval_*` 频道，绝不向非受信连接泄露 `approval_nonce`**。

---

### 2.4 取消在途请求帧：`cancel`

**大白话**：下载整合包手滑点错了，或者 AI 正在长篇大论你想让它停嘴，发一条 `cancel` 点名要停掉哪个 `req_id` 就行。

```json
// Client → Daemon：请求取消本连接正在执行的 r_dl_99
{
  "type": "cancel",
  "req_id": "r_cancel_01",
  "target_req_id": "r_dl_99"
}

// Daemon → Client（第 1 条）：立即确认收到取消指令（幂等：就算 r_dl_99 刚巧在前 1 毫秒跑完了也不报错）
{
  "type": "response",
  "req_id": "r_cancel_01",
  "ok": true,
  "result": {
    "target_req_id": "r_dl_99",
    "triggered": true
  }
}

// Daemon → Client（第 2 条）：原请求 r_dl_99 安全收尾清理后，独立返回终态 CANCELLED 回复
{
  "type": "response",
  "req_id": "r_dl_99",
  "ok": false,
  "error": {
    "code": "CANCELLED",
    "message": "请求已被调用方主动取消，临时半成品已安全清理。",
    "retryable": true,
    "hint": "如需继续可重新发起请求（断点续传文件会自动复用已校验分片）。",
    "details": { "target_req_id": "r_dl_99" }
  }
}
```

* **连接隔离与安全边界**：`cancel` 只能取消**同一个客户端连接**发起的在途请求（防旁路 CLI 恶意中断桌面端操作）；跨端取消 AI 会话请走显式业务指令 `harness.cancel`。
* **一求一答铁律与原子事务保护**：每一个发出的 `request` 无论正常完成还是被 `cancel`，都**严格保证收到且只收到 1 条终态 `response`**；若目标请求已跨入不可中断的 WAL `APPLYING` 原子文件交换临界区（毫秒级），内核会等该原子步安全收尾后再返回结果，绝不强杀制造半残整合包（守住 INV-07）。

---

### 2.5 3 级极危审批专用帧：`security.approval_request` 与 `security.approval_reply`

**大白话**：为什么“点同意删存档”要做成底层专属控制帧，而不是普通的 `dmc call` 指令？因为从协议根上就不让 `dmc call` 和 AI 工具列表摸到这个开关，只有通过真身核验的唯一桌面窗口才能收发这对审批暗号！

```json
// 1. Daemon → 唯一受信 GUI（最高优先级 event）：弹出红框 60s 倒计时确认窗
{
  "type": "event",
  "topic": "security.approval_request",
  "seq": 1042,
  "ts_ms": 1763996540123,
  "dropped_frames": 0,
  "payload": {
    "approval_nonce": "apv_01JXYZ9K8M7N6P5Q4R3S2T1U0V",
    "caller_info": {
      "role": "cli",
      "pid": 48210,
      "exe_path": "/Applications/DeepMinecraft.app/Contents/MacOS/dmc",
      "display_label": "外部 CLI / Agent (pid 48210)"
    },
    "command": "saves.delete",
    "instance_id": "inst_fabric_121",
    "target_paths": [
      "<DataRoot>/instances/inst_fabric_121/saves/我的养老存档"
    ],
    "risk_summary": "即将永久删除正式存档「我的养老存档」（约 342 MB），此操作无法通过实例快照找回。",
    "timeout_sec": 60,
    "expires_at_ms": 1763996600123
  }
}

// 2. 唯一受信 GUI → Daemon（专属控制帧）：回传主人的点击决定
{
  "type": "security.approval_reply",
  "req_id": "r_apv_01",
  "approval_nonce": "apv_01JXYZ9K8M7N6P5Q4R3S2T1U0V",
  "decision": "approve"
}

// 3. Daemon → 唯一受信 GUI（完结/超时撤回通知 event）：驱动界面立即收起弹窗
{
  "type": "event",
  "topic": "security.approval_resolved",
  "seq": 1045,
  "ts_ms": 1763996543800,
  "dropped_frames": 0,
  "payload": {
    "approval_nonce": "apv_01JXYZ9K8M7N6P5Q4R3S2T1U0V",
    "resolution": "approved"
  }
}
```

* **`security.approval_request` 必填载荷字段**：
  * `approval_nonce: String`：CSPRNG 生成的单次有效防重放随机令牌（审批完结、拒绝或超时后立即作废）；
  * `caller_info`：包含塔台从 OS 内核实测拿到的发起方 `role`、`pid`、`exe_path` 及拼好的人话标签 `display_label`（弹窗醒目展示是谁想删档）；
  * `command: String`、`instance_id: Option<String>`、`target_paths: Vec<String>`（实际命中的高危目标路径列表）、`risk_summary: String`（中文风险摘要）、`timeout_sec: u32`（默认 `60`，可由请求 `meta.approval_timeout_sec` 指定，上限 `300` 秒）、`expires_at_ms: i64`。
* **`security.approval_reply` 校验铁律**：
  * `decision` 仅允许枚举值 `"approve"` 或 `"deny"`；
  * 塔台收到后**第一步先验 `conn.gui_trusted == true`**——若非受信连接胆敢发送此帧，无视 `approval_nonce` 直接返回 `GUI_AUTH_FAILED`；第二步原子消费匹配的未过期 `approval_nonce`（过期或不存在则返回 `APPROVAL_TIMEOUT` / `INVALID_PARAMS`）；
  * 无论因用户点击（`"approved"` / `"denied"`）、倒计时归零（`"timeout"`）还是发起方主动取消（`"caller_cancelled"`）结束，塔台均推送一条 `security.approval_resolved` 事件让桌面弹窗即时关闭。

---

## 3. 统一业务指令起名规则与「自写说明书」

所有业务功能统一命名为 **`领域.动作`**（全小写点分；前端展示为「版本」但指令与字段一律保持 `instance`）：

| 领域 | 常见指令举例（Phase 1 核心） |
| :--- | :--- |
| `kernel.*` | 心跳检测 `kernel.ping`、拉取能力与插槽、插件列表与开关、平滑更新退场 `kernel.shutdown_for_update`、导出说明书 `kernel.schema` |
| `auth.*` | 查账号列表、建离线号、发起微软双模式登录、外置登录、设为全局默认账号 |
| `java.*` | 扫描本机 Java、按 MC 版本清单与芯片架构匹配 Java、自动下载安装 Java |
| `mc.*` | 拉取版本清单、装游戏与加载器、启动游戏 `mc.launch`、停机 `mc.stop`、查正在跑的游戏 |
| `instance.*` | 列表/新建/删除实例、建副本 `instance.clone`、算对比 `instance.diff_clone`、合并 `instance.apply_clone`、丢弃副本 |
| `snapshot.*` | 查快照列表、手动打快照、完整性预检并回滚 `snapshot.rollback` |
| `saves.*` | 存档列表、一键备份、还原、删除存档（命中 3 级极危！） |
| `jar.*` | 拆包体检 `jar.inspect`（返回关系图：依赖 / 冲突 / 加载顺序环 / `unknown`） |
| `content.*` | 聚合搜资源 `content.search`（自动走 0ms 中文反查）、看详情、解析精确版本 |
| `mod.*` | 列表、安装、批量启停、批量查更新、移除（原子移入回收区） |
| `log.*` / `crash.*` | 按 `run_id` 读脱敏日志与存活状态 `log.read`、15 条离线规则崩溃诊断与导出脱敏包 `crash.analyze` |
| `workspace.*` | 实例沙盒内读文件、改文件、搜索关键字、列目录 |
| `harness.*` | 会话列表、发消息给 AI、取消生成 `harness.cancel`、回复 2 级确认卡片、从历史某步分叉 `harness.session_fork` |

* **单一真值与确定性序列化（守住 INV-02 / INV-09）**：每个指令在 `dmc-protocol` / `dmc-kernel` 注册时自动用 `schemars` 生成标准 JSON Schema（入参、出参、风险说明），且所有指令注册表与 JSON Schema 属性字典**强制使用 `BTreeMap` 按键名字典序确定性序列化**（严禁使用遍历顺序随机的 `HashMap`），确保桌面端、`dmc schema` 与发给大模型的 `tools` 前缀字节 100% 稳定一致。

---

## 4. 请求/回复信封、标准错误码与 Harness 恢复语义对照

### 4.1 `request` 与 `response`（成功 / 失败）标准信封

```json
// 发出的业务请求
{
  "type": "request",
  "req_id": "r_01JXYZ...",
  "command": "mod.install",
  "params": { "instance_id": "inst_fabric_121", "project_id": "fabric-api" },
  "meta": {
    "caller": "cli",
    "idempotency_key": "sess_01:call_03",   // 写操作防崩溃重跑的唯一幂等键（<session_id>:<call_id>）
    "confirm_token": null,                  // 2 级中危二次确认口令
    "approval_timeout_sec": 60              // 3 级极危等待桌面 GUI 弹窗确认的最长秒数
  }
}

// 成功时的回复（ok = true，携带脱敏后的 result）
{
  "type": "response",
  "req_id": "r_01JXYZ...",
  "ok": true,
  "result": {
    "instance_id": "inst_fabric_121",
    "installed_file": "mods/fabric-api-0.102.0+1.21.1.jar",
    "snapshot_id": "snap_01JXYZ...",
    "mutation_rev": 14
  }
}

// 失败时的回复（ok = false，error 字段统一对应 Rust `dmc_protocol::DmcError` 结构，与 PLUGIN_KERNEL.md 完全同构）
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

> **统一错误对象契约（`dmc_protocol::DmcError`）**：`hello_ack.error`、`response.error`、`protocol_error.error` 以及内核跨包 Trait 返回的错误一律共用同一结构体 `DmcError { code: ErrorCode, message: String, retryable: bool, hint: Option<String>, details: Option<serde_json::Value> }`，出站前强制完成五出口脱敏（`<REDACTED:...>` / `<USER_HOME>`）。

### 4.2 核心错误码全表（`dmc_protocol::ErrorCode`）

| 错误码 | 大白话含义 | 下一步该怎么办？ |
| :--- | :--- | :--- |
| `INVALID_PARAMS` | 传的参数缺项、类型不对、JSON 格式损坏或口令已失效 | 对照 `kernel.schema` 提示修正参数重试 |
| `FRAME_TOO_LARGE` | 单行 NDJSON 超过 `4 MiB` 安全上限 | 拆分请求或改走文件路径引用，勿内联超大文本 |
| `COMMAND_NOT_FOUND` / `PLUGIN_INACTIVE` | 没这个指令，或者对应插件被关了/在等前置 | 查 `kernel.schema` 或先引导开启对应插件 |
| `CANCELLED` | 请求被调用方发送 `cancel` 或点击「取消生成」主动中止 | 临时文件已清理；按需重新发起请求 |
| `INTERRUPTED` | 上次执行途中进程崩溃/断电，落盘终态未知（防盲目重跑） | **严禁直接重发写操作**，先调只读指令查清当前实际状态 |
| `NETWORK_ERROR` | 网络连接失败、超时、DNS 异常或上游服务不可用 | 检查网络与代理配置，或稍后重试（`retryable: true`） |
| `HASH_MISMATCH` | 下载或读取的文件 SHA1/SHA256 指纹与官方元数据不匹配 | 已自动丢弃坏文件并尝试备用源；若全源失败请清缓存或排查网络劫持 |
| `DISK_FULL` | 目标分区剩余空间不足（无法完成下载、建副本或 WAL 暂存） | 清理磁盘/回收区，或在设置页将 `DataRoot` 迁移到大容量分区 |
| `AUTH_FAILED` | 登录授权、令牌刷新或正版游戏所有权校验失败 | 按提示重新发起微软/外置登录，或检查是否已创建 Xbox 档案与购买游戏 |
| `CREDENTIALS_INSECURE_PERMISSIONS` | 本地凭据文件（`credentials.key` / `credentials.enc`）权限过宽、属主异常或为软链 | 拒绝加载凭据防泄密；按提示收紧文件权限（如 Unix `chmod 600`） |
| `PROCESS_NOT_FOUND` | 指定的 `run_id` 游戏进程不存在或已退出 | 调运行状态查询或 `log.read` 核实游戏最新终态 |
| `INVALID_JAR_META` | Mod `.jar` 压缩包损坏或内部加载器元数据语法非法无法解析 | 重新下载该 Mod 文件或将其移出 `mods/` 目录 |
| `INSTANCE_BUSY` | 玩家正在玩这个正式实例 | 改走 `instance.clone` 副本测试，或等游戏关闭 |
| `INSTANCE_RECOVERING` | 上次写入中途断电，塔台正在按 WAL 自动回退恢复旧实例 | 等几秒恢复完解锁后再操作 |
| `RECOVERY_FAILED` | WAL 崩溃恢复时发现事务计划、快照或回收区物理损坏，无法无损回退 | 实例已锁定保护态防二次破坏，提示玩家人工核查或从备份还原 |
| `CLONE_BASE_CONFLICT` | AI 修副本期间，正式实例被别人改过了 | 把冲突文件列给玩家，选覆盖还是重诊 |
| `ROLLBACK_MISSING_FILES` | 回滚预检发现：有绝版本地 Mod 已被回收区淘汰 | 尚未动任何文件，先告知玩家选放弃还是跳过缺项恢复其余文件 |
| `SANDBOX_VIOLATION` | 实例内命令（如 `workspace.*`）试图越出实例根目录或命中悬空/越界软链 | **硬性拦截（绝不走审批放行）**，仅限在当前实例允许目录内操作 |
| `CONFIRMATION_REQUIRED` | 命中 **2 级中危**，需要二次确认 | 把风险说明拿给主人确认，再带上 `confirm_token` 重发 |
| `GUI_NOT_CONNECTED` | 命中 **3 级极危**，但唯一受信桌面窗口没开，没人能点弹窗 | 提醒主人先打开 DeepMinecraft 桌面窗口再试 |
| `GUI_AUTH_FAILED` | 未通过系统进程真身核验或非受信连接尝试发审批帧 | 拒绝伪造审批并断开违规连接 |
| `DAEMON_VERSION_MISMATCH` | 新版客户端撞上正挂着游戏的旧不兼容主版本塔台 | 提示玩家正常退出当前游戏后自动切换新版塔台 |
| `APPROVAL_TIMEOUT` | 3 级弹窗等满 60 秒（或自定义超时）没人点，已自动撤回 | 通知超时，按需重发或调大 `--timeout` |
| `APPROVAL_DENIED` | 主人在 2 级卡片或 3 级红框弹窗点了「拒绝」 | 立即停手，尊重主人决定 |
| `PAUSED_NO_MIRROR` | 玩家把全部下载源插件都关了（0 活跃源） | 提示重开任一下载源后一键断点续传 |
| `DEP_CONFLICT` | Mod 之间版本打架或 `Ordering` 加载顺序成环 | 按关系图调整 Mod 版本或移除冲突项 |
| `CF_DISTRIBUTION_BLOCKED` | CurseForge 独家 Mod 禁止第三方直链下载（Phase 2） | 走浏览器半自动打开 + 监听系统下载目录自动收编 |

### 4.3 取消、审批与 Harness 崩溃恢复语义对照（对齐 `HARNESS_SPEC.md` · 守住 INV-09 / INV-10）

内置 AI 大脑（`dmc-harness`）在调用内核指令时必须严格满足大模型 API「每一个 `tool_call_id` 必须 1:1 闭合对应一条 `tool_result`」的铁律，同时严禁在会话中途删改已冻结的 `tools` 列表或崩溃后盲目重跑写操作。IPC `DmcError.code` / `command_executions` 账本与会话日记 `.dmc/sessions/*.jsonl` 中 `tool_result.status` 的精确映射如下：

| 场景分类 | IPC `DmcError.code` / 账本状态 | `tool_result.status` | `synthetic` | Harness 标准处置动作 |
| :--- | :--- | :--- | :---: | :--- |
| **正常成功 / 崩溃后查账已成功** | `ok: true`（或 `command_executions == 'SUCCEEDED'`） | `OK` | `false` | 直接写入（或从幂等账本取 `result_json`、`snapshot_id`、`after_mutation_rev` 补齐）已脱敏结果，绝不重跑 |
| **常规业务失败（含账本已记失败）** | `PLUGIN_INACTIVE` / `INSTANCE_BUSY` 等（或账本 `'FAILED' \| 'ROLLED_BACK'`） | `ERROR` | `false` | 保持会话 `tools` 数组冻结不变（保 INV-09 缓存），回填已脱敏 `error_json` 与 `hint` 供模型纠偏 |
| **崩溃重启且账本处于未决态** | `command_executions == 'RUNNING'` 或无记录 → **`INTERRUPTED`** | `INTERRUPTED` | `true` | **严禁静默重跑写操作（INV-10）**；补写合成结果提示模型先调只读工具核实状态 |
| **玩家点拒绝审批（L2/L3）** | `APPROVAL_DENIED` | `APPROVAL_DENIED` | `true` | 先记 `feedback_resolved("denied")`，再补写拒绝结果，同批未跑后续项标 `CANCELLED` |
| **L3 红框弹窗倒计时超时** | `APPROVAL_TIMEOUT` | `APPROVAL_TIMEOUT` | `true` | 先记 `feedback_resolved("timeout")`，再补写超时结果，同批未跑后续项标 `CANCELLED` |
| **主动取消（点取消生成 / `cancel` 帧）** | `CANCELLED` | `CANCELLED` | `true` | 中断在途可取消任务，为本轮所有未闭合 `tool_call_id` 补写 `CANCELLED` 保证可续聊 |

---

## 5. 2 级与 3 级安全确认怎么走完一圈？

每次准备写数据前，L0 地基里的 `SecurityGateway` 会按 **「命令 + `risk_extractor` 提取的实际目标路径」** 动态判级（严禁只看命令名静态布尔判断）：

* **实例内沙盒硬边界（零审批直接拒止）**：凡作用域限定在实例/副本内部的命令（如 `workspace.*`），若目标路径试图越出该实例根目录或命中越界/悬空软链，一律由 L0 `resolve_in_sandbox` 直接硬拒返回 **`SANDBOX_VIOLATION`**，绝不降级为弹窗审批放行。
* **2 级中危（例如修改 `instance.toml` 里的 `[hooks]` 启动钩子）**：
  * 走**内置 AI**：暂停当次工具执行，在聊天流弹出确认卡片，玩家点同意后放行；
  * 走 **`dmc` 命令行**：塔台按 `BTreeMap` 规范化参数算出 `params_sha256`，把 5 分钟有效的一次性口令写入 SQLite `confirm_tokens` 表，立刻返回 `CONFIRMATION_REQUIRED`（CLI 退出码 `3`）。外部 AI 请示主人同意后，带 `--confirm-token <T>` 重发完全一致的命令，内核原子校验并销毁该口令（`DELETE ... RETURNING` 防重放）后放行。
* **3 级极危（删除/覆写正式 `saves/` 存档、删除正式实例，以及明确设计为操作实例外宿主机路径的专用系统命令如切换 `DataRoot` / 导入外部目录）**：
  * **无论谁发起的，都必须找唯一 `gui_trusted == true` 的桌面窗口弹窗审批**；桌面端未连接直接返回 `GUI_NOT_CONNECTED`（CLI 退出码 `4`）；
  * 塔台生成单次 `approval_nonce`，通过最高优通道向桌面端推 `security.approval_request`（展示发起进程真身、目标路径与 **60 秒倒计时**）；
  * 桌面端通过专属控制帧 `security.approval_reply` 回传决定与 `approval_nonce`：点同意即执行，点拒绝或满 60 秒无人操作则自动发 `security.approval_resolved` 收起弹窗，并向发起方返回 `APPROVAL_DENIED` 或 `APPROVAL_TIMEOUT`（CLI 退出码 `4`）。

---

## 6. 单连接多路复用、分级背压与防卡顿广播规格

### 6.1 为什么单个卡死终端绝不能拖垮整个塔台？（读写拆分 + 零阻塞广播）

**大白话**：假设玩家开了一个终端窗口跑 `dmc events` 看日志，不小心用鼠标框选了终端文字（Windows 控制台会瞬间冻结进程读取），此时游戏正好每秒狂吐几千行报错——如果塔台傻傻排队等这个卡死的终端收消息，整个桌面界面和所有后台任务都会被连坐卡死！为此我们定死 **单连接独立多路复用与非阻塞背压架构**：

1. **单连接全双工多路复用**：同一个本地连接支持同时并发多个在途 `request`（靠 `req_id` 独立匹配 `response`，快查询不必排在慢下载后面），同时交织接收已订阅的 `event` 广播帧。
2. **独立读写协程拆分**：每个客户端连接经 `tokio::io::split` 拆分为两个独立任务：
   * **Reader Task**：流式读取 NDJSON 入站帧，维护本连接在途请求的 `CancellationToken` 表；连接断开时自动清理本连接订阅与非脱管挂起请求。
   * **Writer Task**：独占该连接的 Socket 写半部，按优先级轮询消费本连接私有的**双级有界出站队列（bounded `mpsc`）**并写出。
3. **全局 `EventBus` 零阻塞铁律**：内核全局 `EventBus` 与命令路由向任何客户端投递帧时，**只允许调用非阻塞 `try_send`（或有界槽位原地合并）**，**绝对禁止（`MUST NOT`）** 在全局广播循环或锁内直接 `.await` 任何客户端连接的 Socket 写入！

### 6.2 双级有界队列与分级背压策略（可丢预览帧 vs 不可静默丢弃帧）

Writer Task 严格优先排空高优控制队列（其中 `security.approval_*` 拥有最高插队权），高优队列为空（或每连续写出 32 帧高优消息穿插 1 次）时写出低优预览队列：

| 队列层级 | 覆盖的帧 / 事件频道 | 有界容量建议 | 慢客户端满队列时的背压处置策略 |
| :--- | :--- | :--- | :--- |
| **Tier 1 · 不可静默丢弃帧**<br>（Critical Control & State） | `hello_ack`、`response`、`protocol_error`、`security.approval_request`、`security.approval_resolved`、`mc.process_state`、`harness.stream_delta`、`kernel.capabilities` | `512` 帧<br>（或 `16 MiB`） | **严禁静默丢包！** 若偷丢 `response` 会让调用方永久死等，偷丢 `mc.process_state` 会让界面状态错乱。一旦某连接因僵死不读导致高优队列满溢触顶，塔台**立即主动断开该异常僵死连接**并在 `daemon.log` 记录 `WARN`（含 `pid`、`role`），让正常客户端重连拉快照自愈，绝不连坐其他健康连接。 |
| **Tier 2 · 可合并/可丢预览帧**<br>（Coalescing Preview） | `task.progress_batch`（100ms 进度汇总）<br>`mc.log_batch`（50ms 日志批次预览） | `16`–`32` 槽位 | **安全合并/丢旧保新 + 下一帧透明汇报 `dropped_frames`**：<br>• `task.progress_batch` 满队列时直接用最新进度快照**原地覆盖**未发出的旧预览帧，累加 `dropped_frames += 1`；<br>• `mc.log_batch` 满队列时丢弃旧预览批次并累加 `dropped_frames += 1`（及 `dropped_lines`），**后端全量脱敏日志仍 100% 独立落盘至 `<Instance>/.dmc/game_logs/<run_id>.log` 不丢一字节**；<br>• 待慢连接恢复消费、下一帧成功发出时，在 `EventFrame.dropped_frames` 中如实填报期间跳过的帧数并归零重计（正常不卡时恒为 `0`）。 |

### 6.3 广播事件频道清单与 `EventFrame` 精确信封（守住 INV-12）

```json
// EventFrame 统一信封示例（以高速刷屏后恢复推送的 mc.log_batch 为例）
{
  "type": "event",
  "topic": "mc.log_batch",
  "seq": 2089,
  "ts_ms": 1763996540250,
  "dropped_frames": 2,
  "payload": {
    "run_id": "run_8a3f",
    "batch_seq": 42,
    "dropped_lines": 380,
    "lines": [
      "[23:02:20] [Render thread/INFO]: Created: 1024x512x4 minecraft:textures/atlas/blocks.png-atlas"
    ]
  }
}
```

| 频道名 (`topic`) | 背压分级 | 聚合节流与触发规则 | `payload` 关键内容 |
| :--- | :---: | :--- | :--- |
| `task.progress_batch` | Tier 2（可合并） | 每 **100ms** 聚合推送一次最新进度快照（绝不按单个网络 chunk 刷屏） | 各活跃任务的 `task_id`、已完成字节、总字节、实时网速、已完成文件数、状态（含 `PAUSED_NO_MIRROR`） |
| `mc.log_batch` | Tier 2（可丢预览） | 全量日志 100% 写盘；每 **50ms** 批打包推送（单批最多 200 行，前端配 5,000 行环形虚拟滚动） | `run_id`、`batch_seq`、`dropped_lines`（暴雪刷屏或慢连接跳过的预览行数）、已脱敏日志行数组 `lines` |
| `mc.process_state` | Tier 1（不可丢） | 进程生命周期每次跳变立刻推送 | `run_id`、`instance_id`、状态（`starting` / `running` / `exited` / `crashed`）、`exit_code` |
| `harness.stream_delta` | Tier 1（不可丢） | AI 会话流式增量实时推送 | `session_id`、`turn_id`、思考链增量、正文增量、工具调用起止状态、Diff/确认卡片与 `turn_snapshot_ref` |
| `kernel.capabilities` | Tier 1（不可丢） | 插件启用/禁用/级联挂起状态一变立刻广播 | 最新 `active_plugins` 名单与前端 `ui_slots` 插槽描述符列表 |
| `security.approval_request` | Tier 1（最高优） | 命中 3 级极危立刻仅推给唯一受信 GUI | `approval_nonce`、`caller_info`、`command`、`target_paths`、`risk_summary`、`timeout_sec` |
| `security.approval_resolved` | Tier 1（最高优） | 3 级审批点击完结、超时或取消时立刻推给唯一受信 GUI | `approval_nonce`、`resolution`（`"approved" \| "denied" \| "timeout" \| "caller_cancelled"`） |

---

## 7. `dmc` 命令行怎么用？（给外部 AI 与脚本的纯接口）

原则：**标准输出（`stdout`）永远只吐干净合法的 JSON / NDJSON**，方便外部 Agent、管道脚本与 `jq` 直接解析；人类排查提示或进度说明只走标准错误输出（`stderr`）。当用户在终端按下 `Ctrl+C` 中断在途 `dmc call` 时，CLI 会先向塔台发送一条 `cancel` 帧优雅取消对应请求再退出。

### 通用万能指令（以后加了任何新插件，命令行零改动直接能用）
```bash
dmc schema [--command <id>]                              # 导出全部或单个指令的确定性 JSON Schema 说明书
dmc call <command_id> --json '<json>'                    # 调用任意内核指令（内部走 hello + request）
dmc call <command_id> --json '<json>' --confirm-token T  # 带 2 级二次确认口令重发
dmc call <command_id> --json '<json>' --timeout 120      # 自定义 3 级等待桌面 GUI 弹窗确认的秒数
dmc events [--topic <t1,t2>]                             # 持续输出 NDJSON 事件流（内部走 hello + subscribe）
dmc daemon status | stop                                 # 查看塔台状态或请求空闲优雅关闭
```

### 常用顺手短命令（内部直接转发到同名 `instance.*` / `mc.*` / `jar.*` / `log.*` 指令）
```bash
dmc instance list | create | clone | diff | apply | discard
dmc launch <instance_id> [--force]
dmc stop <run_id>
dmc inspect <instance_id>                                # 输出 Mod 关系图体检 JSON
dmc log <run_id> [--tail 200]                            # 查看已脱敏日志与游戏进程存活状态
```

### 退出码一目了然（Wave 2 硬性验收门禁）
* `0`：执行成功；
* `1`：运行或业务出错（解析 `stdout` JSON 里的 `error.code` 与 `error.hint`）；
* `2`：参数格式错误（未通过 Schema 校验，对应 `INVALID_PARAMS`）；
* `3`：命中 **2 级中危**（`CONFIRMATION_REQUIRED`），请外部 AI 向主人二次确认后携带 `--confirm-token` 重发；
* `4`：命中 **3 级极危**，但桌面端未打开（`GUI_NOT_CONNECTED`）/ 被主人点拒绝（`APPROVAL_DENIED`）/ 等满超时未点（`APPROVAL_TIMEOUT`）。

---

## 8. AI 工具与聊天日记白名单（守死 5 出口脱敏 INV-05）

* 内置 AI 拿到的工具说明书直接从内核 `CommandMeta` 注册表按 `BTreeMap` 确定性导出，三端零重复维护；
* 写进会话日记 `.dmc/sessions/*.jsonl`、返回给调用方的 `response` / `event` 以及导出错误报告的内容，出站前一律经过 L0 全局脱敏网关清洗（凭据/令牌替换为 `<REDACTED:...>`，导出报告路径额外匿名化为 `<USER_HOME>`）；
* 会话日记严格执行字段白名单（仅记录脱敏后的对话、思考链、工具名/参数/结果摘要、Token 用量与 `turn_snapshot_ref`），**绝不把原始启动命令行里的 `--accessToken`、`gui_session_secret` 或未脱敏环境变量写进日记或日志**。
