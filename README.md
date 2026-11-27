# DeepMC Launcher

DeepMC Launcher（源码中也称 DeepMinecraft）是一款正在开发的 Minecraft Java 版桌面启动器，面向 Windows、macOS 和 Linux。项目包含游戏版本与模组管理、Java 运行时管理、命令行工具，以及可选的 AI 工作台。

## 本地开发

安装 Rust、Node.js 和对应平台的 [Tauri v2 开发依赖](https://v2.tauri.app/start/prerequisites/)。

```sh
cargo test -p dmc-core -p dmc-cli -p dmc-ai
cd apps/desktop
npm ci
npm run tauri dev
```

项目结构、里程碑与贡献约定见 [设计文档](docs/README.md) 和 [AGENTS.md](AGENTS.md)。微软正版登录依赖已获 Minecraft Services 授权的应用程序 ID。开发构建通过 `DMC_MS_CLIENT_ID` 读取该值。

## 许可

本仓库中的 DeepMC Launcher 原创源码和文档按 GNU General Public License version 3 only（`GPL-3.0-only`）授权。完整条款见 [LICENSE](LICENSE)。内嵌字体及其他第三方材料保留各自条款，详见 [第三方声明](THIRD_PARTY_NOTICES.md)。

DeepMC Launcher 是独立开发的非官方项目，与 Mojang 或 Microsoft 无隶属关系。
