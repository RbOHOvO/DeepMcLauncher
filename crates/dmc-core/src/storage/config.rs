//! 全局应用配置 `<AppDir>/config.toml` 的安全读写与原子落盘（`ConfigStore`）。
//!
//! 在读入与写入双边界强制核验 `schema_version`、`max_concurrency` 及无明文代理账密约束，
//! 遇到未来更高版本的配置文件时保留磁盘原文件不动并返回 `INVALID_PARAMS`，绝不静默丢字段覆盖。

use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize};

use crate::error::{DmcError, DmcResult, ErrorCode};
use crate::types::AppConfig;

use super::{metadata_dir::MetadataDir, paths};

/// `<AppDir>/config.toml` 允许读取和写入的最大字节上限（4 MiB，防异常大文件耗尽内存）。
pub const MAX_CONFIG_TOML_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct SchemaVersionProbe {
    schema_version: Option<u32>,
}

/// Parse the current schema once. Probe just the version on a type error so that
/// files written by newer launchers still get the specific version diagnostic.
pub(super) fn decode_toml<T: DeserializeOwned>(
    text: &str,
    name: &str,
    supported: u32,
) -> DmcResult<T> {
    toml::from_str(text).map_err(|_| {
        match toml::from_str::<SchemaVersionProbe>(text)
            .ok()
            .and_then(|probe| probe.schema_version)
        {
            Some(ver) if ver == 0 || ver > supported => DmcError::invalid_params(format!(
                "Unsupported {name} schema_version {ver} (supported: 1..={supported})"
            )),
            _ => DmcError::invalid_params(format!("Invalid {name}")),
        }
    })
}

/// 负责加载与原子保存 `<AppDir>/config.toml` 的持久化存储组件。
#[derive(Clone, Debug)]
pub struct ConfigStore {
    app_dir: PathBuf,
}

impl ConfigStore {
    /// 绑定指定 `<AppDir>` 目录构造 `ConfigStore`。
    pub fn new(app_dir: impl AsRef<Path>) -> Self {
        Self {
            app_dir: app_dir.as_ref().to_owned(),
        }
    }

    /// 同步读取并校验 `config.toml`；文件尚不存在时返回默认 `AppConfig`。
    pub fn load(&self) -> DmcResult<AppConfig> {
        let bytes = match MetadataDir::open(&self.app_dir)
            .and_then(|dir| dir.read_bounded("config.toml", MAX_CONFIG_TOML_BYTES))
        {
            Ok(bytes) => bytes,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(AppConfig::default()),
            Err(e) => return Err(e),
        };
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| DmcError::invalid_params("Non-UTF8 config.toml"))?;
        let config: AppConfig =
            decode_toml(text, "config.toml", AppConfig::CURRENT_SCHEMA_VERSION)?;
        config.validate()?;
        Ok(config)
    }

    /// 同步校验并将 `config` 经临时文件 `fsync` + 原子重命名写入 `config.toml`（校验失败绝不改动原文件）。
    pub fn save(&self, config: &AppConfig) -> DmcResult<()> {
        config.validate()?;
        let encoded = toml::to_string_pretty(config)?;
        if encoded.len() as u64 > MAX_CONFIG_TOML_BYTES {
            return Err(DmcError::invalid_params(
                "Encoded config.toml exceeds 4 MiB limit",
            ));
        }
        paths::ensure_tree(&self.app_dir, &[])?;
        MetadataDir::open(&self.app_dir)?.replace("config.toml", encoded.as_bytes())
    }

    /// 在 Tokio 阻塞池中读取 `config.toml`，避免磁盘 I/O 阻塞异步工作线程。
    pub async fn load_async(&self) -> DmcResult<AppConfig> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.load())
            .await
            .map_err(|err| DmcError::internal(format!("Config load blocking task failed: {err}")))?
    }

    /// 在 Tokio 阻塞池中校验并原子保存 `config.toml`（避免 `fsync` 阻塞异步运行时）。
    pub async fn save_async(&self, config: AppConfig) -> DmcResult<()> {
        config.validate()?;
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.save(&config))
            .await
            .map_err(|err| DmcError::internal(format!("Config save blocking task failed: {err}")))?
    }
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
