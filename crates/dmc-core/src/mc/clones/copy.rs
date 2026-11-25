//! 按白名单构造副本并记录基线，优先使用系统写时复制。

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use crate::content::inspector::InspectInstanceRequest;
use crate::java::matcher::parse_mc_version_tuple;
use crate::mc::{SharedPool, VersionJson};
use crate::storage::locks::validate_version_segment;
use crate::storage::{clone_io, compute_toml_fingerprint, sha256_file_sync};
use crate::{DmcError, DmcResult, InstanceConfig};

use super::{CloneCopyStrategy, INSTANCE};

const DIRECTORIES: &[&str] = &[
    "mods",
    "config",
    "defaultconfigs",
    "kubejs",
    "datapacks",
    "resourcepacks",
    "shaderpacks",
];
const FILES: &[&str] = &[INSTANCE, "options.txt", ".dmc/PROJECT.md"];

const MAX_SNAPSHOT_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SNAPSHOT_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;

/// 预检待合入副本配置文件单文件与总大小，避免超 4 MiB / 16 MiB 文件合入正式实例后锁死后续轻快照。
pub(super) fn check_config_budget<'a>(
    clone_root: &Path,
    paths: impl IntoIterator<Item = &'a str>,
) -> DmcResult<()> {
    let mut total = 0_u64;
    for rel in paths {
        if !(matches!(rel, "options.txt" | ".dmc/PROJECT.md")
            || ["config/", "defaultconfigs/", "kubejs/"]
                .iter()
                .any(|prefix| rel.starts_with(prefix)))
        {
            continue;
        }
        let (_, size) = clone_io::open(clone_root, rel)?
            .ok_or_else(|| DmcError::instance_busy("应用前副本文件已变更。"))?;
        if size > MAX_SNAPSHOT_CONFIG_BYTES {
            return Err(DmcError::invalid_params(
                "待应用配置文件超过 4 MiB 轻快照单文件上限。",
            ));
        }
        total = total.saturating_add(size);
        if total > MAX_SNAPSHOT_ARCHIVE_BYTES {
            return Err(DmcError::invalid_params(
                "待应用配置文件总大小超过 16 MiB 轻快照归档上限。",
            ));
        }
    }
    Ok(())
}

/// 检查副本可复制及合并的玩家路径。
pub(super) fn is_player_path(rel: &str) -> bool {
    if rel.contains('\\') {
        return false;
    }
    let mut components = rel.split('/');
    let first = components.next().unwrap_or_default();
    matches!(rel, "options.txt" | ".dmc/PROJECT.md")
        || (DIRECTORIES.contains(&first)
            && components.all(|part| {
                !matches!(part, "" | "." | "..")
                    && !["saves", "logs", "crash-reports", ".dmc"]
                        .iter()
                        .any(|protected| part.eq_ignore_ascii_case(protected))
            }))
}

/// 校验源实例配置并清空副本配置的宿主机钩子。
pub(super) fn disable_hooks(bytes: &[u8], id: &str) -> DmcResult<(Vec<u8>, u64)> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| DmcError::invalid_params("版本配置必须为 UTF-8。"))?;
    let config: InstanceConfig = toml::from_str(text)?;
    config.validate()?;
    if config.id != id {
        return Err(DmcError::invalid_params("版本配置与实例标识不匹配。"));
    }
    let mut table: toml::Table = toml::from_str(text)?;
    table.insert(
        "hooks".into(),
        toml::Value::try_from(crate::HooksSpec::default())?,
    );
    Ok((
        toml::to_string_pretty(&table)?.into_bytes(),
        config.mutation_rev,
    ))
}

struct Tree {
    directories: Vec<String>,
    files: Vec<(String, u64)>,
}

fn scan(root: &Path, include_instance: bool) -> DmcResult<Tree> {
    let mut tree = Tree {
        directories: Vec::new(),
        files: Vec::new(),
    };
    let mut paths = DIRECTORIES
        .iter()
        .chain(FILES)
        .filter(|&&rel| include_instance || rel != INSTANCE)
        .map(|rel| (*rel).to_owned())
        .collect::<Vec<_>>();
    while let Some(rel) = paths.pop() {
        if rel == ".dmc/PROJECT.md" && metadata(&root.join(".dmc"))?.is_none_or(|m| !m.is_dir()) {
            continue;
        }
        let Some(meta) = metadata(&root.join(&rel))? else {
            continue;
        };
        if meta.is_dir() && !FILES.contains(&rel.as_str()) {
            for entry in fs::read_dir(root.join(&rel))? {
                let name = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| DmcError::invalid_params("副本文件名必须为 UTF-8。"))?;
                let nested = format!("{rel}/{name}");
                if is_player_path(&nested) {
                    paths.push(nested);
                }
            }
            tree.directories.push(rel);
        } else if meta.is_file() && !DIRECTORIES.contains(&rel.as_str()) {
            tree.files.push((rel, meta.len()));
        }
    }
    Ok(tree)
}

fn metadata(path: &Path) -> DmcResult<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if clone_io::is_link(&meta) => Ok(None),
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 对扫描到的普通玩家文件计算指纹。
pub(super) fn fingerprints(
    root: &Path,
    include_instance: bool,
) -> DmcResult<BTreeMap<String, String>> {
    scan(root, include_instance)?
        .files
        .into_iter()
        .map(|(rel, _)| {
            let hash = clone_io::sha(root, &rel)?.ok_or_else(changed)?;
            Ok((rel, hash))
        })
        .collect()
}

/// 副本文件拷贝结果。
pub(super) struct CopyOutcome {
    /// 实际使用的文件拷贝策略。
    pub(super) strategy: CloneCopyStrategy,
    /// 生效的正式实例基线指纹。
    pub(super) fingerprints: BTreeMap<String, String>,
}

/// 预检剩余空间，构造私有副本并记录基线。
pub(super) fn copy_tree(
    source: &Path,
    dest: &Path,
    source_config: &[u8],
    clone_config: &[u8],
    quota: Option<u64>,
) -> DmcResult<CopyOutcome> {
    let Tree { directories, files } = scan(source, false)?;
    let required = files
        .iter()
        .fold(clone_config.len() as u64, |total, (_, size)| {
            total.saturating_add(*size)
        });
    let available = fs2::available_space(dest)?.min(quota.unwrap_or(u64::MAX));
    if required > available {
        return Err(DmcError::disk_full(format!(
            "创建副本需要 {required} 字节，可用 {available} 字节。"
        )));
    }
    for dir in directories {
        fs::create_dir_all(dest.join(dir))?;
    }
    let mut fingerprints =
        BTreeMap::from([(INSTANCE.into(), compute_toml_fingerprint(source_config))]);
    let (mut cow, mut independent) = (false, false);
    for (rel, size) in files {
        let (mut file, actual_size) = clone_io::open(source, &rel)?.ok_or_else(changed)?;
        if size != actual_size {
            return Err(changed());
        }
        let path = dest.join(&rel);
        fs::create_dir_all(path.parent().expect("白名单文件在副本内"))?;
        if try_reflink(&file, &path) {
            File::open(&path)?.sync_all()?;
            cow = true;
        } else {
            let mut to = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            if io::copy(&mut (&mut file).take(size.saturating_add(1)), &mut to)? != size {
                return Err(changed());
            }
            to.sync_all()?;
            independent = true;
        }
        if fs::metadata(&path)?.len() != size {
            return Err(changed());
        }
        fingerprints.insert(rel, sha256_file_sync(&path)?);
    }
    if clone_io::read_config(source)? != source_config {
        return Err(changed());
    }
    clone_io::replace_meta(dest, INSTANCE, clone_config)?;
    Ok(CopyOutcome {
        strategy: match (cow, independent) {
            (true, true) => CloneCopyStrategy::Mixed,
            (true, false) => CloneCopyStrategy::CopyOnWrite,
            _ => CloneCopyStrategy::IndependentCopy,
        },
        fingerprints,
    })
}

fn changed() -> DmcError {
    DmcError::instance_busy("正式实例文件在复制期间发生变化。")
}

#[cfg(target_os = "macos")]
fn try_reflink(source: &File, dest: &Path) -> bool {
    use std::ffi::{c_char, c_int, CString};
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};

    unsafe extern "C" {
        fn fclonefileat(src: c_int, dst_dir: c_int, name: *const c_char, flags: u32) -> c_int;
    }
    let (Some(parent), Some(name)) = (dest.parent(), dest.file_name()) else {
        return false;
    };
    let (Ok(dir), Ok(name)) = (File::open(parent), CString::new(name.as_bytes())) else {
        return false;
    };
    // 两个描述符均在调用期间有效，目标名称来自受控临时副本中的单个普通文件。
    unsafe { fclonefileat(source.as_raw_fd(), dir.as_raw_fd(), name.as_ptr(), 0) == 0 }
}

#[cfg(target_os = "linux")]
fn try_reflink(source: &File, dest: &Path) -> bool {
    use std::ffi::{c_int, c_ulong};
    use std::os::fd::AsRawFd;

    unsafe extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }
    // ioctl 的写方向编码因内核架构而异。
    const FICLONE: c_ulong = if cfg!(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "mips32r6",
        target_arch = "mips64r6",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "sparc",
        target_arch = "sparc64"
    )) {
        0x8004_9409
    } else {
        0x4004_9409
    };

    let Ok(file) = OpenOptions::new().write(true).create_new(true).open(dest) else {
        return false;
    };
    // FICLONE 的第三个参数为打开的源文件描述符，两端均为普通文件。
    let cloned = unsafe { ioctl(file.as_raw_fd(), FICLONE, source.as_raw_fd()) == 0 };
    drop(file);
    if !cloned {
        let _ = fs::remove_file(dest);
    }
    cloned
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn try_reflink(_source: &File, _dest: &Path) -> bool {
    false
}

/// 缺失版本清单时按 Minecraft 版本号推导默认 Java 主版本，避免向体检注入非法 `java@0`。
pub(super) fn default_java_major_for_mc(mc_version: &str) -> u32 {
    match parse_mc_version_tuple(mc_version) {
        Some((major, minor, _)) if major > 26 || (major == 26 && minor >= 1) => 25,
        Some((major, _, _)) if major >= 2 => 25,
        Some((1, minor, patch)) if minor > 20 || (minor == 20 && patch >= 5) => 21,
        Some((1, minor, _)) if minor >= 18 => 17,
        Some((1, 17, _)) => 16,
        _ => 8,
    }
}

/// 构造隔离副本的离线体检输入（缺失版本清单时自动推导默认 Java 主版本）。
pub(super) fn build_inspect_request(
    pool: &SharedPool,
    root: &Path,
    config: InstanceConfig,
) -> DmcResult<InspectInstanceRequest> {
    validate_version_segment(&config.game.mc_version)?;
    let java_major = match File::open(pool.version_json_path(&config.game.mc_version)) {
        Ok(file) => serde_json::from_reader::<_, VersionJson>(file)?.required_java_major(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            default_java_major_for_mc(&config.game.mc_version)
        }
        Err(err) => return Err(err.into()),
    };
    Ok(InspectInstanceRequest {
        mods_dir: crate::content::checked_path(root, "mods")?,
        mc_version: config.game.mc_version,
        java_major,
        loader: config.game.loader,
        loader_version: config.game.loader_version,
        budget: Default::default(),
    })
}
