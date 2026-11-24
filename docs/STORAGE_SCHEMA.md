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
> * **两套目录不爆 C 盘**：小配置/数据库/加密箱跟系统走，大游戏、共享池、副本和回收区放进玩家自选的大容量硬盘同一分区。
> * **断网也能 100% 撤回**：本地回收区优先死保无来源的绝版本地 Mod，回滚前先做预检，缺文件一字节不动提前告知。
> * **防断电 & 零拷贝副本**：副本大包走 CoW / 只读硬链接秒建且隔离 `saves/`；合并变更走 WAL 三步账本，中途断电重启自动回退成完整旧实例。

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
├── app.db                     # SQLite 主数据库（记实例列表、账号信息、中文搜索词典、确认口令、事务账本等）
├── credentials.enc            # 本地加密保险箱（权限 0600 仅本人可读，存微软/外置登录令牌与 AI API Key）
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
├── instances/                 # 你的所有正式游戏实例（一个整合包就是一个独立干净文件夹）
│   └── <instance_id>/         # 详见第 2 节
├── clones/                    # AI 排错用的临时隔离测试副本（用完即焚）
│   └── <clone_id>/            # 详见第 4 节
├── trash/                     # 本地回收区（被换掉或删掉的旧 Mod 暂存处，断网也能完整找回）
│   └── blobs/
│       └── <sha256>_<ulid>.bin
└── cache/
    ├── downloads/             # 断点续传的临时半成品 (.part)
    ├── manifests/             # 官方与加载器版本清单缓存
    └── zh_index/              # 开源中文 Mod 译名表缓存与自带兜底快照
```

---

## 2. 单个正式实例里有什么？

```text
<DataRoot>/instances/<instance_id>/
├── instance.toml              # 这个实例的全部配置（总说明书）
├── .dmc/
│   ├── PROJECT.md             # 你和 AI 共用的整合包备忘录（玩法风格、电脑限制、注意事项）
│   ├── snapshots/
│   │   └── <snapshot_id>/
│   │       ├── manifest.json  # 几 KB 的 Mod 清单与文件指纹
│   │       └── configs.tar.zst# 配置文件压缩备份（config/defaultconfigs/kubejs/instance.toml）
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

### `instance.toml` 配置示例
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

---

## 3. 轻量快照 + 本地回收区：断网和绝版 Mod 也能 100% 撤回

### 3.1 快照里只存几 KB 的清单，不浪费硬盘
每张快照的 `manifest.json` 只记下「当时有哪些 Mod、各自是否启用、文件指纹（SHA256）是什么、网上下载地址在哪（玩家自己拖的本地文件写 `null`）」以及一份压得很小的配置文件压缩包 `configs.tar.zst`。

### 3.2 本地回收区怎么守住你的绝版本地 Mod？
1. **绝不直接粉碎旧 Mod**：不管是删 Mod、升级替换，还是应用副本变更，旧 `.jar` 都会先用同盘原子重命名（0 毫秒不拷贝）放进 `<DataRoot>/trash/blobs/`，并在数据库登记。
2. **智能腾空间（优先保绝版）**：回收区默认上限 **2 GB**、保留 **14 天**。满了要清理时，**先清理网上能重新下载的旧 Mod，尽量把玩家自己手工拖进去、网上买不到下不到的本地绝版 Mod 留到最后！**
3. **回滚前的「先查齐再动手」检查（Pre-flight Check）**：
   * 点回滚时，在动你任何文件之前，系统先检查目标快照里缺的每一个 Mod 指纹，看看能不能从回收区或联网下载地址找齐；
   * 万一发现有**既被回收区清掉、又没有网上下载地址的本地绝版 Mod**，系统**一字节都不动**，直接弹窗报错 `ROLLBACK_MISSING_FILES` 告诉你少了哪几个文件，让你自己选「算了不回滚」还是「跳过这几个缺的，恢复其余文件」；
   * 查齐之后才走防断电事务把 Mod（优先从回收区 0 毫秒还原，断网照样行）和配置文件完整复原。

---

## 4. 隔离测试副本与防断电崩溃恢复事务

### 4.1 建一个 1 GB 大整合包的测试副本，怎么做到又快又安全？
副本建在 `<DataRoot>/clones/<clone_id>/`，内含 `clone_meta.json`（记下原实例 ID 和创建瞬间原实例所有白名单文件的指纹，防止后面合并撞车）：
1. **只读大包目录（`mods/`、`resourcepacks/`、`shaderpacks/`）**：
   * macOS (APFS) / Linux (Btrfs·XFS) 直接用系统级 **写时复制（CoW，`clonefile`/`FICLONE`）**——几毫秒建好，不占额外硬盘，写文件时系统自动分开；
   * Windows (NTFS) / Linux (ext4) 等无 CoW 的系统，因为游戏和 JVM 对 `.jar`、资源包、光影包都是只读加载的，我们建 **同盘硬链接 + 加上操作系统只读保护位（`0444` / 只读属性）**；内核替换或删 Mod 一律新建文件/删链接，绝不原地覆写原文件，确保丢弃副本不污染正式实例（该隔离承诺建立在只读大包不变性与只读属性保护之上）。
2. **可写小文本目录（`instance.toml`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`）**：全部老老实实完整拷贝一份，随便游戏和 AI 怎么改都不影响正式实例。
3. **绝对隔离禁区**：`saves/`（正式存档）、`logs/`、`.dmc/sessions/`、`.dmc/snapshots/` **彻底不进副本**！

### 4.2 合并变更时万一断电或硬盘满了怎么办？（WAL 防半残事务）
电脑无法把“同时改 20 个文件”做成一步原子操作，万一写到第 5 个文件时突然断电，文件夹就会一半新一半旧。所以我们借鉴数据库原理，用 `instance_transactions` 表记三步账本：

1. **阶段一 `PREPARING`（准备阶段：原实例一字节都不动）**：
   * 检查没在玩游戏、没撞车、硬盘剩余空间够用；
   * 把所有要写入的新文件先全部放进临时暂存区 `.dmc/tx_stage/<tx_id>/` 并核对完整；
   * 给正式实例打好前置快照，并在数据库记下 `state = 'PREPARING'`。
2. **阶段二 `APPLYING`（动手替换阶段）**：
   * 数据库把状态改成 `APPLYING` 落盘；
   * 把要被换掉的旧文件原子移进回收区，再把暂存区验好的新文件移进正式实例。
3. **阶段三 `DONE`（圆满收工，用完即焚）**：
   * 数据库记为 `DONE`（如果带了幂等键，同时记进 `command_executions` 防 AI 重跑）；
   * 删掉暂存区，并立刻删掉临时测试副本！
4. **重启自动救场（Crash Recovery）**：
   * 每次塔台启动都会检查有没有没到 `DONE` 的烂尾事务。只要发现，立刻把该实例标为 **`RECOVERING`（恢复中，界面锁死「启动游戏」按钮防止误开）**：
     * 停在 `PREPARING` → 直接删暂存区，**旧实例原本就一字节没动，完好无损**；
     * 停在 `APPLYING` → 对照前置快照和回收区，**自动把正式实例完整回退回原来的旧状态**！
   * 恢复完立刻解锁按钮，永远不会给你留一个半死不活的损坏整合包。

---

## 5. SQLite 主数据库表结构（`app.db` 的 10 张核心表）

数据库固定开启 WAL 并发模式与外键检查，由 L0 地基统一管理：

```sql
-- 1. 实例清单表（方便首页毫秒级加载和分组排序；详细设置仍以 instance.toml 为准）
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
    created_at TEXT NOT NULL
);

-- 2. 账号基本信息表（密码和令牌不放这里，只记一个代号去 credentials.enc 里拿）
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

-- 5. 开源中文 Mod 译名词典 + 全文检索表（0 毫秒中文搜 Mod 的秘密武器）
CREATE TABLE zh_mod_index (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    modrinth_slug TEXT,
    curseforge_id INTEGER,
    mcmod_id INTEGER,
    en_name TEXT NOT NULL,
    zh_name TEXT NOT NULL,
    aliases TEXT NOT NULL DEFAULT '', -- 常用简称和拼音
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_zh_mod_slug ON zh_mod_index(modrinth_slug);
CREATE INDEX idx_zh_mod_cf ON zh_mod_index(curseforge_id);

CREATE VIRTUAL TABLE zh_mod_fts USING fts5(
    zh_name,
    aliases,
    en_name,
    content='zh_mod_index',
    content_rowid='rowid',
    tokenize='unicode61'
);

-- 6. 2 级中危二次确认口令表（存硬盘里 5 分钟有效，塔台闲时退出再开也能认出来）
CREATE TABLE confirm_tokens (
    token TEXT PRIMARY KEY,
    command_id TEXT NOT NULL,
    params_sha256 TEXT NOT NULL,
    risk_summary TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL      -- 默认 5 分钟后过期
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

-- 9. 防断电崩溃恢复事务账本（合并副本与回滚快照时全程登记）
CREATE TABLE instance_transactions (
    tx_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    kind TEXT NOT NULL,              -- 'apply_clone' | 'snapshot_rollback'
    state TEXT NOT NULL,             -- 'PREPARING' | 'APPLYING' | 'DONE' | 'ROLLED_BACK'
    pre_snapshot_id TEXT,
    stage_dir TEXT NOT NULL,
    clone_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_inst_tx_active ON instance_transactions(instance_id, state);

-- 10. 写操作幂等账本（内核干完活但 AI 日记没来得及写就崩溃时，重启靠它补全结果、绝不重复执行）
CREATE TABLE command_executions (
    idempotency_key TEXT PRIMARY KEY, -- 例如 "<session_id>:<call_id>"
    command_id TEXT NOT NULL,
    status TEXT NOT NULL,             -- 'RUNNING' | 'SUCCEEDED' | 'FAILED' | 'ROLLED_BACK'
    result_json TEXT,                 -- 已打码的返回结果
    snapshot_id TEXT,                 -- 对应的前置快照号
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_cmd_exec_created ON command_executions(created_at);
```

---

## 6. 本地加密凭据箱（`credentials.enc`）怎么保安全又不烦人？

* 存在 `<AppDir>/credentials.enc`，一创建就锁死权限（macOS/Linux `0600` 仅本人可读，Windows 仅当前登录用户可读）；
* 文件内容用现代认证加密算法（`XChaCha20-Poly1305` + `Argon2id` 密钥派生 + 随机 Nonce）加密，不是明文，同时避开 macOS 钥匙串动不动弹开机密码框的烦恼；
* 塔台每次启动解开凭据箱（或存入新令牌/API Key）时，自动把所有真实密码注册进内存打码词典，让 5 个出口脱敏网关时刻保持警惕。
