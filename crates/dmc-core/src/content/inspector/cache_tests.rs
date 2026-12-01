//! 多个副本目录下的体检缓存容量与最近访问顺序回归。

use super::*;

#[test]
fn clone_scopes_share_one_lru_cap_and_hits_refresh_access_order() {
    let cache = InspectorCache::default();
    let budget = JarScanBudgetConfig::default();
    let loader = LoaderKind::Fabric;
    let jar = Arc::new(InspectedJar::default());
    let stamp = (SystemTime::UNIX_EPOCH, 1);
    let key = |i: usize| {
        (
            PathBuf::from(format!("clone-{i}/mods/test.jar")),
            loader,
            budget,
        )
    };
    let mut roots = cache.roots.lock().unwrap();
    for i in 0..MAX_CACHE_ENTRIES {
        roots.insert(key(i), stamp, Arc::clone(&jar));
    }
    assert!(Arc::ptr_eq(&roots.get(&key(0), stamp).unwrap(), &jar));
    for i in MAX_CACHE_ENTRIES..MAX_CACHE_ENTRIES + 128 {
        roots.insert(key(i), stamp, Arc::clone(&jar));
        assert_eq!(roots.order.len(), MAX_CACHE_ENTRIES);
        assert_eq!(roots.entries.len(), MAX_CACHE_ENTRIES);
    }
    assert!(roots.get(&key(1), stamp).is_none());
    assert!(roots.get(&key(0), stamp).is_some());
    assert!(roots.get(&key(0), (stamp.0, 2)).is_none());
}

#[test]
fn destroyed_clone_directories_stay_bounded_and_hot_report_reuses_tree() {
    use crate::content::inspector::InspectInstanceRequest;
    let root = tempfile::tempdir().unwrap();
    let cache = InspectorCache::default();
    let bytes = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()))
        .finish()
        .unwrap()
        .into_inner();
    // 129 个不同的副本目录，每个扫描 16 个不同文件，随后模拟销毁副本。
    for index in 0..=MAX_CACHE_ENTRIES / 16 {
        let dir = root.path().join(format!("clone-{index}"));
        fs::create_dir(&dir).unwrap();
        for n in 0..16 {
            fs::write(dir.join(format!("{n}.jar")), &bytes).unwrap();
        }
        let req = InspectInstanceRequest {
            mods_dir: dir.clone(),
            mc_version: "1.21.1".into(),
            java_major: 21,
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".into(),
            budget: Default::default(),
        };
        let cold = cache.inspect(&req).unwrap();
        if index == MAX_CACHE_ENTRIES / 16 {
            let path = dir.canonicalize().unwrap().join("0.jar");
            let key = (path.clone(), req.loader, req.budget);
            let original = Arc::clone(&cache.roots.lock().unwrap().entries[&key].jar);
            let hot = cache.inspect(&req).unwrap();
            assert_eq!(
                serde_json::to_value(cold).unwrap(),
                serde_json::to_value(hot).unwrap()
            );
            assert!(Arc::ptr_eq(
                &original,
                &cache.roots.lock().unwrap().entries[&key].jar
            ));
            fs::write(path, b"updated").unwrap();
            cache.inspect(&req).unwrap();
            assert!(!Arc::ptr_eq(
                &original,
                &cache.roots.lock().unwrap().entries[&key].jar
            ));
        }
        fs::remove_dir_all(dir).unwrap();
    }
    assert_eq!(cache.roots.lock().unwrap().entries.len(), MAX_CACHE_ENTRIES);
}

#[test]
fn cache_recovers_from_poisoned_mutex_without_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let jar_path = dir.path().join("empty.jar");
    let bytes = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()))
        .finish()
        .unwrap()
        .into_inner();
    fs::write(&jar_path, &bytes).unwrap();

    let cache = Arc::new(InspectorCache::default());
    let poisoner = Arc::clone(&cache);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.roots.lock().unwrap();
        panic!("intentional cache poison");
    })
    .join();

    let scanned = cache.scan_cached(
        LoaderKind::Fabric,
        JarScanBudgetConfig::default(),
        "empty.jar",
        &jar_path,
    );
    assert_eq!(scanned.classification, JarClassification::UnknownJar);
    let second = cache.scan_cached(
        LoaderKind::Fabric,
        JarScanBudgetConfig::default(),
        "empty.jar",
        &jar_path,
    );
    assert_eq!(second.classification, JarClassification::UnknownJar);
}
