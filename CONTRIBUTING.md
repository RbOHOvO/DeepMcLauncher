# 贡献指南（Contributing to DeepMC Launcher）

欢迎向 DeepMC Launcher 提交 Bug 修复、功能改进与测试用例！

## 1. 贡献者许可协议（CLA，合并前必读）

本项目开放社区 Pull Request，同时维护者 **`RbOH_OvO`** 保留对项目进行重新许可、双重授权及随时闭源的完整权益。

**所有向本仓库提交 PR 的贡献者必须阅读并同意 [CLA.md](./CLA.md)**：
- 提交 PR 时，请在 PR 模板中勾选 CLA 确认框；或
- 在 PR 评论区回复：`I have read the CLA Document and I hereby sign the CLA.`

未确认同意 CLA 的 PR 将无法合并。

## 2. 许可边界速览

- **程序源代码**：遵循 [LICENSE](./LICENSE)（`GPL-3.0-only`）与 [ADDITIONAL_TERMS.md](./ADDITIONAL_TERMS.md)（GPLv3 第 7 节附加条款）。
- **品牌标识、原创视觉资源与 `docs/` 文档**：遵循 [ASSET_LICENSE.md](./ASSET_LICENSE.md)（保留所有权利，严禁商用）。
- 请勿在 PR 中引入与 `GPL-3.0-only` 不兼容的依赖（如 `GPL-2.0-only`）或未经授权的第三方专有代码/版权素材。

## 3. 开发规范与合并门禁

开始编码前请先阅读 [AGENTS.md](./AGENTS.md) 中的 8 条全局红线（`INV-01`–`INV-08`）与代码结构约定，提交 PR 前确保本地全部门禁全绿：

```bash
# Rust
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 桌面端前端
cd apps/desktop
npm run typecheck
npm run build
```

> 安全红线：严禁提交任何真实 `DMC_MS_CLIENT_ID`、API Key、个人凭据或未脱敏敏感日志。
