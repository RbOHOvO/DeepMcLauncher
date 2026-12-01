//! 回归验证模型列表仅解密一次保险箱，并逐项校验来源和非空密钥。

use std::sync::Arc;

use dmc_core::security::{CredentialVault, Redactor, VaultOp};
use dmc_core::{AiProfileMeta, ReasoningReplayPolicy, RedactedSecret};

use crate::profile_credentials::key_presence;

fn entry(url: &str, key: &str) -> AiProfileMeta {
    AiProfileMeta {
        base_url: url.to_owned(),
        cred_key: key.to_owned(),
        ..super::profile(ReasoningReplayPolicy::Auto)
    }
}

#[test]
fn profile_list_batches_vault_reads_and_propagates_vault_failure() {
    let url = "https://model.example/v1";
    let empty = entry(url, " ");
    let malformed = entry("file:///model", "ignored");
    assert!(key_presence(&[], |_| panic!("empty list opened vault"))
        .unwrap()
        .is_empty());
    assert_eq!(
        key_presence(&[empty.clone(), malformed.clone()], |_| panic!(
            "no valid keys"
        ))
        .unwrap(),
        [false, false],
    );

    let temp = tempfile::tempdir().unwrap();
    let vault = CredentialVault::open(temp.path(), Arc::new(Redactor::default())).unwrap();
    vault
        .update_batch(&[
            VaultOp::set("provider", RedactedSecret::new("dummy-test-value")),
            VaultOp::set(
                "provider:origin",
                RedactedSecret::new("https://model.example:443"),
            ),
            VaultOp::set("unbound", RedactedSecret::new("unbound-test-value")),
            VaultOp::set("blank", RedactedSecret::new("")),
            VaultOp::set(
                "blank:origin",
                RedactedSecret::new("https://model.example:443"),
            ),
        ])
        .unwrap();

    let valid = entry(url, "provider");
    assert_eq!(
        key_presence(std::slice::from_ref(&valid), |keys| {
            assert_eq!(keys.len(), 2);
            vault.get_many(keys)
        })
        .unwrap(),
        [true]
    );

    let profiles = [
        valid,
        entry("https://MODEL.example:443/other", "provider"),
        entry("https://other.example", "provider"),
        entry(url, "unbound"),
        entry(url, "blank"),
        entry(url, "missing"),
        empty,
        malformed,
    ];
    let mut reads = 0;
    let actual = key_presence(&profiles, |keys| {
        reads += 1;
        assert_eq!(keys.len(), 8);
        vault.get_many(keys)
    })
    .unwrap();
    assert_eq!(reads, 1);
    assert_eq!(
        actual,
        [true, true, false, false, false, false, false, false]
    );

    std::fs::write(temp.path().join("credentials.enc"), b"broken").unwrap();
    assert!(key_presence(&profiles, |keys| vault.get_many(keys)).is_err());
}
