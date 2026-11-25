---
doc_id: save-git-spec
title: 区块级类 Git 存档时光机规格（SaveGit，Phase 2 新增功能）
phase: [2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-cli, desktop]
depends_on: [design, storage-schema, inspector-crash-spec, protocol]
status: locked
---

# DeepMinecraft 区块级类 Git 存档时光机规格（SaveGit）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md) · [总纲](./DESIGN.md)
>
> **⚡ 30 秒看懂本篇**：
> * **零 Mod 全版本通吃，省下 95%+ 硬盘**：直接把 Minecraft 存档里的 `.mca` 区域文件按**单个区块**切片算指纹，原版、五大加载器和任意 Mod 整合包 100% 通用；2 GB 的大世界备 100 次，总占用往往只有 ~2.1 GB。
> * **最保险双触发 + 三大玩法**：每次**启动游戏前 + 退出游戏后**自动增量拍快照（没变化 0 写入、有变化通常 `< 0.5 秒`）；支持**时间线回滚、平行分支切换、坏档单区块三件套（`region`/`entities`/`poi`）精准手术**，**严禁做危险的自动 Merge 合并**。
> * **跟着版本走、不爆小文件、严守红线**：仓库存于当前版本内的 `.dmc/save_repos/`，用 64 MiB **Packfile 大包**避免爆出几十万个小文件；自动容量清理**永久锁死星标里程碑**；零 AI 依赖（守住 `INV-01`），改写正式存档必过 **L3 60 秒红框弹窗**（守住 `INV-03`），绝不进入 AI 隔离副本（守住 `INV-05`）。

---

## 1. 整体工作流与四条硬性边界

```text
[玩家点启动游戏]
        │
        ▼  ① 启动前自动增量快照（持实例锁，先于 active_runs STARTING 登记）
           • 比对各 .mca 的 (size, mtime)：无变动 0 字节读取直接跳过！
           • 有外部改动/手改：只切变动的 .mca，通常 < 0.5 秒追加写入 Packfile
        │
        ▼
[Minecraft 正常运行（运行期间严禁扫盘，杜绝半新半旧撕裂快照）]
        │
        ▼  ② 游戏正常或异常退出后自动快照（active_runs = EXITED 且 session.lock 释放后触发）
        │
        ├──▶ 正常游玩结束 ──▶ 时间线自动前进 1 步（可随时星标为「永久里程碑」或拉出平行分支）
        │
        └──▶ 遭遇坏档崩溃（命中崩溃规则 #13 Ticking entity / block entity 坐标 (x, y, z)）
                   │
                   ▼ 自动换算故障区块号 (cx, cz) 与区域文件 r.<rx>.<rz>.mca
                   ├──▶ 稳妥方案：一键整档回滚至「启动前快照」（L3 60s 红框确认）
                   └──▶ 精准方案：单区块三件套（region + entities + poi）外科手术回退该坏区块，
                                  同晚在别处盖的建筑一砖不动！（手术前自动拍兜底快照 + L3 确认）
```

### 四条绝对不踩的红线
1. **零 AI 依赖（守住 INV-01）**：纯 Rust 实现于 `crates/dmc-core/src/mc/save_git/`，不配任何 API Key 100% 独立可用。
2. **只做时间线与分支切换，绝不做自动 `git merge`**：代码是纯文本可以逐行合并，但 MC 存档里**背包（`level.dat`）+ 实体/矿车（`entities/`）+ 方块/箱子（`region/`）+ Mod 全局网络（`data/`）** 强耦合；硬合并两个平行分支必然引发刷物品、吞箱子或 Mod 列车断轨崩档，因此本规格**只提供快照提交、分支切换（Checkout）与受控单区块手术**。
3. **跟着版本走，绝不进入 AI 隔离副本（守住 INV-05）**：区块仓库固定存放在 `<DataRoot>/instances/<id>/.dmc/save_repos/`，与该版本的 `saves/` 同卷且随版本迁移/删除自动同步；创建 `<DataRoot>/clones/<clone_id>/` 测试副本时，与 `saves/` 一并硬性排除，**绝不复制任何正式存档历史**。
4. **读档无感、写档必过 L3 红框（守住 INV-03 / INV-06）**：
   * 拍快照、查历史、星标里程碑、建分支指针均只读 `saves/`，属于 **L1 安全操作**；
   * **切分支、整档回滚、单区块手术**会覆写正式 `saves/`，必须在实例锁内确认无活跃 JVM、**先自动给当前状态拍一张兜底快照**、经过桌面端 **固定 60 秒倒计时 L3 红框弹窗**（离线 `dmc` CLI 直接返回 `GUI_NOT_CONNECTED` 退出码 `4`），再同卷原子替换落盘。

---

## 2. 区块级拆包协议：怎么做到原版与任意 Mod 100% 通吃？

### 2.1 `.mca` 区域文件零解压切片（不碰 NBT，零破坏 Mod 数据）
Minecraft Java 版自 1.2 起统一使用 Anvil（`.mca`）格式保存区块：
* 每张 `r.<rx>.<rz>.mca` 固定对应 **32 × 32 = 1,024 个区块**：
  * `0..4096` 字节：**位置表**（每区块 4 字节：3 字节 4 KiB 扇区偏移 + 1 字节扇区数）；
  * `4096..8192` 字节：**时间戳表**（每区块 4 字节大端 Unix 秒级最后修改时间）；
  * `8192..EOF`：**区块载荷区**（每区块头为 `4 字节长度 + 1 字节压缩方式 + 原始压缩载荷字节`）。
* **零解压直哈希核心技巧**：
  * 切片器**绝不解压、绝不解析 NBT**，而是直接把每个非空区块的 `[compression_type (1B) || raw_compressed_bytes]` 当作不可变二进制块计算 `SHA-256`；
  * 这样既省掉了 90%+ 的 CPU 开销（单张 `.mca` 切片 `< 1 ms`），又对任何 Mod 的自定义方块/实体/NBT 格式 **100% 透明无损**；
  * **兼容 MC 1.15+ 超大溢出区块（`.mcc`）**：当区块压缩方式高位（`0x80`）置位时，规范对应同目录的 `c.<cx>.<cz>.mcc` 外部文件；切片器同步把该 `.mcc` 关联进同一区块条目一并哈希存库，彻底防止超大型红石/NBT 区块被漏备！

### 2.2 四类文件统一进同一棵快照树（确保整档状态一致）
一次提交（Commit）不是只拍 `region/`，而是把整个存档文件夹拍成一棵原子快照树（Tree）：

| 文件类别 | 扫描范围（自动兼容原版与所有 Mod 维度） | 去重存储方式 |
| :--- | :--- | :--- |
| **1. 区块区域文件（`.mca`）** | 主世界 `region/`、`entities/`、`poi/`；下界 `DIM-1/{region,entities,poi}/`；末地 `DIM1/{region,entities,poi}/`；任意 Mod 维度 `dimensions/<ns>/<name>/{region,entities,poi}/` | 按 **1,024 槽位区块表** 拆分成独立区块对象（零解压直存，仅保留非空槽位的 `(slot, timestamp, chunk_sha256, optional_mcc_sha256)`） |
| **2. 溢出外部区块（`.mcc`）** | 与 `.mca` 同目录的 `c.<cx>.<cz>.mcc` | 绑定到对应区块对象一起存入 Packfile |
| **3. 非区块全局状态文件** | `level.dat`、`playerdata/*.dat`、`data/*.dat`、`stats/`、`advancements/`、`datapacks/` 及其他 Mod 自定义数据文件 | 按整文件流式算 `SHA-256` 存入 Packfile（对未压缩文本/配置启用 `zstd` 压缩） |
| **4. 固定忽略项** | `session.lock`、`*.lock`、以及指向存档外的任何软链接（跳过防逃逸） | 不入库；还原时不破坏有效运行锁检查 |

### 2.3 启动前 `< 0.5 秒` 极速扫描策略
为了保证「每次启动前自动拍一次」几乎零等待，提交扫描采用**三层短路跳过**：
1. **文件级快筛**：对比存档内每个文件的 `(rel_path, size_bytes, mtime_ns)` 与上次 `HEAD` 提交的缓存表——完全未变动的 `.mca` 和普通文件 **0 字节读取直接复用上次的树哈希**；
2. **区块级快筛**：对 `mtime` 或体积发生变化的 `.mca`，读入内存后先按每区块原始载荷算 `SHA-256` 查本地对象索引，已存在的区块对象跳过写入，只把真正变动的几十个区块顺序追加到 Packfile；
3. **零改动免提交**：如果整棵快照树的根哈希与当前 `HEAD` 完全一致（例如退出游戏后刚自动拍过，玩家直接再次点启动），**直接返回「无变更跳过」**，0 磁盘写入、不产生垃圾空提交！

---

## 3. 硬盘目录结构与 Packfile 大包设计（消灭小文件爆炸）

### 3.1 独立存于版本目录内（不膨胀全局 `app.db`，守住 INV-06）
每个正式版本下的存档仓库存放在 `<DataRoot>/instances/<id>/.dmc/save_repos/`：

```text
<DataRoot>/instances/<id>/.dmc/save_repos/
└── <repo_id>/                          # 由存档名规范化 + 短校验后缀构成（安全单段目录名，防非法字符与大小写冲突）
    ├── repo.toml                       # 人类可读元信息：绑定 save_name、HEAD、活跃分支、单库配额（4 GiB / 30 天）
    ├── index.db                        # 本存档专属极简 SQLite WAL 索引（不进全局 4 表 app.db！）
    ├── packs/
    │   ├── pack_000001.dmcp            # 只追加大包文件（单包写满 64 MiB 自动滚动开新包，硬盘永远只有几个大文件）
    │   └── pack_000002.dmcp
    └── trees/
        └── <commit_ulid>.tree.zst      # 每次提交的完整存档树清单（zstd 压缩，通常仅几十 KB）
```

> **为什么每个存档用自己的 `index.db`，而不塞进 `<AppDir>/app.db`？**
> 一来严格守住 `INV-06`（全局 `app.db` 永远精简为 4 张核心表）；二来所有历史、索引、Packfile 全跟着版本文件夹走，玩家整体拷贝、转移或删掉某个版本时天然干干净净，绝不留跨盘孤儿数据！

### 3.2 `Packfile`（`.dmcp`）二进制帧格式与断电安全
硬盘上最怕出现 20 万个零碎小区块文件把 Windows NTFS 拖死。我们采用类似 Git Packfile 的顺序追加大包：
* **单条对象帧格式**：
  ```text
  [Magic "DMCB" (4B)] [Kind (1B: 1=Chunk, 2=File)] [Codec (1B: 0=Raw, 1=Zstd)]
  [SHA-256 (32B)] [RawLen (u32 LE)] [StoredLen (u32 LE)]
  [Payload (StoredLen bytes)] [CRC32 (u32 LE)]
  ```
* **避免无效二次压缩**：`.mca` 区块载荷本身已经做过 zlib/lz4 压缩，默认以 `Codec = Raw` 原样写入，省 CPU 且读还原零解压；未压缩的大配置文件/数据文件自动走 `Codec = Zstd`。
* **单存档 `index.db` 极简 3 表**：
  * `pack_objects(sha256 PRIMARY KEY, pack_id, offset, stored_len, raw_len, kind, codec, crc32)`：O(1) 查重与定位；
  * `commits(commit_id PRIMARY KEY, parent_id, branch_name, tree_sha256, trigger_kind, message, pinned, changed_chunks, added_bytes, created_at)`：`trigger_kind` 区分 `pre_launch` / `post_exit` / `manual` / `pre_restore_guard`；
  * `branches(name PRIMARY KEY, head_commit_id, updated_at)`：平行分支指针（默认分支 `main`）。
* **断电零损坏写入顺序**：
  1. 顺序追加新对象到当前 `pack_XXXXXX.dmcp` → `fsync` 刷盘；
  2. 在 `index.db` 事务内登记新增 `pack_objects` 与 `commits`；
  3. `.tmp` + `fsync` + 原子 `rename` 落盘 `trees/<commit_id>.tree.zst`；
  4. 最后更新 `branches` 的 `head_commit_id` 与 `repo.toml`；
  * 任何一步中途断电，分支指针仍指向上一个完好提交，未挂钩的 Packfile 尾部半截帧在下次打开时校验 CRC32 自动截断清理，历史 100% 完好！

---

## 4. 四大核心玩法的精确工程规范

### 4.1 自动双触发与星标里程碑（`commit` & `pin`）
* **启动前自动拍（`pre_launch`）**：在 `AppCore` 启动流程拿到单实例锁之后、登记 `STARTING` 之前执行；单存档超时保护（默认可配置）且跳过无变动存档，一般耗时 `< 0.5 秒`。
* **退出后自动拍（`post_exit`）**：游戏进程退出、`active_runs` 写为 `EXITED` 且确认目标存档 `session.lock` 已释放后触发，记录本局真实进度。
* **手动星标里程碑（`pinned = true`）**：玩家随时可以给某次快照点「★ 星标」并写备忘（如「下末地打龙前」「机械动力主厂竣工」），**自动清理绝对跳过星标提交**。

### 4.2 平行分支与整档切换（`branch` & `checkout`）
* **拉分支（0 毫秒、0 空间）**：只需在 `branches` 表新增一条记录指向当前 `commit_id`（例如从 `main` 拉出 `redstone-lab` 分支）。
* **切分支 / 整档回滚（L3 红框保护）**：
  1. 持单实例锁，确认 `active_runs` 无运行中 JVM 且存档无活跃 `session.lock`；
  2. 走桌面端 **L3 60 秒红框确认弹窗**（写清目标存档、当前分支/目标快照时间与说明）；
  3. **先自动给当前磁盘上的存档拍一张兜底提交（`trigger_kind = 'pre_restore_guard'`）**，防止点错反悔；
  4. 对比当前工作区与目标提交的树清单：未变动的 `.mca` 一字节不动，只把变动过的 `.mca` 在同卷临时目录 `.restore-staging-<ulid>` 拼装校验完（核对每块 CRC32 与 SHA-256），再与变动非区块文件一起执行原子替换，最后切换 `HEAD`！

### 4.3 坏档单区块三件套精准手术（`restore_chunks`，联动崩溃规则 #13）
当 M2 离线崩溃诊断第 13 条（`TickingEntityOrBlock`）抓出故障方块或实体坐标 `(x, y, z)` 时，启动器可直接算出目标区块并开放精准手术：
* **防负坐标偏移 1 格的精确数学公式**（严禁直接用整数 `/` 和 `%`！必须用欧几里得除法）：
  * 区块坐标：`cx = x.div_euclid(16)`，`cz = z.div_euclid(16)`
  * 区域文件坐标：`rx = cx.div_euclid(32)`，`rz = cz.div_euclid(32)` → 对应文件 `r.{rx}.{rz}.mca`
  * `.mca` 内部槽位：`local_x = cx.rem_euclid(32)`，`local_z = cz.rem_euclid(32)`，`slot = local_x + local_z * 32`（`0..1024`）
  * 例如坐标 `(-1, 64, -1)` → 区块 `(-1, -1)` → 区域 `r.-1.-1.mca` 的槽位 `(31, 31)`！
* **三件套强绑定同步恢复**：
  * 玩家选定目标维度、历史快照及目标区块（支持单区块或以故障区块为中心的 3×3 缓冲圈）后，引擎**强制同时从该历史快照取出并覆盖目标区块在 `region/`、`entities/`、`poi/` 三个目录中的对应槽位**（含对应的溢出 `.mcc`；若历史快照中该槽位为空则同步清空当前对应槽位）；
  * 同一张 `.mca` 里其他 1,023 个健康区块原样保留，世界里其他几百张 `.mca` 一字节不动！
* **诚实风险提示 + 兜底快照**：L3 弹窗中明确告知「若故障区块内包含跨区块 Mod 列车/多方块结构或刚取出的箱子物品，建议优先选整档回滚」；手术前同样自动拍一张 `pre_restore_guard` 兜底快照，随时可一键撤销手术！

### 4.4 自动空间上限与安全垃圾回收（Mark-and-Sweep GC）
* **默认单存档配额**：`max_repo_bytes = 4 GiB`（4,294,967,296 字节）且 `max_age_days = 30`（均可在配置中调整或关闭自动清理）。
* **三条永久免死金牌（GC 绝不删除）**：
  1. 每一条分支当前的 `HEAD` 提交；
  2. 所有玩家手动点星的里程碑提交（`pinned = true`）；
  3. 当前活跃分支最近至少 `5` 条自动提交（保证手滑后永远有近期退路）。
* **不卡顿的分包整理（Pack Compaction）**：
  1. 按时间从旧到新清理超出配额的非免死自动提交记录（及对应 `.tree.zst`）；
  2. **Mark（标记）**：遍历所有仍存活提交的树清单，收集存活对象 `SHA-256` 集合；
  3. **Sweep & Compact（整理）**：仅当某个旧 `pack_XXXXXX.dmcp` 中「已失效字节占比 `>= 40%`」时，将其存活对象流式抄写进新 Packfile，先 `fsync` 新包并原子更新 `index.db` 指针，最后才删除旧包文件——全程断电安全、不伤 SSD！

---

## 5. 未来落地蓝图：模块拆分、指令协议与必测反例

### 5.1 Rust 模块拆分（归入 `crates/dmc-core/src/mc/save_git/`，单文件 `<= 400` 行）
| 文件路径 | 职责 |
| :--- | :--- |
| `mc/save_git/mod.rs` | 公开类型、配置配额、入口门面与错误包装 |
| `mc/save_git/mca.rs` | `.mca` / `.mcc` 只读切片、零解压区块提取、欧几里得负坐标换算与 `.mca` 重写拼装 |
| `mc/save_git/pack.rs` | 64 MiB 只追加 `.dmcp` Packfile 读写、CRC32 校验、尾帧自愈与 Mark-and-Sweep 压缩 GC |
| `mc/save_git/index.rs` | 单存档独立 SQLite `index.db` 迁移、`pack_objects` / `commits` / `branches` 事务读写 |
| `mc/save_git/ops.rs` | 自动/手动提交、平行分支、整档 Checkout、单区块三件套精准手术与原子发布 |
| `mc/save_git/tests.rs` | 全真 `.mca` 二进制夹具单元测试与断电/负坐标/GC 回归测试 |

### 5.2 统一指令与风控分级（接入 `dmc-core::commands` 与 `dmc` CLI）
| 指令 ID | 功能说明 | 风控分级与离线 CLI 行为 |
| :--- | :--- | :--- |
| `save_git.status` / `save_git.log` | 查看存档时光机状态、空间占用、分支与提交时间线 | **L1 安全**（离线 CLI 直跑） |
| `save_git.commit` / `save_git.pin` | 手动拍增量快照、星标或取消星标里程碑 | **L1 安全**（离线 CLI 直跑） |
| `save_git.branch_create` / `save_git.branch_list` | 创建或列出平行分支 | **L1 安全**（离线 CLI 直跑） |
| `save_git.gc` | 按配额触发垃圾回收并压缩高空洞 Packfile | **L2 中危**（CLI 走 5 分钟一次性 `confirm_token`） |
| `save_git.checkout` | 切换分支或整档回滚至指定历史快照 | **L3 极危**（必过桌面 60s 红框；离线 CLI 返 `GUI_NOT_CONNECTED` 退出码 `4`） |
| `save_git.restore_chunks` | 按方块/区块坐标对目标维度执行 `region+entities+poi` 三件套精准手术 | **L3 极危**（必过桌面 60s 红框；离线 CLI 返 `GUI_NOT_CONNECTED` 退出码 `4`） |

### 5.3 上线前必过 6 项硬验收反例
1. **极速去重与逐字节还原**：在含 500 个区块的真实 `.mca` 测试档里仅修改 1 个区块，验证第二次提交新增 Packfile 字节 `< 50 KiB`，检出回滚后 `.mca` 逐字节完全一致；
2. **负坐标精确命中**：输入故障坐标 `(-1, 64, -1)` 与 `(-513, 70, 32)`，验证欧几里得换算精确命中 `r.-1.-1.mca (31, 31)` 与 `r.-2.0.mca (31, 2)`，零偏 1 格 Bug；
3. **单区块三件套强绑定**：同步构造 `region`、`entities`、`poi` 与溢出 `.mcc`，验证单区块手术同时回退四者且同张 `.mca` 内其余区块一字节未变；
4. **GC 死保星标与分支**：连续制造 100 次自动提交并在中段星标 2 个里程碑、拉出 1 条分支后跑 GC，验证旧自动提交空间成功释放，而所有星标快照与各分支 `HEAD` 均 100% 可完整检出；
5. **运行期防撕裂**：模拟 `active_runs` 活跃或 `session.lock` 存在时调用提交/回滚，验证拒绝写盘或跳过撕裂扫描；
6. **红线联动验证**：验证离线 `dmc` CLI 调 `save_git.checkout` / `save_git.restore_chunks` 返回退出码 `4`（`GUI_NOT_CONNECTED`），且创建 `clones/` 隔离副本时 `.dmc/save_repos/` 100% 不被复制。
