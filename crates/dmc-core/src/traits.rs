//! 核心多实现扩展接口（Core multi-implementation traits）。
//!
//! 遵循 v1.0 实用极简架构，全引擎只在真正存在多种策略实现的 4 个边界定义普通 Rust `trait`：
//! `DownloadMirror`（下载镜像）、`AuthProvider`（账号认证）、`ModLoader`（模组加载器）与 `JarMetaParser`（JAR 体检解析）。

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::error::DmcResult;
use crate::types::{
    AccountKind, AccountRecord, AssetKind, LaunchAuthTokens, LoaderInstallRequest, LoaderKind,
    LoaderProfilePatch, LoaderVersion, ParsedJarMeta,
};

/// 1. 下载镜像策略接口（Mojang 官方源 / BMCLAPI 国内镜像）。
#[async_trait]
pub trait DownloadMirror: Send + Sync {
    /// 镜像唯一标识（如 `"bmclapi"`、`"mojang"`），与 `config.toml` 键名对齐。
    fn id(&self) -> &'static str;
    /// 面向界面展示的镜像中文或友好名称。
    fn display_name(&self) -> &'static str;
    /// 默认调度优先级（数值越大越优先尝试）。
    fn priority(&self) -> i32;

    /// 是否为官方兜底源（官方源在镜像缺件或报错时作为最终回退目标）。
    fn is_official(&self) -> bool {
        false
    }

    /// 识别直接指向该镜像的 URL，包括关闭该源时收到的整合包候选地址。
    fn owns_url(&self, _url: &url::Url) -> bool {
        false
    }

    /// 该镜像允许的最大并发连接数上限。
    fn max_concurrency(&self) -> usize {
        16
    }

    /// 将官方逻辑 URL 重写为当前镜像地址；不支持该资源类型时返回 `None`。
    fn rewrite_url(&self, original_url: &str, kind: AssetKind) -> Option<String>;
}

/// 2. 账号认证提供方策略接口（离线 / 微软正版 / 外置 `authlib-injector`）。
#[async_trait]
pub trait AuthProvider: Send + Sync {
    /// 返回当前实现对应的账号认证类型。
    fn kind(&self) -> AccountKind;

    /// 按需刷新令牌并返回仅供本次启动 JVM 使用的临时脱敏启动凭据。
    async fn refresh_or_prepare_launch(
        &self,
        account: &AccountRecord,
        cancel: CancellationToken,
    ) -> DmcResult<LaunchAuthTokens>;
}

/// 3. 模组加载器安装策略接口（Vanilla / Fabric / NeoForge / Forge / Quilt）。
#[async_trait]
pub trait ModLoader: Send + Sync {
    /// 返回当前实现对应的加载器类型。
    fn kind(&self) -> LoaderKind;

    /// 查询指定 Minecraft 版本可用的加载器版本列表。
    async fn list_versions(
        &self,
        mc_version: &str,
        cancel: CancellationToken,
    ) -> DmcResult<Vec<LoaderVersion>>;

    /// 下载并生成对应加载器的启动配置补丁（主类、类路径依赖库与附加参数）。
    async fn install_profile(
        &self,
        req: &LoaderInstallRequest,
        cancel: CancellationToken,
    ) -> DmcResult<LoaderProfilePatch>;
}

/// 传递给 `JarMetaParser` 的只读 ZIP 目录索引（按需读取元数据，绝不整包解压到磁盘）。
pub trait ReadOnlyZipIndex: Send + Sync {
    /// 判断压缩包内是否存在指定相对路径条目。
    fn contains_entry(&self, entry_path: &str) -> bool;
    /// 按字节预算安全读取单个元数据条目，防止解压炸弹撑爆内存。
    fn read_entry_bytes(&self, entry_path: &str, max_bytes: usize) -> DmcResult<Vec<u8>>;
    /// 收集包内顶层 Java 包名前缀，供崩溃堆栈反查归属 Mod。
    fn collect_top_level_packages(&self) -> Vec<String>;
}

/// 4. 加载器专属 JAR 元数据解析接口（M2 实现 Fabric / Quilt / NeoForge / Forge 四大解析器）。
#[async_trait]
pub trait JarMetaParser: Send + Sync {
    /// 返回本解析器负责的模组加载器类型。
    fn loader_kind(&self) -> LoaderKind;
    /// 快速嗅探压缩包内是否包含当前加载器的描述文件。
    fn can_parse(&self, zip: &dyn ReadOnlyZipIndex) -> bool;
    /// 解析当前层级的 Mod 元数据、依赖边与嵌套 Jar-in-Jar 路径列表。
    fn parse(&self, zip: &dyn ReadOnlyZipIndex) -> DmcResult<ParsedJarMeta>;
}
