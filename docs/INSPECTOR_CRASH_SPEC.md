---
doc_id: inspector-crash-spec
title: Mod 关系图体检与无 AI 离线崩溃分析规格（v1.0 精简版）
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, desktop]
depends_on: [design, storage-schema]
status: locked
---

# DeepMinecraft Mod 关系图体检与无 AI 离线崩溃分析规格

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[内置 AI 工作台](./HARNESS_SPEC.md) · 下一篇：[国内与跨平台避坑](./ECOSYSTEM.md)
>
> **⚡ 30 秒看懂本篇**：
> * **0 误报套娃体检**：`dmc_core::content` 只读 ZIP 索引毫秒拆包四大加载器，递归展开 3 层套娃（界面默认折叠、带防炸弹预算）、注入虚拟环境节点（不拿 `java` 搜 Mod）、仅对加载顺序查环。
> * **PCL2 级无 AI 离线崩报**：内置 15 条高频确定性诊断规则 + 堆栈反查 `.jar` 高度嫌疑 Mod 排序，不配 AI 也能一键补齐无歧义缺失前置和导出全文件脱敏错误包。
> * **帮 AI 省 80% Token**：默认输出「问题优先紧凑视图」，把健康 Mod 压成紧凑单行 `id@version`，让模型一眼锁死病因。

---

## 1. Mod 拆包体检（`dmc_core::content::inspector`）：怎么做到快、准、不误报？

### 1.1 只读 ZIP 索引 + 增量缓存（200 个 Mod 只要 ~50 毫秒）
* 体检器**绝不把几百 MB 的 `.jar` 解压到硬盘**，而是用 Rust 多核并发直接读取 ZIP 尾部中央目录索引，只挑出几 KB 的元数据文件解析；
* 按 `(文件名, 修改时间 mtime, 文件大小)` 缓存解析结果，二次打开实例页面时秒出（`< 5 ms`）。

### 1.2 四大主力加载器解析实现（`JarMetaParser` 统一接口）
| 解析器实现（`dmc_core::content`） | 读取的内部描述文件 | 套娃（Jar-in-Jar）清单路径 | 特殊兼容规则 |
| :--- | :--- | :--- | :--- |
| `FabricMetaParser` | `fabric.mod.json` | `jars` 字段（通常在 `META-INF/jars/`） | 支持 `provides` 别名提供表 |
| `QuiltMetaParser` | `quilt.mod.json` | `jars` 字段 | **原生兼容 Fabric Mod**：Quilt 实例下自动联合调用 `FabricMetaParser` |
| `NeoForgeMetaParser` | `META-INF/neoforge.mods.toml` | `META-INF/jarjar/metadata.json` | 支持读取 `[[dependencies.<modId>]]` 的 `type` 与 `ordering` |
| `ForgeMetaParser` | `META-INF/mods.toml` | `META-INF/jarjar/metadata.json` | 老版本（如 1.12.2）自动兜底识别 `mcmod.info` |

### 1.3 异常 JAR 的精准三分法（绝不瞎报错）
1. **`CORRUPTED_JAR`（标红 · 文件损坏）**：打不开、非合法 ZIP 或触发解压炸弹阈值 → 提示「文件损坏或异常，建议移入回收区重下」；
2. **`WRONG_LOADER`（标红 · 加载器放错了）**：如 Fabric 实例里放了 Forge Mod → 指明所属加载器并提供「一键去 Modrinth 搜对应加载器版本」；
3. **`UNKNOWN`（标灰 · 未知格式）**：完好 ZIP/JAR 但无四大加载器描述文件（如纯 Java 库或特殊核心补丁）→ **诚实标灰显示「未知格式」，绝不误判报错**。

---

## 2. 彻底消灭误报的三大核心机制

### 2.1 套娃 Mod（Jar-in-Jar）递归解包 + 防解压炸弹硬预算
* **痛点与解法**：像 `fabric-api.jar` 内嵌了 50+ 子模块，不拆套娃会疯狂误报缺前置！后端流式递归扫描内部 `jars`，将内嵌子 Mod 与 `provides` 别名全部纳入「已满足能力池」实现 **0 误报**；前端列表默认折叠只展示外层 `.jar`，仅当内嵌子库引发冲突时才亮红标明来源。
* **防炸弹硬预算**：单棵根 `.jar` 树严格限制 **递归深度 `<= 3` 层**、**累计读取/解压字节 `<= 64 MiB`**（单个描述文件 `<= 1 MiB`）、**累计扫描条目 `<= 4,096` 条**；超限立即中止深潜并标为 `CORRUPTED_JAR`，绝不引发内存溢出。

### 2.2 内置「虚拟环境节点」参与体检（绝不拿 `java` 去 Modrinth 傻搜）
体检建图时自动把当前实例的 **`minecraft` 版本、`java` 主版本、当前加载器版本** 作为虚拟节点注入关系图——既杜绝 0 AI 补前置时拿 `java` 乱搜，又能精准提示「该 Mod 要求 Fabric Loader ≥ 0.16.10，点击一键升级加载器」。

### 2.3 双版本区间统一比较器 & 4 种关系分开建模
* 同时解析 Fabric/Quilt 的 SemVer 区间（`>=1.2.0 <2.0.0`、`^1.2`、`~1.2`、`||`）和 Forge/NeoForge 的 Maven 区间（`[1.2.0,2.0.0)`、`(1.0,]`）；
* 严格区分 `Depends`、`Optional`、`Conflicts`、`Ordering`（`BEFORE` / `AFTER`）四类边——**铁律：仅对 `Ordering` 边做环检测**，合法双向 `Depends` 绝不误报成死循环！

---

## 3. 两种视图与「0 AI 确定性补前置」唯一性门禁

* **给人类看（无 AI 100% 独立可用）**：
  * **宁缺毋滥自动安装门禁**：排除虚拟环境节点后，**只有能唯一无歧义核实 `(mod_id, 加载器兼容, 所有依赖方版本区间交集)` 的远端文件**，才开放「0 AI 一键安装缺失前置」（装前自动拍快照并挂 `pending_op.json` 防半残）；凡存在多项目重名歧义或无法核实身份的候选，一律保持未知/待确认态并列出候选证据交由玩家手动勾选，绝不盲装。
* **给 AI 看（问题优先紧凑视图）**：全部异常及候选证据详细置顶，其余百余个健康 Mod 压成单行 `id@version`，节省 80%+ 上下文 Token。

---

## 4. PCL2 级无 AI 离线规则崩溃分析器（`dmc_core::content::crash`）

游戏异常退出后无需联网或 AI，几十毫秒内联合分析 **退出码 + 最新 `crash-reports/` + `hs_err_pid*.log` + 本次游戏日志尾段**：

### 4.1 确定性根因规则库（首版必配 15 条高频规则）
| # | 崩溃类型 | 典型识别特征 | 给玩家的人话说明与 0 AI 快捷操作 |
| :--- | :--- | :--- | :--- |
| **1** | 堆内存不足（OOM） | `OutOfMemoryError: Java heap space` | 分配内存不够用 → `[一键调大内存]` |
| **2** | 元空间/直接内存不足 | `OutOfMemoryError: Metaspace` / `Direct buffer memory` | 常见于光影或重型 Mod → `[调整 JVM 参数]` |
| **3** | Java 版本不匹配 | `UnsupportedClassVersionError`（如 class 69 需 Java 25） | 当前 Java 太旧或太新 → `[一键切回自动匹配 Java]` |
| **4** | 缺失前置 Mod | `Missing dependency` / `ModResolutionException` | 列出缺失 Mod ID 与版本 → `[0 AI 一键补齐缺失前置]` |
| **5** | 加载器或 MC 版本过旧 | 依赖报错指向 `minecraft` / `fabricloader` / `neoforge` | 提示升级加载器或更换对应版本 Mod → `[一键升级加载器]` |
| **6** | 重复安装同一个 Mod | `Duplicate mod ID` / `Found duplicate mods` | 标出重复的两个 `.jar` → `[一键禁用较旧版本]` |
| **7** | 损坏或残缺的 `.jar` | `ZipException` / `Invalid CEN header` / `End of central directory` | 指出损坏的 `.jar` 文件 → `[移入回收区并重下]` |
| **8** | 明确的 Mixin 注入冲突 | `MixinApplyError` / `InvalidMixinException` | 提取冲突源 Mixin Mod 与目标类，提示两者不兼容 |
| **9** | 缺类/方法签名错配 | `ClassNotFoundException` / `NoClassDefFoundError` / `NoSuchMethodError` | 前置库版本错配导致接口不符，列出涉事类名 |
| **10** | 显卡驱动 / OpenGL 报错 | `GLFW error 65542` / `WGL` / `Pixel format not accelerated` | 显卡驱动过旧或未切独显，给出更新/切独显指引 |
| **11** | macOS 线程或芯片架构错配 | 缺 `-XstartOnFirstThread` 或 `UnsatisfiedLinkError` / `wrong architecture` | 自动补主线程参数，或提示安装 Rosetta 2 / 切 x86_64 Java |
| **12** | 存档被占用锁死 | `SessionLockException` | 另一进程正占用该存档，提示关闭重复窗口 |
| **13** | 坏档实体/方块异常 | `Ticking entity` / `Ticking block entity` | 提取故障实体与 `(x, y, z)` 坐标，建议从存档备份恢复 |
| **14** | 配置文件语法写坏了 | `ParsingException` / `JsonSyntaxException` / NightConfig 报错 | 精准指出写坏的 `.toml`/`.json` 路径，支持打开或回滚快照 |
| **15** | JVM 底层原生崩溃 | 出现 `hs_err_pid*.log` 与 `EXCEPTION_ACCESS_VIOLATION` | 指出引发崩溃的底层驱动库（如 `atio6axx.dll` / `nvoglv64.dll`） |

### 4.2 堆栈反查「高度嫌疑 Mod」与一键接力 AI
未命中单一确定规则时，提取堆栈中非原版/非 JDK 包名对照 `inspector` 包名索引反查，诚实标为 **「高度嫌疑 Mod」**（绝不乱冤枉无辜库），并挂出 **「✨ 让 AI 在隔离副本中深入排查并修复」** 按钮。

---

## 5. 无 AI 一键导出「黄金四件套全脱敏错误报告（`.zip`）」

打包内含：① `summary.txt`（硬件/环境 + 离线诊断结论）；② `crash_and_logs/`（`crash-reports/*.txt`、`hs_err_pid*.log`、`logs/latest.log`、`game_log.txt`）；③ `mods_list.txt`（Mod 清单与关系图异常）；④ `instance_safe.toml`（结构化剥离 `[hooks]` 与账号绑定字段后的干净配置）。
* **全文件流式脱敏死线（守住 INV-04）**：严禁直接原样拷贝磁盘文件入包！包括 JVM 绕过控制台直接写盘的 `hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log` 在内的**全部打包文件**，均必须按行流经 `dmc_core::security` 五出口脱敏网关（统一替换令牌、含 `@` 代理密码与 `<USER_HOME>` 个人主目录，详见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 5.3 节）后再写入 `.zip`，公开发群零隐私泄露！
