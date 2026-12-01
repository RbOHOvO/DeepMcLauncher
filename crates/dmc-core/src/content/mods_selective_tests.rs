//! 离线暂存夹具验证选择性指纹核验、禁用重命名与事务目标冲突。

use sha2::Digest;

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

#[tokio::test]
async fn apply_staged_aborts_and_cleans_stage_when_instance_toml_changes_during_download() {
    use crate::content::mods::apply::{apply_staged, ModApplyTarget};
    use crate::net::{MojangOfficialMirror, MultiSourceDownloader};

    let (_temp, core, root) = fixture().await;
    let toml_path = root.join("instance.toml");
    let initial_raw = fs::read(&toml_path).unwrap();
    let baseline_fp = compute_toml_fingerprint(&initial_raw);

    let mirrors = std::sync::Arc::new(crate::net::MirrorRegistry::empty());
    mirrors.register(std::sync::Arc::new(MojangOfficialMirror::default()), true);
    let downloader =
        MultiSourceDownloader::with_defaults(crate::net::NetClient::default(), mirrors, None);

    let target = ModApplyTarget {
        root: root.clone(),
        instance_id: ID.into(),
        toml_sha256: baseline_fp,
        inspection: InspectInstanceRequest {
            mods_dir: root.join("mods"),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".into(),
            mc_version: MC.into(),
            java_major: 21,
            budget: Default::default(),
        },
        locks: core.instance_locks(),
        db: std::sync::Arc::clone(core.db().unwrap()),
        trash: core.trash_store().unwrap(),
        snapshots: core.snapshot_manager(),
        downloader,
    };

    let toml_for_hook = toml_path.clone();
    let err = apply_staged(
        target,
        Vec::new(),
        "install_missing_deps",
        "mod.install_missing_deps",
        Some("call-deps-test".into()),
        BTreeMap::new(),
        tokio_util::sync::CancellationToken::new(),
        move |target, _staged| {
            let stage_dir = fs::read_dir(target.root.join(".dmc"))
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".m2-stage-"))
                })
                .expect("active .m2-stage-* directory should exist");
            let staged_jar = stage_dir.join("test_mod.jar");
            let mod_bytes = b"downloaded-mod-jar-bytes";
            fs::write(&staged_jar, mod_bytes).unwrap();

            // Simulate external editor modifying `instance.toml` AFTER `apply_staged` precheck!
            let mut cfg: InstanceConfig =
                toml::from_str(&fs::read_to_string(&toml_for_hook).unwrap()).unwrap();
            cfg.game.mc_version = "1.21.4".into();
            fs::write(&toml_for_hook, toml::to_string_pretty(&cfg).unwrap()).unwrap();

            Ok(vec![Change {
                rel: "mods/test_mod.jar".into(),
                old: None,
                new: Some(Replacement::File(
                    staged_jar,
                    compute_toml_fingerprint(mod_bytes),
                )),
                remote: Some(None),
            }])
        },
    )
    .await
    .unwrap_err();

    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(!root.join("mods/test_mod.jar").exists());
    // Stage directory (and staged jar inside it) must be cleaned up on drop!
    let leftover_stages = fs::read_dir(root.join(".dmc"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".m2-stage-"))
        .count();
    assert_eq!(leftover_stages, 0);
}

#[tokio::test]
async fn mod_file_cache_skips_rehash_across_scans_and_disabled_toggle_and_invalidates_on_edit() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let (_temp, _core, root) = fixture().await;
    let make_jar = |id: &str, name: &str, extra: &str| {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            zip.start_file("fabric.mod.json", SimpleFileOptions::default())
                .unwrap();
            write!(
                zip,
                r#"{{"schemaVersion":1,"id":"{id}","version":"1.0.0","name":"{name}","description":"{extra}"}}"#
            )
            .unwrap();
            zip.finish().unwrap();
        }
        cursor.into_inner()
    };

    // 写入 10 个启用 JAR 与 1 个禁用 JAR，同时覆盖 >= 8 未命中的并行扫描路径。
    for idx in 0..10 {
        let bytes = make_jar(&format!("mod_{idx}"), &format!("Mod {idx}"), "initial");
        put(&root, &format!("mods/mod-{idx:02}.jar"), &bytes);
    }
    put(
        &root,
        "mods/initial.jar.disabled",
        &make_jar("init_mod", "Initial Mod", "disabled"),
    );

    let file_cache = cache::ModFileCache::with_capacity(cache::MAX_MOD_FILE_CACHE);
    let first = list_installed_mods_with_cache(&root, &file_cache).unwrap();
    assert_eq!(first.len(), 11);
    assert_eq!(file_cache.computed_count(), 11);
    assert_eq!(file_cache.len(), 11);

    // 同一目录二次扫描 100% 命中缓存，零重复哈希。
    let second = list_installed_mods_with_cache(&root, &file_cache).unwrap();
    assert_eq!(second, first);
    assert_eq!(file_cache.computed_count(), 11);

    // 启停 `.disabled` 重命名零重算，且新启停标记与原有三组哈希/元数据一致。
    fs::rename(
        root.join("mods/mod-00.jar"),
        root.join("mods/mod-00.jar.disabled"),
    )
    .unwrap();
    fs::rename(
        root.join("mods/initial.jar.disabled"),
        root.join("mods/initial.jar"),
    )
    .unwrap();
    let toggled = list_installed_mods_with_cache(&root, &file_cache).unwrap();
    assert_eq!(file_cache.computed_count(), 11);
    let orig_00 = first.iter().find(|m| m.file_name == "mod-00.jar").unwrap();
    let now_00 = toggled
        .iter()
        .find(|m| m.file_name == "mod-00.jar.disabled")
        .unwrap();
    assert!(!now_00.enabled);
    assert_eq!(now_00.sha256, orig_00.sha256);
    assert_eq!(now_00.sha1, orig_00.sha1);
    assert_eq!(now_00.sha512, orig_00.sha512);
    assert_eq!(now_00.mod_id.as_deref(), Some("mod_0"));
    let now_init = toggled
        .iter()
        .find(|m| m.file_name == "initial.jar")
        .unwrap();
    assert!(now_init.enabled);
    assert_eq!(now_init.mod_id.as_deref(), Some("init_mod"));

    // 修改单个文件内容后立刻失效，仅重算该 1 个文件，其余 10 个继续命中缓存。
    let updated_bytes = make_jar(
        "mod_1_updated",
        "Mod 1 Updated",
        "modified payload with different length",
    );
    put(&root, "mods/mod-01.jar", &updated_bytes);
    let after_edit = list_installed_mods_with_cache(&root, &file_cache).unwrap();
    assert_eq!(file_cache.computed_count(), 12);
    let edited = after_edit
        .iter()
        .find(|m| m.file_name == "mod-01.jar")
        .unwrap();
    assert_eq!(edited.sha256, compute_toml_fingerprint(&updated_bytes));
    assert_eq!(edited.mod_id.as_deref(), Some("mod_1_updated"));

    // 校验 Windows 去 `.disabled` 基础名归一化逻辑与有界 LRU 淘汰。
    assert_eq!(
        cache::base_stem_without_disabled("Sodium.JAR.DISABLED"),
        "sodium.jar"
    );
    assert_eq!(
        cache::base_stem_without_disabled("Sodium.jar"),
        "sodium.jar"
    );
    let tiny_cache = cache::ModFileCache::with_capacity(2);
    let _ = list_installed_mods_with_cache(&root, &tiny_cache).unwrap();
    assert_eq!(tiny_cache.len(), 2);
}
