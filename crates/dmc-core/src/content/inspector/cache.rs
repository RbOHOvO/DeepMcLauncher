//! 按文件路径、加载器和预算缓存根 JAR，按最近使用顺序淘汰。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::types::LoaderKind;

use super::{
    empty_jar, scan_root, InspectedJar, JarClassification, JarScanBudgetConfig, JarSource,
};

const MAX_CACHE_ENTRIES: usize = 2048;
type CacheKey = (PathBuf, LoaderKind, JarScanBudgetConfig);
type Fingerprint = (SystemTime, u64);

struct Entry {
    fingerprint: Fingerprint,
    jar: Arc<InspectedJar>,
    last_used: u64,
}

#[derive(Default)]
struct Roots {
    entries: HashMap<CacheKey, Entry>,
    order: BTreeMap<u64, CacheKey>,
    clock: u64,
}

impl Roots {
    fn get(&mut self, key: &CacheKey, fingerprint: Fingerprint) -> Option<Arc<InspectedJar>> {
        let entry = self.entries.get_mut(key)?;
        if entry.fingerprint != fingerprint {
            return None;
        }
        let key = self
            .order
            .remove(&entry.last_used)
            .expect("缓存访问序号已登记");
        self.clock += 1;
        entry.last_used = self.clock;
        self.order.insert(self.clock, key);
        Some(Arc::clone(&entry.jar))
    }

    fn insert(
        &mut self,
        key: CacheKey,
        fingerprint: Fingerprint,
        jar: Arc<InspectedJar>,
    ) -> Option<Entry> {
        let removed = if let Some(previous) = self.entries.remove(&key) {
            self.order.remove(&previous.last_used);
            Some(previous)
        } else if self.entries.len() == MAX_CACHE_ENTRIES {
            let (_, oldest) = self.order.pop_first().expect("满缓存至少有一项");
            self.entries.remove(&oldest)
        } else {
            None
        };
        self.clock += 1;
        self.order.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            Entry {
                jar,
                fingerprint,
                last_used: self.clock,
            },
        );
        removed
    }
}

/// 按模组目录、加载器和预算隔离的线程安全根 JAR 增量缓存。
#[derive(Default)]
pub struct InspectorCache {
    roots: Mutex<Roots>,
}

impl InspectorCache {
    /// 读取缓存或解析普通文件，复核前后指纹一致后才存入缓存。
    pub(super) fn scan_cached(
        &self,
        loader: LoaderKind,
        budget: JarScanBudgetConfig,
        name: &str,
        path: &Path,
    ) -> InspectedJar {
        let key = (path.to_owned(), loader, budget);
        let before = fingerprint(path);
        let cached = before.and_then(|fp| self.roots.lock().unwrap().get(&key, fp));
        if let Some(jar) = cached {
            return (*jar).clone();
        }
        let source = JarSource {
            file_name: name.to_owned(),
            nested_entries: Vec::new(),
        };
        let result =
            scan_root(path, loader, budget, source.clone()).unwrap_or_else(|error| InspectedJar {
                classification: JarClassification::CorruptedJar,
                error: Some(format!("{}。建议移入回收区后重新下载", error.message)),
                ..empty_jar(source)
            });
        if let Some(before) = before.filter(|fp| fingerprint(path).as_ref() == Some(fp)) {
            let jar = Arc::new(result.clone());
            let evicted = self.roots.lock().unwrap().insert(key, before, jar);
            drop(evicted);
        }
        result
    }
}

fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.modified().ok()?, meta.len()))
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
