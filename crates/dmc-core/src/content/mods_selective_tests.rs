//! 离线暂存夹具验证选择性指纹核验、禁用重命名与事务目标冲突。

use super::*;
use crate::content::inspector::InspectInstanceRequest;

thread_local! {
    pub(super) static HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[tokio::test]
async fn selected_batch_hashes_one_of_200_and_commits_disabled_rename() {
    let (temp, core, root) = fixture().await;
    put(&root, "mods/old.jar.disabled", b"old");
    for i in 1..200 {
        put(&root, &format!("mods/sibling-{i}.jar"), b"sibling");
    }
    let before = list_installed_mods(&root)
        .unwrap()
        .into_iter()
        .find(|m| !m.enabled)
        .unwrap();
    let current = version(
        "project",
        "v1",
        "1",
        "2025-01-01T00:00:00Z",
        file("old.jar", &before.sha512),
    );
    let bytes = b"new";
    let latest_file = file("new.jar", &hex::encode(sha2::Sha512::digest(bytes)));
    let latest = version(
        "project",
        "v2",
        "2",
        "2025-02-01T00:00:00Z",
        latest_file.clone(),
    );
    let items = [ModUpdateItem {
        installed: before,
        current,
        latest,
        file: latest_file,
    }];
    let staged = temp.path().join("staged.jar");
    fs::write(&staged, bytes).unwrap();
    let files = [(staged, compute_toml_fingerprint(bytes))];
    let request = InspectInstanceRequest {
        mods_dir: root.join("mods"),
        loader: LoaderKind::Fabric,
        loader_version: "0.16.10".into(),
        mc_version: MC.into(),
        java_major: 21,
        budget: Default::default(),
    };
    let db = core.db().unwrap();
    let _guard = core
        .instance_locks()
        .acquire_for_write(ID, db)
        .await
        .unwrap();
    let snapshots = core.snapshot_manager();
    let trash = core.trash_store().unwrap();
    let mutation = Mutation {
        root: &root,
        id: ID,
        snapshots: &snapshots,
        trash: &trash,
        db,
    };
    let changes = || batch::selected_changes(&root, &request, &items, &files).unwrap();
    put(&root, "mods/new.jar.disabled", b"occupied");
    assert_eq!(
        mutation
            .commit("batch_mod_update", changes())
            .unwrap_err()
            .code,
        ErrorCode::InstanceBusy
    );
    fs::remove_file(root.join("mods/new.jar.disabled")).unwrap();

    HASHED.set(0);
    let result = mutation.commit("batch_mod_update", changes()).unwrap();
    assert_eq!(HASHED.get(), 1);
    assert_eq!(result.mutation_rev, 1);
    assert!(result.pre_snapshot_id.is_some());
    assert_eq!(fs::read(root.join("mods/new.jar.disabled")).unwrap(), bytes);
    assert!(!root.join("mods/old.jar.disabled").exists());
    for i in 1..200 {
        assert_eq!(
            fs::read(root.join(format!("mods/sibling-{i}.jar"))).unwrap(),
            b"sibling"
        );
    }
}

#[test]
fn single_digest_stream_retries_interrupted_reads_without_duplicating_bytes() {
    use std::io::{self, Read};
    struct InterruptedOnce {
        first: bool,
        bytes: &'static [u8],
    }
    impl Read for InterruptedOnce {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.first {
                self.first = false;
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.read(buf)
        }
    }

    let source = b"single pass";
    let mut seen = Vec::new();
    let reader = InterruptedOnce {
        first: true,
        bytes: source,
    };
    let (sha, len) = hash_mod_stream(reader, |chunk| seen.extend_from_slice(chunk)).unwrap();
    assert_eq!(seen, source);
    assert_eq!(len, source.len() as u64);
    assert_eq!(sha, compute_toml_fingerprint(source));
}
