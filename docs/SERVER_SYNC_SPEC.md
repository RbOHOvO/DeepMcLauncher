---
doc_id: server-sync-spec
title: 服务器整合包自动同步与服务端伴生工具规格
phase: [2]
audience: [human, agent]
applies_to_crates: [dmc-core, desktop]
depends_on: [design, storage-schema, ecosystem]
status: locked
---

# DeepMinecraft 服务器整合包自动同步与服务端伴生工具规格（易读版）

> 🧭 导航：[返回总目录与名词词典](./README.md) · 上一篇：[国内与跨平台避坑](./ECOSYSTEM.md) · 下一篇：[Phase 1 多 Agent 施工图](./ROADMAP_PHASE1.md)
>
> **⚡ 30 秒看懂本篇**：
> * **分工极简**：客户端整合包由服主自己做好，服务端伴生工具 `DeepMcServerSync` 只专心做「清单一键生成 + 分发 + 进服版本校验」。
> * **服主省流、玩家省心**：支持混合省流（省服主 95% 带宽）和纯自托管双模式；配置分 `overwrite` / `init_only`，默认保留玩家私加小 Mod 与个人习惯。
> * **轻量硬安全**：优先 HTTPS + 全文件强验 SHA256 + 禁路径穿越与可执行脚本，死保玩家 `saves/`、`options.txt` 与 `hooks`。

---

## 1. 整体协作流程（一眼看懂）

```text
[服主制作好客户端整合包（可借助 DeepMinecraft + AI 辅助，也可手工整理）]
        │
        ▼
[服务端伴生同步工具 DeepMcServerSync]
  • `/dmcsync build`  ──▶ 扫描指定包目录，自动生成轻清单 `dmc-server-pack.json`
                          （支持混合省流 / 纯自托管双模式 + 自动过滤敏感密码黑名单）
  • 分发二选一        ──▶ ① 开启内置轻量 HTTP 端口  或  ② `/dmcsync export` 导出丢 OSS/CDN/GitHub Pages
  • `/dmcsync link`   ──▶ 生成一键加入码 `dmc://sync/https://...` 发到玩家群
        │
        ▼
[玩家端 DeepMinecraft (`modpack.server_sync`)]
  • 首次：粘贴加入码 ──▶ 自动建专属实例 + 填好直连服务器 + 勾选可选 Mod ──▶ 装齐开玩
  • 日常：每次点「启动」前花 ~100ms 对比版本号：
        ├─ 没更新 ──▶ 秒进游戏
        └─ 有更新 ──▶ 展示更新日志 ──▶ 仅增量下载变动文件（前置快照 + pending_op.json 防半残 + 回收区）──▶ 自动进服
```

---

## 2. 标准同步清单格式（`dmc-server-pack.json`）

清单本身是一个极轻的透明 JSON 文件（几十 KB），同时支持 **混合省流** 与 **纯服主自托管** 两种分发模式：

```json
{
  "schema_version": 1,
  "pack_id": "create-sky-server",
  "pack_name": "机械动力空岛联机服",
  "pack_version": "1.4.2",
  "changelog": "新增 2 个装饰 Mod，平衡了动力合成器配方",
  "mc_version": "1.21.1",
  "loader": "fabric",
  "loader_version": "0.16.10",
  "server_address": "mc.example.com:25565",
  "distribution_mode": "hybrid",          // "hybrid"(混合省流) | "self_hosted"(纯自托管)
  "strict_clean_mods": false,             // false=保留玩家自加的客户端小Mod; true=严格纯净模式
  "files": [
    {
      "path": "mods/create-fabric-0.5.1.jar",
      "sha256": "a1b2c3...",
      "size": 18204120,
      "role": "required",                 // "required"(必装) | "optional"(玩家可自由开关)
      "sources": [
        "https://cdn.modrinth.com/data/.../create-fabric-0.5.1.jar",
        "https://cdn.myserver.com/pack/files/a1b2c3.jar"
      ]
    },
    {
      "path": "mods/iris-mc1.21.1.jar",
      "sha256": "d4e5f6...",
      "size": 2410000,
      "role": "optional",
      "default_enabled": true,
      "label": "光影支持（低配电脑可取消勾选）",
      "sources": ["https://cdn.modrinth.com/data/.../iris-mc1.21.1.jar"]
    },
    {
      "path": "config/create-server.toml",
      "sha256": "112233...",
      "size": 4096,
      "role": "required",
      "config_mode": "overwrite",         // 玩法平衡配置：每次更新强制覆盖保持全服一致
      "sources": ["https://cdn.myserver.com/pack/files/112233.toml"]
    },
    {
      "path": "config/xaerominimap-client.txt",
      "sha256": "445566...",
      "size": 2048,
      "role": "required",
      "config_mode": "init_only",         // 界面偏好配置：仅首次安装下发，玩家自己调过永不覆盖
      "sources": ["https://cdn.myserver.com/pack/files/445566.txt"]
    }
  ]
}
```

---

## 3. 配套服务端同步工具（`DeepMcServerSync`）设计

### 3.1 极轻架构：一套纯 Java 核心 + 多端薄外壳
* 公共核心逻辑（扫描文件、算 SHA256、匹配 Modrinth/CurseForge/GitHub 公开源省带宽、内置轻量 HTTP 服务、导出静态包）抽成**零外部依赖的纯 Java 核心模块**；
* 外层只包极薄的平台壳，覆盖主流开服端：
  * **Mod 服模组**：Fabric / NeoForge / Forge / Quilt 服务端；
  * **插件/混合服插件**：Paper / Spigot / Velocity / Arclight。

### 3.2 服主核心功能（只做 4 件刚需，不笨重）
1. **一键打清单（`/dmcsync build`）**：
   * 扫描服主准备好的客户端包目录（或配置好的同步目录），自动计算 SHA256；
   * **混合省流模式**：自动反查每个 Mod 的哈希是否命中 Modrinth / CurseForge / GitHub 公开文件——命中的直接写公网链接，**帮服主省下 95% 服务器带宽**；仅私有魔改 Mod 和配置文件打包走自托管分发；
   * **纯自托管模式**：所有文件统一由服主 HTTP 端口或静态 CDN 地址分发；
   * **内置防泄密黑名单**：无论服主怎么配，永远自动排除 `server.properties`、`ops.json`、`whitelist.json`、`banned-*.json`、常见数据库密码文件及服主自定义的 `.dmcsyncignore`，绝不把服务器机密漏给玩家。
2. **双零门槛托管出口**：
   * 有公网端口的服主 → 直接开启插件自带的轻量 HTTP 端口；
   * 用内网穿透/面板服/怕被打的服主 → 敲 `/dmcsync export` 导出一个静态文件夹，上传到阿里云 OSS / 腾讯 COS / GitHub Pages / 任意静态空间即可，**游戏服零额外端口暴露**。
3. **生成加入码（`/dmcsync link`）**：生成形如 `dmc://sync/https://...` 的短链，玩家复制粘贴进 DeepMinecraft 即可。
4. **进服版本友好提示**：玩家如果没用最新 `pack_version` 强行连服，服务端给出明确中文提示：「服务器整合包已更新至 v1.4.2，请返回 DeepMinecraft 点击启动自动同步」。

---

## 4. 启动器端同步规则与安全红线（`modpack.server_sync`）

### 4.1 精准追踪服主文件，不误伤玩家小 Mod 与习惯
客户端在实例内维护 `.dmc/server_sync_state.json`，清晰记住**哪些文件是服务器清单发下来的**以及**玩家自己勾选了哪些 `optional` 可选 Mod**：
* **服主下架了某 Mod**：对照上次追踪记录，精准把该 Mod 移入本地回收区；
* **玩家私下多加了顺手的客户端小 Mod**（如中文输入法补丁、习惯的小地图）：
  * 默认模式（`strict_clean_mods: false`）：**原样保留，绝不误删**；
  * 严格纯净模式（`strict_clean_mods: true`）：服主为防私塞 Mod 破坏公平开启时，将多余 `.jar` 移入回收区并在同步卡片里明示告知玩家。
* **配置文件双策略**：`overwrite` 强制对齐服主平衡性修改；`init_only` 仅在玩家本地没有该文件时下发，玩家自己调过永不覆盖。

### 4.2 启动前同步与离线应急
* **必选更新**：因为服务端更新了必选 Mod 不同步根本连不上服，点启动检测到新版本后直接展示更新日志并自动增量更新，更新完顺滑启动游戏；
* **同步站连不上（3 秒超时）**：不死卡启动按钮，弹出提示「无法连接服务器更新源，请检查网络或联系服主」，并提供折叠的「使用本地当前版本应急启动」入口；
* **落盘保障**：所有文件替换和删除全部复用 `dmc-core` 现成的 **前置轻量快照 + `.dmc/pending_op.json` 防半残 + 旧文件进本地回收区**，断网或中途断电绝不损坏实例。

### 4.3 轻量安全底线（服主零负担、玩家不踩雷）
不做繁琐的服主私钥签发，但启动器客户端死守 **4 条硬性安全底线**：
1. **优先 HTTPS**（若服主填了纯 HTTP 链接，首次添加时给黄色风险提醒由玩家确认）；
2. **全量强验 SHA256**：下载的每一个文件必须与清单里的 `sha256` 逐字节一致，不符立即丢弃报错；
3. **严格白名单目录 + 禁止路径穿越**：只允许写入 `mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`resourcepacks/`、`shaderpacks/`、`datapacks/`，拦截任何含 `../` 或绝对路径的恶意条目；
4. **三大禁区绝对不可触碰**：严禁同步任何可执行程序/脚本（`.exe` / `.bat` / `.cmd` / `.sh` / `.app` / `.dll` / `.so` / `.dylib`），严禁写入 `saves/`、`options.txt` 与启动钩子（`hooks`）。
