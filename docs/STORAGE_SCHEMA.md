---
doc_id: storage-schema
title: 文件目录树、SQLite 表结构与防断电事务规格
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-kernel, dmc-plugins-infra, dmc-plugins-mc, dmc-plugins-content, dmc-harness]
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
* Linux：`${XDG_DATA_HOME:-~/.local/share}/deep-minecraft/`
  > **单实例锁固定锚点铁律（P0-3）**：无论什么系统，全局排他锁文件 **`daemon.lock` 永远固定在 `<AppDir>/run/daemon.lock`**（Linux 下**绝不**随 `$XDG_RUNTIME_DIR` 有无而搬移锁路径，防止桌面窗口与无 `$XDG_RUNTIME_DIR` 的 SSH/纯终端各自拿到不同锁却同时写同一个 `app.db` 引发脑裂！）。Linux 的本地 Socket 若优先建在 `$XDG_RUNTIME_DIR/deep-minecraft/daemon.sock`，塔台获锁后立即通过 `fs_atomic` 将实际监听地址写入 `<AppDir>/run/daemon.endpoint`（权限 `0600`）供所有客户端统一发现。

```text
<AppDir>/
├── config.toml                # 全局设置（记录大硬盘数据根目录位置、主题、代理、AI 熔断上限等）
├── plugins.toml               # 玩家手动开关过的插件配置（与设置页同步）
├── app.db                     # SQLite 主数据库（11 张核心表：实例、账号、词典、口令、活跃进程、事务账本等）
├── credentials.enc            # 本地加密凭据载荷（HKDF-SHA256 + XChaCha20-Poly1305 密文信封）
├── credentials.key            # [仅 macOS/Linux] 32 字节随机主密钥（强制 0600 权限，放宽即拒载）
├── credentials.key.dpapi      # [仅 Windows] DPAPI + 显式唯一本人 SID 私有 DACL 主密钥（零弹窗）
├── global_sessions/           # 全局主会话（不绑定单一实例的跨包整理/引导对话）JSONL 日记（已脱敏）
│   └── <session_id>.jsonl
├── tool_catalogs/             # 按内容寻址持久化的冻结工具集字节（保障跨重启/升级 Resume 100% 稳定前缀）
│   └── <tools_sha256>.json
├── run/
│   ├── daemon.lock            # 跨平台固定单实例排他锁（永远锚定 <AppDir>/run/，绝不飘移）
│   ├── daemon.endpoint        # 记录当前活塔台实际监听的 Socket / Pipe 地址（0600 原子写入）
│   └── daemon.sock            # 默认本地通信套接字（Linux 有 $XDG_RUNTIME_DIR 时实体置于该运行目录）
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
    ├── artifacts/             # 超 8–12 KB 工具大输出外置只读文件（<session_id>/<artifact_id>.txt，由 artifact.read 分页回读）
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

* **精确同步与递增契约（由 L0 固定地基 `InstanceCoordinator` 唯一收口所有写入！）**：
  1. **统一写入所有权与递增范围（P0-2）**：
     为杜绝多个插件各自直接写磁盘导致批量更新失败无法整批回退，**所有针对正式实例的文件与配置修改（`apply_clone`、`snapshot_rollback`、`batch_mod_mutation`、`single_file_edit`）均必须向 L0 不可热卸载的 `InstanceCoordinator::execute_mutation_plan(&guard, plan)` 提交统一 `FileMutationPlan` 走防断电 WAL 事务执行**（`&InstanceWriteGuard` 构造器为 `dmc-kernel` 内部私有，只能由 `InstanceCoordinator` 在核验 `active_runs` 无游戏占用且健康态为 `Ready` 后签发）：
     * 安装、删除、替换、批量更新、0 AI 补前置或启停 Mod（`batch_mod_mutation`）；
     * 修改 `instance.toml` 配置或通过 `workspace.*` 在正式实例内读写删单文件（`single_file_edit`）；
     * 合并测试副本（`apply_clone`）；
     * 回滚历史快照（`snapshot_rollback`）及崩溃恢复自动回退（Crash Recovery）。
     > **关键铁律**：即便执行了 `snapshot_rollback` 把 `instance.toml` 和 Mod 还原回了三天前的旧状态，SQLite 中的 `mutation_rev` **依然是 `+1` 递增（绝不倒退回三天前的旧数字）**！因为“回滚”本身就是一次新的正式实例写入，递增后能让回滚前残留的其他旧聊天撤回卡片全部自动失效置灰。
     > *注：纯只读操作、创建/修改隔离副本 `clones/<clone_id>`、或正常启动/退出游戏更新 `active_runs` 与累加 `play_time_sec` / `last_played_at`，**不递增** `mutation_rev`。*
  2. **统一 WAL 事务与启动四重对账闭环**：
     * **统一 WAL 事务收尾（覆盖全部 4 类 `kind`）**：所有正式实例修改统一经历第 4.3 节 `PREPARING → APPLYING → DONE`（单文件修改亦生成轻量单条目 `tx_plan.json` 保障写前预登记与断电可回退）；文件替换与涉及变动的父目录 `fsync` 全部完成后，重新解析磁盘上最新的 `instance.toml` 并重算 `content_fingerprint`，与 `UPDATE instance_transactions SET state = 'DONE'`（及 `command_executions.after_mutation_rev`）放在**同一个 SQLite `FULL` 事务**内刷新 `instances` 表并令 `mutation_rev = mutation_rev + 1`。
     * **WAL 崩溃恢复回退**：经 Phase 0 全量预检通过后回退文件及父目录 `fsync`，重新读取磁盘上的 `instance.toml` 与最新 `content_fingerprint` 刷新 `instances` 表，并令 `mutation_rev = mutation_rev + 1`。
     * **塔台启动全量对账与自愈扫描（Startup Reconcile：活跃进程 → 烂尾事务 → 目录指纹 → 只读自愈）**：
       塔台启动对外服务前按严格先后顺序执行：
       1. **脱管游戏进程优先对账（`active_runs`，详见第 5.4 节）**：核查是否有塔台退出期间仍在后台运行的 Minecraft JVM；凡存活或身份无法确认（Indeterminate）的实例立即锁定为运行占用态（`INSTANCE_BUSY`），严禁后续任何自动恢复或外部请求误改正在玩的游戏目录！
       2. **未完结 WAL 事务恢复（详见第 4.3 节）**；
       3. **受管目录树轻量指纹（`content_fingerprint`）巡检**：对每个无锁实例收集 `instance.toml` 及 `mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`resourcepacks/`、`shaderpacks/` 下所有受管条目的 `(规范化相对路径, size_bytes, mtime_ns)` 排序计算 `SHA-256`（千级文件仅需 `1~3ms`）：
          * 磁盘有合法实例但 SQLite 无记录 → 自动计算 `content_fingerprint` 并 `INSERT` 入库（初始 `mutation_rev = 0`）；
          * 磁盘 `instance.toml` **或实时 `content_fingerprint` 与库中不一致**（如玩家关着启动器手工拖删了 Mod 或改了配置）→ **以磁盘现状为准** `UPDATE` 刷新 `instances` 字段与 `content_fingerprint`，并强制执行 **`mutation_rev = mutation_rev + 1`**（守死 INV-08）；
          * SQLite 有记录但磁盘目录已被手工删除（且无活跃进程与未决事务）→ 清理 SQLite 孤儿行；
       4. **只读大包属性幂等自愈（防强杀漏锁，详见第 4.2 节）**：核验正式实例 `mods/`、`resourcepacks/`、`shaderpacks/` 下所有 `.jar`/`.jar.disabled`/`.zip` 普通文件的操作系统只读保护位，若缺失立即幂等补回。
  3. **INV-08 连续同轮修订段与防误撤玩家改动契约（P0-1 对齐）**：
     * **防交错写误伤**：若 AI 在本轮第 1 次写把修订号从 `10 → 11`，中途玩家用 CLI 改了配置变成 `12`，AI 第 2 次写变成 `13`——此时第 11 与第 13 次之间夹杂了非本轮写者，**绝对禁止把整轮合并撤回到 10（否则会把玩家第 12 次修改一起吞掉！）**！因此会话 `turn_snapshot_ref` 记录连续同轮修订锚点 `{ snapshot_id, instance_id, base_rev, last_rev, interrupted_by_external_write, target_fingerprints }`：同轮后续写合并前强校验 `before_rev == turn_ref.last_rev`，一旦检测到中间穿插了其他写者，立刻落盘 `interrupted_by_external_write = true` 切断合并撤回锚点并将卡片置灰提示「本轮期间检测到其他修改，为防误删已停用一键撤回，可前往快照历史按需恢复」；
     * **执行撤回前锁内双重复核**：点击「↩ 撤回本次修改」时，必须在持有 `&InstanceWriteGuard` 锁内同时核验 `!turn_ref.interrupted_by_external_write`、`current_instance.mutation_rev == turn_ref.last_rev`、健康态为 `Ready`、且本次回滚涉及的所有目标路径状态与 `target_fingerprints: BTreeMap<String, Option<String>>` 完全一致（`Some(sha256)` 要求文件仍存在且哈希吻合；`None` 要求路径仍不存在，防止静默覆盖玩家新建的同名文件），彻底守住玩家手改内容零丢失。

---

## 3. 轻量快照 + 本地回收区：断网和绝版 Mod 也能 100% 撤回

### 3.1 快照里只存几 KB 的清单，不浪费硬盘
每张快照的 `manifest.json` 只记下「当时有哪些 Mod、各自是否启用、文件指纹（SHA256）是什么、网上下载地址在哪（玩家自己拖的本地文件写 `null`）」以及一份压得很小的配置文件压缩包 `configs.tar.zst`。

### 3.2 本地回收区怎么守住你的绝版本地 Mod？
1. **绝不直接粉碎旧文件**：不管是删 Mod、升级替换，还是应用副本变更，被换下的旧文件都会先用同盘原子重命名（0 毫秒不拷贝）放进 `<DataRoot>/trash/blobs/<sha256>_<ulid>.bin`，Mod 文件同步在 `trash_entries` 登记。
2. **智能腾空间（优先保绝版 + 锁死在途与待修复事务底牌）**：
   * 回收区默认上限 **2 GB**、保留 **14 天**；
   * 清理淘汰排序 SQL 严格按 `ORDER BY has_remote_source DESC, created_at ASC` 执行：**先清理网上随时能重新下载的旧 Mod（`has_remote_source = 1`），把玩家手工拖进去、网上买不到下不到的本地绝版 Mod（`has_remote_source = 0`）死保到最后！**
   * **在途与故障待决事务豁免铁律**：任何正被未完结或待人工处置的 WAL 事务（**`instance_transactions.state IN ('PREPARING', 'APPLYING', 'RECOVERY_FAILED')`**）引用的 `trash_blob`，在 2 GB / 14 天淘汰扫描中**绝对禁止清理**，确保恢复失败现场引用的全部备份在玩家完成人工处置前 100% 完好留存！
3. **回滚前的「先查齐再动手」检查（Pre-flight Check）**：
   * 点回滚时，在动你任何文件之前，系统先检查目标快照里缺的每一个 Mod 指纹，看看能不能从本地回收区或联网下载地址找齐；
   * 万一发现有**既被回收区清掉、又没有网上下载地址的本地绝版 Mod**，系统**一字节都不动**，直接返回 `ROLLBACK_MISSING_FILES` 列出缺失清单，让你自己选「算了不回滚」还是「跳过这几个缺的，恢复其余文件」；
   * 查齐之后才走第 4.3 节的 WAL 防断电事务把 Mod（优先从回收区 0 毫秒还原，断网照样行）和配置文件完整复原。

---

## 4. 隔离测试副本、跨平台硬链接避坑与防断电崩溃恢复

### 4.1 建一个 1 GB 大整合包的测试副本，怎么做到又快又安全？（含默认禁钩子与威胁边界）
副本建在 `<DataRoot>/clones/<clone_id>/`，内含 `clone_meta.json`（记下源 `instance_id`、创建时的 `base_mutation_rev` 以及创建瞬间原实例所有白名单文件的 SHA256 指纹，防止后面合并撞车）：
1. **只读大包目录（仅限不可变资产：`mods/*.jar`、`resourcepacks/*.zip`、`shaderpacks/*.zip`）**：
   * macOS (APFS) / Linux (Btrfs·XFS) 直接用系统级 **写时复制（CoW，`clonefile`/`FICLONE`）**——几毫秒建好，不占额外硬盘，写文件时内核自动分家；
   * Windows (NTFS) / Linux (ext4) 等无 CoW 的系统，硬链接**严格仅限于上述只读大包**，并加上操作系统只读保护位（POSIX `0444` / Windows `FILE_ATTRIBUTE_READONLY`）；内核替换或删 Mod 一律走新建临时文件 + 原子替换或移除链接，**严禁原地 `open(O_WRONLY)` 修改任何 `.jar`/`.zip`**（INV-06）。
2. **可变资产 100% 独立拷贝 + 事前磁盘空间预检**：
   * 凡在试启动期间可能被 JVM、加载器或 Mod 写入/改写的可变资产——包括 **`instance.toml`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`options.txt`、`servers.dat` 等全部可变文件**——在无 CoW 平台上**必须 100% 独立物理拷贝到副本**，绝不共享底层 inode/MFT；
   * **空间预检铁律**：动手建副本前，先统计待独立拷贝可变资产总字节数并预留至少 `+ 256 MiB` 运行日志余量，校验 `<DataRoot>` 分区可用空间充足（不足立即报错 `DISK_FULL` 零残留退出）。
3. **默认强制禁用宿主机钩子（`[hooks]` 清空）与绝对隔离禁区**：
   * **默认禁钩子（防外部脚本写穿）**：生成副本 `instance.toml` 及 `mc.launch` 启动副本（`is_clone = 1`）时，**默认强制清空并禁用 `[hooks]`（`pre_launch = ""`、`post_exit = ""`）**，防止正式实例挂接的宿主机脚本在试跑时被触发而意外修改外部目录；
   * **绝对隔离禁区**：`saves/`（正式存档）、`logs/`、`.dmc/sessions/`、`.dmc/snapshots/`、`.dmc/tx_stage/` **彻底不进副本**！副本在「应用合并」或「丢弃」或事务中断收尾后立即删除（用完即焚）。
4. **诚实安全威胁边界声明**：
   * 隔离副本承诺的是 **「正常整合包调优与 AI 试错场景下的文件级防误改与防半残崩溃隔离」**（AI 配错参数、换错 Mod 版本或游戏启动崩掉绝不污染正式实例与正式存档）；
   * 由于试启动的 Minecraft JVM 与内部 Mod 仍以当前登录用户的普通系统进程权限运行，**副本机制并非防御恶意木马 Mod（Untrusted Malware）的操作系统级进程沙箱**（若未来需承诺安全试跑不可信来源整合包，须另立 OS 进程级沙箱门禁）。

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
  * 先通过 L0 `InstanceCoordinator`（核查内存与 `active_runs` 占用表）确认目标实例当前**没有**正在运行的 MC 游戏进程（若是真正在玩游戏，立刻报 `INSTANCE_BUSY` 不瞎等）；
  * 在执行同卷移动覆盖或删除文件遇到瞬态占用错误（Windows `ERROR_SHARING_VIOLATION (32)` 或瞬态 `ERROR_ACCESS_DENIED (5)`）时，按 **`50ms → 100ms → 200ms → 400ms`** 执行最多 **4 次指数退避异步重试**（累计最长等待 750ms）；4 次后仍被外部进程死锁才返回明确 IO 错误。

#### 坑点三：真断电下的跨平台原子替换、父目录刷盘原语（`fs_atomic`）与跨卷持久性边界
所有关键文件写入与 WAL 事务替换严禁裸调省略目录刷盘的 `std::fs::rename`，统一走 `dmc-kernel::fs_atomic` 原语：
* **POSIX（macOS / Linux）**：① 临时文件写完执行 `tmp_file.sync_all()`（刷文件数据与 inode）；② 调用 `renameat`（句柄相对原语）原子替换目标；③ **必须打开变动目标的父目录句柄执行 `parent_dir.sync_all()`（父目录 `fsync` 铁律）**，确保目录项变更本身落入物理闪存，防止物理掉电后目录项回退导致与 SQLite 账本错位！
* **Windows（NTFS）**：① 临时文件写完执行 `FlushFileBuffers`（`sync_all()`）；② 统一调用 Win32 **`MoveFileExW(src, dst, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`**（同目录单配置热替换亦可用 `ReplaceFileW`），强制带 `MOVEFILE_WRITE_THROUGH` 将重命名目录元数据直刷目标卷磁盘后再返回。
* **跨卷掉电边界诚实说明与双层验收契约**：当 `<AppDir>/app.db`（系统盘）与 `<DataRoot>`（数据盘）分属两块不同物理卷/磁盘控制器时，Windows `MOVEFILE_WRITE_THROUGH` 与 SQLite `PRAGMA synchronous = FULL` 各自保证单卷持久化，但**操作系统并不提供跨两个独立卷目录项与 SQLite WAL 之间的硬件级两阶段原子提交证明**。因此系统依靠下方「严格偏序刷盘 + Phase 0 全量材料预检与三分哈希比对」实现跨卷崩溃收敛，并在工程验收中将 **「进程强杀崩溃（`kill -9` / `TerminateProcess`）」** 与 **「虚拟机/实机卷掉电故障注入」** 作为两个独立测试层级分别验证。

### 4.3 L0 统一事务执行器、`tx_plan.json` 与 Phase 0 预检幂等恢复算法（守住 INV-06 / INV-07）

* **大白话解释**：
  无论是合并测试副本（`apply_clone`）、回滚历史快照（`snapshot_rollback`）、批量更新/0 AI 补前置 Mod（`batch_mod_mutation`），还是单文件编辑（`single_file_edit`），**全部收口到 L0 不可热卸载的 `InstanceCoordinator` 走同一套三步防断电账本**（绝不允许批量更到第 2 个 Mod 失败时留一半新一半旧）！更关键的是堵死四个连环坑：
  1. **脏新增文件坑**：断电前刚新塞进去的新 Mod 和新配置文件，恢复时必须精准清除；
  2. **先删后崩破坏现场坑**：如果恢复器一上来先把第 1 个文件删了，走到第 5 个文件才发现回收区备份丢了，现场就被恢复器自己改残了！所以**动手改任何一字节前，必须先做一遍“Phase 0 全量材料预检”**；
  3. **误删玩家外部文件坑**：如果断电后玩家自己往文件夹里放了一个同名但内容不同的重要文件（`unknown_hash`），恢复器绝不能闭眼覆盖或删除，必须**当场停手保全现场**转入 `RECOVERY_FAILED` 交玩家定夺；
  4. **二次断电坑**：恢复期间全程保留回收区底牌不删，直到整包 100% 复原完才结账——连拔十次电源照样幂等还原，且测试副本一律**当场焚毁零残留（INV-06）**！

#### 1. `tx_plan.json` 精确格式契约
落盘路径：`<DataRoot>/instances/<instance_id>/.dmc/tx_stage/<tx_id>/tx_plan.json`（`kind` 覆盖 `'apply_clone' | 'snapshot_rollback' | 'batch_mod_mutation' | 'single_file_edit'`，`trash_blob` 严格统一为 `<64位小写hex sha256>_<26位ULID>.bin`）：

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
   * 持有 `InstanceCoordinator` 签发的 `&InstanceWriteGuard`，校验 `active_runs` 无活跃进程（非 `INSTANCE_BUSY`）、无 `RECOVERY_FAILED` 挂起故障、基线修订号无冲突（非 `CLONE_BASE_CONFLICT`）、同分区剩余空间充足；
   * 给当前正式实例生成前置快照 `pre_snapshot_id`（单配置微改亦留存轻量回退备份）；
   * 在 SQLite（`synchronous = FULL`）插入 `instance_transactions(kind = ..., state = 'PREPARING', stage_dir = ..., idempotency_key = ...)`；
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
     3. 若携带 `idempotency_key`，在删除 `<stage_dir>/tx_plan.json` **之前**，从 `tx_plan.json` 提取本次事务各路径写后目标状态（`add`/`replace` 记 `Some(new_sha256)`，`delete` 记 `None`）按 `BTreeMap<String, Option<String>>` 序列化为 JSON，同步更新 `command_executions` 为 `'SUCCEEDED'`，一并写入脱敏 `result_json`、`snapshot_id = tx.pre_snapshot_id`、`after_mutation_rev` 与 **`target_fingerprints_json`**（确保 Harness Resume 重建 `turn_snapshot_ref.target_fingerprints` 时永远拥有权威持久化数据源，绝不依赖即将清理的 `tx_plan.json`）；
   * 释放数据库事务后，删除 `<stage_dir>` 暂存区；若关联 `clone_id IS NOT NULL`，**立即调用安全副本销毁彻底删除 `<DataRoot>/clones/<clone_id>/`（严守 INV-06 用完即焚）**！

#### 3. 启动自动救场：Phase 0 全量预检 + 三分哈希保全现场 + 幂等恢复算法
每次塔台启动在完成 `active_runs` 存活进程对账后（若目标实例有存活或存疑 JVM 则暂缓恢复并保持运行锁），对扫描到的未完结事务（`state IN ('PREPARING', 'APPLYING')`）执行：
1. **锁死实例防误开**：立即在内存中将该 `instance_id` 标记为 **`RECOVERING`**（任何 `mc.launch` 或写操作秒回 `INSTANCE_RECOVERING`）。
2. **分支 A：账本停在 `PREPARING`**：
   * 正式实例一字节未动！删除 `stage_dir` 目录；**若 `clone_id IS NOT NULL`，立即彻底删除 `<DataRoot>/clones/<clone_id>/`（INV-06）**；在 SQLite 将 `instance_transactions.state` 更新为 `'ROLLED_BACK'`（若关联 `command_executions.status == 'RUNNING'` 同步标为 `'ROLLED_BACK'` + 脱敏 `error_json`），解除 `RECOVERING` 锁。
3. **分支 B：账本停在 `APPLYING`（先做 Phase 0 全量只读预检，再做 Phase 1 幂等还原）**：
   * **Phase 0 · 全量恢复材料核验与磁盘内容三分预检（未全绿前一字节不动！）**：
     1. 只读加载并校验 `<stage_dir>/tx_plan.json` 合法性及前置快照 `pre_snapshot_id` 元数据可读；
     2. 遍历全部 `ops`，在不改动任何正式实例文件的前提下，对每条 `<instance>/<rel_path>` 当前磁盘状态严格按 SHA-256 划分为三类：
        * **`matches_old_hash`（已处于旧态）**：对 `delete`/`replace` 当前文件存在且 SHA-256 == `old_sha256`；对 `add` 当前路径物理不存在；
        * **`matches_new_hash`（确系本事务在途产物）**：对 `add` 当前文件存在且 SHA-256 == `new_sha256`；对 `replace` 当前文件存在且 SHA-256 == `new_sha256`，或目标刚移入 `trash_blob` 当前为空缺；对 `delete` 当前路径已移空；
        * **`unknown_hash`（未知内容 / 外部人工改动或损坏）**：例如 `add` 位置躺着 SHA-256 != `new_sha256` 的文件，或 `replace`/`delete` 位置躺着既不等于 `old_sha256` 也不等于 `new_sha256` 的文件！
     3. 同时对所有非 `matches_old_hash` 的 `delete`/`replace` 项，核验其恢复材料（`<DataRoot>/trash/blobs/<trash_blob>` 或 `configs.tar.zst` 内对应备份）**100% 物理存在且实测 SHA-256 == `old_sha256`**；
     4. **Phase 0 门禁裁决**：只要任意一项出现 **「恢复材料缺失/哈希不符」** 或 **「当前磁盘命中 `unknown_hash`」**，**严禁删除或覆盖任何正式实例文件！立即跳入下方分支 C 保全完整现场并落盘 `RECOVERY_FAILED`**！
   * **Phase 1 · 幂等可重入执行还原（仅 Phase 0 100% 全绿放行后执行，连断十次电仍收敛）**：
     * 清理正式实例内残留的我方 `<rel_path>.recover.tmp` 临时文件（若有）；
     * 对 `op == "add"`：`matches_old_hash` 直接跳过；`matches_new_hash` 清只读后调 `remove_file_with_backoff` 删除该新增文件并自底向上回收变空的子目录；
     * 对 `op == "delete"` 或 `op == "replace"`：`matches_old_hash` 仅补齐 `old_readonly` 后跳过；`matches_new_hash`（或空缺）则**保留 `trash_blob` 原件不动**，在同目录生成 `<rel_path>.recover.tmp`（硬链接/CoW 或拷贝 + `sync_all()` 验完 `old_sha256` 设好 `old_readonly`），若目标在 Windows 上存在且只读则短暂清只读后，立即调 `fs_atomic` 原语原子覆盖回原位；
     * 全部 `ops` 还原完毕并对变动父目录统一 `fsync` 后，在单次 SQLite `FULL` 事务中更新 `instances`（重算 `content_fingerprint` 并令 **`mutation_rev = mutation_rev + 1`**）、将 `instance_transactions.state` 置为 `'ROLLED_BACK'`（关联 `command_executions` 置 `'ROLLED_BACK'`）；随后清理冗余 `trash_entries`、删除 `<stage_dir>`、**若 `clone_id IS NOT NULL` 立即彻底焚毁 `<DataRoot>/clones/<clone_id>/`（INV-06）**，解除 `RECOVERING` 锁。
4. **分支 C：保全现场转入持久化故障态 `RECOVERY_FAILED`（防误删未知文件、防死卡 `RECOVERING`、锁死回收区底牌）**：
   * 当 Phase 0 发现备份缺损或 `unknown_hash`（或 Phase 1 遭遇硬件 I/O 故障）时，**立即中止改动保留全部正式实例文件与 `<stage_dir>/tx_plan.json` 现场**，若 `clone_id IS NOT NULL` 仍立即销毁隔离副本 `<DataRoot>/clones/<clone_id>/`（INV-06），在 SQLite 将 `instance_transactions.state` 持久化更新为 **`'RECOVERY_FAILED'`** 并写入脱敏诊断 `failure_reason`（关联 `command_executions` 置 `'FAILED'` + `error_json`），**释放内存 `RECOVERING` 锁**；
   * 处于 `'RECOVERY_FAILED'` 期间，该事务 `tx_plan.json` 引用的所有尚存 `trash_blob` 均受 §3.2 GC 豁免锁死保护（绝不被回收区自动清理淘汰）；此后对该实例的启动或常规写请求统一返回 **`RECOVERY_FAILED`**（列出具体缺失备份或命中 `unknown_hash` 的文件清单，直到玩家在 GUI 故障向导中显式选择「保留当前未知文件解锁实例」或「指定其他完好快照重置」后方才结账释放）。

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

### 5.3 11 张核心表与触发器完整定义（`0001_init.sql` 基准契约）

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

-- 4. AI 模型配置表（支持存多套配置，区分主思考/轻量模型及思考链跨轮回放策略）
CREATE TABLE ai_profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    base_url TEXT NOT NULL,
    model_id TEXT NOT NULL,
    cred_key TEXT NOT NULL,          -- API Key 存在 credentials.enc
    role TEXT NOT NULL DEFAULT 'primary' CHECK (role IN ('primary', 'lightweight', 'custom')),
    context_window INTEGER NOT NULL DEFAULT 65536,
    reasoning_replay_policy TEXT NOT NULL DEFAULT 'auto' CHECK (
        reasoning_replay_policy IN ('auto', 'preserve_across_turns_with_tools', 'current_user_turn_only', 'omit')
    ),                               -- 对齐 HARNESS_SPEC.md ReasoningReplayPolicy（'auto' 按模型/供应商自动适配）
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
    status TEXT NOT NULL CHECK (status IN ('RUNNING', 'SUCCEEDED', 'FAILED', 'ROLLED_BACK')),
    result_json TEXT,                 -- SUCCEEDED 时已脱敏的返回载荷 JSON
    error_json TEXT,                  -- FAILED / ROLLED_BACK 时已脱敏的 DmcError JSON 载荷
    snapshot_id TEXT,                 -- 对应的前置快照号（若有）
    after_mutation_rev INTEGER,       -- 正式实例写入提交后的 instances.mutation_rev（供重建 turn_snapshot_ref）
    target_fingerprints_json TEXT,    -- 写后逐路径目标指纹 BTreeMap<String, Option<String>> JSON（WAL DONE 删 tx_plan 前持久落库）
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_cmd_exec_created ON command_executions(created_at);
CREATE INDEX idx_cmd_exec_instance ON command_executions(instance_id);

-- 10. L0 统一防断电文件事务账本（所有正式实例文件修改统一经 InstanceCoordinator 登记；直接以 idempotency_key 外键关联 command_executions 主键，不另设冗余代理键 command_execution_id）
CREATE TABLE instance_transactions (
    tx_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('apply_clone', 'snapshot_rollback', 'batch_mod_mutation', 'single_file_edit')),
    state TEXT NOT NULL CHECK (state IN ('PREPARING', 'APPLYING', 'DONE', 'ROLLED_BACK', 'RECOVERY_FAILED')),
    pre_snapshot_id TEXT,
    stage_dir TEXT NOT NULL,
    clone_id TEXT,
    idempotency_key TEXT REFERENCES command_executions(idempotency_key) ON DELETE SET NULL, -- 直接关联 command_executions(idempotency_key) 主键，无独立 command_execution_id 列
    failure_reason TEXT,             -- 仅 state = 'RECOVERY_FAILED' 时记录已脱敏诊断摘要
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_inst_tx_active ON instance_transactions(instance_id, state);
CREATE INDEX idx_inst_tx_idem ON instance_transactions(idempotency_key);

-- 11. 活跃脱管游戏进程持久化登记表（防塔台意外退出重启后丢失 JVM 占用状态导致误写运行中实例）
CREATE TABLE active_runs (
    run_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,        -- 所属正式实例 ID（跑副本时亦记源实例 ID 供溯源）
    is_clone INTEGER NOT NULL DEFAULT 0 CHECK (is_clone IN (0, 1)),
    clone_id TEXT,                    -- is_clone = 1 时记录 <clone_id>，否则 NULL
    state TEXT NOT NULL CHECK (state IN ('STARTING', 'RUNNING', 'EXITED')),
    pid INTEGER,                      -- state = 'RUNNING' 时记录 OS 进程 PID
    proc_start_time_ns INTEGER,       -- OS 内核记录的该进程精确启动时间戳（防 PID 循环复用误判！）
    log_rel_path TEXT,                -- 归属的脱敏日志相对路径（如 .dmc/game_logs/<run_id>.log）
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_active_runs_inst_state ON active_runs(instance_id, state);
CREATE INDEX idx_active_runs_clone_state ON active_runs(clone_id, state);
```

### 5.4 `active_runs` 脱管 JVM 进程登记与塔台重启对账契约（P0-3）
* **大白话原因**：Minecraft（Java 进程）是独立脱管运行的，就算后台塔台崩了重启，你的游戏也不会闪退。但如果新醒来的塔台看自己内存里是空的，误以为“现在没人玩游戏”，放行了回滚快照或批量改 Mod，就会直接把正在跑的游戏改崩！
* **精确两步登记与重启对账铁律（由 L0 `InstanceCoordinator` 独占执掌）**：
  1. **拉起前先占坑（`STARTING`）**：`mc.launch` 调用系统 `spawn` 拉起 JVM **之前**，先在 `InstanceCoordinator` 内存与 `active_runs` 表持久化写入 `state = 'STARTING'`（并发到达的写操作立即被拦截为 `INSTANCE_BUSY`）；
  2. **拉起后回填内核防伪身份（`RUNNING`）**：子进程创建成功后，立即读取操作系统内核记录的 `(pid, proc_start_time_ns)`（Windows `GetProcessTimes` `CreationTime` / macOS `proc_pidinfo(PROC_PIDTBSDINFO)` / Linux `/proc/<pid>/stat` `starttime`），更新为 `state = 'RUNNING'`；若 `spawn` 失败或正常监听到进程退出，立即标为 `'EXITED'`；
  3. **塔台启动首步对账（先于任何恢复与写操作）**：新塔台启动时查询 `SELECT * FROM active_runs WHERE state IN ('STARTING', 'RUNNING')`：
     * 若 `pid` 明确已不存在（`ESRCH`），或 `pid` 虽存在但 OS 返回的 `proc_start_time_ns` 与表中不符（证明旧游戏早已退出、PID 被其他软件复用）→ 安全结账为 `state = 'EXITED'`；
     * 若 `pid` 存活且 `proc_start_time_ns` 吻合 → 重新挂载进 `InstanceCoordinator` 活跃运行集，继续锁定该实例禁止写入；
     * **保守防误写死线**：凡因系统权限或半途崩溃（如残留无 `pid` 的刚写入 `'STARTING'` 瞬间）导致进程存活或身份**无法 100% 证伪（Indeterminate）**时，**一律按“仍在运行”保守阻塞正式实例写入（返回 `INSTANCE_BUSY`）**，待确认无同名关联进程或玩家确认游戏已关后再解锁。

### 5.5 中文 Mod 搜索避坑契约：为什么升级 `trigram` + 1~2 字短词兜底？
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
  3. **词典分批同步约定**：日常更新按 **每批 `500` 条** 小事务由 `zh_mod_index_ai/ad/au` 触发器增量同步（详见第 5.7 节）；仅在离线空载修复损坏索引时才执行 `INSERT INTO zh_mod_fts(zh_mod_fts) VALUES('rebuild');`。

### 5.6 `confirm_tokens` 防篡改与防并发重放契约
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

### 5.7 SQLite 单写者调度纪律与分批提交监控（P2）
虽然开启了 `WAL` 与 `busy_timeout = 5000`，但 SQLite 同一时刻只允许一个写事务，为杜绝后台刷中文词典卡住高优审批或状态提交，全工程遵守三条写调度纪律：
1. **事务内零外部 I/O 铁律**：严禁在 `BEGIN IMMEDIATE ... COMMIT` 事务块内执行任何网络请求、大文件哈希计算、磁盘文件拷贝或 `fsync`（一律在进事务前算完，单次写事务持锁压在 `< 5ms`）；
2. **`zh_mod_index` 500 条分批让路提交**：后台静默更新全量中文译名词典（1~2 万条）时，强制按 **每批 `500` 条** 拆分为独立短事务提交，每批提交后执行 `tokio::task::yield_now().await` 主动将写通道让给审批核销、游戏启动与 WAL 账本；
3. **写锁等待耗时观测**：在 `SqlitePool::with_write_tx` 入口采集获取写锁等待时长 `lock_wait_ms`，超 `100ms` 自动打点记 `WARN` 日志（首版保持单库极简架构；仅当实测观测到持续争用时，后续再将可随时重建的 `zh_mod_index` 拆出独立只读附挂库）。

---

## 6. 本地加密凭据箱（`credentials.enc`）与五出口全局脱敏契约（守住 INV-05）

### 6.1 为什么要换掉“无口令 Argon2id”，又不碰系统钥匙串弹窗？
* **大白话解释**：
  * 如果每次打开游戏启动器都弹窗让你手输一串“保险箱总密码”，没人受得了；但如果不输密码，光写一个 `Argon2id` 算法却没有秘密种子，就等于把钥匙垫在门口脚垫底下（自欺欺人）。
  * 如果去用苹果 macOS 钥匙串（Keychain）或 Linux `gnome-keyring` 呢？只要是开发测试版或每次小版本更新二进制，macOS 就会狂弹“请输入开机密码以允许访问钥匙串”，纯终端 Linux 甚至根本没装钥匙串服务！
  * 所以我们采用最诚实、工业界（如 Chrome / VS Code 无口令本地凭据）通用的 **「跨平台系统隔离随机主密钥 + 显式私有权限/ACL + AEAD 认证加密」** 闭环模型——**全程零弹窗、不存明文、其他系统用户偷不走**！

### 6.2 主密钥（32 字节 CSPRNG）与文件访问控制跨平台契约
1. **Windows 平台（DPAPI 绑定当前登录用户 + 读写完全统一的唯一本人 SID 私有 DACL）**：
   * 首次初始化时，用密码学安全随机数生成器（`OsRng`）生成 **32 字节** 随机主密钥 `master_key`；
   * 调用 Windows 原生 **DPAPI `CryptProtectData`**：传入标志位 `CRYPTPROTECT_UI_FORBIDDEN`（禁止任何系统弹窗），且**严禁传入 `CRYPTPROTECT_LOCAL_MACHINE`**（强制将密文绑定在当前登录 Windows 用户的系统凭据上，同电脑其他 Windows 账号或把硬盘拆到别的电脑上均无法调用 `CryptUnprotectData` 解开）；
   * **读写共用唯一白名单 `AllowedVaultSids = [current_user_sid]`（彻底杜绝写允许 `SYSTEM`、读又拒载的自锁矛盾！）**：
     * **写入时禁继承锁死**：通过 `GetTokenInformation(TokenUser)` 获取当前进程登录用户的唯一 `current_user_sid`，构造**仅含单条 `EXPLICIT_ACCESS` 允许 `current_user_sid` `GENERIC_ALL`（严禁额外添加 `NT AUTHORITY\SYSTEM`、`Administrators`、`BUILTIN\Users` 或 `Everyone` ACE！）**的显式 `ACL`，在创建 `credentials.key.dpapi` 与 `credentials.enc` 临时文件落盘时调用 `SetNamedSecurityInfoW` 传入 **`DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION`**，强制阻断父目录权限继承；
     * **每次读取前共享同一判定函数核验**：读取端调用与写入端完全同源的 `verify_vault_dacl(path, &AllowedVaultSids)`——核验安全描述符控制位含 `SE_DACL_PROTECTED`，且全部 `ACCESS_ALLOWED_ACE` 的 `SID` 集合严格等于 `[current_user_sid]`（零额外授权主体）；一旦违规立即拒载并返回 **`CREDENTIALS_INSECURE_PERMISSIONS`**（附一键重设私有 DACL 修复动作）。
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
   写入时先在 `<AppDir>/` 创建显式私有权限（Unix `0600` / Windows `AllowedVaultSids` 受保护私有 DACL）的临时文件 `credentials.enc.tmp.<pid>` → 写入完整信封 → 调用 `file.sync_all()` 确保落入物理闪存 → 调用 `fs_atomic` 原语原子覆盖 `credentials.enc`（POSIX 补父目录 `fsync`，Windows 走 `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`），断电绝不会把原凭据箱截断成 0 字节空文件。

### 6.4 诚实透明的安全边界说明
* ✅ **稳稳防住的风险**：防硬盘全文扫描搜出明文 Token / API Key；防同台电脑的其他系统登录账号偷看；防玩家打包分享配置、`app.db` 或崩溃报告时意外把密钥传上网；全程零系统密码弹窗。
* ⚠️ **诚实告知的物理边界**：
  1. **不防已攻破当前系统账号的本机木马**：任何免输主密码的桌面软件，只要木马已经用你本人的系统账号权限在后台运行，就能和启动器一样调用 DPAPI 或读取 `0600` 文件；
  2. **换新电脑或重装系统后需重新点一次登录**：因为主密钥绑定本机用户环境，直接把文件夹拷到新电脑时旧 `credentials.enc` 会因缺少原机密钥而无法解开——此时启动器不会报错崩溃，而是温和提示“检测到迁移新设备，请重新登录微软账号 / 重新填写 API Key”，你的所有游戏实例、Mod 和存档 100% 完好如初。

### 6.5 L0 五出口全局脱敏管线、流式分块防漏与验收测试向量（`SecurityGateway::redact`）

所有流经 **① 游戏日志（实时流与 `game_logs/*.log` 落盘） ② Tool Result（含外置 `cache/artifacts/`） ③ Session JSONL（含 `global_sessions/`） ④ 发往外部 LLM 请求 ⑤ 脱敏崩溃诊断导出包 `.zip` 内全部文件（含 JVM 自生成的 `hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log`）及 `daemon.log`** 这 5 个出口的文本，**必须**统一经 `SecurityGateway::redact` 清洗，统一输出小写分类尖括号占位符 **`<REDACTED:...>`**（严禁混用无分类的方括号旧写法）：

> **💡 唯一窄化原值控制帧边界（对齐 P0-4）**：运行期一次性审批口令 `approval_nonce`（及 CLI 发起方自身收到的 `CONFIRMATION_REQUIRED` 结构化响应字段 `confirm_token`）同样登记入内存打码器——在全部日志、AI 上下文、JSONL 日记与崩溃导出中 100% 打码为 `<REDACTED:session_secret>`；**唯一允许携带原始 `approval_nonce` 的窄化通道**是塔台直接发往当前连接代次（`conn_generation`）唯一受信桌面 GUI 的 `security.approval_request` 专用控制帧（完结通知 `security.approval_resolved` 改用非秘密 `approval_id` ULID，不再携带 `approval_nonce`；旁路审计日志仅记录脱敏投影）。

#### 1. 严格三阶段流水线与结构化代理遮蔽规则（严禁颠倒顺序！）
1. **第 1 阶段 · 已登记秘密词典精确替换（按字节长度严格降序 `len DESC` + 最左最长匹配）**：
   * 每当 `credentials.enc` 解密加载、刷新令牌或签发运行期秘密时，将长度 `>= 6` 的秘密原串及其 URL 编码变体（percent-encoded）注册进内存 `AhoCorasick` 自动机（`MatchKind::LeftmostLongest`，词条按明文长度从长到短排列——**防止短密钥先命中切碎包含它的长密钥导致后半截明文泄露！**），并实时维护当前最大已登记秘密字节长度 `max_registered_secret_len`；
   * 按登记类别替换为：`<REDACTED:mc_token>`、`<REDACTED:api_key>`、`<REDACTED:proxy_auth>`、`<REDACTED:session_secret>`（通用秘密兜底为 `<REDACTED:secret>`）。
2. **第 2 阶段 · 结构化代理 URL 遮蔽 + 正则启发式兜底（彻底修复密码内含 `@` 截断漏洞！）**：
   * **结构化代理账密解析（取代脆弱的 `[^@]+@` 正则）**：扫描文本中的 `(https?|socks5h?)://([^\s/"'<>]+)` 片段，提取 `scheme://` 后至首个 `/`、`?`、`#` 或空白引号前的 `authority` 段，在 `authority` 内**从右向左定位最后一个 `@`（`authority.rfind('@')`）**！只要存在 `@`，将最后一个 `@` 左侧的整段 `userinfo`（无论密码内部包含多少个 `@`、`:`、`%40` 等特殊字符）完整替换为 `<REDACTED:proxy_auth>`，保留右侧 `@host:port`；若 URL 语法畸形存在主机边界歧义，保守将整个 `authority` 遮蔽为 `<REDACTED:proxy_auth>`！
   * 命令行启动令牌：`(--accessToken\s+)(\S+)` → `$1<REDACTED:mc_token>`；
   * Bearer 授权头：`(?i)(Authorization:\s*Bearer\s+)([A-Za-z0-9._\-~+/]+=*)` → `$1<REDACTED:token>`；
   * 标准三段式 JWT：`eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}` → `<REDACTED:token>`；
   * 常见 AI Key 前缀：`sk-[A-Za-z0-9_-]{16,}` → `<REDACTED:api_key>`。
3. **第 3 阶段 · `<USER_HOME>` 跨编码用户主目录匿名化（防止泄露系统真实姓名/中文路径）**：
   * 放在最后一步执行，防止先替换路径意外截断前两步的长 Token 特征；
   * 启动时读取系统真实主目录（如 Windows `C:\Users\张三`、macOS `/Users/alice`），预构造 **4 种编码变体并按长度降序替换**（Windows / macOS 大小写不敏感匹配）：
     1. JSON 转义双反斜杠：`C:\\Users\\张三` → `<USER_HOME>`
     2. URL 编码（UTF-8 percent-encoded）：`C%3A%5CUsers%5C%E5%BC%A0%E4%B8%89` 及 `/Users/%E5%BC%A0%E4%B8%89` → `<USER_HOME>`
     3. 正斜杠形式（JVM / `file://` URI 常见）：`C:/Users/张三` 或 `/Users/alice` → `<USER_HOME>`
     4. 原生反斜杠形式：`C:\Users\张三` → `<USER_HOME>`

#### 2. 动态重叠窗口 + 跨块状态流式扫描器与崩溃导出 `.zip` 全文件清洗契约
* **行优先 + 动态重叠 `overlap = max(1024, max_registered_secret_len)` + 跨块状态机（彻底防超长密钥跨块劈断！）**：
  1. 实时读取子进程 `stdout/stderr` 或流式清洗超大日志文件时，**按换行符 `\n` 优先整行脱敏**；
  2. 当遇到无换行超长单行（`> 64 KiB`）被迫跨块切分时，流式扫描器启用 **动态尾部滑动重叠窗口 `overlap = max(1024, max_registered_secret_len)`**（例如微软/企业 OAuth 令牌长达 800~1500 字节时自动扩大重叠区，绝不因固定 512B 截断漏检！）；
  3. **跨块未闭合敏感词法状态保持**：扫描器同时跟踪块尾词法状态——若当前块末尾正处于未闭合的 `(https?|socks5h?)://` authority 段（尚未见到首个 `/`、`?`、`#` 或空白引号），或正处于未见空白结束符的 `--accessToken <prefix>`、`Bearer <prefix>`、`eyJ...`、`sk-...` 野生令牌内部，则将该未闭合前缀整体扣留至下一块拼接（若直到设定硬上限 `32 KiB` 仍未见结束符，则**保守将整段疑似未闭合区直接遮蔽为 `<REDACTED:token>` / `<REDACTED:proxy_auth>`**，宁可多遮绝不漏密！）。
* **崩溃导出包 `.zip` 全文件必过网关**：打包错误导出 `.zip` 时，严禁把磁盘原文件直接塞入归档；包括 JVM 绕过控制台直接落盘的 **`hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log`** 在内的每一个打包文件，均必须流经上述动态重叠 + 跨块状态流式扫描器清洗，且 `instance_safe.toml` 在结构化序列化阶段直接剔除 `[hooks]` 与账号绑定字段。

#### 3. Wave 0 必过五出口脱敏单测向量表（Test Vectors）
Wave 0 `dmc-kernel` 单元测试必须将下列 **7 组输入**送入全部 5 个出口适配器并断言输出逐字一致：

| 编号 | 测试场景 | 预设环境 / 已登记秘密 | 原始输入文本 | 期望脱敏输出（5 出口完全一致） |
| :--- | :--- | :--- | :--- | :--- |
| **TV-01** | 长短重叠密钥防切碎 | 登记 `api_key="sk-abc123"` 与 `secret="sk-abc123XYZ999"` | `key=sk-abc123XYZ999` | `key=<REDACTED:secret>` |
| **TV-02** | MC 启动参数 + 野生 JWT | 未登记野生令牌 | `--username Steve --accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U` | `--username Steve --accessToken <REDACTED:mc_token>` |
| **TV-03** | 含 `@` 代理密码 + Bearer 头 | 未登记野生代理（密码含 `@`） | `proxy=http://user:p@ss@proxy:8080 Authorization: Bearer tok_live_987654321` | `proxy=http://<REDACTED:proxy_auth>@proxy:8080 Authorization: Bearer <REDACTED:token>` |
| **TV-04** | Win 原生反斜杠与大小写 | `USERPROFILE=C:\Users\ZhangSan` | `Loading C:\Users\zhangsan\AppData\Roaming\DeepMinecraft\logs` | `Loading <USER_HOME>\AppData\Roaming\DeepMinecraft\logs` |
| **TV-05** | JSON 双反斜杠转义路径 | `USERPROFILE=C:\Users\ZhangSan` | `{"crash":"C:\\Users\\ZhangSan\\Desktop\\hs_err.log"}` | `{"crash":"<USER_HOME>\\Desktop\\hs_err.log"}` |
| **TV-06** | JVM `file://` URL 编码中文主目录 | `USERPROFILE=C:\Users\张三` | `at file:///C:/Users/%E5%BC%A0%E4%B8%89/mods/a.jar` | `at file:///<USER_HOME>/mods/a.jar` |
| **TV-07** | 1,200B 超长密钥跨块双侧 `>512B` 切分 | 登记 `mc_token = "M." + "A"*1196 + ".Z"`（共 **1,200 字节**），模拟无换行超 `64 KiB` 行在密钥第 **`650` 字节**处跨两个 `read` 块切开（前段 `650B > 512B`、后段 `550B > 512B`，任何退回固定 512B 重叠窗口的实现必败！） | `"prefix=" + "X"*65500 + mc_token + ";end"` | `"prefix=" + "X"*65500 + "<REDACTED:mc_token>;end"` |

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
