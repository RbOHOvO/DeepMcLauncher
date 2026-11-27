---
doc_id: ecosystem
title: 跨平台、国内生态与双程序同步更新规格
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-cli, desktop]
depends_on: [design, protocol, storage-schema]
status: locked
---

# DeepMinecraft 跨平台、国内生态与更新规格

> 导航：[返回总目录](./README.md) · 上一篇：[Mod 体检与离线崩报](./INSPECTOR_CRASH_SPEC.md) · 下一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md)

---

## 1. 多账号管理与三类登录鉴权（`dmc_core::auth`）

### 1.1 同渠道多账号并存与生效优先级
* **同渠道多账号并存**：启动器支持同时保存并登录多个微软正版账号（`Microsoft`）、多个 Yggdrasil 外置皮肤站账号（`Yggdrasil`，可来自同一或不同皮肤站地址）以及多个离线账号（`Offline`）。账号元数据列表与全局默认账号 `default_account_id` 存于 `<AppDir>/config.toml`，正版与外置令牌按各自的 `cred_key` 独立加密存入 `<AppDir>/credentials.enc`。
* **全局默认与版本级覆写**：实例配置 `instance.toml` 的 `[account].override_account_id` 非空时优先使用该绑定账号，留空时自动回退至全局 `default_account_id`。
* **按账号分桶并发刷新锁（`KeyedRefreshLocks`）**：启动前令牌验活与静默刷新按规范化 `cred_key` 加锁；同一账号并发启动时串行复用刷新结果，不同账号并发启动互不阻塞。鉴权 HTTP JSON 响应体统一限制 `2 MiB` 上限。

### 1.2 微软正版登录（`auth::microsoft`）
* **Azure Client ID 注入策略（`INV-04`）**：仓库禁止硬编码真实微软 Client ID；正式发行构建通过编译/运行期环境变量 `DMC_MS_CLIENT_ID` 注入，本地开发联调支持通过环境变量或设置项指定自定义 Client ID，未配置时离线与外置登录仍完整可用（`INV-01`）。
* **双授权流支持**：
  * **系统浏览器授权码 + PKCE（桌面默认）**：在 `127.0.0.1` 随机端口启动临时回调监听，强制启用 PKCE（`S256` `code_challenge`）与一次性 CSPRNG 随机 `state`；回调时先严格比对 `state` 再提交 `code_verifier` 换取令牌，防范授权码劫持与本机 CSRF；
  * **设备码流（备用与 CLI 模式）**：端口受限或纯终端运行 `dmc` 时使用 OAuth2 Device Code 流完成授权，不依赖本地监听端口。
* **令牌交换链**：按序完成 Microsoft OAuth → Xbox Live → XSTS → Minecraft Services 令牌交换及正版所有权、角色档案校验；针对常见异常码返回明确原因（如未创建 Xbox 档案、未成年账号家庭组限制、当前微软账号未持有 Java 版授权）。获取到的令牌写入 `credentials.enc` 并同步注册至全局脱敏器。

### 1.3 外置皮肤站登录（`auth::yggdrasil`）与离线登录（`auth::offline`）
* **Yggdrasil 外置登录**：支持 LittleSkin、Blessing Skin 等标准 Yggdrasil 皮肤站；支持拖入或粘贴 `authlib-injector:yggdrasil-server:...` 链接自动解析 API 根地址；首次启动外置账号时自动下载并校验 `authlib-injector.jar` 存入 `<DataRoot>/pool/tools/`，启动参数自动注入 `-javaagent` 与预取元数据（`prefetched`）以减少进服握手耗时。
* **离线登录**：按玩家名确定性派生 `OfflinePlayer:<name>` UUID（或使用用户显式指定的合法 UUID）与内置离线皮肤预设。

---

## 2. 元数据驱动的 Java 运行时匹配（`INV-08`）

不硬编码固定的「MC 版本段 → Java 版本」静态映射表；每次安装或启动实例按以下 4 步解析运行时：

```text
1. 读取目标 MC 版本官方清单中的 javaVersion.majorVersion（覆盖 8 / 17 / 21 及 MC 26.1 所需的 Java 25 等后续版本）
        │
        ▼
2. 按操作系统与处理器架构确定目标二进制架构
   • Windows / Linux：匹配宿主机架构（x86_64 或 ARM64）
   • macOS Apple Silicon（ARM64）：
       ├─ MC ≥ 1.19   ──▶ 选用原生 ARM64 Java
       └─ MC ≤ 1.18.2 ──▶ 旧版原生依赖库缺失 ARM64 构建，自动选用 x86_64 Java 经 Rosetta 2 运行（未安装 Rosetta 2 时返回安装命令提示）
        │
        ▼
3. 扫描宿主机已安装运行时与 <DataRoot>/pool/runtimes/，命中主版本与架构要求则直接复用
        │（未命中）
        ▼
4. 从 Mojang 官方运行时清单与 Adoptium (Temurin) API 拉取对应归档（支持镜像加速），校验 SHA-256 后解压入池
```

---

## 3. 多源下载与镜像切换规则（`dmc_core::net`）

* **源配置**：支持 Mojang/Modrinth 官方源与 BMCLAPI 镜像源，可在设置页实时开关并持久化至 `config.toml`。
* **请求规范**：统一携带 `User-Agent: DeepMinecraft/<version>`，限制最大并发连接数，遇到 HTTP `429` 按 `Retry-After` 或指数退避重试。
* **校验与故障切源（`INV-08`）**：所有下载文件强制核对官方清单 SHA-1 / SHA-256。若镜像返回 `404`（新版本尚未同步）、`5xx`、连接超时、哈希不匹配，或在下载途中用户关闭 BMCLAPI 开关，**立即取消当前镜像源活跃连接并切换至官方源续传**；当所有下载源均被关闭时，队列进入 `PAUSED_NO_MIRROR` 暂停状态。

---

## 4. 本地中文模组检索（`zh_mod_index`）

1. **离线快照与增量同步**：安装包内置开源社区维护的中文译名映射快照（支持离线检索），联网状态下每 7 天后台检查增量更新并按批写入本地库。
2. **本地索引反查**：依托 SQLite `zh_mod_fts`（`trigram` 分词器，1–2 字短词回退 `LIKE` 匹配，详见 [STORAGE_SCHEMA.md](./STORAGE_SCHEMA.md) 第 4 节），输入中文名、简称或拼音时在本地毫秒级反查出对应的 Modrinth Slug / CurseForge ID，再合并远端项目列表展示为 `中文名 (原名)`。
3. **按需简介翻译缓存（Phase 2）**：模组详情页仅在用户主动触发翻译时调用模型接口，并将结果按项目键写入 `cache_kv` 缓存，不在列表浏览时后台自动发起翻译请求。

---

## 5. 跨平台兼容性约束

| 平台 | 平台特性与常见故障点 | 处理规范 |
| :--- | :--- | :--- |
| **macOS** | 1. LWJGL/GLFW 要求在主线程初始化窗口；<br>2. Apple Silicon 运行 ≤1.18.2 缺少 ARM64 原生库；<br>3. 未签名或频繁重签构建访问系统 Keychain 触发授权弹窗 | 1. 启动参数自动注入并去重 `-XstartOnFirstThread`；<br>2. ≥1.19 选 ARM64 Java，≤1.18.2 自动选 `x86_64` Java 走 Rosetta 2；<br>3. 凭据存于私有 `0600` `credentials.enc`，不调用系统 Keychain |
| **Windows** | 1. 默认系统盘空间受限；<br>2. 非 UTF-8 代码页导致中文路径/日志乱码及 `MAX_PATH` 限制；<br>3. 多用户或浏览器页面探测本机回环端口 | 1. 引导将大容量 `DataRoot` 独立设置至非系统分区；<br>2. 启动参数固定注入 `-Dfile.encoding=UTF-8`，底层长路径补齐 `\\?\` 前缀；<br>3. 本机 API 仅绑定 `127.0.0.1`，`api.json` 限制当前用户 DACL 并拒绝携带 `Origin` 头的请求 |
| **Linux** | 1. Wayland + NVIDIA 专有驱动下 WebKitGTK 偶发渲染异常；<br>2. 轻量桌面环境缺少 `$XDG_RUNTIME_DIR` 或 `gnome-keyring` | 1. 启动检测异常组合并提示回退渲染环境变量；<br>2. CLI 发现文件固定位于 `<AppDir>/run/api.json`（`0600`），凭据库不依赖桌面密钥环服务 |

---

## 6. 双程序同包更新与运行期保护

发行包仅包含桌面主程序 `DeepMinecraft` 与命令行工具 `dmc` 两个可执行文件：
1. **同包原子替换与签名校验**：`DeepMinecraft` 与 `dmc` 随同一更新包绑定分发（macOS/Linux 通过符号链接暴露 `dmc` 至 `PATH`，Windows 将安装目录加入用户 `PATH`）。更新包安装前强制使用内置公钥校验 Ed25519 数字签名，验签失败直接丢弃。
2. **游戏运行期延迟更新**：后台下载并验签完成后不弹窗中断前台窗口；若 `active_runs` 无活跃游戏进程，支持立即重启应用更新；若存在运行中的游戏实例，状态标记为「更新已就绪，游戏退出后生效」，待活跃实例全部退出后再执行替换。
3. **子进程脱管存活**：Minecraft JVM 以独立脱管进程组启动，并在 `active_runs` 记录 `(run_id, instance_id, pid, proc_start_time_ns)`。桌面端意外退出或重启不会连带终止正在运行的游戏进程；重启后通过 `active_runs` 识别存活实例并维持写入锁保护。
