---
doc_id: ecosystem
title: 跨平台、国内生态与双程序同步更新规格（v1.0 精简版）
phase: [1, 2]
audience: [human, agent]
applies_to_crates: [dmc-core, dmc-cli, desktop]
depends_on: [design, protocol, storage-schema]
status: locked
---

# DeepMinecraft 跨平台与国内生态工程规格（v1.0 精简版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[体检算法与离线崩报](./INSPECTOR_CRASH_SPEC.md) · 下一篇：[服务器整合包同步](./SERVER_SYNC_SPEC.md)
>
> **⚡ 30 秒看懂本篇**：
> * **登录与运行时零卡壳**：微软双模式登录（支持开发测试 ID 覆盖）、外置登录拖链接秒配、按版本清单动态装 Java（直达 MC 26.1 的 Java 25，苹果 M 芯片 ≤1.18.2 自动切 Rosetta 2）。
> * **国内网络稳又快**：BMCLAPI 合规加速 + 故障自动切官方源 + 0 毫秒开源中文词典反查（SQLite `trigram` FTS5）。
> * **双程序同包更新不打断游戏**：桌面端 `DeepMinecraft` 与随包 `dmc` CLI 绑定更新 + Ed25519 验签，打游戏时静默就绪、退出后再无缝换新。

---

## 1. 微软正版登录（`auth::microsoft`）怎么不卡开发又好用？

### 1.1 Azure Client ID（微软应用身份证）策略
* **正式公开发布版**：使用项目申请并获批 Minecraft Xbox API 权限的官方 Client ID，打包编译时通过环境变量 `DMC_MS_CLIENT_ID` 注入，绝不把真实配置明文提交进仓库。
* **开发测试不卡壳**：支持通过本地环境变量或高级设置填入开发者备用 Client ID，内部联调与验收零等待。

### 1.2 两种登录姿势 + 人话报错
* **桌面端默认（一键弹浏览器自动跳回 + PKCE 防劫持）**：本地临时开 `127.0.0.1` 随机端口发起 OAuth2 授权码流，**强制启用 PKCE（`S256` `code_challenge`）与一次性 CSPRNG 随机 `state` 参数**；系统浏览器点完“同意”跳回本地回调时，必须先严格校验 `state` 一致，再携带 `code_verifier` 换取令牌，杜绝本机授权码劫持与 CSRF；
* **备用与命令行模式（8 位设备码）**：防火墙拦端口或纯终端用 `dmc` 时，一键切 8 位设备码模式，零端口依赖；
* **完整换票链与脱敏**：微软令牌 → Xbox Live → XSTS → MC 正版令牌 → 校验游戏所有权与角色档案，常见坑直接给中文人话提示（如“尚未创建 Xbox 档案”“未成年账号需加入微软家庭组”“该账号未购买 Java 版”）；令牌存入仅本人可读的 `credentials.enc` 并立即注册进 5 出口脱敏词典。

---

## 2. 外置登录（LittleSkin / `authlib-injector`）

* 完整支持国内常用的 LittleSkin 等 Yggdrasil 外置皮肤站；
* **拖链接秒配置**：支持像 PCL2 一样把网页上的 `authlib-injector:yggdrasil-server:...` 链接直接拖进或粘贴到启动器自动识别；
* 首次使用自动从官方源/BMCLAPI 下载 `authlib-injector.jar` 校验哈希放入 `<DataRoot>/pool/tools/`，启动时自动拼好 `-javaagent` 与预取元数据参数，加快进服速度。

---

## 3. 按版本自动配 Java（永不过时，原生覆盖 MC 26.1 的 Java 25）

坚决不把「Java 8 / 17 / 21」写死在代码里！每次装或启动一个实例，按 4 步动态决策：

```text
第 1 步：读取该 MC 版本官方清单里的 javaVersion.majorVersion（无论是 8、17、21，还是 26.1 所需的 25 及未来版本）
        │
        ▼
第 2 步：按操作系统与芯片架构选型
  • Windows / Linux：匹配本机架构（x86_64 或 ARM64）
  • macOS 苹果芯片（M1–M4）：
      ├─ MC ≥ 1.19   ──▶ 选原生 ARM64 Java，帧率拉满
      └─ MC ≤ 1.18.2 ──▶ 老版本无原生 ARM64 依赖库，自动选 x86_64 Java 走 Rosetta 2 稳定运行（未装 Rosetta 2 给出一句安装命令提示）
        │
        ▼
第 3 步：先扫描本机已装与 <DataRoot>/pool/runtimes/ 里有无匹配版本，有则直接复用
        │（本地没有）
        ▼
第 4 步：Mojang 官方运行时清单 + Adoptium (Temurin) API 双源补齐，走 BMCLAPI / 清华镜像加速，校验 SHA256 后入池
```

---

## 4. 国内高速下载与 BMCLAPI 礼貌合规规则

* **智能选源**：同时支持官方源与国内公益镜像 BMCLAPI，支持玩家在设置页随时开关（写 `config.toml`）。
* **礼貌守规矩**：携带清晰规范的 `User-Agent: DeepMinecraft/<version>`，控制合理并发，遇 `429` 自动退避，绝不给公益站添堵。
* **出错或关源秒切换**：每个文件强制校验官方 SHA1/SHA256 指纹；遇新版本镜像未同步（`404`）、`5xx`、哈希不符，或下载中途玩家手动关掉 BMCLAPI 开关时，**自动取消当前镜像连接并无感切回官方源续传**；仅当所有下载源全关时暂停为 `PAUSED_NO_MIRROR`。

---

## 5. 搜「机械动力」0 延迟出结果怎么做到的？（`zh_mod_index`）

完全沿用 **PCL2 / HMCL 验证过最稳最快的本地开源映射表方案**：
1. **内置兜底 + 静默更新**：安装包内置一份开源社区整理的中文译名映射快照（断网也能查中文），平时每 7 天后台静默检查增量更新；
2. **0 毫秒本地反查**：写入本地 SQLite `zh_mod_fts`（`tokenize='trigram'` 分词 + 1–2 字短词 `LIKE` 兜底）。搜“机械动力”或“连锁”时，本地 0 毫秒反查出英文 Slug / CurseForge ID，再去官方 API 拉列表，拼成 **`机械动力 (Create)`** 并附上 MC百科 直达链接；
3. **详情页按需 AI 翻译（Phase 2）**：新 Mod 详情页提供手动「AI 翻译简介」按钮，点了才翻并缓存在 `cache_kv`，绝不偷跑 Token。

---

## 6. Windows / macOS / Linux 三大系统专属避坑清单

| 系统 | 最容易踩的坑 | 我们提前定好的解法 |
| :--- | :--- | :--- |
| **macOS** | 1. 窗口必须在主线程启动否则秒崩；<br>2. M 芯片跑 ≤1.18.2 缺 ARM64 原生库；<br>3. 测试包访问系统钥匙串频繁弹密码框 | 1. 启动参数自动补 `-XstartOnFirstThread`（去重）；<br>2. ≥1.19 原生 ARM64，≤1.18.2 自动配 Rosetta 2 x86_64；<br>3. 凭据存私有 `0600` `credentials.enc`，零钥匙串弹窗 |
| **Windows** | 1. 大整合包撑爆 C 盘；<br>2. 中文用户名乱码与超长路径报错；<br>3. 本机端口被其他用户或网页探测 | 1. 首次启动引导将 `DataRoot` 设到大容量硬盘；<br>2. 强制加 `-Dfile.encoding=UTF-8` 并兼容超长路径；<br>3. CLI 接口仅绑 `127.0.0.1`，`api.json` 锁当前用户 DACL 且拒浏览器 `Origin` |
| **Linux** | 1. Wayland + N 卡上 WebView 偶发白屏；<br>2. 极简环境无 `$XDG_RUNTIME_DIR` 或系统钥匙串 | 1. 自动检测并提示渲染环境变量回退；<br>2. 无需折腾 Unix Socket，本机 CLI 统一走 `127.0.0.1` + `<AppDir>/run/api.json`（`0600`），凭据不依赖 `gnome-keyring` |

---

## 7. 双程序同包自动更新与「打游戏不中断」策略

砍掉独立 Daemon 后，整个安装包只有 **2 个可执行程序**（桌面主程序 `DeepMinecraft` + 随包命令行 `dmc`），更新逻辑干净彻底：

1. **双程序同包绑定 + Ed25519 验签**：`DeepMinecraft` 与 `dmc` 打包在同一安装包内（macOS/Linux 将包内 `dmc` 软链至 `PATH`，Windows 将安装目录加入 `PATH`），每次更新双程序原子同步换新；更新包强制校验内置公钥的 Ed25519 签名，篡改 1 字节即拒装。
2. **打游戏时静默就绪，退游戏再无缝换新**：
   * 发现新版本后后台静默下载验签，**绝不弹窗打断正在玩的游戏**；
   * 当前无游戏运行时，点「立即更新重启」直接替换并重启新版；当前有游戏运行时，统一标为 **「更新已就绪，本局游戏退出后生效」**，等你正常退出 Minecraft 后再完成更新。
3. **启动器闪退也不掉游戏**：Minecraft 以独立脱管子进程启动并在 SQLite `active_runs` 登记 `(run_id, instance_id, pid, proc_start_time_ns)`——即使桌面端意外闪退，正在玩的游戏也绝不会被强关；重开桌面端或跑 `dmc` 时先核对 `active_runs`，自动保护仍在运行游戏的实例不被误改。
