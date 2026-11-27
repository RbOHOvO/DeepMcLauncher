---
doc_id: storage-schema
title: 文件目录树、SQLite 表结构与安全存储规格
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, dmc-cli, desktop]
depends_on: [design, protocol]
status: locked
---

# DeepMinecraft 文件目录、数据库与安全存储规格

> 导航：[返回总目录](./README.md) · 上一篇：[桌面直通与 CLI 协议](./PROTOCOL.md) · 下一篇：[内置 AI 工作台](./HARNESS_SPEC.md)

---

## 1. 双根目录划分

### 1.1 应用配置目录（`AppDir`）
存放全局配置、加密凭据、本地索引与进程状态，路径随操作系统固定：
* macOS：`~/Library/Application Support/DeepMinecraft/`
* Windows：`%APPDATA%\DeepMinecraft\`
* Linux：`${XDG_DATA_HOME:-~/.local/share}/deep-minecraft/`

```text
<AppDir>/
├── config.toml                # 全局配置（DataRoot 路径、主题、BMCLAPI/DoH 开关、多账号元数据与默认账号、AI 模型配置）
├── credentials.enc            # 加密凭据库（按 cred_key 存各账号正版/外置令牌、API Key、代理口令，HKDF + XChaCha20-Poly1305）
├── credentials.key            # [macOS/Linux] 32 字节随机主密钥（强制 0600，权限放宽即拒绝加载）
├── credentials.key.dpapi      # [Windows] DPAPI 绑定当前登录用户加密的主密钥（仅当前用户 DACL）
├── app.db                     # SQLite 数据库（4 张业务表 + 1 张 FTS5 虚表，M1 启动迁移一次建齐 DDL）
├── global_sessions/           # 全局会话 AI 对话记录（<session_id>.jsonl，已脱敏）
├── run/
│   ├── app.lock               # 核心写排他锁（桌面端未运行时供 dmc CLI 防止并发写冲突）
│   └── api.json               # 桌面端运行时写入的 { port, token, pid }（0600，供 dmc CLI 连接 127.0.0.1）
└── logs/
    └── app.log                # 启动器滚动日志（已脱敏）
```

### 1.2 数据根目录（`DataRoot`）
存放游戏资源、实例文件、隔离副本与本地回收区，可在首次启动或设置页指定任意本地分区。初始化与迁移时强制校验 `instances/`、`clones/`、`trash/` 位于同一文件系统（Unix 核对 `st_dev`，Windows 核对卷序列号并执行零字节 `rename` 探测），避免原子移动触发跨卷 `EXDEV` 错误：

```text
<DataRoot>/
├── pool/                      # 全局共享只读资源池（跨实例复用）
│   ├── assets/ & libraries/   # 原版资源与加载器依赖库
│   ├── runtimes/              # 按需安装的各版本 Java 运行时（Java 25 / 21 / 17 / 8）
│   └── tools/authlib-injector.jar
├── instances/                 # 正式实例目录（前端界面展示为「版本」，后端代码与目录统一保持 instance 语义）
│   └── <id>/                  # 结构见第 2 节
├── clones/                    # AI 排错试运行所用的物理隔离副本（结构与生命周期见第 3 节）
│   └── <clone_id>/
├── trash/blobs/               # 本地回收区文件池（<64位sha256>_<26位ulid>.bin，同卷原子 rename 入库）
└── cache/
    ├── downloads/             # 断点续传临时分片 (.part)
    ├── manifests/ & zh_index/ # 版本清单缓存与中文译名词典快照
    └── artifacts/<session_id>/# 超过 8–12 KB 的工具输出外置只读文件（<artifact_id>.txt，默认保留 7 天 / 512 MiB）
```

---

## 2. 正式实例与单源真值 `instance.toml`

### 2.1 实例目录结构
```text
<DataRoot>/instances/<id>/
├── instance.toml              # 实例唯一配置真值（含单调递增 mutation_rev，不在 SQLite 重复建镜像表）
├── .dmc/
│   ├── PROJECT.md             # 实例说明与维护备忘录（记录目标玩法、硬件约束与禁止改动项）
│   ├── pending_op.json        # 未完成写操作事务日志（写前创建、写完删除，异常中断重启后用于恢复）
│   ├── snapshots/<snap_id>/   # 历史快照：manifest.json（Mod 指纹与下载源清单）+ configs.tar.zst
│   ├── sessions/<sid>.jsonl   # 实例绑定的 AI 会话日志（只追加，已脱敏）
│   └── game_logs/<run_id>.log # 按次留存的脱敏游戏运行日志
├── mods/                      # 模组目录（禁用项后缀为 .jar.disabled）
├── config/ & defaultconfigs/ & kubejs/ & datapacks/
├── resourcepacks/ & shaderpacks/ & screenshots/
├── saves/                     # 正式存档目录（受 Level 3 确认保护，创建隔离副本时硬性排除）
└── logs/ & crash-reports/     # 游戏原生日志与崩溃报告
```

### 2.2 `instance.toml` 格式、多账号覆写与 `mutation_rev` 修订规则（`INV-06`）
实例列表直接通过扫描 `instances/*/instance.toml` 构建，不在 SQLite 维护副本，外部拷入目录或手动修改文件可直接生效：

```toml
schema_version = 1
id = "inst_01JXYZ..."
name = "机械动力轻养老"
group = "日常游玩"
starred = true
mutation_rev = 12              # 单调递增修订号（初始 0）：每次修改 Mod/配置/合并副本/回滚快照均原子 +1
created_at = "2026-11-24T10:00:00Z"

[game]
mc_version = "1.21.1"
loader = "fabric"              # "vanilla" | "fabric" | "neoforge" | "forge" | "quilt"
loader_version = "0.16.10"

[runtime]
java_mode = "auto"             # "auto" (按版本清单匹配 Java，含 Java 25 / macOS Rosetta 2) | "custom"
java_path = ""
memory_mode = "auto"           # "auto" | "fixed"
max_memory_mb = 4096
extra_jvm_args = []
quick_play_server = ""

[account]
override_account_id = ""       # 留空时回退至 config.toml 的 default_account_id；非空时绑定指定账号 ID

[hooks]                        # 修改本节需经 Level 2 确认；隔离副本试运行时强制禁用
pre_launch = ""
post_exit = ""

[stats]
play_time_sec = 3600
last_played_at = "2026-11-24T18:00:00Z"
```

* **多账号存储与路由语义**：`<AppDir>/config.toml` 的 `accounts` 列表支持同渠道并存多个账号（多个微软正版账号、多个同一或不同皮肤站的 Yggdrasil 外置账号、多个离线账号），并由 `default_account_id` 指定全局默认账号；各受保护账号凭据按独立 `cred_key` 存入 `credentials.enc`。启动实例时按「实例 `override_account_id` 非空优先 → 全局 `default_account_id` 兜底」解析生效账号。
* **连续修订段与文件指纹撤回校验**：正式实例每次写入（含快照回滚）均通过写 `instance.toml.tmp` + `fsync` + 原子替换将 `mutation_rev` 单调 `+1`。AI 连续修改记录 `{ snapshot_id, base_rev, last_rev }` 及涉及路径写后指纹；若 `last_rev != 当前 mutation_rev`（存在穿插写入），或持实例锁复核发现目标文件指纹/存否状态已被外部改动，则停用会话内撤回并引导通过快照历史恢复。

---

## 3. 隔离副本、本地回收区与崩溃恢复

### 3.1 物理隔离副本（`INV-05`）
副本位于 `<DataRoot>/clones/<clone_id>/`，内含记录源实例基线版本与文件指纹的 `clone_meta.json`：
1. **复制策略**：
   * **macOS (APFS) / Linux (Btrfs, XFS)**：优先调用系统写时复制（`clonefile` / `FICLONE`），不支持或失败时回退为常规文件拷贝；
   * **Windows (NTFS) 及无 CoW 分区**：先预检剩余磁盘空间（不足返回 `DISK_FULL`），再对白名单内容（`mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`resourcepacks/`、`shaderpacks/`、`instance.toml`、`options.txt`）执行独立文件拷贝，不使用 NTFS 硬链接，避免写入穿透正式实例。
2. **固定约束**：① 不复制 `saves/`、`logs/`、`.dmc/sessions/`、`.dmc/snapshots/` 与 `.dmc/save_repos/`；② 副本试运行强制忽略 `[hooks]`（`pre_launch` / `post_exit`）；③ 执行「应用变更」或「丢弃副本」后立即删除 `<clone_id>/`。
3. **隔离边界**：副本用于隔离配置文件与模组变更及试启动崩溃，试运行 JVM 仍以当前系统用户普通进程权限执行，不构成操作系统级恶意代码沙箱。

### 3.2 本地回收区与回滚预检
* 被移除或替换的 `.jar` 统一经同卷原子 `rename` 移入 `<DataRoot>/trash/blobs/<sha256>_<ulid>.bin`（Windows 文件被占用时按 `50/100/200/400ms` 退避重试），并在 `trash_entries` 写入索引。
* **容量淘汰策略（上限 2 GiB / 14 天）**：超限时按 `ORDER BY has_remote_source DESC, created_at ASC` 淘汰，优先清理可从远端重新下载的文件（`has_remote_source = 1`），保留无远端来源的本地文件（`has_remote_source = 0`），并跳过任意活动 `pending_op.json` 引用的备份对象。
* **回滚预检**：执行快照回滚前先校验全部目标文件在本地回收区或远端源是否完整可用；若存在缺失的本地无源 Mod，直接中止并返回 `ROLLBACK_MISSING_FILES`，不修改当前实例文件。

### 3.3 单实例互斥锁与 `.dmc/pending_op.json` 恢复流程
* **单实例锁与运行态登记**：每个正式实例由进程内异步互斥锁保护，启动游戏、异常恢复与所有正式实例写操作共用该锁：
  * 获取实例锁后先在 `active_runs` 写入 `state = 'STARTING'`，拉起子进程后回填 `(pid, proc_start_time_ns)` 并更新为 `'RUNNING'`（启动失败则更新为 `'EXITED'`）；
  * 启动器重启扫描 `active_runs` 时，若进程存活（PID 与启动时间匹配）或存在尚未核实的残留 `'STARTING'` 记录，均拒绝修改该实例并返回 `INSTANCE_BUSY`，直至核实进程已退出或由用户确认。
* **正式实例原子写操作顺序**：持有实例锁且确认无活跃进程后按序执行：
  1. 生成前置快照 `pre_snapshot_id`（`manifest.json` + `configs.tar.zst`），将待替换/删除的旧文件移入或备份至 `trash/blobs/` 并刷盘；
  2. 写入 `.dmc/pending_op.json`，记录 `pre_snapshot_id`、`op_kind` 及逐文件恢复项 `items: [{ rel_path, existed_before, old_backup_ref, old_sha256, expected_new_sha256 }]`，对文件及 `.dmc/` 目录执行 `fsync`；
  3. 新文件写入 `.tmp`、`fsync` 后原子替换目标路径，再将 `instance.toml` 的 `mutation_rev + 1` 原子落盘并同步父目录；
  4. 删除 `.dmc/pending_op.json` 并同步父目录（若为合并副本则同时清理源副本目录）。
* **中断恢复规则**：启动时若检测到残留 `.dmc/pending_op.json`，在实例锁内禁用该实例启动并对所有 `rel_path` 执行 `resolve_in_sandbox` 校验：先验证全部 `old_backup_ref` 存在且匹配 `old_sha256`；随后逐项核对当前文件——已处于旧状态（匹配 `old_sha256`，或 `existed_before = false` 且文件不存在）则跳过；匹配 `expected_new_sha256` 则删除新增文件或从备份原子还原旧文件；若发现任一文件既不匹配 `old_sha256` 也不匹配 `expected_new_sha256`，或备份文件缺失，立即中止自动回退、保留现场并交由用户确认。

---

## 4. SQLite 数据库表结构（`app.db`）

`dmc-core` 启用 `rusqlite` 的 `bundled` 静态编译（内置 SQLite 与 FTS5 `trigram` 分词器）。连接初始化固定执行 `PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;`。M1 首次启动通过 `PRAGMA user_version` 迁移一次性创建以下 4 张业务表与 1 张 FTS5 虚表（事务内禁止执行网络请求或大文件 I/O）：

```sql
-- 1. 中文 Mod 译名词典表
CREATE TABLE zh_mod_index (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    modrinth_slug TEXT,
    curseforge_id INTEGER,
    mcmod_id INTEGER,
    en_name TEXT NOT NULL,
    zh_name TEXT NOT NULL,
    aliases TEXT NOT NULL DEFAULT '', -- 简称与拼音检索词（如 "jxdl create 齿轮"）
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_zh_mod_slug ON zh_mod_index(modrinth_slug);
CREATE INDEX idx_zh_mod_cf ON zh_mod_index(curseforge_id);

-- 中文子串全文索引（使用 trigram 分词支持无空格中文匹配）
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

-- 2. 本地回收区索引表
CREATE TABLE trash_entries (
    id TEXT PRIMARY KEY,
    blob_filename TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL,
    original_instance_id TEXT NOT NULL,
    original_rel_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    has_remote_source INTEGER NOT NULL DEFAULT 0, -- 0 = 本地无远端源，淘汰优先级最低
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_trash_sha256 ON trash_entries(sha256);

-- 3. 运行中游戏进程表
CREATE TABLE active_runs (
    run_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL,
    is_clone INTEGER NOT NULL DEFAULT 0 CHECK (is_clone IN (0, 1)),
    clone_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('STARTING', 'RUNNING', 'EXITED')),
    pid INTEGER,
    proc_start_time_ns INTEGER,       -- 配合 PID 校验进程启动时间，防止 PID 复用误判
    started_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_active_runs_inst ON active_runs(instance_id, state);

-- 4. 通用键值缓存表（版本清单缓存、CLI L2 5 分钟一次性 confirm_token、简介翻译缓存）
CREATE TABLE cache_kv (
    key TEXT PRIMARY KEY,             -- 如 "confirm:<token>"、"manifest:mc"、"trans:<project_key>"
    value TEXT NOT NULL,              -- JSON 载荷（confirm_token 含 command 与 BTreeMap 规范化 params_sha256）
    expires_at INTEGER                -- Unix 秒级过期时间戳（NULL 表示不过期）
);
CREATE INDEX idx_cache_kv_exp ON cache_kv(expires_at);
```

* **中文词典查询与同步**：词典后台更新按 500 条分批提交短事务。查询词字符数 `char_len >= 3` 时执行 `zh_mod_fts MATCH '"' || replace(?1, '"', '""') || '"'` 并按 `bm25(zh_mod_fts, 10.0, 5.0, 2.0)` 排序；`char_len` 为 1–2 字（如“连锁”“钠”）时回退至 `zh_mod_index` 的 `LIKE '%词%' ESCAPE '\'` 扫描。
* **L2 确认令牌原子核销**：CLI 二次确认令牌存于 `cache_kv`（键 `"confirm:<token>"`），核销时执行单条 `DELETE FROM cache_kv WHERE key = ?1 RETURNING value, expires_at;` 原子删除并校验过期时间与 `params_sha256`。

---

## 5. 加密凭据存储、路径沙盒与五出口脱敏（`INV-03` / `INV-04`）

### 5.1 `credentials.enc` 密钥保护模型
* **Windows**：首次使用 `OsRng` 生成 32 字节主密钥，调用 DPAPI `CryptProtectData`（传入 `CRYPTPROTECT_UI_FORBIDDEN`，禁止设置 `LOCAL_MACHINE`）加密写入 `credentials.key.dpapi`。`credentials.key.dpapi` 与 `credentials.enc` 均设置 `PROTECTED_DACL_SECURITY_INFORMATION` 阻断权限继承，并校验 ACL 仅包含 `AllowedVaultSids = [current_user_sid]`，不符时返回 `CREDENTIALS_INSECURE_PERMISSIONS`。
* **macOS / Linux**：32 字节随机主密钥写入 `credentials.key`（权限 `0600`），每次读取前通过 `symlink_metadata` 校验非符号链接、属主为当前用户且 `(mode & 0o077) == 0`，否则拒绝加载。
* **加密格式与威胁边界**：由主密钥经 `HKDF-SHA256(info = b"deepminecraft.credentials.v1")` 派生子密钥，采用 `XChaCha20-Poly1305` 加密（45 字节头部 `b"DMCC" || 0x01 || 16B Salt || 24B Nonce` 作为 AAD），经 `.tmp` + `fsync` + 原子 `rename` 落盘。该机制用于防范明文凭据扫描、同机其他系统用户读取及误分享配置文件泄露，不防御当前系统用户会话内已获同等权限的恶意进程。

### 5.2 实例路径沙盒校验（`resolve_in_sandbox`）
实例与副本内的文件访问及 `pending_op.json` 恢复路径均须通过沙盒校验，敏感读写与删除操作绑定已验证的父目录句柄（`cap-std::fs::Dir`）以消除 TOCTOU 竞态：
1. **路径语法过滤**：拒绝空字节 `\0`、`..` 组件、Windows UNC 路径（`\\server\share` / `\\?\UNC\`）、保留设备名（`CON`、`NUL` 等）及备用数据流 `:`；比对前统一剥离 Windows `\\?\` 前缀（超 248 字符路径在底层 I/O 时补回 `\\?\`）。
2. **祖先路径与符号链接校验**：对待创建路径向上回溯时，使用 `symlink_metadata` 拦截悬空符号链接（直接返回 `SANDBOX_VIOLATION`，防止 `O_CREAT` 越界创建），对最近已存在祖先目录执行 `std::fs::canonicalize` 并按 `Path::components()` 校验 `starts_with(&canon_root)`，拒绝指向沙盒外的 Symlink 或 NTFS Junction。
3. **受保护子路径规则**：
   * 正式实例下首段路径忽略大小写匹配 `"saves"`（含 `Saves/`、`SAVES/` 及指向该目录的链接）时，常规 `workspace.*` 写删直接拒绝；存档删除与覆写还原必须经由桌面端进程内的 Level 3 60 秒倒计时确认弹窗执行；
   * 常规 `workspace.*` 接口仅允许访问内容子目录（`mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`datapacks/`、`.dmc/PROJECT.md`），禁止直接修改或删除 `instance.toml`、`.dmc/pending_op.json`、`.dmc/snapshots/`、`.dmc/sessions/` 与 `.dmc/save_repos/`。

### 5.3 五出口脱敏管线与测试向量（`dmc_core::security::redact_line`）
输出至 **① 游戏日志 ② 工具返回结果（含 `cache/artifacts/`） ③ Session JSONL ④ LLM 请求载荷 ⑤ 崩溃导出 `.zip` 内全部文件（含 `hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log` 按行流式处理）** 的文本，按以下顺序执行脱敏：
1. **已登记密钥最长优先匹配**：使用 `AhoCorasick`（`LeftmostLongest`）按长度降序替换已注册的令牌与密钥，防止短前缀截断长密钥；
2. **代理凭据与通用令牌规则匹配**：解析 `(https?|socks5h?)://` 后的 `authority` 段，通过 `rfind('@')` 定位最后一个 `@`，将其左侧完整 `userinfo` 替换为 `<REDACTED:proxy_auth>`（兼容密码中包含 `@` 的情况）；同时匹配替换 `--accessToken <v>`、`Bearer <v>`、`eyJ...` JWT 与 `sk-...` 密钥；
3. **用户主目录路径匿名化**：将当前用户主目录路径的 `/`、`\`、JSON 双反斜杠 `\\` 与 URL 编码四种形式（忽略大小写）统一替换为 `<USER_HOME>`。

| 编号 | 场景 | 输入示例 | 期望输出 |
| :--- | :--- | :--- | :--- |
| **TV-01** | 长短重叠密钥匹配 | `key=sk-abc123XYZ999`（同时登记短串 `sk-abc123` 与完整串） | `key=<REDACTED:secret>` |
| **TV-02** | 启动参数与 JWT | `--accessToken eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_12345` | `--accessToken <REDACTED:mc_token>` |
| **TV-03** | 含 `@` 的代理口令 | `proxy=http://user:p@ss@proxy:8080 Authorization: Bearer tok_98765` | `proxy=http://<REDACTED:proxy_auth>@proxy:8080 Authorization: Bearer <REDACTED:token>` |
| **TV-04** | 用户主目录多编码形式 | `C:\Users\张三\mods` / `{"p":"C:\\Users\\张三"}` / `file:///C:/Users/%E5%BC%A0%E4%B8%89/a` | `<USER_HOME>\mods` / `{"p":"<USER_HOME>"}` / `file:///<USER_HOME>/a` |
