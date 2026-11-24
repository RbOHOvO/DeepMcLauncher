---
doc_id: storage-schema
title: 文件目录树、SQLite 表结构与防断电事务规格
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-kernel, dmc-plugins-infra, dmc-plugins-mc, dmc-harness]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 文件怎么存、数据库表结构与防断电事务（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[三端统一通信协议](./PROTOCOL.md) · 下一篇：[内置 AI 大脑](./HARNESS_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **两套目录不爆 C 盘 + 同盘强校验**：小配置/数据库/加密箱跟系统走；大游戏、副本和回收区放进玩家自选的大容量硬盘同一分区（启动强制校验同文件系统防 `EXDEV`）。
> * **断网 100% 撤回 + 单调版本号防误撤**：本地回收区优先死保绝版本地 Mod；`instances.mutation_rev` 单调递增权威判定最新一轮「↩ 撤回」是否有效（INV-08）；合并与回滚靠 `tx_plan.json` 实现断电幂等自愈（INV-07）。
> * **零弹窗凭据箱 + 铁桶路径沙盒**：Windows DPAPI / Unix `0600` 强校验主密钥 + `HKDF-SHA256` + `XChaCha20-Poly1305` 全程免系统弹窗；`FsPaths::resolve_in_sandbox` 堵死 `..`、软链接与 `Saves/` 大小写绕过（INV-04/05）；`trigram` 分词 + 短词兜底实现真 0ms 中文搜 Mod。

---

## 1. 两套文件夹分工：小配置跟系统走，大游戏自己选盘

为了防止 Minecraft 动辄几十 GB 的整合包把 Windows 的 C 盘撑爆，同时让桌面端和命令行总能稳稳找到单内核塔台，我们把文件拆到两个地方：

### 1.1 系统标准目录（`AppDir`，放轻量核心文件，固定位置）
* macOS：`~/Library/Application Support/DeepMinecraft/`
* Windows：`%APPDATA%\DeepMinecraft\`
* Linux：`${XDG_DATA_HOME:-~/.local/share}/deep-minecraft/`（Socket 优先放 `$XDG_RUNTIME_DIR/deep-minecraft/`）

```text
<AppDir>/
├── config.toml                # 全局设置（记录大硬盘数据根目录位置、主题、代理、AI 熔断上限等）
├── plugins.toml               # 玩家手动开关过的插件配置（与设置页同步）
├── app.db                     # SQLite 主数据库（记实例索引、账号信息、中文词典、确认口令、事务账本等）
├── credentials.enc            # 本地加密凭据载荷（HKDF-SHA256 + XChaCha20-Poly1305 密文信封）
├── credentials.key            # [仅 macOS/Linux] 32 字节随机主密钥（强制 0600 权限，放宽即拒载）
├── credentials.key.dpapi      # [仅 Windows] DPAPI + 显式私有 DACL 绑定当前登录用户的主密钥（零弹窗）
├── global_sessions/           # 全局主会话（不绑定单一实例的跨包整理/引导对话）JSONL 日记（已脱敏）
│   └── <session_id>.jsonl
├── tool_catalogs/             # 按内容寻址持久化的冻结工具集字节（保障跨重启/升级 Resume 100% 命中前缀缓存）
│   └── <tools_sha256>.json
├── run/
│   ├── daemon.sock            # 塔台本地通信管道（Windows 用 Named Pipe）
│   └── daemon.lock            # 单实例锁文件（保证全局只活 1 个塔台）
└── logs/
    └── daemon.log             # 塔台自身运行日志（滚动保存，已打码）
```

### 1.2 玩家自选大硬盘目录（`DataRoot`，比如 `D:\DeepMinecraftData\`）
首次打开软件时就能自由挑选大容量硬盘；并且 `instances/`、`clones/`、`trash/` 都在同一个分区下，这样移动文件进回收区、建测试副本都能瞬时完成：

```text
<DataRoot>/
├── pool/                      # 全局共享只读公共池（所有实例共用一份，绝不重复下载占空间）
│   ├── assets/                # MC 原版贴图、音效等素材
│   ├── libraries/             # 游戏和各加载器所需的运行依赖库
│   ├── runtimes/              # 按版本自动装好的各版本 Java（如 Java 25 / Java 21 / Java 8）
│   └── tools/
│       └── authlib-injector.jar
├── instances/                 # 你的所有正式游戏实例（前端中文展示为「版本」，后端统一叫 instance）
│   └── <instance_id>/         # 详见第 2 节
├── clones/                    # AI 排错用的临时隔离测试副本（用完即焚）
│   └── <clone_id>/            # 详见第 4 节
├── trash/                     # 本地回收区（被换掉或删掉的旧文件暂存处，断网也能完整找回）
│   └── blobs/
│       └── <sha256>_<ulid>.bin # 完整 64 位小写 SHA-256 + "_" + 26 位 ULID + ".bin"
└── cache/
    ├── artifacts/             # 超 8–12 KB 工具大输出外置只读文件（<session_id>/<call_id>.txt，已脱敏）
    ├── downloads/             # 断点续传的临时半成品 (.part)
    ├── manifests/             # 官方与加载器版本清单缓存
    └── zh_index/              # 开源中文 Mod 译名表缓存与自带兜底快照
```

### 1.3 `DataRoot` 同文件系统强制核验（防跨盘 `EXDEV` 铁律）
* **大白话原因**：为什么把旧 Mod 移进回收区、建 1 GB 整合包硬链接副本能做到“0 毫秒且不占双倍空间”？因为同分区下的 `rename` 和 `hard_link` 只是改一下目录户口本，根本不用搬运文件字节！但如果高级玩家用软链接或磁盘挂载点把 `clones/` 或 `trash/` 指到了另一块硬盘（比如 `instances/` 在 D 盘，`trash/` 被软链到 E 盘），操作系统就会当场抛出 `EXDEV (Cross-device link)` 跨设备错误导致事务失败。
* **精确核验契约（`FsPaths::verify_same_filesystem`）**：
  在首次引导设置 `DataRoot`、设置页切换 `DataRoot` 以及每次塔台启动初始化 `FsPaths` 时，先确保 `<DataRoot>/instances`、`<DataRoot>/clones`、`<DataRoot>/trash/blobs` 目录已创建，随后立即执行同卷核验：
  1. **macOS / Linux**：读取三个目录 `std::fs::metadata`（跟随挂载点后）的设备号 `MetadataExt::dev()`（`st_dev`），断言 `dev(instances) == dev(clones) == dev(trash/blobs)`；
  2. **Windows**：对三个目录句柄调用 `GetFileInformationByHandle` 比对卷序列号 `dwVolumeSerialNumber` 一致，并在启动/切换时用 0 字节临时探针文件 `<DataRoot>/clones/.fs_probe_<pid>` 实测一次向 `trash/blobs/` 的 `hard_link` 与原子 `rename` 后立即清理（同时拦截 FAT32/exFAT 等不支持硬链接的 U 盘格式并提示更换 NTFS 分区）；
  3. 核验未通过时立即拦截并返回明确错误，绝不让运行期 WAL 事务撞上跨盘 `EXDEV`。

### 1.4 外置大产物与会话冻结目录 GC（垃圾回收）规则
* **`<DataRoot>/cache/artifacts/`（大输出外置缓存，守住 INV-09）**：
  * 所有外置文件在写入前已完成 L0 脱敏并设为只读；
  * 默认保留 **7 天** 且总体积上限 **512 MB**：塔台启动后及每日空闲巡检时按文件 `mtime ASC` 淘汰超期或超额旧产物（**强制豁免当前打开活跃会话及最近 24 小时内生成的产物**）；若用户在极老历史会话中点开已淘汰的外置引用，友好提示“历史大输出临时缓存已过期清理，可重新执行对应检查”。
* **`<AppDir>/tool_catalogs/<tools_sha256>.json`（冻结工具目录字节库）**：
  * 每个文件仅数十 KB（内容寻址去重，百次版本迭代也不足数 MB）；平时永久保留以保证任何历史会话（`<AppDir>/global_sessions/*.jsonl` 与 `<DataRoot>/instances/*/.dmc/sessions/*.jsonl`）在重启、升级或热关插件后 Resume / Fork 都能 100% 字节级还原原始第 1 层 `tools` 数组；仅在离线清理确认全量会话 `session_meta` 零引用且非当前版本默认快照时才允许回收。

---

## 2. 单个正式实例里有什么？（含双源同步与 `mutation_rev` 契约）

> **💡 命名边界提醒**：前端中文界面统一向玩家展示为符合国内习惯的「**版本**」，但在磁盘目录名、TOML 配置、SQLite 表字段与 IPC 指令中，统一保持精准的 **`instance`（实例）** 语义，避免跟「MC 游戏版本号（`mc_version`）」混淆。

### 2.1 实例目录结构

```text
<DataRoot>/instances/<instance_id>/
├── instance.toml              # 这个实例的全部配置（持久化唯一真值说明书）
├── .dmc/
│   ├── PROJECT.md             # 你和 AI 共用的整合包备忘录（玩法风格、电脑限制、注意事项）
│   ├── snapshots/
│   │   └── <snapshot_id>/
│   │       ├── manifest.json  # 几 KB 的 Mod 清单与文件指纹
│   │       └── configs.tar.zst# 配置文件压缩备份（config/defaultconfigs/kubejs/instance.toml）
│   ├── tx_stage/              # WAL 事务临时暂存区（平时为空，仅合并/回滚期间存在）
│   │   └── <tx_id>/
│   │       ├── tx_plan.json   # 逐文件 Add/Replace/Delete 操作与回收区映射清单
│   │       └── files/         # 已验完哈希待移入正式实例的新文件
│   ├── sessions/
│   │   └── <session_id>.jsonl # 这个实例专属的 AI 聊天日记（已打码）
│   └── game_logs/
│       └── <run_id>.log       # 每次启动游戏独立留存的全量脱敏日志
├── mods/                      # 模组文件夹（禁用的 Mod 后缀改为 .jar.disabled）
├── config/
├── defaultconfigs/
├── kubejs/
├── resourcepacks/
├── shaderpacks/
├── datapacks/
├── screenshots/
├── saves/                     # 命根子：你的游戏存档（3 级最高保护，绝不进测试副本）
└── logs/ & crash-reports/     # 游戏运行期产生的日志（对比副本时自动忽略）
```

### 2.2 `instance.toml` 配置示例

```toml
schema_version = 1
id = "inst_01JXYZ..."
name = "机械动力轻养老"
group = "日常游玩"
starred = true
icon = "builtin:gear"
created_at = "2026-11-24T10:00:00Z"

[game]
mc_version = "1.21.1"
loader = "fabric"              # "vanilla" | "fabric" | "neoforge" | "forge" | "quilt"
loader_version = "0.16.10"

[runtime]
java_mode = "auto"             # "auto" (自动按版本与芯片选 Java) | "custom"
java_path = ""                 # 选 custom 时填自定义路径
memory_mode = "auto"           # "auto" (自动算最合理内存) | "fixed"
max_memory_mb = 4096
extra_jvm_args = []
window_width = 1280
window_height = 720
fullscreen = false
window_title = ""
quick_play_server = ""         # 填了服务器地址，启动游戏直接进服！
launcher_behavior = "minimize" # "keep"(保持) | "minimize"(最小化) | "hide"(隐藏)

[account]
override_account_id = ""       # 留空用首页默认号；填了账号 ID 则此实例永远自动用该专属账号

[hooks]                        # 修改此处命中 2 级中危（必须二次确认）
pre_launch = ""
post_exit = ""

[stats]
play_time_sec = 3600
last_played_at = "2026-11-24T18:00:00Z"
```

### 2.3 `instance.toml ↔ SQLite instances` 双源同步与 `mutation_rev` 版本号契约（守住 INV-08）

* **大白话解释**：
  1. **为什么既有 `instance.toml` 又有 SQLite `instances` 表？** 如果你有 50 个整合包，每次打开启动器都去硬盘挨个打开 50 个文件夹读 TOML 会拖慢首屏；但只存数据库的话，万一数据库坏了或你想直接把文件夹拷给朋友，配置就没了。所以**磁盘上的 `instance.toml` 是唯一持久化真值（Source of Truth）**，而 SQLite 的 `instances` 表只是方便首页 0 毫秒展示、分组和排序的“高速花名册”。
  2. **为什么要加 `mutation_rev`（单调递增修改计步器）？** 红线 **INV-08** 规定：AI 聊天流里的「↩ 撤回本次修改」按钮，只有在“这轮之后实例没被任何人动过”时才能点。如果靠对比修改时间，一旦电脑校准过系统时钟、或同一秒内执行了两次命令就会判错！给每个正式实例装一个**只增不减的整数计步器 `mutation_rev`**（从 `0` 起步），任何成功改动都让它 `+1`，AI 记下干完活那一刻的数字 `after_rev`——以后只要看 `after_rev == mutation_rev` 是否相等，就能 100% 零误差锁死撤回按钮！

* **精确同步与递增契约（`InstanceDirectoryService` 统一收口）**：
  1. **递增触发范围（什么操作会让 `mutation_rev + 1`）**：
     凡是对**正式实例**内容产生实际状态变更并落盘成功的操作——无论来自桌面 GUI、外部 `dmc` CLI 还是内置 AI——均**必须**在同一个数据库写事务中将 `instances.mutation_rev = mutation_rev + 1`：
     * 安装、删除、替换、启用/禁用 Mod（`mod.*`）；
     * 修改实例设置或启动钩子（改写 `instance.toml`）；
     * 通过 `workspace.*` 在正式实例内写入/修改/删除文件；
     * 合并测试副本（`instance.apply_clone`）；
     * 回滚历史快照（`snapshot.rollback`）及崩溃恢复自动回退（Crash Recovery）。
     > **关键铁律**：即便执行了 `snapshot.rollback` 把 `instance.toml` 和 Mod 还原回了三天前的旧状态，SQLite 中的 `mutation_rev` **依然是 `+1` 递增（绝不倒退回三天前的旧数字）**！因为“回滚”本身就是一次新的正式实例写入，递增后能让回滚前残留的其他旧聊天撤回卡片全部自动失效置灰。
     > *注：纯只读操作、创建/修改隔离副本 `clones/<clone_id>`、或正常启动/退出游戏仅累加 `play_time_sec` 与 `last_played_at`，**不递增** `mutation_rev`。*
  2. **双源同步四条路径（闭合单文件崩溃窗口 + 目录树轻量指纹巡检）**：
     * **常规正式实例写操作（防崩溃漏增窗口契约）**：
       如果先改磁盘文件再调 SQLite `mutation_rev + 1`，万一中间断电会导致“文件已变但版本号没变”，旧撤回按钮误亮！因此所有常规正式实例写操作（持有写锁能力令牌 `&InstanceWriteGuard`）严格分两步紧耦合执行：
       1. **写前预登记递增**：在触碰正式实例磁盘文件**之前**，先在 SQLite 执行 `BEGIN IMMEDIATE; UPDATE instances SET mutation_rev = mutation_rev + 1 WHERE id = ?1 RETURNING mutation_rev;`（若带 `idempotency_key` 同步插入 `command_executions(status = 'RUNNING', ...)` 后提交）——哪怕下一毫秒断电，`mutation_rev` 也早已翻篇，旧撤回卡片 100% 立即失效！
       2. **原子落盘与收尾指纹归档**：通过跨平台防断电原子替换（详见第 4.3 节 `fs_atomic`：临时文件 `sync_all` + 原子替换 + 父目录 `fsync`）落盘文件变更 → 重算轻量受管目录树指纹 `content_fingerprint` → 在同一 SQLite 事务中更新 `instances` 元数据列与 `content_fingerprint`（并将 `command_executions` 更新为 `'SUCCEEDED'` 且记录 `after_mutation_rev`）。
     * **WAL 事务收尾（`apply_clone` / `snapshot.rollback`）**：文件替换与涉及变动的父目录 `fsync` 全部完成后，重新解析磁盘上最新的 `instance.toml` 并重算 `content_fingerprint`，与 `UPDATE instance_transactions SET state = 'DONE'`（及 `command_executions.after_mutation_rev`）放在**同一个 SQLite 事务**内刷新 `instances` 表并令 `mutation_rev = mutation_rev + 1`。
     * **WAL 崩溃恢复回退**：回退文件（含可能还原的旧 `instance.toml`）及父目录 `fsync` 完毕后，重新读取磁盘上的 `instance.toml` 与最新 `content_fingerprint` 刷新 `instances` 表，并令 `mutation_rev = mutation_rev + 1`。
     * **塔台启动全量对账与自愈扫描（Startup Reconcile & Readonly Self-Heal）**：
       塔台启动（或手动触发刷新）时扫描 `<DataRoot>/instances/*`（先确认 `<DataRoot>/instances` 目录本身已挂载可达）：
       * **受管目录树轻量指纹（`content_fingerprint`）算法**：对每个实例收集 `instance.toml` 以及 `mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`resourcepacks/`、`shaderpacks/` 下所有受管条目的 `(规范化相对路径, 文件大小 size_bytes, 修改时间 mtime_ns)`，按字典序排序后计算 `SHA-256`（纯目录元数据扫描，千级文件仅需 `1~3ms`，不读大文件体）；
       * **新增收编**：磁盘有文件夹且含合法 `instance.toml`，但 SQLite 无记录（手工拷入整合包或 `app.db` 重建）→ 自动计算 `content_fingerprint` 并 `INSERT` 入库（初始 `mutation_rev = 0`）；
       * **漂移捕获与自动递增**：磁盘与 SQLite 均有记录，但磁盘 `instance.toml` 字段 **或实时算出的 `content_fingerprint` 与库中不一致**（无论是玩家关着启动器手工往 `mods/` 拖删了 `.jar`、改了 `config/`，还是上次异常断电导致指纹未归档）→ **以磁盘现状为准** `UPDATE` 刷新 `instances` 各字段与 `content_fingerprint`，并强制执行 **`mutation_rev = mutation_rev + 1`**（守死 INV-08）；
       * **孤儿清理**：SQLite 有记录但 `<DataRoot>/instances/<dir_name>` 整个目录已被玩家在资源管理器删除（且无未决事务）→ 清理 SQLite 孤儿行；
       * **只读大包属性幂等自愈（防强杀漏锁，详见第 4.2 节）**：顺手核验正式实例 `mods/`、`resourcepacks/`、`shaderpacks/` 下所有 `.jar`/`.jar.disabled`/`.zip` 普通文件的操作系统只读保护位，若发现缺失（如上次在 Windows 拆硬链接瞬间遭遇断电/强杀未执行 `Drop`）立即幂等补回只读属性！
  3. **INV-08 权威判定公式**：
     AI 每轮成功修改正式实例后，在会话 JSONL 写入 `turn_snapshot_ref { snapshot_id, instance_id, after_rev }`（崩溃恢复时亦可从 `command_executions.after_mutation_rev` 100% 精确重建）；前端渲染与后端执行撤回前统一校验：
     `can_undo = (turn_ref.after_rev == current_instance.mutation_rev) && !is_instance_busy_or_recovering_or_failed`。一旦不等，后端拒绝快捷撤回并返回明确状态，前端撤回按钮即时置灰。

---

## 3. 轻量快照 + 本地回收区：断网和绝版 Mod 也能 100% 撤回

### 3.1 快照里只存几 KB 的清单，不浪费硬盘
每张快照的 `manifest.json` 只记下「当时有哪些 Mod、各自是否启用、文件指纹（SHA256）是什么、网上下载地址在哪（玩家自己拖的本地文件写 `null`）」以及一份压得很小的配置文件压缩包 `configs.tar.zst`。

### 3.2 本地回收区怎么守住你的绝版本地 Mod？
1. **绝不直接粉碎旧文件**：不管是删 Mod、升级替换，还是应用副本变更，被换下的旧文件都会先用同盘原子重命名（0 毫秒不拷贝）放进 `<DataRoot>/trash/blobs/<sha256>_<ulid>.bin`，Mod 文件同步在 `trash_entries` 登记。
2. **智能腾空间（优先保绝版 + 锁死在途事务底牌）**：
   * 回收区默认上限 **2 GB**、保留 **14 天**；
   * 清理淘汰排序 SQL 严格按 `ORDER BY has_remote_source DESC, created_at ASC` 执行：**先清理网上随时能重新下载的旧 Mod（`has_remote_source = 1`），把玩家手工拖进去、网上买不到下不到的本地绝版 Mod（`has_remote_source = 0`）死保到最后！**
   * **在途事务豁免铁律**：任何正被未完结 WAL 事务（`instance_transactions.state IN ('PREPARING', 'APPLYING')`）引用的 `trash_blob`，在淘汰扫描中**绝对禁止清理**。
3. **回滚前的「先查齐再动手」检查（Pre-flight Check）**：
   * 点回滚时，在动你任何文件之前，系统先检查目标快照里缺的每一个 Mod 指纹，看看能不能从本地回收区或联网下载地址找齐；
   * 万一发现有**既被回收区清掉、又没有网上下载地址的本地绝版 Mod**，系统**一字节都不动**，直接返回 `ROLLBACK_MISSING_FILES` 列出缺失清单，让你自己选「算了不回滚」还是「跳过这几个缺的，恢复其余文件」；
   * 查齐之后才走第 4.3 节的 WAL 防断电事务把 Mod（优先从回收区 0 毫秒还原，断网照样行）和配置文件完整复原。

---

## 4. 隔离测试副本、跨平台硬链接避坑与防断电崩溃恢复

### 4.1 建一个 1 GB 大整合包的测试副本，怎么做到又快又安全？
副本建在 `<DataRoot>/clones/<clone_id>/`，内含 `clone_meta.json`（记下源 `instance_id`、创建时的 `base_mutation_rev` 以及创建瞬间原实例所有白名单文件的 SHA256 指纹，防止后面合并撞车）：
1. **只读大包目录（`mods/`、`resourcepacks/`、`shaderpacks/`）**：
   * macOS (APFS) / Linux (Btrfs·XFS) 直接用系统级 **写时复制（CoW，`clonefile`/`FICLONE`）**——几毫秒建好，不占额外硬盘，写文件时内核自动分家；
   * Windows (NTFS) / Linux (ext4) 等无 CoW 的系统，因为游戏和 JVM 对 `.jar`、资源包、光影包都是只读加载的，我们建 **同盘硬链接 + 加上操作系统只读保护位（POSIX `0444` / Windows `FILE_ATTRIBUTE_READONLY`）**；内核替换或删 Mod 一律走新建临时文件 + 原子 `rename` 或移除链接，**严禁原地 `open(O_WRONLY)` 修改任何 `.jar`/`.zip`**（INV-06）。
2. **可写小文本目录（`instance.toml`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`）**：全部老老实实完整拷贝一份，随便游戏和 AI 怎么改都不影响正式实例。
3. **绝对隔离禁区**：`saves/`（正式存档）、`logs/`、`.dmc/sessions/`、`.dmc/snapshots/`、`.dmc/tx_stage/` **彻底不进副本**！副本在「应用合并」或「丢弃」后立即删除（用完即焚）。

### 4.2 跨平台硬链接只读位大坑、杀毒退避与真断电原子替换原语

#### 坑点一：无 CoW 平台硬链接共享 `inode / MFT` 属性位、零窗口拆链与断电自愈契约
* **大白话解释**：硬链接不是桌面快捷方式！硬链接是同一个物理文件在硬盘户口本上登记了两个名字（正式实例一个名，测试副本一个名），它们**共用同一份底层档案（Linux `inode` / Windows NTFS `MFT Record`）**，包括“只读锁”也是共用的！
  在 Linux/macOS 上，删掉只读硬链接直接就能删；但在 **Windows 上，普通 `remove_file` 删带只读属性的文件会当场报错 `PermissionDenied（拒绝访问）`**！如果先清掉只读位再靠 Rust `Drop` 锁回去，万一就在那 0.1 毫秒被任务管理器强杀或拔掉电源，`Drop` 来不及跑，正式实例里的原版 Mod 就会丢失只读锁！
* **精确安全移除与自愈三道防线（`safe_unlink_clone_file`）**：
  1. **句柄锚定防调包（消除 TOCTOU）**：基于已打开并核验的副本目录句柄定位目标条目（POSIX `unlinkat` 不跟随软链接；Windows 使用 `CreateFileW(..., DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, ..., FILE_FLAG_OPEN_REPARSE_POINT)` 直接锁定副本链接自身并经 `GetFinalPathNameByHandleW` 确认位于 `<DataRoot>/clones/<clone_id>/` 内）；
  2. **Windows 10 1709+ / Win11 零窗口首选原语**：在 Windows 上优先对已打开句柄调用 `SetFileInformationByHandle(..., FileDispositionInfoEx)` 并传入 **`FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`**——内核直接原子摘除副本目录项，**全程零修改共享 MFT 上的 `FILE_ATTRIBUTE_READONLY` 属性位（0 微秒裸奔窗口）**！
  3. **旧卷回退 + 塔台启动幂等自愈兜底**：
     * 仅当底层卷不支持上述标志返回 `ERROR_INVALID_PARAMETER` 且遭遇只读拒绝时，回退至 `GetFileInformationByHandle` 核验 `nNumberOfLinks`：若 `nNumberOfLinks >= 2`，挂上 `ReadonlyRestoreGuard(&official_peer)` 短暂清只读、拆链并在 `Drop` 中立即重置正式侧 `FILE_ATTRIBUTE_READONLY`；
     * **断电/强杀终极自愈**：每次塔台启动执行 `Startup Reconcile`（§2.3）以及每次执行 `instance.clone` 建新副本前，**强制扫描正式实例 `mods/`、`resourcepacks/`、`shaderpacks/` 下全部 `.jar`/`.jar.disabled`/`.zip` 普通文件并幂等重施操作系统只读位**（POSIX `0444` / Windows `FILE_ATTRIBUTE_READONLY`），即便遭遇极端物理断电也 100% 自动修复只读金钟罩。

#### 坑点二：Windows 杀毒软件短时锁文件指数退避重试
* **大白话解释**：Windows 自带的 Defender 或火绒等杀毒软件，在看到新落地的 `.jar` 文件时会悄悄打开扫几百毫秒。如果这时候刚好执行原子替换移入回收区或正式目录，Windows 会偶发报“文件正被另一进程使用（`os error 32`）”，导致装大整合包到第 99% 时冤枉报错。
* **精确退避契约（`atomic_replace_with_backoff` / `remove_file_with_backoff`）**：
  * 先通过 `ProcessRegistryService` 确认目标实例当前**没有**正在运行的 MC 游戏进程（若是真正在玩游戏，立刻报 `INSTANCE_BUSY` 不瞎等）；
  * 在执行同卷移动覆盖或删除文件遇到瞬态占用错误（Windows `ERROR_SHARING_VIOLATION (32)` 或瞬态 `ERROR_ACCESS_DENIED (5)`）时，按 **`50ms → 100ms → 200ms → 400ms`** 执行最多 **4 次指数退避异步重试**（累计最长等待 750ms）；4 次后仍被外部进程死锁才返回明确 IO 错误。

#### 坑点三：真断电下的跨平台原子替换与父目录刷盘原语（`fs_atomic`）
所有关键文件写入与 WAL 事务替换严禁裸调省略目录刷盘的 `std::fs::rename`，统一走 `dmc-kernel::fs_atomic` 原语：
* **POSIX（macOS / Linux）**：① 临时文件写完执行 `tmp_file.sync_all()`（刷文件数据与 inode）；② 调用 `renameat`（句柄相对原语）原子替换目标；③ **必须打开变动目标的父目录句柄执行 `parent_dir.sync_all()`（父目录 `fsync` 铁律）**，确保目录项变更本身落入物理闪存，防止物理掉电后目录项回退导致与 SQLite 账本错位！
* **Windows（NTFS）**：① 临时文件写完执行 `FlushFileBuffers`（`sync_all()`）；② 统一调用 Win32 **`MoveFileExW(src, dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`**（同目录单配置热替换亦可用 `ReplaceFileW`），强制带 `MOVEFILE_WRITE_THROUGH` 将重命名目录元数据直刷磁盘后再返回。

### 4.3 WAL 防断电事务、`tx_plan.json` 与 `APPLYING` 幂等可重入恢复算法（守住 INV-06 / INV-07）

* **大白话解释**：
  把副本的 20 处修改合并回正式实例时，万一改到第 8 个文件家里突然跳闸断电，文件夹就成了“一半新一半旧”的残废包！更棘手的是三个连环坑：
  1. **脏新增文件坑**：如果只靠“旧快照清单”往回拷旧文件，那些**原本旧包里没有、断电前刚新塞进去的新 Mod 和新配置文件**就会留在文件夹里没人管，重启照样冲突崩溃！
  2. **二次断电坑**：万一重启自动恢复到一半，玩家又手滑拔了电源怎么办？如果恢复程序第一次跑的时候把回收区里的备份直接搬走了，第二次重启再跑就会发现“备份没了”！
  3. **坏道死卡坑**：万一玩家自己手欠去硬盘里把回收区备份删了导致无法自动恢复，绝不能让实例永远卡死在“正在恢复中”谁也打不开！
  所以我们在动手前先写好精确到每个文件的施工蓝图 **`tx_plan.json`**，恢复期间不动回收区底牌直至整包 100% 复原，遇到物理坏损则明确转入 **`RECOVERY_FAILED`** 引导修复，且无论合并成功还是中断回退，测试副本一律**当场焚毁零残留（INV-06）**！

#### 1. `tx_plan.json` 精确格式契约
落盘路径：`<DataRoot>/instances/<instance_id>/.dmc/tx_stage/<tx_id>/tx_plan.json`（其中 `trash_blob` 严格统一为 `<64位小写hex sha256>_<26位ULID>.bin` 完整文件名）：

```json
{
  "schema_version": 1,
  "tx_id": "tx_01JDF8G9K0A1B2C3D4E5F6G7H8",
  "instance_id": "inst_01JXYZ...",
  "kind": "apply_clone",
  "pre_snapshot_id": "snap_01JXYZ...",
  "idempotency_key": "sess_01:call_09",
  "created_at": 1763980000,
  "ops": [
    {
      "op": "add",
      "rel_path": "mods/create-fabric-0.5.1.jar",
      "stage_rel_path": "files/mods/create-fabric-0.5.1.jar",
      "new_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      "new_readonly": true
    },
    {
      "op": "replace",
      "rel_path": "mods/sodium-fabric.jar",
      "stage_rel_path": "files/mods/sodium-fabric.jar",
      "old_sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
      "old_readonly": true,
      "trash_blob": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08_01JDF8G9K2M3N4P5Q6R7S8T9V0.bin",
      "new_sha256": "4b227777d4dd1fc61c6f884f48641d02b4d121d3fd328cb08b5531fcacdabf8a",
      "new_readonly": true
    },
    {
      "op": "delete",
      "rel_path": "mods/optifabric-old.jar",
      "old_sha256": "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35",
      "old_readonly": true,
      "trash_blob": "d4735e3a265e16eee03f59718b9b5d03019c07d8b6c51f90da3a666eec13ab35_01JDF8G9K2M3N4P5Q6R7S8T9V1.bin"
    }
  ]
}
```

#### 2. 正向三步事务状态机（`PREPARING → APPLYING → DONE`）
1. **阶段一 `PREPARING`（原实例一字节不动）**：
   * 持有写锁令牌 `&InstanceWriteGuard`，校验实例未运行（非 `INSTANCE_BUSY`）、无 `RECOVERY_FAILED` 挂起故障、`clone_meta.base_mutation_rev` 无基线冲突（非 `CLONE_BASE_CONFLICT`）、同分区剩余空间充足；
   * 给当前正式实例生成前置快照 `pre_snapshot_id`；
   * 在 SQLite（`synchronous = FULL`）插入 `instance_transactions(state = 'PREPARING', stage_dir = ..., idempotency_key = ...)`；
   * 将所有 `add` / `replace` 的目标新文件准备进 `<stage_dir>/files/...`（大包设只读位、`sync_all()` 刷盘并核验 `new_sha256`），为每条 `replace` / `delete` 预分配唯一的 `<sha256>_<ulid>.bin`，写出完整的 `tx_plan.json` 并对文件及 `<stage_dir>` 父目录执行 **`sync_all()`（`fsync`）强制落盘**！
2. **阶段二 `APPLYING`（先翻持久化账本，再按原语换文件）**：
   * **严格刷盘顺序**：必须在 `tx_plan.json` 及暂存目录完成 `fsync` 之后，才在 SQLite（`synchronous = FULL`）提交 `UPDATE instance_transactions SET state = 'APPLYING', updated_at = ?`；
   * 遍历 `tx_plan.json` 的 `ops`（全部使用 `fs_atomic` 句柄相对移动与退避原语）：
     * `delete`：将正式实例中的 `<rel_path>` 原子移入 `<DataRoot>/trash/blobs/<trash_blob>`（Mod 同步登记 `trash_entries`）；
     * `replace`：先将正式实例旧 `<rel_path>` 原子移入 `<DataRoot>/trash/blobs/<trash_blob>`，再将 `<stage_dir>/<stage_rel_path>` 原子移入正式实例 `<rel_path>`；
     * `add`：按需创建父目录，将 `<stage_dir>/<stage_rel_path>` 原子移入正式实例 `<rel_path>`；
   * **切 `DONE` 前批量父目录 `fsync`**：在 POSIX 上对本次涉及变动的全部父目录（`<DataRoot>/trash/blobs/`、`<instance_root>/`、`mods/`、`config/` 等）统一执行 `dir.sync_all()`（Windows 已由 `MOVEFILE_WRITE_THROUGH` 逐笔直刷）。
3. **阶段三 `DONE`（原子收官 + 副本用完即焚）**：
   * 在**同一个 SQLite 写事务（`synchronous = FULL`）**中同时提交：
     1. `UPDATE instance_transactions SET state = 'DONE', updated_at = ?`；
     2. 用最新磁盘 `instance.toml` 与重算的 `content_fingerprint` 刷新 `instances` 表，并令 **`mutation_rev = mutation_rev + 1`**；
     3. 若携带 `idempotency_key`，同步更新 `command_executions` 为 `'SUCCEEDED'`，写入脱敏 `result_json`、`snapshot_id = tx.pre_snapshot_id`（向 `command_executions.snapshot_id` 列写入本次事务的前置快照号）与本次递增后的 **`after_mutation_rev`**；
   * 释放数据库事务后，删除 `<stage_dir>` 暂存区；若是 `apply_clone`（`clone_id IS NOT NULL`），**立即调用安全副本销毁彻底删除 `<DataRoot>/clones/<clone_id>/`（严守 INV-06 用完即焚）**！

#### 3. 启动自动救场：`APPLYING` 幂等可重入恢复与 `RECOVERY_FAILED` 故障兜底
每次塔台启动对外提供服务前（扫描发现 `state IN ('PREPARING', 'APPLYING')` 的未完结记录时）：
1. **锁死实例防误开**：立即在内存中将该 `instance_id` 标记为 **`RECOVERING`**（此时任何 `mc.launch` 或写操作一律秒回 `INSTANCE_RECOVERING`，桌面端锁死启动按钮并提示“正在自动修复上次中断的修改”）。
2. **分支 A：账本停在 `PREPARING`**：
   * 正式实例一字节未动！删除 `stage_dir` 目录；**若关联了临时副本 `clone_id IS NOT NULL`，立即彻底删除 `<DataRoot>/clones/<clone_id>/`（严守 INV-06 副本用完即焚）**；在 SQLite 将 `instance_transactions.state` 更新为 `'ROLLED_BACK'`（若关联 `command_executions.status == 'RUNNING'` 则同步标为 `'ROLLED_BACK'` 并写入脱敏 `error_json`），解除 `RECOVERING` 锁。
3. **分支 B：账本停在 `APPLYING`（支持恢复中途再次断电 N 次仍 100% 幂等收敛）**：
   * 读取 `<stage_dir>/tx_plan.json`（所有目标路径均经句柄锚定沙盒原语操作），逐条逆向核对 `ops`：
     * **若 `op == "add"`（清除新增脏文件）**：
       * 检查 `<instance>/<rel_path>`（不跟随软链接）：若不存在 → 已干净，跳过；若存在 → 若带只读位先清只读，调用 `remove_file_with_backoff` 删除该新增脏文件，并自底向上顺手移除因此变空的空子目录。
     * **若 `op == "delete"` 或 `op == "replace"`（幂等还原旧文件，全程保留 `trash_blob` 底牌不删！）**：
       * 若 `<instance>/<rel_path>` 当前已存在且计算其 SHA256 **恰好等于 `old_sha256`** → 说明该文件从未被搬走、或上一轮恢复断电前已成功还原！仅核对补齐 `old_readonly` 只读位即可 `O(1)` 跳过；
       * 否则（`<instance>/<rel_path>` 不存在，或当前躺着的是 `new_sha256` 新文件/半截文件）：
         1. 定位备份源：优先取 `<DataRoot>/trash/blobs/<trash_blob>`（若为小配置文件且 `trash_blob` 不在，则从 `pre_snapshot_id` 的 `configs.tar.zst` 提取）；核验备份源 SHA256 == `old_sha256`；
         2. **保留 `trash_blob` 原件不动**，在正式实例目标同目录生成临时还原文件 `<rel_path>.recover.tmp`（无 CoW 同盘大包可通过硬链接/CoW 创建，或完整拷贝 + `sync_all()` 刷盘，按 `old_readonly` 设好权限）；
         3. 若当前 `<instance>/<rel_path>` 在 Windows 上存在且带只读位，短暂清除其只读位后，立即调用 `fs_atomic` 原语（`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` / POSIX `renameat`）一把原子覆盖还原回旧文件！
   * **全部 `ops` 校验还原 100% 通过并对涉及变动的所有父目录执行 `fsync` 后，在同一个 SQLite 事务（`synchronous = FULL`）中结账**：
     1. 重新解析还原后的磁盘 `instance.toml` 与重算的 `content_fingerprint` 刷新 `instances` 表，并令 **`mutation_rev = mutation_rev + 1`**；
     2. 将 `instance_transactions.state` 更新为 `'ROLLED_BACK'`（关联 `command_executions` 若为 `'RUNNING'` 同步更新为 `'ROLLED_BACK'` 并写入脱敏 `error_json`）；
     3. 提交事务后，清理本次未生效事务在 `trash_entries` 中临时插入的冗余记录与仅供本次事务生成的临时配置文件 blob，删除 `<stage_dir>`（含 `tx_plan.json`）；**若 `clone_id IS NOT NULL`，立即调用安全副本销毁彻底删除 `<DataRoot>/clones/<clone_id>/`（彻底执行 INV-06 副本用完即焚，绝不留存残余副本）**，最后解除 `RECOVERING` 锁！
4. **分支 C：底层物理损坏转入持久化故障态 `RECOVERY_FAILED`（防永久死卡 `RECOVERING`）**：
   * 若在执行分支 B 时遇到不可自动自愈的底层物理缺失或损坏（例如人为误删或磁盘坏道导致 `tx_plan.json` 无法解析、某条必需的 `trash_blob` 与 `configs.tar.zst` 双双丢失或 SHA256 验签失败）：
   * 恢复引擎**立即中止继续覆写剩余文件**（保护现有磁盘现场），若 `clone_id IS NOT NULL` 仍立即销毁隔离副本 `<DataRoot>/clones/<clone_id>/`（守住 INV-06），随后在 SQLite 将 `instance_transactions.state` 持久化更新为 **`'RECOVERY_FAILED'`** 并写入脱敏原因 `failure_reason`（关联 `command_executions` 置为 `'FAILED'` + `error_json`），**释放内存 `RECOVERING` 锁**；
   * 只要某实例存在未消解的 `state = 'RECOVERY_FAILED'` 记录，后续对其调用 `mc.launch` 或常规修改统一返回标准错误码 **`RECOVERY_FAILED`**（桌面端显示醒目故障修复横幅，供玩家明确选择「强制接受当前磁盘状态解锁」或「回退至其他完好历史快照」后清除故障态，绝不无限卡死在“恢复中”）。

---

## 5. SQLite 主数据库表结构与运维契约（`app.db`）

### 5.1 编译期 `bundled` 绑定与连接池启动必设项（PRAGMA 契约）
* **静态内置编译铁律**：`dmc-kernel` 引入 SQLite 驱动（如 `rusqlite` / `sqlx`）时 **必须启用 `bundled` 特性静态编译内置最新 SQLite 源码（自动开启 `-DSQLITE_ENABLE_FTS5`）**，严禁动态链接操作系统自带的 `libsqlite3`（实测 macOS 默认系统库未开启 `fts5` 模块，部分老旧 Linux 发行版缺失 `trigram` 分词器或 `DELETE ... RETURNING` 语法）。
* **单连接必跑 PRAGMA（锁定 `synchronous = FULL` 真断电顺序保证）**：
  因为启动器的高频游戏日志直接写磁盘文件而不进 SQLite，写 `app.db` 全是低频关键账本操作（安装、配置、WAL 状态机与幂等记录），所以将 `synchronous` 硬性锁定为 **`FULL`**——日常操作耗时零体感差异，但能保证物理拔电源瞬间 WAL 事务状态（`PREPARING` / `APPLYING` / `DONE`）的落盘顺序 100% 严丝合缝不丢帧！每次从连接池建立新连接（`after_connect` 钩子）时**必须**执行：

```sql
PRAGMA journal_mode = WAL;          -- 开启读写并发模式（界面高频查询与后台写入互不阻塞）
PRAGMA synchronous = FULL;          -- 真断电级持久化保证，确保 WAL 状态机落盘先后顺序绝对可靠
PRAGMA foreign_keys = ON;           -- 强制开启外键约束检查（SQLite 默认关闭，每次新连接必开！）
PRAGMA busy_timeout = 5000;         -- 写锁排队最多等 5000ms，杜绝瞬时并发直接抛 SQLITE_BUSY
PRAGMA temp_store = MEMORY;         -- 临时排序与索引走内存加速
```

### 5.2 `app.db` 向前迁移机制（`PRAGMA user_version` + 嵌入式 SQL 脚本）
* **大白话解释**：软件升级新版本时难免要加新表或新列。我们不引入笨重的外部数据库迁移工具，直接用 SQLite 内置的整数版本号 `PRAGMA user_version`，把每一步升级 SQL 焊进程序二进制里，打开软件 10 毫秒内自动无感升级。
* **精确迁移流程契约**：
  1. **只增不改脚本表**：在 `dmc-kernel` 中用 `include_str!` 按版本号升序固化只读数组 `MIGRATIONS: &[(u32, &str)]`（`1 => 0001_init.sql`, `2 => 0002_xxx.sql`...）。已发布的迁移脚本**严禁事后修改**，任何表结构演进一律新增下一个整数版本号。
  2. **防降级误伤**：塔台启动获取独占写连接后读取 `current_ver = PRAGMA user_version`：
     * 若 `current_ver > LATEST_VERSION`（玩家用老版本程序打开了已被新版升级过的数据库）：**立即拒绝启动并返回明确提示**，严禁旧代码乱写损坏新库；
     * 若 `current_ver == LATEST_VERSION`：0 开销直接跳过。
  3. **自动备份 + 逐版原子事务升级**：
     * 若 `0 < current_ver < LATEST_VERSION`（老用户跨版本升级）：执行任何 DDL 前，先调用 SQLite Online Backup API（或 WAL checkpoint 后拷贝）生成一份 `<AppDir>/app.db.bak.v{current_ver}` 兜底备份；
     * 按序遍历所有 `v > current_ver` 的脚本，**每个版本单独包裹在一个 `BEGIN IMMEDIATE; ...; PRAGMA user_version = <v>; COMMIT;` 事务中执行**（SQLite 原生支持事务内 DDL，万一某版失败当场整版无损回滚）。

### 5.3 10 张核心表与触发器完整定义（`0001_init.sql` 基准契约）

```sql
-- 1. 实例清单表（加速首页 0ms 加载与分组排序；持久化真值为磁盘 instance.toml）
CREATE TABLE instances (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    dir_name TEXT NOT NULL UNIQUE,
    group_name TEXT NOT NULL DEFAULT '',
    starred INTEGER NOT NULL DEFAULT 0,
    mc_version TEXT NOT NULL,
    loader TEXT NOT NULL,
    loader_version TEXT NOT NULL DEFAULT '',
    play_time_sec INTEGER NOT NULL DEFAULT 0,
    last_played_at TEXT,
    mutation_rev INTEGER NOT NULL DEFAULT 0, -- 单调递增写入版本号（只增不减，权威判定 INV-08 撤回是否有效）
    content_fingerprint TEXT NOT NULL DEFAULT '', -- 受管目录树轻量元数据指纹（启动对账捕获外部手工改动/崩溃漂移）
    created_at TEXT NOT NULL
);

-- 2. 账号基本信息表（密码和令牌绝不放这里，只记 cred_key 去 credentials.enc 里拿）
CREATE TABLE accounts (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,              -- 'offline' | 'microsoft' | 'yggdrasil'
    username TEXT NOT NULL,
    uuid TEXT NOT NULL,
    yggdrasil_api_url TEXT,
    cred_key TEXT,                   -- 对应 credentials.enc 里的键名
    is_default INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

-- 3. 本地已扫到或自动装好的 Java 清单
CREATE TABLE java_runtimes (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    major_version INTEGER NOT NULL,  -- 如 8, 17, 21, 25...
    full_version TEXT NOT NULL,
    arch TEXT NOT NULL,              -- 'arm64' | 'x86_64'
    vendor TEXT NOT NULL DEFAULT '',
    managed_by_dmc INTEGER NOT NULL DEFAULT 0,
    last_verified_at TEXT NOT NULL
);

-- 4. AI 模型配置表（支持存多套配置，并区分主思考模型与轻量辅助模型）
CREATE TABLE ai_profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    model_id TEXT NOT NULL,
    cred_key TEXT NOT NULL,          -- API Key 存在 credentials.enc
    role TEXT NOT NULL DEFAULT 'primary', -- 'primary' | 'lightweight' | 'custom'
    context_window INTEGER NOT NULL DEFAULT 65536,
    is_active INTEGER NOT NULL DEFAULT 0
);

-- 5. 开源中文 Mod 译名词典 + Trigram 全文检索表（0 毫秒中文搜 Mod 的秘密武器）
CREATE TABLE zh_mod_index (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    modrinth_slug TEXT,
    curseforge_id INTEGER,
    mcmod_id INTEGER,
    en_name TEXT NOT NULL,
    zh_name TEXT NOT NULL,
    aliases TEXT NOT NULL DEFAULT '', -- 常用简称和拼音（如 "jxdl create 齿轮"）
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_zh_mod_slug ON zh_mod_index(modrinth_slug);
CREATE INDEX idx_zh_mod_cf ON zh_mod_index(curseforge_id);

-- 必须使用 trigram 分词器（严禁用 unicode61，否则无空格中文无法切分子串！）
CREATE VIRTUAL TABLE zh_mod_fts USING fts5(
    zh_name,
    aliases,
    en_name,
    content='zh_mod_index',
    content_rowid='rowid',
    tokenize='trigram'
);

-- 外部内容表（External Content FTS5）自动同步触发器三件套
CREATE TRIGGER zh_mod_index_ai AFTER INSERT ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name)
    VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;

CREATE TRIGGER zh_mod_index_ad AFTER DELETE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name)
    VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
END;

CREATE TRIGGER zh_mod_index_au AFTER UPDATE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name)
    VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name)
    VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;

-- 6. 2 级中危二次确认口令表（存硬盘里 5 分钟有效，塔台闲时退出再开也能认出来）
CREATE TABLE confirm_tokens (
    token TEXT PRIMARY KEY,
    command_id TEXT NOT NULL,
    params_sha256 TEXT NOT NULL,     -- 基于 BTreeMap Canonical JSON 计算的参数哈希
    risk_summary TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL      -- 默认 created_at + 300 秒后过期
);
CREATE INDEX idx_confirm_tokens_exp ON confirm_tokens(expires_at);

-- 7. 本地回收区登记表（兜底断网和本地绝版 Mod 完整回滚）
CREATE TABLE trash_entries (
    id TEXT PRIMARY KEY,
    blob_filename TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL,
    original_instance_id TEXT NOT NULL,
    original_rel_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    has_remote_source INTEGER NOT NULL DEFAULT 0, -- 0 = 本地绝版手工 Mod，清理空间时放最后淘汰
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_trash_sha256 ON trash_entries(sha256);

-- 8. Phase 2 详情页 AI 翻译中文简介本地缓存（翻过一次就存着，绝不重复花钱）
CREATE TABLE translation_cache (
    project_key TEXT PRIMARY KEY,
    source_hash TEXT NOT NULL,
    zh_summary TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- 9. 写操作幂等与恢复账本（内核干完活但 AI 日记没来得及写就崩溃时，重启靠它精确重建结果与 turn_snapshot_ref）
CREATE TABLE command_executions (
    idempotency_key TEXT PRIMARY KEY, -- 格式 "<session_id>:<call_id>"
    command_id TEXT NOT NULL,
    instance_id TEXT,                 -- 涉及正式实例时记录 instance_id（否则为 NULL）
    target_scope TEXT NOT NULL,       -- 对齐 target_key_extractor：'instance:<id>' | 'clone:<id>' | 'global'
    params_sha256 TEXT NOT NULL,      -- 基于 BTreeMap Canonical JSON 计算的参数哈希（防同 key 异参误复用）
    status TEXT NOT NULL,             -- 'RUNNING' | 'SUCCEEDED' | 'FAILED' | 'ROLLED_BACK'
    result_json TEXT,                 -- SUCCEEDED 时已脱敏的返回载荷 JSON
    error_json TEXT,                  -- FAILED / ROLLED_BACK 时已脱敏的 DmcError JSON 载荷
    snapshot_id TEXT,                 -- 对应的前置快照号（若有）
    after_mutation_rev INTEGER,       -- 正式实例写入提交后的 instances.mutation_rev（供重建 turn_snapshot_ref）
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_cmd_exec_created ON command_executions(created_at);
CREATE INDEX idx_cmd_exec_instance ON command_executions(instance_id);

-- 10. 防断电崩溃恢复事务账本（合并副本与回滚快照时全程登记；直接以 idempotency_key 外键关联 command_executions 主键，不另设冗余代理键 command_execution_id）
CREATE TABLE instance_transactions (
    tx_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    kind TEXT NOT NULL,              -- 'apply_clone' | 'snapshot_rollback'
    state TEXT NOT NULL,             -- 'PREPARING' | 'APPLYING' | 'DONE' | 'ROLLED_BACK' | 'RECOVERY_FAILED'
    pre_snapshot_id TEXT,
    stage_dir TEXT NOT NULL,
    clone_id TEXT,
    idempotency_key TEXT REFERENCES command_executions(idempotency_key) ON DELETE SET NULL, -- 直接关联 command_executions(idempotency_key) 主键，无独立 command_execution_id 列
    failure_reason TEXT,             -- 仅 state = 'RECOVERY_FAILED' 时记录已脱敏物理损坏诊断摘要
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_inst_tx_active ON instance_transactions(instance_id, state);
CREATE INDEX idx_inst_tx_idem ON instance_transactions(idempotency_key);
```

### 5.4 中文 Mod 搜索避坑契约：为什么升级 `trigram` + 1~2 字短词兜底？
* **大白话解释两个大坑**：
  1. **为什么之前写 `tokenize='unicode61'` 搜不出中文？** 因为英文单词中间有空格，而中文没有空格！`unicode61` 会把 `"机械动力"` 当成一整个不可拆分的“四字英文单词”存进去——结果玩家搜 `"机械"` 或 `"动力"` 时，数据库两手一摊返回 0 条！换成 SQLite 原生内置的 **`tokenize='trigram'`**（每 3 个字滑动切分，启用 `rusqlite` `bundled` 特性即全平台自带），它会切成 `"机械动"`、`"械动力"`，任意 3 字及以上子串（大小写不敏感）都能 0 毫秒秒出结果！
  2. **那玩家只搜 1~2 个字（比如搜 `"连锁"`、`"暮色"`、`"钠"`）怎么办？** 因为 `trigram` 最小索引块是 3 个字符，搜 2 个字无法走 `trigram` 倒排树。所以查询路由器对 1~2 字极短词自动切到主表 `zh_mod_index` 的 `LIKE '%词%'` 扫描兜底——整张中文词典总共只有一两万行（几百 KB 常驻内存缓存），扫一遍同样不到 1 毫秒，彻底补齐所有字长！
* **精确查询路由契约（`content.zh_index`）**：
  设用户输入去首尾空白后的关键字为 `q`，按 Unicode 标量字符数 `char_len = q.chars().count()` 分流：
  1. **当 `char_len >= 3`（走 FTS5 `trigram` 索引 + BM25 权重排序）**：
     先将 `q` 中的双引号 `"` 替换为 `""` 并包裹为精确子串短语 `"..."`（彻底防止用户输入 `-`、`OR`、`*` 触发 FTS5 语法报错）：
     ```sql
     SELECT m.modrinth_slug, m.curseforge_id, m.mcmod_id, m.en_name, m.zh_name, m.aliases
     FROM zh_mod_fts f
     JOIN zh_mod_index m ON m.rowid = f.rowid
     WHERE zh_mod_fts MATCH '"' || replace(?1, '"', '""') || '"'
     ORDER BY bm25(zh_mod_fts, 10.0, 5.0, 2.0)
     LIMIT ?2;
     ```
  2. **当 `char_len` 为 `1` 或 `2`（自动走 `zh_mod_index` `LIKE` 兜底 + 精确度优先级排序）**：
     先将 `q` 中的 `\`、`%`、`_` 转义为 `\\`、`\%`、`\_` 得到 `q_esc`：
     ```sql
     SELECT modrinth_slug, curseforge_id, mcmod_id, en_name, zh_name, aliases
     FROM zh_mod_index
     WHERE zh_name LIKE '%' || ?1 || '%' ESCAPE '\'
        OR aliases LIKE '%' || ?1 || '%' ESCAPE '\'
        OR en_name LIKE '%' || ?1 || '%' ESCAPE '\'
     ORDER BY
        CASE
            WHEN zh_name = ?2 OR lower(en_name) = lower(?2) THEN 0
            WHEN zh_name LIKE ?1 || '%' ESCAPE '\' OR lower(en_name) LIKE lower(?1) || '%' ESCAPE '\' THEN 1
            ELSE 2
        END,
        length(zh_name) ASC
     LIMIT ?3;
     ```
  3. **词典全量重灌同步约定**：日常增量更新直接由 `zh_mod_index_ai/ad/au` 三个触发器自动同步；若每 7 天同步大版本快照时选择清空重灌，可在事务末尾显式执行一次 `INSERT INTO zh_mod_fts(zh_mod_fts) VALUES('rebuild');` 强制对齐全量索引。

### 5.5 `confirm_tokens` 防篡改与防并发重放契约
当命令行或外部 Agent 调用命中 2 级中危（如改 `hooks.pre_launch`）时，`SecurityGateway` 按以下铁律签发与核销口令：
1. **Canonical JSON 参数指纹（`params_sha256`）**：
   将请求的 `params` JSON 值递归转换为 **`BTreeMap<String, serde_json::Value>`**（所有嵌套 Object 键名按 UTF-8 字节序严格升序排列，序列化为无空白紧凑字节流），计算小写十六进制 `SHA-256`。无论重发时 JSON 字段顺序怎么调换，只要业务键值完全一致哈希就 100% 相同；哪怕偷改半个字符，哈希立刻不匹配。
2. **原子一次性撕票消费（彻底消灭先查后删的并发重放漏洞）**：
   客户端带 `meta.confirm_token` 重发时，**严禁先 `SELECT` 再 `DELETE`**，必须用单条原子 SQL 销毁并取回口令：
   ```sql
   DELETE FROM confirm_tokens
   WHERE token = ?1
   RETURNING command_id, params_sha256, expires_at;
   ```
3. **三项死线核验**：
   * 若 `RETURNING` 无返回行 → 口令不存在或已被消费过（防重放），直接拒绝；
   * 若 `now_unix_sec > row.expires_at` → 已超过 5 分钟有效期，拒绝；
   * 若 `req.command != row.command_id || canonical_sha256(&req.params) != row.params_sha256` → 企图拿着 A 命令口令偷换 B 参数，当场拒绝（且原口令已在上方 `DELETE` 中同步作废）。

---

## 6. 本地加密凭据箱（`credentials.enc`）与五出口全局脱敏契约（守住 INV-05）

### 6.1 为什么要换掉“无口令 Argon2id”，又不碰系统钥匙串弹窗？
* **大白话解释**：
  * 如果每次打开游戏启动器都弹窗让你手输一串“保险箱总密码”，没人受得了；但如果不输密码，光写一个 `Argon2id` 算法却没有秘密种子，就等于把钥匙垫在门口脚垫底下（自欺欺人）。
  * 如果去用苹果 macOS 钥匙串（Keychain）或 Linux `gnome-keyring` 呢？只要是开发测试版或每次小版本更新二进制，macOS 就会狂弹“请输入开机密码以允许访问钥匙串”，纯终端 Linux 甚至根本没装钥匙串服务！
  * 所以我们采用最诚实、工业界（如 Chrome / VS Code 无口令本地凭据）通用的 **「跨平台系统隔离随机主密钥 + 显式私有权限/ACL + AEAD 认证加密」** 闭环模型——**全程零弹窗、不存明文、其他系统用户偷不走**！

### 6.2 主密钥（32 字节 CSPRNG）与文件访问控制跨平台契约
1. **Windows 平台（DPAPI 绑定当前登录用户 + 显式禁继承私有 DACL，零弹窗）**：
   * 首次初始化时，用密码学安全随机数生成器（`OsRng`）生成 **32 字节** 随机主密钥 `master_key`；
   * 调用 Windows 原生 **DPAPI `CryptProtectData`**：传入标志位 `CRYPTPROTECT_UI_FORBIDDEN`（禁止任何系统弹窗），且**严禁传入 `CRYPTPROTECT_LOCAL_MACHINE`**（强制将密文绑定在当前登录 Windows 用户的系统凭据上，同电脑其他 Windows 账号或把硬盘拆到别的电脑上均无法调用 `CryptUnprotectData` 解开）；
   * **显式私有 DACL 落盘与校验铁律（覆盖 `credentials.key.dpapi` 与 `credentials.enc` 两个文件）**：
     * **写入时禁继承锁死**：通过 `GetTokenInformation(TokenUser)` 获取当前进程登录用户的 `SID`，构造仅含单条允许当前用户 `SID` `GENERIC_ALL`（及内核 `NT AUTHORITY\SYSTEM`）的显式 `ACL`，在创建临时文件及原子替换落盘时调用 `SetNamedSecurityInfoW` 传入 **`DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION`**，**强制阻断父目录权限继承**，杜绝因父文件夹误共享或 `BUILTIN\Users` 继承导致同机其他账户读取密文；
     * **每次读取前 DACL 门禁核验**：调用 `GetNamedSecurityInfoW(..., DACL_SECURITY_INFORMATION)` 核验控制位含 `SE_DACL_PROTECTED`，且遍历全部 `ACCESS_ALLOWED_ACE` 确认不存在 `Everyone (S-1-1-0)`、`BUILTIN\Users (S-1-5-32-545)`、`Authenticated Users` 或任何非当前登录用户 `SID` 的授权项；一旦违规立即拒载并返回 **`CREDENTIALS_INSECURE_PERMISSIONS`**（附一键收紧 DACL 修复提示）。
2. **macOS / Linux 平台（`0600` 独占主密钥文件 + 每次读取强校验权限位）**：
   * 首次初始化时，确保父目录权限收敛（如新建 `<AppDir>` 设 `0700`），用 `OsRng` 生成 **32 字节** 随机主密钥，通过 `OpenOptions::new().write(true).create_new(true).mode(0o600)` 写入临时文件、`sync_all()` 后原子 `rename`（加父目录 `fsync`）存为 `<AppDir>/credentials.key`；
   * **每次读取前强制安全门禁（同时校验 `credentials.key` 与 `credentials.enc`）**：调用 `std::fs::symlink_metadata` 执行三连检：
     1. 必须是普通文件且**严禁为软链接**（`meta.file_type().is_file() && !meta.file_type().is_symlink()`）；
     2. 文件属主 UID 必须等于当前进程有效用户 `meta.uid() == geteuid()`；
     3. **严格核验权限掩码 `(meta.mode() & 0o077) == 0`**（即同组和其他用户权限必须全为 0）！一旦发现文件权限被意外放宽（例如用户误跑了 `chmod -R 777` 变成 `0644` 或 `0777`），**内核必须当场拒绝读取该密钥并报错 `CREDENTIALS_INSECURE_PERMISSIONS`**，给出清晰人话提示玩家执行 `chmod 600 "<AppDir>/credentials.key" "<AppDir>/credentials.enc"` 修复后重试。

### 6.3 `<AppDir>/credentials.enc` 二进制信封、密钥派生与原子落盘
1. **`HKDF-SHA256` 域分离密钥派生**：
   每次写入凭据箱时，用 `OsRng` 生成全新的 **16 字节 `hkdf_salt`** 与 **24 字节随机 `nonce`**，从内存中的 `Zeroizing<[u8; 32]>` 主密钥派生本次加密专用的 32 字节子密钥：
   `aead_key = HKDF-SHA256(ikm = master_key, salt = hkdf_salt, info = b"deepminecraft.credentials.v1")`
2. **`XChaCha20-Poly1305` 二进制文件格式（45 字节定长头 + 密文与 16 字节认证标签）**：
   ```text
   +---------------+---------------+-------------------+-------------------+---------------------------+
   | Magic (4B)    | Version (1B)  | HKDF Salt (16B)   | Nonce (24B)       | Ciphertext + Poly1305 Tag |
   | b"DMCC"       | 0x01          | OsRng 16 bytes    | OsRng 24 bytes    | XChaCha20-Poly1305        |
   +---------------+---------------+-------------------+-------------------+---------------------------+
   ```
   * 明文载荷为 `BTreeMap<String, SecretValue>` 确定性 UTF-8 JSON；
   * 前 45 字节文件头 `header[0..45]` 原样作为 AEAD 的 **`AAD`（关联认证数据）** 参与完整性签名校验——文件头哪怕被篡改 1 个比特，解密时立刻触发验签失败报错。
3. **防断电写坏原子落盘**：
   写入时先在 `<AppDir>/` 创建显式私有权限（Unix `0600` / Windows 受保护私有 DACL）的临时文件 `credentials.enc.tmp.<pid>` → 写入完整信封 → 调用 `file.sync_all()` 确保落入物理闪存 → 调用 `fs_atomic` 原语原子覆盖 `credentials.enc`（POSIX 补父目录 `fsync`，Windows 走 `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`），断电绝不会把原凭据箱截断成 0 字节空文件。

### 6.4 诚实透明的安全边界说明
* ✅ **稳稳防住的风险**：防硬盘全文扫描搜出明文 Token / API Key；防同台电脑的其他系统登录账号偷看；防玩家打包分享配置、`app.db` 或崩溃报告时意外把密钥传上网；全程零系统密码弹窗。
* ⚠️ **诚实告知的物理边界**：
  1. **不防已攻破当前系统账号的本机木马**：任何免输主密码的桌面软件，只要木马已经用你本人的系统账号权限在后台运行，就能和启动器一样调用 DPAPI 或读取 `0600` 文件；
  2. **换新电脑或重装系统后需重新点一次登录**：因为主密钥绑定本机用户环境，直接把文件夹拷到新电脑时旧 `credentials.enc` 会因缺少原机密钥而无法解开——此时启动器不会报错崩溃，而是温和提示“检测到迁移新设备，请重新登录微软账号 / 重新填写 API Key”，你的所有游戏实例、Mod 和存档 100% 完好如初。

### 6.5 L0 五出口全局脱敏管线顺序与验收测试向量（`SecurityGateway::redact`）

所有流经 **① 游戏日志（实时流与 `game_logs/*.log` 落盘） ② Tool Result（含外置 `cache/artifacts/`） ③ Session JSONL（含 `global_sessions/`） ④ 发往外部 LLM 请求 ⑤ 脱敏崩溃诊断导出包 `.zip`（及 `daemon.log`）** 这 5 个出口的文本，**必须**统一调用 `SecurityGateway::redact(input: &str) -> String`，且全仓库统一使用尖括号分类占位符 **`<REDACTED:...>`**（严禁混用无分类的方括号旧写法）：

#### 1. 严格三阶段流水线执行顺序（严禁颠倒顺序！）
1. **第 1 阶段 · 已登记秘密词典精确替换（按字节长度严格降序 `len DESC` + 最左最长匹配）**：
   * 每当 `credentials.enc` 解密加载、刷新令牌或内核签发运行期 `gui_session_secret` / `confirm_token` / `approval_nonce` 时，将长度 `>= 6` 的秘密原串及其 URL 编码变体（percent-encoded）注册进内存 `AhoCorasick` 自动机（配置 `MatchKind::LeftmostLongest`，词条按明文长度从长到短排列——**防止短密钥先命中切碎包含它的长密钥导致后半截明文泄露！**）；
   * 按登记类别替换为：`<REDACTED:MC_TOKEN>`、`<REDACTED:API_KEY>`、`<REDACTED:PROXY_AUTH>`、`<REDACTED:SESSION_SECRET>`（通用未分类秘密兜底为 `<REDACTED:SECRET>`）。
2. **第 2 阶段 · 正则启发式兜底扫描（拦截玩家手工粘进配置/聊天的未登记野生密钥）**：
   * 命令行启动令牌：`(--accessToken\s+)(\S+)` → `$1<REDACTED:MC_TOKEN>`；
   * Bearer 授权头：`(?i)(Authorization:\s*Bearer\s+)([A-Za-z0-9._\-~+/]+=*)` → `$1<REDACTED:TOKEN>`；
   * 代理账密 URL：`(https?|socks5h?)://([^:/@\s]+):([^@\s]+)@` → `$1://<REDACTED:PROXY_AUTH>@`；
   * 标准三段式 JWT：`eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}` → `<REDACTED:TOKEN>`；
   * 常见 AI Key 前缀：`sk-[A-Za-z0-9_-]{16,}` → `<REDACTED:API_KEY>`。
3. **第 3 阶段 · `<USER_HOME>` 跨编码用户主目录匿名化（防止泄露系统真实姓名/中文路径）**：
   * 放在最后一步执行，防止先替换路径意外截断前两步的长 Token 特征！
   * 启动时读取系统真实主目录（如 Windows `C:\Users\张三`、macOS `/Users/alice`），预构造 **4 种编码变体并按长度降序替换**（Windows / macOS 大小写不敏感匹配，末尾不含路径分隔符以保留后续 `/Library` 或 `\AppData` 结构）：
     1. JSON 转义双反斜杠：`C:\\Users\\张三` → `<USER_HOME>`
     2. URL 编码（UTF-8 percent-encoded，含盘符与空格/汉字）：`C%3A%5CUsers%5C%E5%BC%A0%E4%B8%89` 及 `/Users/%E5%BC%A0%E4%B8%89` → `<USER_HOME>`
     3. 正斜杠形式（JVM / `file://` URI 常见）：`C:/Users/张三` 或 `/Users/alice` → `<USER_HOME>`
     4. 原生反斜杠形式：`C:\Users\张三` → `<USER_HOME>`

#### 2. Wave 0 必过五出口脱敏单测向量表（Test Vectors）
Wave 0 `dmc-kernel` 单元测试必须将下列 6 组输入同时送入全部 5 个出口适配器并断言输出逐字一致：

| 编号 | 测试场景 | 预设环境 / 已登记秘密 | 原始输入文本 | 期望脱敏输出（5 出口完全一致） |
| :--- | :--- | :--- | :--- | :--- |
| **TV-01** | 长短重叠密钥防切碎 | 登记 `API_KEY="sk-abc123"` 与 `SECRET="sk-abc123XYZ999"` | `key=sk-abc123XYZ999` | `key=<REDACTED:SECRET>` |
| **TV-02** | MC 启动参数 + 野生 JWT | 未登记野生令牌 | `--username Steve --accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U` | `--username Steve --accessToken <REDACTED:MC_TOKEN>` |
| **TV-03** | 代理账密与 Bearer 头 | 未登记野生代理 | `proxy=socks5h://vip:MyP@ss!23@127.0.0.1:1080 Authorization: Bearer tok_live_987654321` | `proxy=socks5h://<REDACTED:PROXY_AUTH>@127.0.0.1:1080 Authorization: Bearer <REDACTED:TOKEN>` |
| **TV-04** | Win 原生反斜杠与大小写 | `USERPROFILE=C:\Users\ZhangSan` | `Loading C:\Users\zhangsan\AppData\Roaming\DeepMinecraft\logs` | `Loading <USER_HOME>\AppData\Roaming\DeepMinecraft\logs` |
| **TV-05** | JSON 双反斜杠转义路径 | `USERPROFILE=C:\Users\ZhangSan` | `{"crash":"C:\\Users\\ZhangSan\\Desktop\\hs_err.log"}` | `{"crash":"<USER_HOME>\\Desktop\\hs_err.log"}` |
| **TV-06** | JVM `file://` URL 编码中文主目录 | `USERPROFILE=C:\Users\张三` | `at file:///C:/Users/%E5%BC%A0%E4%B8%89/mods/a.jar` | `at file:///<USER_HOME>/mods/a.jar` |

---

## 7. L0 沙盒路径规范化与防 TOCTOU 句柄门禁（`FsPaths::resolve_in_sandbox`，守住 INV-04）

### 7.1 为什么不能只查 `".."`，也不能校验完只返回裸 `PathBuf`？
* **大白话解释**：AI 工具（`workspace.*`）或整合包脚本读写实例里的文件时，绝对不能让它跑到实例文件夹外面去删你桌面的照片，更不能让它偷偷溜进 `saves/` 删你的命根子存档！但普通字符串检查有 **5 个致命系统暗门**：
  1. **软链接 / 目录联接点暗道（Symlink / NTFS Junction）**：名字叫 `config/pack_link/a.txt`，其实 `pack_link` 指向 `C:\Users\你\Desktop` 或 `../saves`！
  2. **悬空软链接写穿坑（Dangling Symlink）**：如果 `config/ghost_link` 指向沙盒外一个**尚不存在**的文件 `/Users/你/.zshrc_evil`，普通 `exists()` 和 `canonicalize()` 都会报“不存在”；若误当成待新建文件直接 `open(O_CREAT)`，系统会顺着悬空软链接直接写穿到沙盒外！
  3. **待写新文件尚不存在**：AI 新建 `config/create/client.toml` 时 `create/` 还没建，直接对全路径调 `canonicalize` 会报 `NotFound` 罢工。
  4. **大小写伪装绕过存档保护**：Windows（NTFS）和 macOS（默认 APFS）不区分大小写，传 `"Saves/我的世界/level.dat"` 或 `"SAVES/"` 会直接命中真存档！
  5. **TOCTOU 时间差调包计（先验后用竞态）**：如果第 1 毫秒校验完路径安全返回一个裸字符串 `PathBuf`，第 2 毫秒去打开文件前中间目录 `config/sub` 被闪电替换成指向桌面的软链接，裸 `std::fs::File::create(path)` 就会中招写穿！

### 7.2 越沙盒风控统一口径（实例内命令硬拒 vs 宿主机显式命令 L3 审批）
为彻底统一全系统对“越界路径”的处理口径，L0 `SecurityGateway` 将命令严格划分为两类：
* **A 类 · 实例/副本沙盒内命令（`workspace.*`、`mod.*`、`jar.inspect`、快照与 WAL 恢复等）**：
  100% 强制走下方的 `FsPaths::resolve_in_sandbox`——凡试图跳出当前 `<instance_id>/` 或 `<clone_id>/` 根目录的请求，**一律无条件当场硬拦截返回 `SANDBOX_VIOLATION`（绝不弹审批框放行越界！）**；在正式实例沙盒内部命中 `saves/` 则强制升为 **Level 3 极危审批**。
* **B 类 · 显式宿主机系统路径命令（仅限全局设置切换 `DataRoot`、从系统外部路径导入整合包、配置自定义外部 `java_path` 等专用系统指令）**：
  此类命令参数本身就是宿主机路径，**不调** `resolve_in_sandbox`，而是走独立的宿主机风控策略（`HostPathPolicy`）——凡涉及在实例沙盒外写入、迁移或删除系统目录/文件的操作，强制判定为 **Level 3 极危风险**，必须经唯一通过 OS 进程真身核验的桌面 GUI 弹窗确认 `approval_nonce` 方可执行（与 `AGENTS.md` INV-04 完全对齐）。

### 7.3 `FsPaths::resolve_in_sandbox` 与防 TOCTOU 句柄相对执行契约

所有沙盒内文件读写删必须统一通过 `FsPaths` 产出的**已验证目录句柄锚点（`VerifiedSandboxTarget`）**执行，**严禁业务插件拿到路径后自行裸调 `std::fs::open / write / remove_file` 二次解析中间目录**：

```rust
pub enum SandboxKind {
    OfficialInstance, // <DataRoot>/instances/<instance_id>
    IsolatedClone,    // <DataRoot>/clones/<clone_id>
}

pub enum SandboxZone {
    NormalWorkspace,  // 普通可读写区（mods/config/kubejs/PROJECT.md 等，Level 1）
    LaunchHooksOrCfg, // 敏感配置（如 instance.toml 中的 [hooks]，Level 2）
    OfficialSaves,    // 正式实例 saves/ 存档区（大小写不敏感匹配，强制 Level 3 极危！）
    InternalLedger,   // .dmc/snapshots | tx_stage | sessions（禁止普通 workspace.* 直接篡改）
}

/// 绑定已验证父目录句柄的安全沙盒访问凭证（私有构造，杜绝裸 PathBuf 二次打开 TOCTOU）
pub struct VerifiedSandboxTarget {
    parent_dir: SandboxDirHandle, // 已打开并锁定的安全父目录句柄（cap-std::fs::Dir / 平台句柄）
    leaf_name: OsString,          // 清洗完毕的最终单级文件名（不含任何分隔符或 ..）
    pub rel_path: PathBuf,        // 相对于 canon_root 的干净正斜杠相对路径（供审计与 UI 展示）
    pub zone: SandboxZone,        // 命中的安全分区分级
}
```

#### 七步精确校验与句柄相对执行铁律：
1. **第 1 步：输入预检与拦截 Windows 特殊命名空间逃逸**
   * 拒绝空字符串或含 `\0` 空字节的路径；
   * **Windows 专属前置拦截**：当场拒绝任何 UNC 网络共享路径（以 `\\server\share`、`//server/share`、`\\?\UNC\` 开头，防止触发远程 SMB 连接泄露系统凭据）、设备命名空间（`\\.\`）、非磁盘 Verbatim 前缀，以及带冒号 `:` 的 NTFS 备用数据流（Alternate Data Streams，如 `a.toml:evil`）或驱动器相对路径（如 `C:foo`）。
2. **第 2 步：规范化沙盒根目录（`canon_root`）并打开根锚点句柄 `root_dir_fd`**
   * 对 `sandbox_root` 执行 `std::fs::canonicalize`，通过 `strip_win_verbatim_disk_prefix` 将 Windows 返回的 `\\?\D:\...` 统一还原为标准盘符形式 `D:\...` 作为比对基准 `canon_root`（确认非 UNC），并打开锚定该物理目录的句柄 `root_dir_fd`（POSIX `O_RDONLY | O_DIRECTORY | O_NOFOLLOW` / Windows `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` 复核 `GetFinalPathNameByHandleW`）。
3. **第 3 步：拼接输入并词法拦截越界 `..`**
   * 将全平台输入中的 `\` 与 `/` 统一拆分为路径组件：
     * 若输入为绝对路径：剥离可选的 `\\?\` 后，必须按 `Path::components()` 前缀匹配 `canon_root`，否则立即返回 `SANDBOX_VIOLATION`；提取相对后缀组件；
     * 遍历相对路径组件：忽略 `.`（`CurDir`）；**一旦遇到任何 `..`（`ParentDir`），直接拒绝并返回 `SANDBOX_VIOLATION`**；
     * 校验每个 `Normal` 组件：全平台禁止空段，Windows 额外禁止尾随空格/句点及保留设备名（`CON`、`PRN`、`AUX`、`NUL`、`COM1`..`COM9`、`LPT1`..`LPT9`，忽略大小写及扩展名如 `NUL.txt`）。
4. **第 4 步：支持“目标尚不存在”的逐级向上回溯 + 悬空软链接猎杀**
   * 设待检路径 `cursor = canon_root.join(&clean_rel_path)`，新建空栈 `uncreated_tail: Vec<OsString>`；
   * 循环检查不跟随软链接的 `std::fs::symlink_metadata(&cursor)`（**严禁用跟随软链接的 `Path::exists()`！**）：
     * 若返回 `Err(ErrorKind::NotFound)`：该级物理真不存在 → 将 `cursor.file_name()` 压入 `uncreated_tail`，令 `cursor = cursor.parent()` 继续向上找最近已存在祖先；
     * 若返回 `Ok(_meta)`（磁盘已有该目录项，含真文件/目录或软链接/Junction）：
       * 对其调用 `std::fs::canonicalize(&cursor)`：
         * **若 `symlink_metadata` 成功但 `canonicalize` 报 `NotFound`** → 抓获**悬空软链接 / 失效 Junction（Dangling Symlink）**！为防止 `open(O_CREAT)` 写穿沙盒，**无条件当场返回 `SANDBOX_VIOLATION`**！
         * 若 `canonicalize` 成功得到 `canon_ancestor` → 剥离 Windows `\\?\` 前缀（跳往 UNC 同样拒绝），进入第 5 步。
5. **第 5 步：祖先物理边界断言与安全回拼**
   * 按 `Path::components()` 组件级前缀断言 **`canon_ancestor.starts_with(&canon_root)`**（**严禁用字符串 `str::starts_with`**，防止 `/instances/inst_1` 误放行 `/instances/inst_10`！），不满足立即返回 `SANDBOX_VIOLATION`；
   * 将 `uncreated_tail` 中的干净 `Normal` 组件逆序拼回 `canon_ancestor` 得到 `resolved`。
6. **第 6 步：大小写不敏感锁定正式存档 `saves/`（100% 触发 Level 3 极危保护）**
   * 取 `rel_path = resolved.strip_prefix(&canon_root)` 的第 1 个路径组件 `first_seg`：
   * 当 `sandbox_kind == SandboxKind::OfficialInstance` 时：
     * **大小写不敏感匹配 `saves`**：计算 `first_seg.to_string_lossy().to_ascii_lowercase() == "saves"`——无论传 `saves/`、**`Saves/`、`SAVES/`、`sAvEs/`** 还是沙盒内指向 `../saves` 的软链接，**100% 命中 `SandboxZone::OfficialSaves`**！普通 `workspace.*` 写删直接拒绝；存档删除/覆写指令强制进入 **Level 3 唯一受信 GUI `approval_nonce` 审批**（死守 INV-04）；
     * **内部账本保护**：若 `first_seg`（忽略大小写）为 `".dmc"` 且第 2 个组件为 `snapshots`、`tx_stage` 或 `sessions`（非 `PROJECT.md`），标记为 `SandboxZone::InternalLedger`，禁止通用 `workspace.*` 直接覆写或删除。
7. **第 7 步：基于句柄相对原语（Handle-Relative I/O）执行最终敏感读写删，彻底消灭 TOCTOU**
   * 对于写文件、创建目录、原子重命名与删除操作，内核从 `root_dir_fd` 出发沿相对段步进（或使用 `cap-std::fs::Dir` 沙盒句柄集）：
     * **POSIX（macOS / Linux）**：每级中间目录用 `openat(fd, seg, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` 步进（缺省待建新子目录用 `mkdirat` 后再 `openat`），最终在已锁定的 `parent_fd` 上直接调用 `openat(parent_fd, leaf, O_WRONLY | O_CREAT | O_NOFOLLOW, ...)`、`renameat`、`unlinkat`——任何中途被偷偷调包塞入的软链接都会在内核态当场触发 `ELOOP` 被拒为 `SANDBOX_VIOLATION`！
     * **Windows（NTFS）**：逐级打开/创建目标目录与文件句柄时携带 `FILE_FLAG_OPEN_REPARSE_POINT`（拒绝透明穿越 NTFS Junction / Symlink；超 248 字符路径底层自动冠上 `\\?\`），并在执行实际写入或 `SetFileInformationByHandle` 删除前，对**已打开句柄本身**调用 `GetFinalPathNameByHandleW` 做最终物理前缀复核（`handle_canon.starts_with(&canon_root)` 且重新核对 `OfficialSaves` 分区），不匹配立即关闭句柄并报错 `SANDBOX_VIOLATION`，真正做到“校验的句柄就是操作的句柄”，零时间窗逃逸！
