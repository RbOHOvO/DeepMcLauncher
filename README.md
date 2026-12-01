# DeepMinecraft（DeepMC Launcher）

> **一台为 Minecraft Java 版玩家打造的跨平台现代启动器：不配 AI 也能 100% 满血畅玩，配了 AI 还能给你派一位「绝不碰正式存档」的排错搭子。**

支持 **Windows / macOS / Linux**，用 **Rust + Tauri v2 + React 19** 打造——启动快、占内存低，长得还像一张会动的现代设计海报。

---

## 为什么你会想试试它？

### 🚀 1. 零 AI 依赖，拿来就能爽玩
核心引擎 `dmc-core` 在编译期就彻底隔离了 AI 代码。**不填 API Key、不登录任何 AI 服务，所有启动器功能 100% 完整可用**，而且永远不会弹窗催你配置 AI。

### 🌍 2. 装版本、下 Mod，顺手得像呼吸
- **五大加载器一站搞定**：Vanilla、Fabric、NeoForge、Forge、Quilt 一键安装与管理。
- **下载快还不怕断**：内置官方源与 BMCLAPI 镜像，支持随时切源断点续传；关掉镜像源立刻切回官方连接。
- **0ms 离线中文搜索**：内置 SQLite FTS5 三元组中文词典，搜 Mod 直接打中文名或俗称就能秒出结果，告别翻英文名的痛苦。

### 🔑 3. 多账号同框，多版本不打架
- **多渠道同时在线**：微软正版、外置登录（Authlib-Injector / LittleSkin 等）、离线账号可以同时登着，开游戏前点一下秒切换。
- **Java 自动配对**：自动扫描本机 Java，按 Minecraft 版本清单动态匹配最合适的运行时（一路支持到 Java 25，以及 Apple Silicon 的 Rosetta 2 兜底）。

### 🩺 4. 崩了别慌，先让离线体检抓真凶
- **3 层防炸弹「套娃 Mod」体检**：深入解析 `.jar` 里的 Jar-in-Jar 嵌套子模块，揪出缺前置、版本冲突、加载器不匹配。
- **零 AI 确定性补前置**：唯一匹配的前置 Mod 直接一键补齐，不猜不乱装。
- **15 条离线崩溃诊断 + 一键脱敏打包**：游戏崩了直接给中文人话定位；导出错误 ZIP 时自动把访问令牌、API Key、代理密码、系统用户名统统打码成 `<REDACTED:...>`，放心直接甩群里求助。
- **手滑有退路**：每次改动正式版本里的 Mod 前自动拍轻量快照、旧文件移入本地回收区（绝版自制 Mod 优先保留），炸了随时一键回滚。

### 🤖 5. 可选内置 AI 工作台（BYOK，自带 Key）
如果你常折腾大型整合包、懒得自己一行行翻 `latest.log`，可以按需接入自己的 OpenAI 兼容模型（DeepSeek / OpenAI / 本地模型等）：
- **物理隔离副本试启动**：AI 排错只在临时克隆副本里折腾，**绝不复制你的 `saves/` 存档目录**，默认禁用自定义启动钩子，试完即焚。
- **修改可溯源、可撤回**：每一轮操作都有清晰卡片与变更记录，连续改动支持一键「↩ 撤回」。
- **高危操作死守底线**：删正式存档、删版本等敏感操作必须本人在桌面端 **60 秒红框倒计时确认框**里亲手点通过，任何接口都无法绕过。

### 🎨 6. 颜值在线，连图标都会跟着换色
- 新构成主义几何美学：6 套主题配色 × 浅色 / 纯黑 OLED 深色模式，搭配各主题专属的可动矢量几何壁纸。
- 动态应用图标：切换主题色时，桌面图标也会同步变色（macOS 连续超椭圆风格 / Windows 11 Fluent 风格）。
- 附带轻量命令行工具 `dmc`：桌面端开着直接联动本机接口，没开也能直调核心引擎，适合脚本党与进阶玩家。

---

## 项目结构一览

仓库采用极简 **4-Crate 单向依赖** 架构，边界清晰、好读好改：

| 目录 | 角色 | 说明 |
| :--- | :--- | :--- |
| `crates/dmc-core` | 核心启动器引擎 | **零 AI 依赖**——存储、安全脱敏、下载、多账号、Java、加载器、体检、崩报全在这里 |
| `crates/dmc-ai` | 可选 AI 工作台 | 项目化多会话、隔离副本排错、外置大产物分页读取、连续修订撤回 |
| `crates/dmc-cli` | 命令行工具 `dmc` | 双模式运行：桌面端在跑时转发本机安全 API，未运行时直调 `dmc-core` |
| `apps/desktop` | Tauri v2 桌面端 | Rust 原生壳 + React 19 + TypeScript + Tailwind CSS 界面 |

> 小贴士：中文界面里统一称呼每个独立游戏目录为 **「版本」**，后端代码、协议与目录结构统一保持 `instance` 语义不变。

---

## 本地编译与开发

先准备好 Rust、Node.js（建议 22+）以及对应操作系统的 [Tauri v2 系统依赖](https://v2.tauri.app/start/prerequisites/)：

```sh
# 1. 跑一遍 Rust 核心与工作台测试
cargo test --workspace

# 2. 启动桌面端开发模式
cd apps/desktop
npm ci
npm run tauri dev
```

如果要打包当前平台的正式安装包（`.dmg` / `.exe` / `.AppImage`）：

```sh
cd apps/desktop
npx tauri build
```

> **关于微软正版登录**：开发构建通过环境变量 `DMC_MS_CLIENT_ID` 读取已获 Minecraft Services 授权的 Azure 应用 ID，仓库中不包含任何真实密钥或 Client ID。

更多架构设计、8 条安全硬红线与协作规范，请看 [设计文档索引](docs/README.md) 与 [AGENTS.md](AGENTS.md)。

---

## 许可与贡献

Copyright (C) 2026 `RbOH_OvO`.

本项目采用三层授权与贡献边界：

1. **原创源代码**：按 GNU General Public License version 3 only（`GPL-3.0-only`）及 GPLv3 第 7 节附加条款授权（禁止移除版权声明、修改版须改名/改版本号区分原版、不授予商标权）。详见 [LICENSE](LICENSE) 与 [ADDITIONAL_TERMS.md](ADDITIONAL_TERMS.md)。
2. **品牌标识、原创视觉资源与 `docs/` 文档**：**保留所有权利，严禁商业使用**，不适用 GPLv3。详见 [ASSET_LICENSE.md](ASSET_LICENSE.md)。
3. **社区贡献（PR）**：欢迎提交 PR，所有贡献者须先阅读并同意 [CLA.md](CLA.md)（维护者 `RbOH_OvO` 保留重新许可、双重授权及随时闭源发行的完整权益），开发规范见 [CONTRIBUTING.md](CONTRIBUTING.md)。
4. **第三方材料**：内嵌字体、依赖库及外部项目图标保留各自上游许可，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

> 非 Minecraft 官方产品，未经 Mojang 或 Microsoft 批准，亦与二者无任何关联。
> NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.
