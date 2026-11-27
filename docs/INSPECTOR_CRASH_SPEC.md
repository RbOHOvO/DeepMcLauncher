---
doc_id: inspector-crash-spec
title: Mod 关系图体检与离线崩溃分析规格
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-ai, desktop]
depends_on: [design, storage-schema]
status: locked
---

# DeepMinecraft Mod 关系图体检与离线崩溃分析规格

> 导航：[返回总目录](./README.md) · 上一篇：[内置 AI 工作台](./HARNESS_SPEC.md) · 下一篇：[跨平台与国内生态](./ECOSYSTEM.md)

---

## 1. JAR 元数据解析（`dmc_core::content::inspector`）

### 1.1 中央目录按需读取与增量缓存
* 体检器不在磁盘解压完整 `.jar`，而是并发读取 ZIP 尾部中央目录（Central Directory），仅定位并流式解压数 KB 的模组描述文件；
* 解析结果按 `(文件名, mtime, size_bytes)` 键值缓存，未变动文件二次读取直接命中缓存。

### 1.2 加载器元数据解析器（`JarMetaParser`）
| 解析器实现（`dmc_core::content`） | 描述文件路径 | 嵌套 JAR（Jar-in-Jar）清单字段/路径 | 兼容规则 |
| :--- | :--- | :--- | :--- |
| `FabricMetaParser` | `fabric.mod.json` | `jars` 字段（默认位于 `META-INF/jars/`） | 解析 `provides` 别名列表 |
| `QuiltMetaParser` | `quilt.mod.json` | `jars` 字段 | Quilt 实例下同时回退调用 `FabricMetaParser` 以兼容 Fabric Mod |
| `NeoForgeMetaParser` | `META-INF/neoforge.mods.toml` | `META-INF/jarjar/metadata.json` | 解析 `[[dependencies.<modId>]]` 的 `type` 与 `ordering` |
| `ForgeMetaParser` | `META-INF/mods.toml` | `META-INF/jarjar/metadata.json` | 旧版本（如 1.12.2）回退解析 `mcmod.info` |

### 1.3 异常与非标准 JAR 分类
1. **`CORRUPTED_JAR`（文件损坏或超限）**：无法读取、非合法 ZIP 结构或超出流式解析安全配额，提示移入回收区后重新下载；
2. **`WRONG_LOADER`（加载器不匹配）**：如在 Fabric 实例中放入仅支持 Forge 的 `.jar`，标注实际加载器并提供检索对应加载器构件的入口；
3. **`UNKNOWN`（无加载器清单）**：合法 ZIP/JAR 但不含上述四类描述文件（如纯 Java 依赖库或核心补丁），标记为未知格式，不计入依赖错误。

---

## 2. 依赖图构建与防误报规则

### 2.1 嵌套 JAR（Jar-in-Jar）递归解析与防炸弹配额（`INV-08`）
* **内嵌模块归并**：如 `fabric-api.jar` 等聚合包内嵌数十个子模块，解析器流式递归读取内嵌 `.jar` 的描述文件与 `provides` 声明并并入「已满足能力集合」，避免误报缺失前置。前端默认折叠内嵌模块，仅在内嵌子库发生冲突时展开标示来源。
* **流式资源硬上限**：单棵根 `.jar` 解析树限制 **最大递归深度 `<= 3` 层**、**累计解压读取字节 `<= 64 MiB`**（单个描述文件 `<= 1 MiB`）、**累计扫描 ZIP 条目 `<= 4,096` 条**；任一指标超限立即终止该文件解析并标记为 `CORRUPTED_JAR`。

### 2.2 虚拟环境节点注入
构建依赖图时，自动将当前实例的 `minecraft` 版本、`java` 主版本及当前加载器版本作为虚拟节点注入已满足集合，防止将运行环境依赖误判为缺失模组去远端仓库检索，并在版本不满足时直接给出升级加载器或切换 Java 的诊断项。

### 2.3 版本区间比较与有向边分类
* 统一支持 Fabric/Quilt 的 SemVer 区间（`>=1.2.0 <2.0.0`、`^1.2`、`~1.2`、`||`）与 Forge/NeoForge 的 Maven 区间（`[1.2.0,2.0.0)`、`(1.0,]`）；
* 将关系边区分为 `Depends`、`Optional`、`Conflicts`、`Ordering`（`BEFORE` / `AFTER`）四类；**环检测仅在 `Ordering` 子图上执行**，合法的双向 `Depends` 不判定为循环依赖。

---

## 3. 输出视图与离线补前置门禁

* **界面交互视图与唯一性门禁（`INV-01` / `INV-08`）**：排除虚拟环境节点后，仅当缺失 `mod_id` 在远端源能够**唯一无歧义匹配** `(mod_id, 当前加载器, 游戏版本, 全部依赖方版本区间交集)` 时，开放无 AI「一键补前置」（写入前同样执行前置快照与 `.dmc/pending_op.json` 保护）；若存在同名多项目歧义或版本区间无交集，保持待确认状态并列出候选清单供用户选择。
* **AI 紧凑诊断视图**：供 `dmc-ai` 工具调用时，将异常项与冲突证据完整置顶，其余正常模组压缩为单行 `id@version` 列表以减少上下文占用。

---

## 4. 离线崩溃规则分析器（`dmc_core::content::crash`）

游戏进程非正常退出后，在本地联合分析 **进程退出码、最新 `crash-reports/`、`hs_err_pid*.log` 及当次运行日志尾部**，不依赖网络或 AI 模型（`INV-01`）：

### 4.1 首版 15 条确定性诊断规则
| # | 崩溃类型 | 匹配特征 | 诊断说明与本地处置操作 |
| :--- | :--- | :--- | :--- |
| **1** | 堆内存溢出（OOM） | `OutOfMemoryError: Java heap space` | 最大堆内存不足 → `[调大分配内存]` |
| **2** | 元空间/直接内存溢出 | `OutOfMemoryError: Metaspace` / `Direct buffer memory` | 常见于大型整合包或光影加载 → `[调整 JVM 参数]` |
| **3** | Java 主版本不匹配 | `UnsupportedClassVersionError`（如 class file version 69 需 Java 25） | 当前 Java 版本与目标核心/模组不兼容 → `[切回自动匹配 Java]` |
| **4** | 缺失前置模组 | `Missing dependency` / `ModResolutionException` | 列出缺失 `mod_id` 与版本要求 → `[一键补齐缺失前置]` |
| **5** | 加载器或核心版本过低 | 依赖异常指向 `minecraft` / `fabricloader` / `neoforge` | 当前加载器版本低于模组要求 → `[升级加载器]` |
| **6** | 重复安装同一模组 | `Duplicate mod ID` / `Found duplicate mods` | 列出冲突的两个 `.jar` 文件名 → `[禁用较旧版本]` |
| **7** | 损坏或截断的 `.jar` | `ZipException` / `Invalid CEN header` / `End of central directory` | 定位无法读取的 `.jar` 路径 → `[移入回收区并重新下载]` |
| **8** | Mixin 注入冲突 | `MixinApplyError` / `InvalidMixinException` | 提取源 Mixin 配置所属模组与目标类，提示二者存在字节码注入冲突 |
| **9** | 类或方法签名不兼容 | `ClassNotFoundException` / `NoClassDefFoundError` / `NoSuchMethodError` | 依赖库与调用方版本不匹配，列出缺失类名或方法签名 |
| **10** | 显卡驱动 / OpenGL 初始化失败 | `GLFW error 65542` / `WGL` / `Pixel format not accelerated` | 显卡驱动过旧或未调度独立显卡，给出驱动更新与独显绑定说明 |
| **11** | macOS 线程或架构不匹配 | 缺少 `-XstartOnFirstThread` 或 `UnsatisfiedLinkError` / `wrong architecture` | 自动补充主线程参数，或提示使用 Rosetta 2 / 切换对应架构 Java |
| **12** | 存档锁冲突 | `SessionLockException` | 目标存档正被另一进程持有锁文件，提示关闭重复实例 |
| **13** | 实体或方块实体刻异常 | `Ticking entity` / `Ticking block entity` | 提取异常对象类型与 `(x, y, z)` 坐标，支持从存档备份或区块历史恢复 |
| **14** | 配置文件语法损坏 | `ParsingException` / `JsonSyntaxException` / NightConfig 解析异常 | 定位损坏的 `.toml` / `.json` 相对路径，支持打开修复或回滚快照 |
| **15** | JVM 原生层崩溃 | 生成 `hs_err_pid*.log` 且含 `EXCEPTION_ACCESS_VIOLATION` / `SIGSEGV` | 提取触发崩溃的原生动态库名称（如 `atio6axx.dll` / `nvoglv64.dll`） |

### 4.2 堆栈包名反查与隔离副本转交
未命中上述确定性规则时，提取异常调用栈中的非原版、非 JDK 包名前缀，与 `inspector` 建立的模组类路径索引比对，按栈顶距离输出「疑似相关模组」候选列表，并提供转交内置助手在隔离副本中排查的入口。

---

## 5. 脱敏崩溃报告包导出（`.zip`）

支持在无 AI 环境下将诊断上下文打包导出为 `.zip` 归档，包含四部分内容：
1. `summary.txt`：系统架构、Java 运行时、启动参数摘要与离线规则诊断结果；
2. `crash_and_logs/`：`crash-reports/*.txt`、`hs_err_pid*.log`、`logs/latest.log` 与当次 `game_log.txt`；
3. `mods_list.txt`：已安装模组清单与依赖图异常项；
4. `instance_safe.toml`：移除 `[hooks]` 与 `[account]` 绑定字段后的实例配置副本。

* **全文件流式脱敏约束（`INV-04`）**：禁止将磁盘原始日志或崩溃文件直接拷入归档。包括 JVM 直接落盘的 `hs_err_pid*.log`、`crash-reports/*.txt`、`logs/latest.log` 在内的所有归档条目，写入 `.zip` 前均须逐行通过 `dmc_core::security::redact_line` 脱敏管线（替换访问令牌、代理凭据与 `<USER_HOME>` 主目录路径，规则与测试向量见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 5.3 节）。
