//! M3 集成用例共用的真实应用核心及冻结工具调用构造。

use std::{fs, path::PathBuf, sync::Arc};

use dmc_ai::llm_sse::StreamToolCall;
use dmc_core::storage::FsPaths;
use dmc_core::{AppCore, GameSpec, InstanceConfig, LoaderKind};
use serde_json::Value;

pub struct Fixture {
    pub temp: tempfile::TempDir,
    pub core: Arc<AppCore>,
}

impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let core = Arc::new(AppCore::open(Self::paths(&temp)).unwrap());
        Self { temp, core }
    }

    pub fn paths(temp: &tempfile::TempDir) -> FsPaths {
        FsPaths::from_roots(temp.path().join("app"), temp.path().join("data"))
    }

    pub async fn instance(&self, id: &str) -> PathBuf {
        self.core
            .create_instance(&InstanceConfig::new(
                id,
                "测试版本",
                "2026-11-25T00:00:00Z",
                GameSpec {
                    mc_version: "1.21.1".into(),
                    loader: LoaderKind::Fabric,
                    loader_version: "0.16.10".into(),
                },
            ))
            .await
            .unwrap();
        let root = self.core.instance_dir(id).unwrap();
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config/settings.toml"), "value = 0").unwrap();
        root
    }
}

#[allow(dead_code)]
pub fn call(index: usize, name: &str, arguments: Value) -> StreamToolCall {
    StreamToolCall {
        index,
        id: format!("call_{index}"),
        name: dmc_ai::tools::encode_tool_name(name),
        arguments,
    }
}
