//! 从正式 mc.launch 入口核验本地共享池命中、离线主类选择与缺件诊断。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tempfile::TempDir;

use super::{call, create, fixture, CommandDispatcher, DispatchChannel};
use crate::mc::{loaders::patch_cache, SharedPool};
use crate::{
    AssetKind, DownloadMirror, ErrorCode, JavaRuntimeInfo, LoaderKind, LoaderLibrary,
    LoaderProfilePatch, NetworkSettings, ProxyKind, RunState,
};

const MC: &str = "1.21.1";
const LOADER_VERSION: &str = "1.0.0";
const LIBRARY: &str = "test/client/1/client-1.jar";
const LOADER_LIBRARY: &str = "test/loader/1/loader-1.jar";
const ASSET: &[u8] = b"local language asset";

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn sha1(bytes: &[u8]) -> String {
    hex::encode(Sha1::digest(bytes))
}

fn artifact(name: &str, bytes: &[u8]) -> Value {
    json!({"url":format!("https://example.invalid/{name}"), "size":bytes.len(), "sha1":sha1(bytes)})
}

fn install_vanilla(pool: &SharedPool) {
    let client = b"offline client";
    let library = b"offline library";
    let index =
        json!({"objects":{"lang/test.json":{"hash":sha1(ASSET),"size":ASSET.len()}}}).to_string();
    let mut index_ref = artifact("local.json", index.as_bytes());
    index_ref["id"] = json!("local");
    let manifest = json!({
        "id": MC, "mainClass": "fixture.vanilla.Main",
        "javaVersion": {"majorVersion":21, "component":"java-runtime-delta"},
        "downloads": {"client":artifact("client.jar", client)},
        "libraries":[{"name":"test:client:1", "downloads":{"artifact":artifact("library.jar", library)}}],
        "assetIndex": index_ref
    });
    put(
        &pool.version_json_path(MC).unwrap(),
        manifest.to_string().as_bytes(),
    );
    put(&pool.client_jar_path(MC).unwrap(), client);
    put(&pool.library_path(LIBRARY).unwrap(), library);
    put(&pool.asset_index_path("local").unwrap(), index.as_bytes());
    put(&pool.asset_object_path(&sha1(ASSET)).unwrap(), ASSET);
}

async fn install_loader(pool: &SharedPool, loader: LoaderKind, main_class: &str) {
    let bytes = b"offline loader library";
    put(&pool.library_path(LOADER_LIBRARY).unwrap(), bytes);
    let patch = LoaderProfilePatch {
        loader,
        loader_version: LOADER_VERSION.into(),
        main_class: main_class.into(),
        libraries: vec![LoaderLibrary {
            name: "test:loader:1".into(),
            path: LOADER_LIBRARY.into(),
            url: Some("https://example.invalid/loader.jar".into()),
            size: Some(bytes.len() as u64),
            sha1: Some(sha1(bytes)),
        }],
        extra_jvm_args: vec![],
        extra_game_args: vec![],
        recommended_companion_mods: vec![],
    };
    patch_cache::write(pool, MC, &patch).await.unwrap();
}

// 轻量 JVM 替身检查正式启动器传给子进程的主类，能识别错误回退到原版的情况。
#[cfg(unix)]
fn install_test_java(root: &Path, expected_class: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("test-java");
    let script = format!(
        "#!/bin/sh\nfor arg do\n  [ \"$arg\" = '{expected_class}' ] && exit 0\ndone\nexit 1\n"
    );
    put(&path, script.as_bytes());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(windows)]
fn install_test_java(root: &Path, expected_class: &str) -> PathBuf {
    let path = root.join("test-java.cmd");
    let script = format!("@echo off\r\n:scan\r\nif \"%~1\"==\"\" exit /b 1\r\nif \"%~1\"==\"{expected_class}\" exit /b 0\r\nshift\r\ngoto scan\r\n");
    put(&path, script.as_bytes());
    path
}

pub(super) async fn installed(loader: LoaderKind) -> (TempDir, CommandDispatcher, SharedPool) {
    let (temp, dispatcher) = fixture(DispatchChannel::DesktopUi);
    create(&dispatcher).await;
    call(
        &dispatcher,
        "auth.create_offline",
        json!({"username":"LocalTester","set_as_default":true}),
    )
    .await
    .unwrap();
    let core = dispatcher.core();
    let pool = SharedPool::from_data_root(&core.paths().unwrap().data_root);
    install_vanilla(&pool);
    let main_class = format!("fixture.{loader}.Main");
    if loader != LoaderKind::Vanilla {
        let mut instance = core.load_instance("sample").unwrap();
        install_loader(&pool, loader, &main_class).await;
        instance.game.loader = loader;
        instance.game.loader_version = LOADER_VERSION.into();
        core.save_instance(&mut instance).await.unwrap();
    }
    core.meta_cache().put_java(&[JavaRuntimeInfo {
        path: install_test_java(&pool.runtimes_dir(), &main_class),
        major_version: 21,
        full_version: "21.0.1".into(),
        arch: crate::java::HostPlatform::current().arch,
        vendor: "fixture".into(),
        managed_by_dmc: true,
    }]);
    for mirror in ["bmclapi", "mojang"] {
        assert!(core.mirrors().set_mirror_enabled(mirror, false));
    }
    (temp, dispatcher, pool)
}

pub(super) async fn expect_correct_main_class(dispatcher: &CommandDispatcher) {
    let launched = call(dispatcher, "mc.launch", json!({"instance_id":"sample"}))
        .await
        .unwrap();
    let run_id = launched["run_id"].as_str().unwrap();
    let db = dispatcher.core().db().unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let run = db.get_run(run_id).unwrap().unwrap();
            if run.state == RunState::Exited {
                assert_eq!(run.exit_code, Some(0), "JVM 替身未收到预期主类");
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn installed_vanilla_fabric_and_quilt_launch_with_both_mirrors_disabled() {
    for loader in [LoaderKind::Vanilla, LoaderKind::Fabric, LoaderKind::Quilt] {
        let (_temp, dispatcher, _) = installed(loader).await;
        expect_correct_main_class(&dispatcher).await;
    }
}

// 计数镜像选择。带镜像的元数据请求也必须先经 with_mc_mirror 选源。
struct UnreachableOfficial(AtomicUsize);

impl DownloadMirror for UnreachableOfficial {
    fn id(&self) -> &'static str {
        self.0.fetch_add(1, Ordering::Relaxed);
        "mojang"
    }

    fn display_name(&self) -> &'static str {
        "测试源"
    }
    fn priority(&self) -> i32 {
        1
    }
    fn is_official(&self) -> bool {
        true
    }

    fn rewrite_url(&self, _: &str, _: AssetKind) -> Option<String> {
        Some("http://127.0.0.1:1/unreachable".into())
    }
}

fn unreachable_proxy(dispatcher: &CommandDispatcher) {
    let net = dispatcher.core().net_client();
    let proxy = NetworkSettings {
        proxy_kind: ProxyKind::Http,
        proxy_host: Some("127.0.0.1".into()),
        proxy_port: Some(1),
        ..Default::default()
    };
    net.apply_network_rebuild(net.prepare_network_rebuild(&proxy, None).unwrap());
}

#[tokio::test]
async fn enabled_unreachable_source_is_never_selected_for_cached_fabric_or_quilt() {
    for loader in [LoaderKind::Fabric, LoaderKind::Quilt] {
        let (_temp, dispatcher, _) = installed(loader).await;
        unreachable_proxy(&dispatcher);
        let mirror = Arc::new(UnreachableOfficial(AtomicUsize::new(0)));
        dispatcher.core().mirrors().register(mirror.clone(), true);
        assert!(dispatcher.core().mirrors().has_any_active_mirror());
        let registered = mirror.0.load(Ordering::Relaxed);
        expect_correct_main_class(&dispatcher).await;
        assert_eq!(mirror.0.load(Ordering::Relaxed), registered, "{loader}");
    }
}

#[tokio::test]
async fn missing_pool_files_pause_and_name_the_exact_file() {
    let (_temp, dispatcher, pool) = installed(LoaderKind::Fabric).await;
    for path in [
        pool.library_path(LIBRARY).unwrap(),
        pool.library_path(LOADER_LIBRARY).unwrap(),
        pool.asset_object_path(&sha1(ASSET)).unwrap(),
        pool.asset_index_path("local").unwrap(),
        pool.client_jar_path(MC).unwrap(),
        pool.version_json_path(MC).unwrap(),
    ] {
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let err = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PausedNoMirror, "{path:?} {err}");
        let basename = path.file_name().unwrap().to_str().unwrap();
        assert!(err.message.contains(basename), "{path:?} {err}");
        put(&path, &bytes);
    }
}

#[tokio::test]
async fn missing_profile_names_the_loader_with_disabled_or_unreachable_sources() {
    let (_temp, dispatcher, pool) = installed(LoaderKind::Quilt).await;
    fs::remove_file(
        pool.pool_root()
            .join("loaders/quilt")
            .join(MC)
            .join(format!("{LOADER_VERSION}.patch.json")),
    )
    .unwrap();
    unreachable_proxy(&dispatcher);
    for enabled in [false, true] {
        dispatcher
            .core()
            .mirrors()
            .set_mirror_enabled("mojang", enabled);
        let err = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
            .await
            .unwrap_err();
        assert_eq!(err.code == ErrorCode::PausedNoMirror, !enabled, "{err}");
        for component in ["quilt", LOADER_VERSION, "补丁"] {
            assert!(err.message.contains(component), "{err}");
        }
    }
}

#[tokio::test]
async fn unreachable_source_reports_the_missing_library_on_download_failure() {
    let (_temp, dispatcher, pool) = installed(LoaderKind::Vanilla).await;
    fs::remove_file(pool.library_path(LIBRARY).unwrap()).unwrap();
    unreachable_proxy(&dispatcher);
    assert!(dispatcher
        .core()
        .mirrors()
        .set_mirror_enabled("mojang", true));
    let err = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NetworkError, "{err}");
    assert!(err.message.contains("client-1.jar"), "{err}");
}

#[tokio::test]
async fn cached_forge_profiles_require_a_verified_installer_for_preflight() {
    for loader in [LoaderKind::Forge, LoaderKind::NeoForge] {
        let (_temp, dispatcher, _) = installed(loader).await;
        let err = call(&dispatcher, "mc.launch", json!({"instance_id":"sample"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PausedNoMirror, "{err}");
        assert!(err.message.contains(&loader.to_string()), "{err}");
        assert!(err.message.contains("安装器"), "{err}");
    }
}

#[tokio::test]
async fn verified_local_neoforge_installer_repairs_a_stale_cached_profile() {
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};

    let loader = LoaderKind::NeoForge;
    let (_temp, dispatcher, pool) = installed(loader).await;
    install_loader(&pool, loader, "fixture.stale.Main").await;
    let rel =
        crate::mc::loaders::candidate_installer_rel_paths(loader, MC, LOADER_VERSION).unwrap();
    let path = pool.library_path(&rel[0]).unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("version.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(br#"{"mainClass":"fixture.neoforge.Main","libraries":[]}"#)
        .unwrap();
    zip.start_file("install_profile.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"{}").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    put(&path, &bytes);
    crate::mc::loaders::verify_and_record_installer_archive(
        pool.pool_root(),
        &rel[0],
        &path,
        &crate::HashSpec::Sha1(sha1(&bytes)),
    )
    .await
    .unwrap();

    expect_correct_main_class(&dispatcher).await;
    let repaired = patch_cache::read(&pool, MC, loader, LOADER_VERSION)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(repaired.main_class, "fixture.neoforge.Main");
}
