---
doc_id: inspector-crash-spec
title: Mod 关系图体检与无 AI 离线崩溃分析规格
phase: [1]
audience: [human, agent]
applies_to_crates: [dmc-plugins-content, dmc-harness, desktop]
depends_on: [design, storage-schema]
status: locked
---

# DeepMinecraft Mod 关系图体检与无 AI 离线崩溃分析规格（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[内置 AI 大脑](./HARNESS_SPEC.md) · 下一篇：[国内与跨平台避坑](./ECOSYSTEM.md)
>
> **⚡ 30 秒看懂本篇**：
> * **0 误报套娃体检**：只读 ZIP 索引毫秒拆包四大加载器，递归展开 3 层套娃（界面默认折叠）、引入虚拟环境节点（不拿 `java` 去搜 Mod）、只对加载顺序查环。
> * **PCL2 级无 AI 离线崩报**：内置 15 条高频确定性诊断规则 + 堆栈反查 `.jar` 高度嫌疑 Mod 排序，不配 AI 也能一键补齐缺失前置和导出黄金四件套脱敏错误包。
> * **帮 AI 省 80% Token**：默认输出「问题优先紧凑视图」，把健康 Mod 压成紧凑单行，让模型一眼锁死病因。

---

## 1. Mod 拆包体检（`jar.inspector`）：怎么做到快、准、不误报？

### 1.1 只读 ZIP 索引 + 增量缓存（200 个 Mod 只要 ~50 毫秒）
* 体检器**绝不把几百 MB 的 `.jar` 全部解压到硬盘**，而是用 Rust 多核并发直接读取 ZIP 尾部目录索引，只挑出里面几 KB 的元数据描述文件解析；
* 按 `(文件名, 修改时间 mtime, 文件大小)` 把解析结果缓存下来，二次打开实例页面时直接秒出（`< 5 ms`）。

### 1.2 四大主力加载器解析插件（三段式 Seam）
| 解析插件 | 读取的内部描述文件 | 套娃（Jar-in-Jar）清单路径 | 特殊兼容规则 |
| :--- | :--- | :--- | :--- |
| `jar.meta.fabric` | `fabric.mod.json` | `jars` 字段（通常在 `META-INF/jars/`） | 支持 `provides` 别名提供表 |
| `jar.meta.quilt` | `quilt.mod.json` | `jars` 字段 | **原生兼容 Fabric Mod**：Quilt 实例下自动联合调用 `jar.meta.fabric` |
| `jar.meta.neoforge` | `META-INF/neoforge.mods.toml` | `META-INF/jarjar/metadata.json` | 支持读取 `[[dependencies.<modId>]]` 的 `type` 与 `ordering` |
| `jar.meta.forge` | `META-INF/mods.toml` | `META-INF/jarjar/metadata.json` | 老版本（如 1.12.2）自动兜底识别 `mcmod.info` |

### 1.3 异常 JAR 的精准三分法（绝不瞎报错）
扫描到不正常的 `.jar` 时，严格分成三种诚实状态：
1. **`CORRUPTED_JAR`（标红 · 文件损坏）**：打不开或不是合法 ZIP（常见于下载断网留下的半残文件）→ 提示「文件已损坏，建议删除后重下」；
2. **`WRONG_LOADER`（标红 · 加载器放错了）**：比如在 Fabric 实例里拖进了一个 Forge Mod → 明确指出它属于哪个加载器，并提供 **「一键去 Modrinth 搜当前加载器对应版」** 按钮；
3. **`UNKNOWN`（标灰 · 未知格式）**：是完好的 ZIP/JAR，但里面确实没有上述四大加载器的标准描述文件（可能是底层纯 Java 辅助库或特殊核心补丁）→ **诚实标灰显示「未知格式」，不强行误判为损坏或报错**。

---

## 2. 彻底消灭误报的三大核心机制

### 2.1 套娃 Mod（Jar-in-Jar）递归解包：后端全展开、界面默认折叠 + 防解压炸弹硬预算
* **痛点**：像 `fabric-api.jar` 肚子里套娃塞了 50 多个子模块（如 `fabric-networking-api-v1`），很多大 Mod 也把依赖库塞在自己肚子里。不拆套娃，体检会疯狂误报“缺前置”！
* **解法与防炸弹硬预算（Zip-Bomb Guard）**：
  * 后端流式扫描内部 `jars` 清单，把所有内嵌子 Mod 和 `provides` 别名全部放进「已满足能力池」参与体检，**做到 0 误报**；
  * **强制三项安全预算（防恶意构造的套娃 ZIP 炸弹撑爆内存）**：
    1. **最大递归深度**：严格 `<= 3` 层（超出层级停止下潜并记告警）；
    2. **单棵根 `.jar` 树累计读取/解压字节上限**：严格 **`<= 64 MiB`**（仅流式读取内嵌子 JAR 索引与几 KB 的描述文件，单个元数据 JSON/TOML 解压上限 `<= 1 MiB`）；
    3. **单棵根 `.jar` 树累计扫描 ZIP 条目总数上限**：严格 **`<= 4,096` 条**；
    一旦触发任一阈值立即中止该包深层解包，将其诚实标记为 `CORRUPTED_JAR`（附超限原因），绝不卡死塔台或引发 OOM。
  * **界面克制展示**：给玩家看的 Mod 列表默认只展示外层 `.jar`（装 30 个 Mod 就显示 30 行，清清爽爽），点进某个 Mod 详情页才展开查看它肚子里的内嵌库；**只有当某个内嵌子库引发冲突或版本过旧时，才主动亮红标明「来自 XXX.jar 内嵌」**。

### 2.2 内置「虚拟环境节点」参与体检（绝不拿 `java` 去 Modrinth 傻搜）
Mod 的依赖清单里常常混着运行环境要求（如 `minecraft >= 1.21.1`、`java >= 21`、`fabricloader >= 0.16.10`）。
* 体检器在建图时，自动把当前实例的 **MC 版本、`java` 主版本、当前加载器版本** 作为虚拟节点注入关系图；
* **两大好处**：① 0 AI 一键补前置时，绝不会傻傻拿着 `java` 去 Modrinth 搜 Mod；② 能精准报出「该 Mod 要求 Minecraft 1.21.4（当前 1.21.1）」或「要求 Fabric Loader ≥ 0.16.10（当前版本过旧，点击一键升级加载器）」！

### 2.3 双版本区间统一比较器 & 4 种关系分开建模
* **统一版本区间求解器**：同时看懂 Fabric/Quilt 的 SemVer 区间（`>=1.2.0 <2.0.0`、`^1.2`、`~1.2`、`*`、或关系 `||`）和 Forge/NeoForge 的 Maven 区间（`[1.2.0,2.0.0)`、`(1.0,]`、`[1.2.0]`），统一算出版本满不满足；
* **4 种边严格分清（绝不误判合法双向依赖！）**：
  * `Depends`（必须同时存在 + 满足版本区间）；
  * `Optional`（推荐/可选）；
  * `Conflicts`（明确声明不兼容/冲突）；
  * `Ordering`（明确要求谁在谁之前/之后加载：`BEFORE` / `AFTER`）。
  * **铁律：只对 `Ordering` 边做环检测！** 两个 Mod 互相 `Depends` 对方在 MC 里很常见且完全合法，绝不误报成“加载死循环”。

---

## 3. 一份结果、两种视图与「0 AI 确定性补前置」证据门禁

* **给人类看（无 AI 100% 独立可用）**：
  * 实例页顶部清晰分类展示问题数：缺失前置 / 版本不符 / 冲突 / 加载顺序环 / 坏文件 / 放错加载器；
  * **0 AI 确定性补前置的严格唯一性门禁（宁缺毋滥，绝不盲装）**：
    * **大白话原因**：本地 `.jar` 里只写了“我需要 `mod_id = cloth-config` 且版本 `>=15.0`”，但 Mod 市场搜出来的可能有重名非官方移植版、分支版，或者由别的库通过 `provides` 别名提供——如果只凭名字像就闭眼自动装，很容易装错把整合包搞得更崩！
    * **Phase 1 自动安装铁律**：排除虚拟环境节点后，**只有同时满足以下 3 个条件且结果唯一无歧义**的远端文件，才允许进入「0 AI 一键自动安装」队列（并统一提交给 L0 `InstanceCoordinator` 按 `batch_mod_mutation` 走防断电事务落盘）：
      1. **身份可核实**：通过权威精确映射（已知 `mod_id ↔ project_id` 索引或远端版本元数据核验）明确对应目标 `mod_id`，绝不单凭模糊关键词搜索盲猜；
      2. **环境与区间全匹配**：严格匹配当前实例的 `mc_version`、目标加载器（含 Quilt 兼容 Fabric 规则），且满足当前实例中**所有声明依赖该 `mod_id` 的 Mod 版本区间交集**；
      3. **无多候选歧义**：不存在多个不同项目同时声称提供同一能力（若有多个合法版本，取满足区间交集的最新稳定版 `release`）。
    * **歧义与未知态保留（`DependencyResolution::Ambiguous | Unknown`）**：凡遇到多个不同项目候选、仅模糊搜索相似、或无法核实远端文件内 `mod_id` 的缺失项，**一律保持未知/待确认态**，通过结构化候选证据字段 `candidates: Vec<DependencyCandidateEvidence>`（含项目名、来源、匹配依据说明与详情页链接）交由玩家在界面手动勾选确认，绝不越俎代庖。
* **给 AI 看（问题优先紧凑视图）**：
  * 默认把全部异常条目（缺失及候选证据、冲突、环、坏包、错加载器）详细置顶；
  * 其余 190 个完全健康的 Mod 压成极紧凑的单行 `id@version`，节省 80%+ 上下文 Token，让模型一眼锁定病因。

---

## 4. PCL2 级无 AI 离线规则崩溃分析器（`crash.analyzer`）

游戏异常退出后，无需联网、无需 AI，Rust 在几十毫秒内联合分析 **进程退出码 + 最新 `crash-reports/` + JVM 崩溃日志 `hs_err_pid*.log` + 本次脱敏游戏全量日志尾段**，给出分级诊断：

### 4.1 确定性根因规则库（Phase 1 必配 15 条高频规则）
命中以下规则直接标为 **「确定原因」**，并尽量附带 **0 AI 快捷修复按钮**：

| # | 崩溃类型 | 典型识别特征 | 给玩家的人话说明与 0 AI 快捷操作 |
| :--- | :--- | :--- | :--- |
| **1** | 堆内存不足（OOM） | `OutOfMemoryError: Java heap space` | 分配给游戏的内存不够用 → `[一键调大内存]` |
| **2** | 元空间/直接内存不足 | `OutOfMemoryError: Metaspace` / `Direct buffer memory` | JVM 辅助内存溢出，通常因光影或重型 Mod → `[调整 JVM 参数]` |
| **3** | Java 版本不匹配 | `UnsupportedClassVersionError`（如 class 69 需 Java 25） | 当前 Java 版本太旧或太新 → `[一键切回自动匹配 Java]` |
| **4** | 缺失前置 Mod | Loader 明确报错 Missing dependency / ModResolutionException | 列出缺少的 Mod ID 与版本 → `[0 AI 一键补齐缺失前置]` |
| **5** | 加载器或 MC 版本过旧 | 依赖报错指向 `minecraft` / `fabricloader` / `neoforge` | 说明需升级加载器或换对应 MC 版本的 Mod → `[一键升级加载器]` |
| **6** | 重复安装同一个 Mod | `Duplicate mod ID` / `Found duplicate mods` | 标出重复的两个 `.jar` 文件名 → `[一键禁用较旧版本]` |
| **7** | 损坏或残缺的 `.jar` | `ZipException` / `Invalid CEN header` / `End of central directory` | 指出具体坏掉的 `.jar` 文件名 → `[移入回收区并重下]` |
| **8** | 明确的 Mixin 注入冲突 | `MixinApplyError` / `InvalidMixinException` | 提取出冲突的源 Mixin Mod 与被改的目标类，提示两者不兼容 |
| **9** | 缺类/方法签名错配 | `ClassNotFoundException` / `NoClassDefFoundError` / `NoSuchMethodError` | 通常是某前置库版本太旧/太新导致接口对不上，列出涉事类名 |
| **10** | 显卡驱动 / OpenGL 报错 | `GLFW error 65542` / `WGL` / `Pixel format not accelerated` | 显卡驱动过旧或未切独显，给出对应显卡更新/切独显指引 |
| **11** | macOS 线程或芯片架构错配 | 缺 `-XstartOnFirstThread` 或 `UnsatisfiedLinkError` / `wrong architecture` | 自动提示开启主线程参数，或提示安装 Rosetta 2 / 切 x86_64 Java |
| **12** | 存档被占用锁死 | `SessionLockException` | 另一个游戏进程正开着这个存档，提示关闭重复窗口 |
| **13** | 坏档实体/方块异常 | `Ticking entity` / `Ticking block entity` | 自动提取出坏掉的实体名称与 `(x, y, z)` 坐标，建议先从快照/备份恢复 |
| **14** | 配置文件语法写坏了 | `ParsingException` / `JsonSyntaxException` / NightConfig 报错 | 精准指出写坏语法的 `.toml`/`.json` 文件路径，方便打开修复或一键回滚 |
| **15** | JVM 底层原生崩溃 | 出现 `hs_err_pid*.log` 与 `EXCEPTION_ACCESS_VIOLATION` | 指出引发崩溃的底层驱动库（如 `atio6axx.dll` / `nvoglv64.dll` 等显卡驱动） |

### 4.2 堆栈反查「高度嫌疑 Mod」（绝不武断冤枉好人）
* 如果崩溃没命中上面 15 条单一确定规则，分析器提取堆栈里所有**非原版（非 `net.minecraft.*`）、非 JDK（非 `java.*`/`sun.*`）**的 Java 包名（如 `com.simibubi.create.*`）；
* 对照 `jar.inspector` 建好的「`.jar` → 顶层包名索引」反查归属 Mod，按堆栈从里到外排序，诚实标为 **「高度嫌疑 Mod（可能是其中一个或它们之间冲突）」**，绝不拍胸脯乱冤枉无辜前置库；
* 旁边挂出 **「✨ 让 AI 在隔离副本中深入排查并修复」** 主按钮，一键无缝接力 AI。

---

## 5. 无 AI 一键导出「黄金四件套脱敏错误报告（`.zip`）」

玩家点「导出错误报告」准备发到 QQ 群、贴吧或找服主求助时，启动器自动打包一份干净、隐私绝对安全的 `.zip`：

1. **`summary.txt`**：电脑系统/芯片/总内存概况 + 实例 MC 版本/加载器/Java 版本 + 本地离线规则诊断结论与嫌疑 Mod 排序；
2. **`crash_and_logs/`**：最近一次 `crash-reports/crash-*.txt`、JVM 原生崩溃 `hs_err_pid*.log`（如有）、游戏落盘 `logs/latest.log` 及塔台捕获的 `game_log.txt`；
3. **`mods_list.txt`**：已装 Mod 完整清单（名称、ID、版本、启停状态）+ `jar.inspector` 关系图异常摘要；
4. **`instance_safe.toml`**：白名单重构的精简安全配置（从结构化阶段直接剥离 `[hooks]` 启动钩子、`override_account_id` 等敏感字段，不靠事后字符串修补）。

### 全文件流式脱敏死线（严禁原样打包 JVM 磁盘自生成文件！守住 INV-05）
* **为什么光脱敏塔台控制台输出还不够？** 因为 JVM 崩溃自生成的 `hs_err_pid*.log`（内含完整启动参数 `jvm_args` 与操作系统环境变量！）以及 Minecraft 直接写盘的 `crash-reports/*.txt`、`logs/latest.log` **根本不经过塔台标准输出捕获管道**，里面经常原封不动躺着 `--accessToken`、带特殊符号的代理密码（如 `http://user:p@ss@proxy:8080`）和玩家真实姓名目录 `C:\Users\张三\...`！
* **精确打包清洗契约**：
  1. **严禁直接 `fs::copy` 原始文件进 `.zip`**：导出器读取上述 **全部 4 类条目（尤其是 `crash-reports/*.txt`、`hs_err_pid*.log`、`logs/latest.log`）** 时，必须全部按行优先处理，并在超 `64 KiB` 长行跨块切分时采用 **动态滑动重叠窗口 `overlap = max(1024, max_registered_secret_len)` + 带跨块未闭合状态的流式扫描器**（检测到未闭合 `scheme://` userinfo 或长令牌跨块边界时继续缓冲或保守整段遮蔽，详见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 6.5 节）流经 L0 **`SecurityGateway::redact`** 清洗后，才将干净字节流写入 `.zip` 归档条目；
  2. **统一脱敏标记**：所有已登记凭据、野生令牌、含 `@` 代理账密与个人主目录（含 `/`、`\`、`\\` 及 URL 编码形式）统一替换为 **`<REDACTED:...>`** 与 **`<USER_HOME>`**，发到任何公开社区也 100% 零隐私泄露风险！
