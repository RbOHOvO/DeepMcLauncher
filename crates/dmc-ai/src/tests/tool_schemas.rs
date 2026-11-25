//! 验证所有冻结定义共享、旧版前缀字节及冻结参数的拒绝边界。

use super::*;
use crate::prompt::{HostSummary, Prompt};
use dmc_core::security::Redactor;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
fn cached_schemas_match_pre_pass_wire_bytes_and_reject_invalid_calls() {
    let first = FrozenTools::build_default();
    let second = FrozenTools::build_default();
    assert!(Arc::ptr_eq(&first.tools_json, &second.tools_json));
    // 由优化前的构造器对原始 UTF-8 输出生成的 SHA-256。
    assert_eq!(
        hex::encode(Sha256::digest(&first.tools_json)),
        "15661d0ed03fa81956b4dcc502d731ca630b726be7ca2c2694cb74a545dea872"
    );
    let tools: Vec<Value> = serde_json::from_slice(&first.tools_json).unwrap();
    assert_eq!(tools.len(), 20);
    for tool in tools {
        let function = &tool["function"];
        let name = function["name"].as_str().unwrap();
        let schema = first.parameters(name).unwrap();
        assert_eq!(schema, &function["parameters"]);
        assert!(std::ptr::eq(schema, second.parameters(name).unwrap()));
    }

    let prompt = Prompt::new(
        second,
        &HostSummary {
            os: "test".into(),
            chip: "test".into(),
            memory_mib: 4096,
        },
        None,
        None,
        &Redactor::with_home(""),
    )
    .unwrap();
    assert_eq!(
        hex::encode(Sha256::digest(prompt.layer1_prefix_bytes())),
        "d3dbe6b971d71fd49b521b6228fcdd5209c5a3486638d397516128f1eaafa38e"
    );
    assert!(validate(&first, "host__shell", &json!({})).is_err());
    assert!(validate(&first, "instance__list", &json!({"extra": true})).is_err());
    assert!(validate(&first, "jar__inspect", &json!({})).is_err());
    assert!(validate(
        &first,
        "jar__inspect",
        &json!({"instance_id":"a","clone_id":"b"})
    )
    .is_err());
    assert!(validate(&first, "jar__inspect", &json!({"instance_id":"a"})).is_ok());
    assert!(validate(&first, "jar__inspect", &json!({"clone_id":"b"})).is_ok());
}
