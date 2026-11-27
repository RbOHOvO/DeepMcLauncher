---
doc_id: save-git-spec
title: 区块级存档版本控制规格（SaveGit）
phase: [2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-cli, desktop]
depends_on: [design, storage-schema, inspector-crash-spec, protocol]
status: locked
---

# DeepMinecraft 区块级存档版本控制规格（SaveGit）

> 导航：[返回总目录](./README.md) · 上一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md) · [项目总纲](./DESIGN.md)

---

## 1. 工作流与四项硬性约束

```text
[触发实例启动]
        │
        ▼  ① 启动前增量快照（pre_launch，持有实例锁，先于 active_runs STARTING 写入）
           • 比对各文件 (rel_path, size_bytes, mtime_ns)：未变化文件 0 字节读取直接复用旧哈希
           • 仅对发生变化的 .mca 按区块切分并追加写入新对象至 Packfile
        │
        ▼
[Minecraft 运行期（禁止扫描或写入 saves/，避免读取半刷盘撕裂状态）]
        │
        ▼  ② 退出后增量快照（post_exit，active_runs = EXITED 且 session.lock 释放后触发）
        │
        ├──▶ 常规退出 ──▶ 提交新节点并前移当前分支 HEAD（支持打星标 pin 或创建平行分支）
        │
        └──▶ 命中崩溃规则 #13（Ticking entity / block entity，提取故障坐标 (x, y, z)）
                   │
                   ▼ 经欧几里得除法换算区块 (cx, cz) 与区域文件 r.<rx>.<rz>.mca 槽位
                   ├──▶ 整档回滚：检出启动前快照（经 L3 60s 确认）
                   └──▶ 局部恢复：同步回退目标区块的 region + entities + poi（含 .mcc）
                                 （写入前自动生成 pre_restore_guard 保护快照 + L3 60s 确认）
```

### 硬性约束
1. **零 AI 依赖（`INV-01`）**：纯 Rust 实现于 `crates/dmc-core/src/mc/save_git/`，无需配置 API Key 即可完整运行。
2. **仅支持提交、检出与单区块恢复，禁止自动 Merge**：Minecraft 存档中的玩家数据（`level.dat`）、实体（`entities/`）、地形容器（`region/`）与模组全局状态（`data/`）存在跨文件强耦合，自动合并两个分支会导致物品复制、丢失或多方块结构损坏；因此仅提供快照提交（`commit`）、分支切换（`checkout`）与显式指定的单区块局部恢复（`restore_chunks`）。
3. **随实例存储，隔离副本硬性排除（`INV-05`）**：仓库位于 `<DataRoot>/instances/<id>/.dmc/save_repos/`，与实例 `saves/` 处于同一文件系统；创建 `<DataRoot>/clones/<clone_id>/` 隔离副本时与 `saves/` 一并跳过，不复制任何存档历史数据。
4. **读写风控分级（`INV-03` / `INV-06`）**：
   * 创建快照、查询历史、星标提交、创建分支仅读取 `saves/`，归类为 **L1 操作**；
   * **切换分支、整档回滚、单区块局部恢复**会覆写正式 `saves/`，必须在单实例锁内确认无活跃 JVM 且无 `session.lock`，先对当前磁盘状态生成一条 `pre_restore_guard` 兜底提交，并通过桌面端进程内的 **L3 60 秒倒计时确认弹窗**（桌面端未运行时 `dmc` CLI 直接返回 `GUI_NOT_CONNECTED`，退出码 `4`）后方可原子替换落盘。

---

## 2. 区块切片与快照树协议

### 2.1 Anvil（`.mca`）零解压区块切片
Minecraft Java 版 Anvil 区域文件 `r.<rx>.<rz>.mca` 固定承载 `32 × 32 = 1,024` 个区块槽位：
* `0..4096` 字节：位置表（每槽位 4 字节：高 3 字节大端 4 KiB 扇区偏移 + 低 1 字节扇区计数）；
* `4096..8192` 字节：时间戳表（每槽位 4 字节大端 Unix 秒级修改时间）；
* `8192..EOF`：区块载荷区（每区块头为 `4 字节精确长度 + 1 字节压缩类型 + 原始压缩字节流`）。

**零解压哈希与溢出块规则**：
* 切片器不解压 zlib/lz4 载荷、不解析 NBT 结构，直接将非空槽位的 `[compression_type (1B) || raw_compressed_bytes]` 作为不可变字节块计算 `SHA-256`，单文件切片耗时低于毫秒级，且对任意模组的自定义 NBT 数据完全透明无损；
* **MC 1.15+ 超大溢出区块（`.mcc`）关联**：当 `compression_type` 最高位（`0x80`）置位时，载荷存于同目录外部文件 `c.<cx>.<cz>.mcc`；切片器将该 `.mcc` 文件哈希同步记录在对应区块槽位元数据中并一并存入对象包。

### 2.2 快照树四类条目
每次提交将整个存档目录构建为一棵快照树（Tree）：

| 条目类别 | 覆盖范围（含原版与自定义模组维度） | 存储与去重方式 |
| :--- | :--- | :--- |
| **1. 区域文件（`.mca`）** | 主世界 `region/`、`entities/`、`poi/`；下界 `DIM-1/{region,entities,poi}/`；末地 `DIM1/{region,entities,poi}/`；模组维度 `dimensions/<ns>/<name>/{region,entities,poi}/` | 按 1,024 槽位拆分为独立区块对象，树清单记录非空槽位的 `(slot, timestamp, chunk_sha256, optional_mcc_sha256)` |
| **2. 溢出区块文件（`.mcc`）** | 与 `.mca` 同目录的 `c.<cx>.<cz>.mcc` | 关联至所属区块槽位并写入 Packfile |
| **3. 全局与玩家状态文件** | `level.dat`、`playerdata/*.dat`、`data/*.dat`、`stats/`、`advancements/`、`datapacks/` 及模组附加数据文件 | 按整文件流式计算 `SHA-256` 写入 Packfile（未压缩文本/配置启用 `zstd` 压缩） |
| **4. 忽略项** | `session.lock`、`*.lock` 及指向存档目录外部的符号链接 | 不纳入快照树；检出时不干扰运行锁判定 |

### 2.3 三级短路增量扫描
1. **文件元数据短路**：比对每个文件的 `(rel_path, size_bytes, mtime_ns)` 与当前 `HEAD` 缓存；未变化文件跳过磁盘内容读取，直接复用既有子树哈希；
2. **区块哈希查重**：仅读取元数据发生变化的 `.mca`，对各槽位原始载荷计算 `SHA-256` 并查询本地 `pack_objects` 主键，仅将首次出现的新区块追加写入 Packfile；
3. **空变更跳过**：若最终生成的根树哈希与当前分支 `HEAD` 的 `tree_sha256` 相同，直接跳过提交，不产生冗余空节点。

---

## 3. 目录布局与 Packfile 存储格式

### 3.1 单存档独立仓库目录（`INV-06`）
每个存档的版本库独立存放于 `<DataRoot>/instances/<id>/.dmc/save_repos/` 下，不向全局 `<AppDir>/app.db` 增加业务表，随实例目录迁移或删除时不会残留孤立索引：

```text
<DataRoot>/instances/<id>/.dmc/save_repos/
└── <repo_id>/                          # 存档名安全规范化前缀 + 短哈希后缀（防非法字符与大小写冲突）
    ├── repo.toml                       # 仓库元数据：绑定 save_name、当前分支、单库配额（默认 4 GiB / 30 天）
    ├── index.db                        # 单存档独立 SQLite WAL 索引库
    ├── packs/
    │   ├── pack_000001.dmcp            # 顺序追加对象包（单包达 64 MiB 自动切分新包，避免大量零碎小文件）
    │   └── pack_000002.dmcp
    └── trees/
        └── <commit_ulid>.tree.zst      # 单次提交的完整存档树清单（zstd 压缩）
```

### 3.2 `Packfile`（`.dmcp`）二进制帧与断电安全写入顺序
* **对象帧二进制布局**：
  ```text
  [Magic "DMCB" (4B)] [Kind (1B: 1=Chunk, 2=File)] [Codec (1B: 0=Raw, 1=Zstd)]
  [SHA-256 (32B)] [RawLen (u32 LE)] [StoredLen (u32 LE)]
  [Payload (StoredLen bytes)] [CRC32 (u32 LE)]
  ```
* **压缩策略**：已自带压缩的 `.mca` 区块载荷固定使用 `Codec = Raw` 原样写入以避免重复压缩开销；未压缩文件使用 `Codec = Zstd`。
* **`index.db` 三张索引表**：
  * `pack_objects(sha256 PRIMARY KEY, pack_id, offset, stored_len, raw_len, kind, codec, crc32)`
  * `commits(commit_id PRIMARY KEY, parent_id, branch_name, tree_sha256, trigger_kind, message, pinned, changed_chunks, added_bytes, created_at)`（`trigger_kind` 取值：`pre_launch` / `post_exit` / `manual` / `pre_restore_guard`）
  * `branches(name PRIMARY KEY, head_commit_id, updated_at)`（默认分支为 `main`）
* **崩溃一致性写入顺序**：
  1. 向当前活跃 `pack_XXXXXX.dmcp` 尾部顺序追加新对象帧并执行 `fsync`；
  2. 在 `index.db` 单事务内写入新增 `pack_objects` 与 `commits` 行；
  3. 通过 `.tmp` + `fsync` + 原子 `rename` 写入 `trees/<commit_id>.tree.zst`；
  4. 更新 `branches.head_commit_id` 与 `repo.toml`。
  * 若中途异常断电，分支指针仍停留在上一完整提交；下次打开仓库时核对最新 Packfile 尾部帧 `CRC32`，自动截断未被引用的残缺尾帧。

---

## 4. 核心操作与垃圾回收规范

### 4.1 双触发提交与星标保护（`commit` & `pin`）
* **启动前提交（`pre_launch`）**：在获取单实例锁后、写入 `active_runs` `STARTING` 前执行，受可配置单存档超时上限约束。
* **退出后提交（`post_exit`）**：在游戏子进程退出、`active_runs` 更新为 `EXITED` 且目标存档 `session.lock` 释放后执行。
* **星标里程碑（`pinned = true`）**：支持用户为任意提交添加备注并标记 `pinned = true`，星标提交在自动容量清理中永久豁免。

### 4.2 平行分支与整档检出（`branch` & `checkout`）
* **创建分支**：在 `branches` 表插入指向指定 `commit_id` 的新分支记录，零数据复制。
* **检出分支或历史提交**：
  1. 获取单实例锁，校验 `active_runs` 无活跃进程且存档不存在被占用的 `session.lock`；
  2. 通过桌面端 **L3 60 秒倒计时确认弹窗**；
  3. 自动对当前磁盘存档执行一次 `trigger_kind = 'pre_restore_guard'` 保护提交；
  4. 比对当前树与目标树清单：未变动的 `.mca` 保持不动，仅将存在差异的 `.mca` 在同卷临时目录 `.restore-staging-<ulid>` 内完成拼装与逐块 `CRC32` / `SHA-256` 校验，随后与变动的全局文件一并原子替换至目标路径并更新 `HEAD`。

### 4.3 故障单区块同步恢复（`restore_chunks`，联动崩溃规则 #13）
针对崩溃规则 #13 提取的异常实体/方块坐标 `(x, y, z)`，支持按区块粒度从历史快照恢复：
* **负坐标欧几里得换算公式**（禁止使用向零截断的普通 `/` 与 `%`，必须使用欧几里得整除与取模）：
  * 区块坐标：`cx = x.div_euclid(16)`，`cz = z.div_euclid(16)`
  * 区域文件坐标：`rx = cx.div_euclid(32)`，`rz = cz.div_euclid(32)` → 对应文件 `r.{rx}.{rz}.mca`
  * `.mca` 内部槽位：`local_x = cx.rem_euclid(32)`，`local_z = cz.rem_euclid(32)`，`slot = local_x + local_z * 32`（范围 `0..1024`）
  * 示例：坐标 `(-1, 64, -1)` → 区块 `(-1, -1)` → 区域文件 `r.-1.-1.mca` 的槽位 `(31, 31)`（`slot = 1023`）。
* **三目录同步覆盖**：选定目标维度、历史快照及区块范围（单区块或 `3×3` 邻域）后，必须**同时从该历史快照提取并覆写目标区块在 `region/`、`entities/`、`poi/` 三个子目录中的对应槽位**（含关联 `.mcc`；若历史快照中该槽位为空则同步清空当前槽位），同文件其余槽位与其他 `.mca` 文件保持不变。
* **风险提示与兜底快照**：L3 确认框须提示跨区块多方块结构/列车截断及近期容器物品变动风险，并在写盘前自动创建 `pre_restore_guard` 保护提交以支持随时回退。

### 4.4 配额控制与增量包整理（Mark-and-Sweep GC）
* **默认单库配额**：`max_repo_bytes = 4 GiB`（`4,294,967,296` 字节），`max_age_days = 30`。
* **GC 保留集合（永不清理）**：
  1. 所有分支当前的 `HEAD` 提交；
  2. 所有标记为 `pinned = true` 的星标提交；
  3. 当前活跃分支最近至少 `5` 条自动提交。
* **标记—压缩流程**：
  1. 按创建时间由旧到新移除超出配额且不在保留集合内的提交记录及对应 `.tree.zst`；
  2. **Mark**：扫描所有存活提交的树清单，构建存活对象 `SHA-256` 集合；
  3. **Sweep & Compact**：仅对失效字节占比 `>= 40%` 的旧 `pack_XXXXXX.dmcp` 执行整理——将存活帧流式复制至新 Packfile，`fsync` 新包并在 `index.db` 事务内原子切换偏移指针后，删除旧包文件。

---

## 5. 模块划分、指令分级与验收用例

### 5.1 Rust 模块结构（`crates/dmc-core/src/mc/save_git/`，单文件 `<= 400` 行）
| 文件路径 | 职责 |
| :--- | :--- |
| `mc/save_git/mod.rs` | 公开数据结构、配额配置、模块门面与错误映射 |
| `mc/save_git/mca.rs` | `.mca` / `.mcc` 零解压切片、欧几里得坐标换算与 `.mca` 重建拼装 |
| `mc/save_git/pack.rs` | 64 MiB 顺序追加 `.dmcp` 读写、CRC32 校验、残缺尾帧截断与压缩 GC |
| `mc/save_git/index.rs` | 单存档 SQLite `index.db` 迁移及 `pack_objects` / `commits` / `branches` 事务访问 |
| `mc/save_git/ops.rs` | 自动/手动提交、分支管理、整档 Checkout、单区块三目录同步恢复与原子落盘 |
| `mc/save_git/tests.rs` | 真实 `.mca` 二进制夹具测试及断电截断、负坐标换算、GC 保留回归测试 |

### 5.2 指令清单与风控分级
| 指令 ID | 说明 | 风控等级与离线 CLI 行为 |
| :--- | :--- | :--- |
| `save_git.status` / `save_git.log` | 查询存档版本库状态、空间占用、分支与提交历史 | **L1**（离线 CLI 可直接执行） |
| `save_git.commit` / `save_git.pin` | 手动创建增量快照、设置或取消星标提交 | **L1**（离线 CLI 可直接执行） |
| `save_git.branch_create` / `save_git.branch_list` | 创建或列出平行分支 | **L1**（离线 CLI 可直接执行） |
| `save_git.gc` | 按配额清理过期提交并压缩高碎片率 Packfile | **L2**（CLI 需携带 5 分钟一次性 `confirm_token`） |
| `save_git.checkout` | 切换分支或整档回滚至目标提交 | **L3**（须经桌面端 60s 确认弹窗；离线 CLI 返回 `GUI_NOT_CONNECTED` 退出码 `4`） |
| `save_git.restore_chunks` | 按坐标对目标维度执行 `region+entities+poi` 单区块同步恢复 | **L3**（须经桌面端 60s 确认弹窗；离线 CLI 返回 `GUI_NOT_CONNECTED` 退出码 `4`） |

### 5.3 必测验收用例
1. **区块级去重与逐字节还原**：在包含 500 个区块的 `.mca` 夹具上仅修改 1 个区块，二次提交新增 Packfile 体积 `< 50 KiB`，执行 `checkout` 回退后 `.mca` 与原始文件逐字节一致；
2. **负坐标边界换算**：输入坐标 `(-1, 64, -1)` 与 `(-513, 70, 32)`，验证欧几里得公式精确映射至 `r.-1.-1.mca (31, 31)` 与 `r.-2.0.mca (31, 2)`，无负向偏移误差；
3. **三目录与溢出块同步恢复**：构造同时包含 `region`、`entities`、`poi` 与溢出 `.mcc` 的测试存档，验证 `restore_chunks` 同步回退四处数据且同一 `.mca` 其余槽位字节不变；
4. **GC 保留集合保护**：生成 100 次自动提交，将中段 2 个提交设为 `pinned = true` 并创建 1 条分支后执行 GC，验证旧自动提交空间释放且所有星标提交与各分支 `HEAD` 均可完整检出；
5. **运行期写互斥**：模拟 `active_runs` 存在活跃进程或存档存在有效 `session.lock` 时调用 `commit` / `checkout`，验证拒绝执行并返回占用错误；
6. **L3 与副本隔离红线**：验证桌面端未启动时 `dmc` CLI 调用 `save_git.checkout` / `save_git.restore_chunks` 返回退出码 `4`（`GUI_NOT_CONNECTED`），且创建 `clones/` 副本时 `.dmc/save_repos/` 不被复制。
