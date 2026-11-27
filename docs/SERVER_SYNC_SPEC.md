---
doc_id: server-sync-spec
title: 服务器整合包自动同步与服务端伴生工具规格
phase: [2]
audience: [human, agent]
applies_to_crates: [dmc-core, desktop]
depends_on: [design, storage-schema, ecosystem]
status: locked
---

# DeepMinecraft 服务器整合包自动同步与服务端伴生工具规格

> 导航：[返回总目录](./README.md) · 上一篇：[跨平台与国内生态](./ECOSYSTEM.md) · 下一篇：[Phase 1 里程碑分工](./ROADMAP_PHASE1.md)

---

## 1. 协同流程

```text
[服务端：准备客户端同步目录]
        │
        ▼
[服务端伴生工具 DeepMcServerSync]
  • /dmcsync build   ──▶ 扫描同步目录，计算 SHA-256 并生成清单 dmc-server-pack.json
                         （支持 hybrid 公网分流 / self_hosted 纯自托管，自动排除服务端敏感文件）
  • 清单分发         ──▶ ① 启用插件内置轻量 HTTP 服务  或  ② /dmcsync export 导出至对象存储/静态 CDN
  • /dmcsync link    ──▶ 生成加入链接 dmc://sync/https://...
        │
        ▼
[客户端：DeepMinecraft (modpack.server_sync)]
  • 首次导入：解析加入链接 ──▶ 创建独立实例、写入直连服务器地址并供用户勾选 optional 模组 ──▶ 下载安装
  • 启动前检查：比对远端 pack_version
        ├─ 版本一致 ──▶ 直接启动游戏
        └─ 存在更新 ──▶ 展示 changelog ──▶ 增量拉取变更文件（前置快照 + pending_op.json + 回收区）──▶ 启动进服
```

---

## 2. 同步清单协议（`dmc-server-pack.json`）

清单采用独立 JSON 文件描述目标运行环境、分发策略与逐文件校验信息：

```json
{
  "schema_version": 1,
  "pack_id": "create-sky-server",
  "pack_name": "机械动力空岛联机服",
  "pack_version": "1.4.2",
  "changelog": "新增 2 个装饰 Mod，调整动力合成器配方",
  "mc_version": "1.21.1",
  "loader": "fabric",
  "loader_version": "0.16.10",
  "server_address": "mc.example.com:25565",
  "distribution_mode": "hybrid",          // "hybrid"（公网源优先） | "self_hosted"（纯自托管）
  "strict_clean_mods": false,             // false=保留客户端额外模组; true=清理非清单模组
  "files": [
    {
      "path": "mods/create-fabric-0.5.1.jar",
      "sha256": "a1b2c3...",
      "size": 18204120,
      "role": "required",                 // "required"（必选） | "optional"（可选）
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
      "label": "光影支持（低配置设备可关闭）",
      "sources": ["https://cdn.modrinth.com/data/.../iris-mc1.21.1.jar"]
    },
    {
      "path": "config/create-server.toml",
      "sha256": "112233...",
      "size": 4096,
      "role": "required",
      "config_mode": "overwrite",         // 每次版本更新时强制覆盖，确保客户端与服务端配方一致
      "sources": ["https://cdn.myserver.com/pack/files/112233.toml"]
    },
    {
      "path": "config/xaerominimap-client.txt",
      "sha256": "445566...",
      "size": 2048,
      "role": "required",
      "config_mode": "init_only",         // 仅在本地不存在该文件时写入，保留用户后续自定义修改
      "sources": ["https://cdn.myserver.com/pack/files/445566.txt"]
    }
  ]
}
```

---

## 3. 服务端伴生工具（`DeepMcServerSync`）

### 3.1 模块结构
* **零外部依赖纯 Java 核心**：封装目录扫描、SHA-256 计算、Modrinth / CurseForge / GitHub 公开构件哈希反查、内置静态 HTTP 文件服务与静态目录导出；
* **平台适配层**：以薄封装适配两类服务端生态：
  * 模组服务端：Fabric / NeoForge / Forge / Quilt；
  * 插件与混合服务端：Paper / Spigot / Velocity / Arclight。

### 3.2 核心指令与行为
1. **构建清单（`/dmcsync build`）**：
   * 扫描指定客户端同步目录并计算所有条目 SHA-256；
   * `hybrid` 模式：查询文件哈希是否匹配 Modrinth / CurseForge / GitHub 公开构件；命中项直接写入公开 CDN URL 以降低服务端上行带宽消耗，仅私有模组与配置文件使用自托管地址；
   * `self_hosted` 模式：全部条目统一指向服务端 HTTP 地址或配置的静态存储前缀；
   * **服务端敏感文件强制排除表**：始终排除 `server.properties`、`ops.json`、`whitelist.json`、`banned-*.json`、常见数据库凭据文件及 `.dmcsyncignore` 匹配项，防止服务端配置或权限文件被打包下发。
2. **分发方式**：
   * 内置 HTTP 端口直接提供清单与静态文件下载；
   * 执行 `/dmcsync export` 导出静态目录结构，可托管至任意对象存储（OSS / COS / S3）或静态站点，无需游戏服额外暴露 HTTP 端口。
3. **生成加入链接（`/dmcsync link`）**：输出 `dmc://sync/https://...` URI 供客户端直接导入。
4. **握手版本提示**：当客户端 `pack_version` 落后于服务端要求时，在连接断开原因中返回目标版本号与通过启动器同步的提示文本。

---

## 4. 客户端同步策略与安全约束（`modpack.server_sync`）

### 4.1 状态追踪与增量变更规则
客户端在实例目录内维护 `.dmc/server_sync_state.json`，记录由服务器清单托管的文件集合及用户对 `optional` 条目的启用状态：
* **远端移除条目**：在旧版追踪集合中存在、但新版清单已移除的文件，同步时自动移入本地回收区；
* **客户端自建/附加模组处理**：
  * `strict_clean_mods: false`（默认）：不在 `.dmc/server_sync_state.json` 追踪范围内的本地额外客户端模组原样保留；
  * `strict_clean_mods: true`：将非清单 `.jar` 移入本地回收区，并在同步摘要中列出被移出的文件名。
* **配置文件写入策略**：`overwrite` 条目在哈希变化时覆盖更新；`init_only` 条目仅在本地目标路径不存在时写入。

### 4.2 超时回退与事务落盘
* **源不可达处理（默认超时 3 秒）**：远端清单拉取超时或返回错误时不阻塞界面，提示连接失败并提供「使用本地当前版本直接启动」的显式回退入口；
* **原子落盘保护**：同步涉及的所有文件替换与移除均复用 `dmc-core` 标准实例写入流程（前置快照 + `.dmc/pending_op.json` + 旧文件移入 `trash/blobs/`），中断后可按统一恢复机制回退。

### 4.3 客户端四项安全边界
1. **传输层约束**：默认要求 `https://` 清单与下载源；若导入 `http://` 明文地址，首次绑定时弹出非加密源风险确认。
2. **全文件强校验 SHA-256**：每个下载文件落盘前必须匹配清单声明的 `sha256` 与 `size`，校验失败立即丢弃并中止本次同步。
3. **目标子目录白名单与路径沙盒**：仅允许写入 `mods/`、`config/`、`defaultconfigs/`、`kubejs/`、`resourcepacks/`、`shaderpacks/`、`datapacks/`，并经 `resolve_in_sandbox` 拦截一切 `..`、绝对路径与越界符号链接。
4. **可执行文件与核心路径禁区**：拒绝包含可执行或动态库后缀（`.exe`、`.bat`、`.cmd`、`.ps1`、`.sh`、`.app`、`.dll`、`.so`、`.dylib`）的清单条目；严禁同步写入 `saves/`、`options.txt`、`instance.toml`（含 `[hooks]`）及 `.dmc/` 内部目录。
