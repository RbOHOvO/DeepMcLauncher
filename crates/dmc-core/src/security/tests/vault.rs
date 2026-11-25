//! Credential encryption, concurrent access and platform permission tests.

use super::*;
use std::sync::Barrier;
use tempfile::tempdir;

fn open(dir: &Path) -> CredentialVault {
    CredentialVault::open(dir, Arc::new(Redactor::default())).unwrap()
}

#[test]
fn roundtrip_encrypts_and_registers_on_write_and_reopen() {
    let dir = tempdir().unwrap();
    let value = "vault-test-value+2026";
    let vault = open(dir.path());
    assert!(vault.get("provider").unwrap().is_none());
    vault.set("provider", RedactedSecret::new(value)).unwrap();
    assert_eq!(vault.redactor.redact_line(value), "<REDACTED:secret>");
    let data = fs::read(dir.path().join(DATA_FILE)).unwrap();
    assert_eq!(&data[..5], b"DMCC\x01");
    assert!(!data.windows(value.len()).any(|w| w == value.as_bytes()));
    let decoded = cipher(&read_key(&dir.path().join(KEY_FILE)).unwrap(), &data[5..21])
        .unwrap()
        .decrypt(
            XNonce::from_slice(&data[21..45]),
            Payload {
                msg: &data[45..],
                aad: &data[..45],
            },
        )
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&decoded).unwrap(),
        serde_json::json!({"provider": value})
    );
    let reopened = open(dir.path());
    assert_eq!(reopened.redactor.redact_line(value), "<REDACTED:secret>");
    assert_eq!(
        reopened.get("provider").unwrap().unwrap().expose_secret(),
        value
    );
    reopened
        .set("provider", RedactedSecret::new(value))
        .unwrap();
    let rewritten = fs::read(dir.path().join(DATA_FILE)).unwrap();
    assert_ne!(&rewritten[5..21], &data[5..21]);
    assert_ne!(&rewritten[21..45], &data[21..45]);
    assert!(vault.remove("provider").unwrap());
    assert!(!reopened.remove("provider").unwrap());
}

#[test]
fn corrupted_version_salt_nonce_and_tag_are_rejected_before_updates() {
    let dir = tempdir().unwrap();
    let vault = open(dir.path());
    let path = dir.path().join(DATA_FILE);
    let original = fs::read(&path).unwrap();
    for offset in [0, 4, 5, 21, 45, original.len() - 1] {
        let mut damaged = original.clone();
        damaged[offset] ^= 1;
        fs::write(&path, &damaged).unwrap();
        assert!(vault.set("one", RedactedSecret::new("example")).is_err());
        assert_eq!(fs::read(&path).unwrap(), damaged);
    }
    fs::write(&path, b"DMCC\x01").unwrap();
    assert!(vault.get("one").is_err());
    fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
    assert!(CredentialVault::open(dir.path(), Arc::new(Redactor::default())).is_err());
    assert!(!dir.path().join(KEY_FILE).exists());
}

#[test]
fn simultaneous_initialization_and_updates_preserve_both_handles_writes() {
    let dir = tempdir().unwrap();
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        for id in ["alpha", "beta"] {
            let barrier = &barrier;
            let path = dir.path();
            scope.spawn(move || {
                barrier.wait();
                let vault = open(path);
                for i in 0..5 {
                    vault
                        .set(&format!("{id}-{i}"), RedactedSecret::new(id))
                        .unwrap();
                }
            });
        }
    });
    let vault = open(dir.path());
    for id in ["alpha", "beta"] {
        for i in 0..5 {
            assert_eq!(
                vault
                    .get(&format!("{id}-{i}"))
                    .unwrap()
                    .unwrap()
                    .expose_secret(),
                id
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn every_read_rechecks_mode_and_rejects_symlinks_for_key_and_payload() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = tempdir().unwrap();
    let vault = open(dir.path());
    for name in [KEY_FILE, DATA_FILE] {
        let path = dir.path().join(name);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            vault.get("any").unwrap_err().code,
            ErrorCode::CredentialsInsecurePermissions
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let moved = path.with_extension("bak");
        fs::rename(&path, &moved).unwrap();
        symlink(&moved, &path).unwrap();
        assert_eq!(
            vault.get("any").unwrap_err().code,
            ErrorCode::CredentialsInsecurePermissions
        );
        fs::remove_file(&path).unwrap();
        fs::rename(moved, path).unwrap();
    }
    assert_eq!(fs::metadata(dir.path().join(KEY_FILE)).unwrap().len(), 32);
}

#[cfg(unix)]
#[test]
fn standalone_vault_initialization_privatises_app_dir_and_rejects_redirection() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("app");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    open(&dir);
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let alias = tmp.path().join("alias");
    symlink(&dir, &alias).unwrap();
    let result = CredentialVault::open(&alias, Arc::new(Redactor::default()));
    assert_eq!(
        result.err().unwrap().code,
        ErrorCode::CredentialsInsecurePermissions
    );
}

#[tokio::test]
async fn atomic_batch_update_and_get_many_commit_in_one_pass() {
    let dir = tempdir().unwrap();
    let redactor = Arc::new(Redactor::default());
    let vault = CredentialVault::open_async(dir.path().to_path_buf(), Arc::clone(&redactor))
        .await
        .unwrap();

    let changed = vault
        .update_batch_async(vec![
            VaultOp::set_tagged(
                "acc:access_token",
                RedactedSecret::new("tok_access_99"),
                "mc_token",
            ),
            VaultOp::set_tagged(
                "acc:refresh_token",
                RedactedSecret::new("tok_refresh_88"),
                "refresh_token",
            ),
            VaultOp::set_unredacted("acc:meta", RedactedSecret::new("{\"username\":\"Alex\"}")),
            VaultOp::remove("acc:client_token"),
        ])
        .await
        .unwrap();
    assert_eq!(changed, 3);
    assert_eq!(
        redactor.redact_line("token=tok_access_99 refresh=tok_refresh_88 user=Alex"),
        "token=<REDACTED:mc_token> refresh=<REDACTED:refresh_token> user=Alex"
    );

    let loaded = vault
        .get_many_async(vec![
            "acc:access_token".into(),
            "acc:refresh_token".into(),
            "acc:meta".into(),
            "acc:missing".into(),
        ])
        .await
        .unwrap();
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded["acc:access_token"].expose_secret(), "tok_access_99");
    assert_eq!(
        loaded["acc:refresh_token"].expose_secret(),
        "tok_refresh_88"
    );
    assert_eq!(
        loaded["acc:meta"].expose_secret(),
        "{\"username\":\"Alex\"}"
    );
    assert!(!format!("{vault:?}").contains("tok_access_99"));
}

#[cfg(windows)]
#[test]
fn current_user_dpapi_and_extra_ace_rejection_for_both_files() {
    use std::process::Command;
    for name in [KEY_FILE, DATA_FILE] {
        let dir = tempdir().unwrap();
        let vault = open(dir.path());
        let wrapped = fs::read(dir.path().join(KEY_FILE)).unwrap();
        let master = windows::unprotect_key(&wrapped).unwrap();
        assert_eq!(master.len(), 32);
        assert_ne!(wrapped.as_slice(), master.as_slice());
        let changed = Command::new("icacls.exe")
            .arg(dir.path().join(name))
            .args(["/grant", "*S-1-1-0:(R)"])
            .output()
            .unwrap();
        assert!(changed.status.success());
        assert_eq!(
            vault.get("any").unwrap_err().code,
            ErrorCode::CredentialsInsecurePermissions
        );
    }
}

#[test]
fn vault_open_redacts_raw_and_wrapped_secrets_but_preserves_origins() {
    let dir = tempfile::tempdir().unwrap();
    let redactor = Arc::new(Redactor::default());
    let vault = CredentialVault::open(dir.path(), redactor.clone()).unwrap();
    let origin = "https://api.openai.com:443";
    vault.update_batch(&[
        VaultOp::set("ai_profile:test:rev:origin", RedactedSecret::new(origin)),
        VaultOp::set("ai_profile:test:rev", RedactedSecret::new("vault-raw-profile-token")),
        VaultOp::set_unredacted("ai_profile:legacy", RedactedSecret::new(
            r#"{"origin":"https://api.openai.com:443","api_key":"wrapped-key-value","access_token":"wrapped-access-value","refresh_token":"wrapped-refresh-value","secret":"wrapped-secret-value"}"#,
        )),
    ]).unwrap();
    for redactor in [redactor, Arc::new(Redactor::default())] {
        let reopened = CredentialVault::open(dir.path(), redactor.clone()).unwrap();
        assert_eq!(redactor.redact_line(origin), origin);
        for secret in [
            "vault-raw-profile-token",
            "wrapped-key-value",
            "wrapped-access-value",
            "wrapped-refresh-value",
            "wrapped-secret-value",
        ] {
            assert!(!redactor.redact_line(secret).contains(secret));
        }
        reopened.get("ai_profile:test:rev:origin").unwrap();
        reopened.get_many(["ai_profile:test:rev:origin"]).unwrap();
        assert_eq!(redactor.redact_line(origin), origin);
    }
}
