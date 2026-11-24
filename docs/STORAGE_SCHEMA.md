---
doc_id: storage-schema
title: 文件目录树、SQLite 表结构与安全存储规格（v1.0 精简版）
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 文件目录、极简数据库与安全存储规格

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[桌面直通与 CLI 协议](./PROTOCOL.md) · 下一篇：[内置 AI 工作台](./HARNESS_SPEC.md)
>
> **⚡ 30 秒看懂本篇（v1.0 实用极简版）**：
> * **双目录不爆 C 盘 + 单源真值不打架**：小配置跟系统走，大游戏放自选大硬盘；实例配置唯一认 `instance.toml`（自带 `mutation_rev`），SQLite 精简至 **4 张业务表 + 1 张 FTS5 虚表（`zh_mod_fts`）**，彻底消灭双源同步 Bug。
> * **真物理隔离副本 + 轻快照防半残**：Mac/Linux 用系统 CoW 秒建，Windows 直接普通拷贝（SSD 拷 500MB 不到 1 秒，100% 物理隔离零写穿！）；改正式实例前自动拍快照并写 `.dmc/pending_op.json`，断电重启自动复原。
> * **零弹窗凭据箱 + 铁桶沙盒与 5 出口脱敏**：Win DPAPI / Unix `0600` 保护随机主密钥 + `XChaCha20-Poly1305`；严禁 `..` 与越界软链、`Saves/` 大小写通杀进 L3；日志/AI/导出 ZIP 全文件流式脱敏。

---

## 1. 两套干净根目录：小配置跟系统走，大游戏自己选盘

### 1.1 系统标准目录（`AppDir`，放轻量配置与凭据，固定位置）
* macOS：`~/Library/Application Support/DeepMinecraft/`
* Windows：`%APPDATA%\DeepMinecraft\`
* Linux：`${XDG_DATA_HOME:-~/.local/share}/deep-minecraft/`

```text
<AppDir>/
├── config.toml                # 全局设置（DataRoot 路径、主题、BMCLAPI/DoH 开关、账号元数据、AI 模型配置）
├── credentials.enc            # 本地加密凭据箱（存正版/外置令牌、API Key、代理密码，HKDF + XChaCha20-Poly1305）
├── credentials.key            # [仅 macOS/Linux] 32 字节随机主密钥（强制 0600，权限放宽即拒载）
├── credentials.key.dpapi      # [仅 Windows] DPAPI 绑定当前登录用户加密的主密钥（唯一本人 DACL，零弹窗）
├── app.db                     # 极简 SQLite 数据库（4 张业务表 + 1 张 FTS5 虚表，M1 启动迁移一次建齐 DDL）
├── global_sessions/           # 全局主会话 AI 聊天日记（<session_id>.jsonl，已脱敏）
├── run/
│   ├── app.lock               # 核心写排他锁（桌面端未开时供 dmc CLI 防并发冲突）
│   └── api.json               # 桌面端运行时写入的 { port, token, pid }（0600，供 dmc CLI 连接 127.0.0.1）
└── logs/
    └── app.log                # 启动器自身滚动日志（已脱敏）
```

### 1.2 玩家自选大硬盘目录（`DataRoot`，如 `D:\DeepMinecraftData\`）
首次打开软件即可选大容量分区；初始化与切换时自动校验 `instances/`、`clones/`、`trash/` 位于同一文件系统（Unix 核对 `st_dev`、Windows 核对卷序列号并做零字节 `rename` 探针），杜绝跨盘 `EXDEV` 报错：

```text
<DataRoot>/
├── pool/                      # 全局共享只读池（所有实例共用一份，不重复下载）
│   ├── assets/ & libraries/   # 原版素材与加载器依赖库
│   ├── runtimes/              # 自动按版本装好的各版本 Java（如 Java 25 / 21 / 17 / 8）
│   └── tools/authlib-injector.jar
├── instances/                 # 所有正式实例（前端界面展示为「版本」，后端代码与目录统一叫 instance）
│   └── <id>/                  # 详见第 2 节
├── clones/                    # AI 试跑排错用的物理隔离副本（用完即焚，详见第 3 节）
│   └── <clone_id>/
├── trash/blobs/               # 本地回收区实体文件（<64位sha256>_<26位ulid>.bin，同盘重命名 0ms 入库）
└── cache/
    ├── downloads/             # 断点续传临时分片 (.part)
    ├── manifests/ & zh_index/ # 版本清单与内置/增量更新的开源中文译名快照
    └── artifacts/<session_id>/# 超 8–12 KB 工具大输出外置只读文件（<artifact_id>.txt，默认保留 7 天 / 512MB）
```

---

## 2. 单个正式实例与「单源真值 `instance.toml`」

### 2.1 实例目录结构
```text
<DataRoot>/instances/<id>/
├── instance.toml              # 唯一配置真值说明书（含 mutation_rev 单调递增版本号，绝不在 SQLite 重复建表！）
├── .dmc/
│   ├── PROJECT.md             # 玩家与 AI 共用的整合包备忘录（玩法目标、电脑限制、禁动项）
│   ├── pending_op.json        # 防半残写操作标记（平时不存在；写前创建、写完即删，闪退重启靠它自动复原）
│   ├── snapshots/<snap_id>/   # 轻量历史快照：manifest.json（Mod 指纹与下载源清单）+ configs.tar.zst
│   ├── sessions/<sid>.jsonl   # 本实例专属 AI 对话日记（只追加，已脱敏）
│   └── game_logs/<run_id>.log # 每次启动独立留存的脱敏游戏日志
├── mods/                      # 模组目录（禁用后缀为 .jar.disabled）
├── config/ & defaultconfigs/ & kubejs/ & datapacks/
├── resourcepacks/ & shaderpacks/ & screenshots/
├── saves/                     # 命根子正式存档（Level 3 最高红框保护，绝不进副本！）
└── logs/ & crash-reports/     # 游戏原生日志与崩溃报告
```

### 2.2 `instance.toml` 示例与 `mutation_rev` 撤回锚点（守住 INV-06）
现代 SSD 扫描几十个文件夹下的小 `instance.toml` 总共不到 **3 毫秒**。彻底砍掉 SQLite `instances` 镜像表后，玩家直接拷入整合包文件夹或手动编辑配置天然生效，零双源打架：

```toml
schema_version = 1
id = "inst_01JXYZ..."
name = "机械动力轻养老"
group = "日常游玩"
starred = true
mutation_rev = 12              # 单调递增修改号（初始 0）：每次成功改 Mod/配置/合并副本/回滚快照均原子 +1
created_at = "2026-11-24T10:00:00Z"

[game]
mc_version = "1.21.1"
loader = "fabric"              # "vanilla" | "fabric" | "neoforge" | "forge" | "quilt"
loader_version = "0.16.10"

[runtime]
java_mode = "auto"             # "auto" (按版本清单动态选 Java，含 Java 25 / Mac Rosetta) | "custom"
java_path = ""
memory_mode = "auto"           # "auto" | "fixed"
max_memory_mb = 4096
extra_jvm_args = []
quick_play_server = ""

[account]
override_account_id = ""       # 留空用全局默认账号；填账号 ID 则本实例专属使用

[hooks]                        # 修改此处命中 Level 2 中危（需二次确认）；隔离副本试跑时默认强制忽略！
pre_launch = ""
post_exit = ""

[stats]
play_time_sec = 3600
last_played_at = "2026-11-24T18:00:00Z"
```

* **连续修订段 + 文件指纹双复核「↩ 撤回」规则**：每次正式实例发生文件或配置写入（含快照回滚），`mutation_rev` 单调 `+1`（写 `instance.toml.tmp` + `fsync` + 原子替换 + 父目录刷盘）。AI 每轮连续修改记下 `{ snapshot_id, base_rev, last_rev }` 与涉及路径写后指纹；若中途遇其他写者导致修订段不连续，或执行撤回时在实例锁内复核发现玩家用记事本外部手改了目标文件（指纹/存否状态不符），立刻停用一键撤回按钮并提示前往快照历史恢复。

---

## 3. 物理隔离副本、本地回收区与防半残恢复（砍繁就简，安全满分）

### 3.1 建测试副本：放弃脆弱硬链接体操，做 100% 真物理隔离（守住 INV-05）
副本位于 `<DataRoot>/clones/<clone_id>/`（含记录源实例基线版本与文件指纹的 `clone_meta.json`）：
1. **怎么拷又快又稳？**
   * **macOS (APFS) / Linux (Btrfs·XFS)**：优先调系统级写时复制（CoW，`clonefile` / `FICLONE`），几毫秒零空间秒建，失败自动回退普通拷贝；
   * **Windows (NTFS) 及普通 Linux 分区**：先检查磁盘剩余空间（不足报 `DISK_FULL`），然后对白名单目录（`mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`resourcepacks/`、`shaderpacks/`、`instance.toml`、`options.txt`）**直接做普通独立文件拷贝**！现代 SSD 拷 500MB 整合包不到 1 秒，彻底告别共享 MFT 只读位被强杀漏锁的隐患，**100% 物理隔离绝不写穿正式实例**！
2. **三大铁律**：① **`saves/`、`logs/`、`.dmc/sessions/`、`.dmc/snapshots/` 绝不拷贝进副本**；② **副本试启动默认强制禁用 `[hooks]`**（`pre_launch` / `post_exit` 不执行）；③ **用完即焚**：点击「应用变更」或「丢弃副本」后立即彻底删除 `<clone_id>/` 目录。
3. **诚实安全边界**：副本提供**文件级防改坏与防试跑崩溃隔离**，但试跑 JVM 仍以当前用户普通进程运行，不充当防恶意木马 Mod 的系统级防毒虚拟机。

### 3.2 本地回收区（优先死保绝版本地 Mod）+ 回滚预检
* 所有被移除或升级替换的旧 `.jar` 一律先同盘原子 `rename` 移入 `<DataRoot>/trash/blobs/<sha256>_<ulid>.bin`（Windows 遇杀软短时锁文件自动按 `50/100/200/400ms` 退避重试），并在 `trash_entries` 登记。
* **智能淘汰（2 GB / 14 天上限）**：空间满时按 `ORDER BY has_remote_source DESC, created_at ASC` 清理——**优先淘汰 Modrinth 上随时能重下的旧包（`1`），把玩家手工拖入、网上无源的本地绝版 Mod（`0`）死保到最后**（且豁免存在 `pending_op.json` 实例所引用的备份）。
* **回滚先验齐（Pre-flight Check）**：回滚快照前先核对所有目标 Mod 指纹在回收区或远端是否可找齐；一旦发现绝版本地 Mod 已被淘汰，**一字节不动**直接报 `ROLLBACK_MISSING_FILES` 供玩家选择放弃或跳过缺项。

### 3.3 统一单实例锁与 `.dmc/pending_op.json` 防半残机制（M1 起必保）
* **启动、恢复与改写共用同一实例锁**：每个正式实例拥有唯一一把进程内单实例异步互斥锁，**启动游戏、崩溃恢复与所有正式实例写入共用该锁**：
  * **启动游戏锁内两步登记（M1 必保）**：获取实例锁后，先向 `active_runs` 持久化写入 `state = 'STARTING'`，再拉起 JVM 子进程并立即回填 `(pid, proc_start_time_ns)` 更新为 `'RUNNING'`（拉起失败立即标 `'EXITED'`）；软件重启扫描 `active_runs` 时，凡进程仍存活（PID 与启动时间吻合）或**遇到身份尚未核实的残留 `'STARTING'` 记录，一律保持拒写（返回 `INSTANCE_BUSY`）**，直到核实无关联进程或玩家确认游戏已退出！
* **正式实例修改 5 步持久化铁律**：所有正式实例修改（合并副本、回滚快照、批量装删更新 Mod、单文件编辑）在持有该实例锁并确认 `active_runs` 无占用后按序执行：
  1. **拍快照与备底牌**：自动生成轻量前置快照 `pre_snapshot_id`（`manifest.json` + `configs.tar.zst`），将被替换/删除的旧文件移入或备妥于 `trash/blobs/` 并确保落盘；
  2. **先挂逐项施工牌**：在动手覆盖目标前，先写入 `.dmc/pending_op.json`——包含 `pre_snapshot_id`、`op_kind` 以及本次修改每个目标文件的精确恢复依据 **`items: [{ rel_path, existed_before, old_backup_ref, old_sha256, expected_new_sha256 }]`**，执行文件与 `.dmc/` 父目录 `fsync` 刷盘；
  3. **换文件并刷盘**：新文件统一先写 `.tmp` 临时文件、`fsync` 后原子替换目标，再将 `instance.toml` 的 `mutation_rev + 1` 原子替换落盘，并对变动父目录执行刷盘；
  4. **后摘施工牌**：所有替换持久化完成后，**最后才删除 `.dmc/pending_op.json`**（并刷新父目录；若是合并副本同步删掉临时副本）。
* **断电/闪退安全自愈（未知文件保全现场）**：下次启动若发现残留 `.dmc/pending_op.json`，立即在实例锁内锁死该实例启动按钮（所有 `rel_path` 同样强制经 `resolve_in_sandbox` 校验）：先全量预检每项 `old_backup_ref`（`trash/blobs/` 或 `configs.tar.zst`）存在且匹配 `old_sha256`；逐项比对当前磁盘文件——已匹配旧态（`old_sha256` 或 `existed_before = false` 且不存在）跳过，匹配 `expected_new_sha256` 则安全删除新增项或从备份原子还原旧文件；**一旦发现某文件既不匹配旧指纹也不匹配 `expected_new_sha256`（外部手改未知文件）或备份缺损，立即停止改动保全完整现场绝不乱删，弹窗交由玩家确认处理！**

---

## 4. 极简 SQLite 数据库（`app.db`：4 张业务表 + 1 张 FTS5 虚表）

`dmc-core` 强制启用 `rusqlite` 的 **`bundled` 静态编译**（内置最新 SQLite 与 FTS5 `trigram`，避开 macOS 系统库无 `fts5` 的坑），每次建连接必设 `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;`；**M1 首次启动即通过 `PRAGMA user_version` 嵌入式迁移一次性建齐下方 4 张业务表 + 1 张 FTS5 虚表（`zh_mod_fts`）全部 DDL**（M1 率先启用 `active_runs` 与 `cache_kv`，M2 启用 `zh_mod_index`/`zh_mod_fts` 中文词典检索与 `trash_entries` 回收区；事务内严禁夹带网络或大文件 I/O）：

```sql
-- 1. 开源中文 Mod 译名词典 + Trigram 全文索引（0 毫秒中文搜 Mod 核心表）
CREATE TABLE zh_mod_index (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    modrinth_slug TEXT,
    curseforge_id INTEGER,
    mcmod_id INTEGER,
    en_name TEXT NOT NULL,
    zh_name TEXT NOT NULL,
    aliases TEXT NOT NULL DEFAULT '', -- 常用简称与拼音（如 "jxdl create 齿轮"）
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_zh_mod_slug ON zh_mod_index(modrinth_slug);
CREATE INDEX idx_zh_mod_cf ON zh_mod_index(curseforge_id);

-- 必须用 trigram（unicode61 无法切分无空格中文，会导致搜“动力”找不到“机械动力”！）
CREATE VIRTUAL TABLE zh_mod_fts USING fts5(
    zh_name, aliases, en_name,
    content='zh_mod_index', content_rowid='rowid', tokenize='trigram'
);

CREATE TRIGGER zh_mod_index_ai AFTER INSERT ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name) VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;
CREATE TRIGGER zh_mod_index_ad AFTER DELETE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name) VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
END;
CREATE TRIGGER zh_mod_index_au AFTER UPDATE ON zh_mod_index BEGIN
    INSERT INTO zh_mod_fts(zh_mod_fts, rowid, zh_name, aliases, en_name) VALUES ('delete', old.rowid, old.zh_name, old.aliases, old.en_name);
    INSERT INTO zh_mod_fts(rowid, zh_name, aliases, en_name) VALUES (new.rowid, new.zh_name, new.aliases, new.en_name);
END;

-- 2. 本地回收区登记表（断网与绝版本地 Mod 100% 撤回兜底）
CREATE TABLE trash_entries (
    id TEXT PRIMARY KEY,
    blob_filename TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL,
    original_instance_id TEXT NOT NULL,
    original_rel_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    has_remote_source INTEGER NOT NULL DEFAULT 0, -- 0 = 本地绝版无源 Mod，淘汰时留到最后
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_trash_sha256 ON trash_entries(sha256);

-- 3. 运行中游戏进程登记表（防启动器重启后误改仍在后台运行的脱管 MC 实例）
CREATE TABLE active_runs (
    run_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    is_clone INTEGER NOT NULL DEFAULT 0 CHECK (is_clone IN (0, 1)),
    clone_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('STARTING', 'RUNNING', 'EXITED')),
    pid INTEGER,
    proc_start_time_ns INTEGER,       -- 结合 OS 进程启动时间防 PID 循环复用误判
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_active_runs_inst ON active_runs(instance_id, state);

-- 4. 通用键值缓存表（承载版本清单缓存、CLI L2 5分钟一次性 confirm_token、Phase 2 简介翻译缓存）
CREATE TABLE cache_kv (
    key TEXT PRIMARY KEY,             -- 如 "confirm:<token>"、"manifest:mc"、"trans:<project_key>"
    value TEXT NOT NULL,              -- JSON 载荷（confirm_token 含 command 与 BTreeMap Canonical params_sha256）
    expires_at INTEGER                -- Unix 秒级过期时间（NULL 表示不过期）
);
CREATE INDEX idx_cache_kv_exp ON cache_kv(expires_at);
```

* **中文搜索路由与分批同步**：词典后台刷新按 **500 条一批** 短事务提交；搜索词 `char_len >= 3` 时走 `zh_mod_fts MATCH '"' || replace(?1, '"', '""') || '"'` + `bm25(zh_mod_fts, 10.0, 5.0, 2.0)` 排序；**`char_len` 为 1–2 字（如“连锁”“钠”）时自动走 `zh_mod_index` `LIKE '%词%' ESCAPE '\'` 兜底**（万行内存页扫描 `< 1ms`）。
* **L2 确认口令防重放**：CLI 二次确认令牌存于 `cache_kv`（键 `"confirm:<token>"`），核销时必须用单条 **`DELETE FROM cache_kv WHERE key = ?1 RETURNING value, expires_at;`** 原子撕票并校验未过期及 `params_sha256` 一致。

---

## 5. 零弹窗加密凭据箱、清晰沙盒与 5 出口全局脱敏（守住 INV-03 / INV-04）

### 5.1 `credentials.enc` 跨平台零弹窗密钥模型
* **Windows**：首次用 `OsRng` 生成 32 字节主密钥，经系统 **DPAPI `CryptProtectData`（`CRYPTPROTECT_UI_FORBIDDEN`，禁设 `LOCAL_MACHINE`）** 加密存为 `credentials.key.dpapi`；`credentials.key.dpapi` 与 `credentials.enc` 读写统一使用唯一本人白名单 `AllowedVaultSids = [current_user_sid]`（设 `PROTECTED_DACL_SECURITY_INFORMATION` 禁继承，不加 `SYSTEM` 等多余项防自锁，违规报 `CREDENTIALS_INSECURE_PERMISSIONS`）。
* **macOS / Linux**：32 字节随机主密钥存为 `credentials.key`（强制 `0600`），每次读取前用 `symlink_metadata` 校验非软链、属主匹配且 **`(mode & 0o077) == 0`**（权限被放宽立即拒载提示 `chmod 600` 修复）。
* **载荷加密与边界**：通过 `HKDF-SHA256(info = b"deepminecraft.credentials.v1")` 派生子密钥 + **`XChaCha20-Poly1305`**（45B 文件头 `b"DMCC" || 0x01 || 16B Salt || 24B Nonce` 作 AAD）+ `.tmp` `fsync` 原子 `rename` 落盘。诚实边界：防明文扫描、防其他系统用户、防误分享配置且零弹窗；不防同账号已感染木马，换电脑后重新点一次登录即可。

### 5.2 实例路径沙盒与受保护元数据边界（`resolve_in_sandbox`）
所有实例/副本内的文件读写命令及 `pending_op.json` 恢复路径统一经沙盒边界校验，敏感文件读写删绑定**已验证父目录句柄**（如 `cap-std::fs::Dir` 安全目录句柄）执行以消除先验后用 TOCTOU 调包竞态：
1. **前置拦截**：拒绝空字节 `\0`、任意 `..` 组件、Windows UNC 网络路径（`\\server\share` / `\\?\UNC\`）、设备名（`CON`/`NUL`）与冒号数据流 `:`；统一剥离 Windows `\\?\` 磁盘前缀作为比对基准（超 248 字符 I/O 时自动补回 `\\?\`）；
2. **支持待建新文件的祖先物理校验**：向上回溯时用不跟随软链接的 `symlink_metadata` 识别**悬空软链接**（直接拒为 `SANDBOX_VIOLATION` 防 `O_CREAT` 写穿），对最近已存在祖先目录执行 `std::fs::canonicalize` 并按 `Path::components()` 断言 `starts_with(&canon_root)`，拦截一切指向沙盒外的 Symlink / Junction，再在已验证父目录句柄上操作干净尾段；
3. **大小写不敏感死守 `saves/` 与核心元数据保护**：
   * 正式实例下首段路径转小写等于 `"saves"`（通杀 `Saves/`、`SAVES/` 及指向 `saves` 的内部软链）时，普通 `workspace.*` 写删直接拒绝，专用删档指令 100% 强制进入桌面端真人类点击的 **Level 3 红框 60s 倒计时弹窗**！（注：切换 `DataRoot` 等专用宿主机路径设置走独立 L3 确认）；
   * **`workspace.*` 防绕过内部账本与真值配置**：通用 `workspace.*` 编辑仅开放玩家内容目录（如 `mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`.dmc/PROJECT.md`），**严禁修改或删除 `instance.toml`（含 `mutation_rev` 与 `[hooks]`，只能走核心专用实例配置服务）、`.dmc/pending_op.json`、`.dmc/snapshots/` 与 `.dmc/sessions/`**，彻底堵死绕过修订号递增或篡改恢复账本的后门！

### 5.3 五出口全局脱敏管线与必测向量（`dmc_core::security::redact_line`）
流经 **① 游戏日志 ② Tool Result（含 `cache/artifacts/`） ③ Session JSONL ④ 发往 LLM 请求 ⑤ 崩溃导出 `.zip` 内全部文件（含 JVM 直接落盘的 `hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log`，按行流式清洗）** 的文本，严格按三步顺序替换并统一输出 `<REDACTED:...>`：
1. **已登记秘密按长度降序精确替换**（`AhoCorasick` `LeftmostLongest`，长词优先防短密钥切碎长密钥）；
2. **结构化代理 URL 与野生令牌兜底**：提取 `(https?|socks5h?)://` 后的 `authority` 段，**用 `rfind('@')` 定位最后一个 `@`**，将其左侧整段 `userinfo` 遮蔽为 `<REDACTED:proxy_auth>`（完美兼容含 `@` 的复杂代理密码！）；同步正则遮蔽 `--accessToken <v>`、`Bearer <v>`、`eyJ...` JWT 与 `sk-...` Key；
3. **`<USER_HOME>` 跨格式路径匿名化**：将当前用户主目录的 JSON 双反斜杠 `\\`、URL 编码、` / `、`\` 四种变体（忽略大小写）统一替换为 `<USER_HOME>`。

| 编号 | 场景 | 输入示例 | 期望五出口一致输出 |
| :--- | :--- | :--- | :--- |
| **TV-01** | 长短重叠防切碎 | `key=sk-abc123XYZ999`（同时登记了短串 `sk-abc123` 与全串） | `key=<REDACTED:secret>` |
| **TV-02** | 启动令牌与 JWT | `--accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_12345` | `--accessToken <REDACTED:mc_token>` |
| **TV-03** | 含 `@` 代理密码 | `proxy=http://user:p@ss@proxy:8080 Authorization: Bearer tok_98765` | `proxy=http://<REDACTED:proxy_auth>@proxy:8080 Authorization: Bearer <REDACTED:token>` |
| **TV-04** | 用户主目录各变体 | `C:\Users\张三\mods` / `{"p":"C:\\Users\\张三"}` / `file:///C:/Users/%E5%BC%A0%E4%B8%89/a` | `<USER_HOME>\mods` / `{"p":"<USER_HOME>"}` / `file:///<USER_HOME>/a` |
