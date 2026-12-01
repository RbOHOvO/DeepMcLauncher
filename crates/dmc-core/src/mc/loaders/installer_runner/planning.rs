//! Resolve client-side profile variables, mapping downloads and processor output declarations.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

use crate::error::DmcResult;
use crate::mc::manifest::{maven_coord_to_rel_path, VersionJson};
use crate::mc::pool::SharedPool;
use crate::storage::dir_handle::BoundDir;
use crate::types::{AssetKind, DownloadItem, HashSpec};

use super::profile::{
    applies_to_client, collect_output_args, is_download_mojmaps_step, resolve_arg_token,
    resolve_data_value, DataEntry, ProcessorSpec,
};
use super::ProcessorStep;

pub(super) fn client_data(
    entries: BTreeMap<String, DataEntry>,
    installer_path: &Path,
    mc_version: &str,
    pool: &SharedPool,
    archive: &mut ZipArchive<BufReader<File>>,
    data_root: &Path,
    temp_dir: &mut Option<BoundDir>,
) -> DmcResult<BTreeMap<String, String>> {
    let mut data_map: BTreeMap<String, String> = BTreeMap::from([
        ("SIDE".into(), "client".into()),
        (
            "MINECRAFT_JAR".into(),
            pool.client_jar_path(mc_version)?
                .to_string_lossy()
                .into_owned(),
        ),
        (
            "INSTALLER".into(),
            installer_path.to_string_lossy().into_owned(),
        ),
        (
            "ROOT".into(),
            pool.pool_root().to_string_lossy().into_owned(),
        ),
        (
            "LIBRARY_DIR".into(),
            pool.libraries_dir().to_string_lossy().into_owned(),
        ),
    ]);
    for (key, entry) in entries {
        data_map.insert(
            key,
            resolve_data_value(&entry.client, pool, archive, data_root, temp_dir)?,
        );
    }
    Ok(data_map)
}

/// A mapping resolved into the library pool can use the verified downloader and skip
/// DOWNLOAD_MOJMAPS, even when its target still needs to be downloaded.
pub(super) fn plan_mappings(
    version: &VersionJson,
    data_map: &BTreeMap<String, String>,
    pool: &SharedPool,
    verify_hashes: bool,
    known_sha1s: &mut BTreeMap<PathBuf, String>,
    download_items: &mut Vec<DownloadItem>,
) -> Option<PathBuf> {
    let mappings = version.downloads.as_ref()?.client_mappings.as_ref()?;
    let target = PathBuf::from(data_map.get("MOJMAPS")?);
    if !target.starts_with(pool.libraries_dir()) {
        return None;
    }
    known_sha1s
        .entry(target.clone())
        .or_insert_with(|| mappings.sha1.clone());
    if !pool.verify_file(
        &target,
        Some(mappings.size),
        Some(&mappings.sha1),
        verify_hashes,
    ) {
        download_items.push(DownloadItem {
            url: mappings.url.clone(),
            asset_kind: AssetKind::Library,
            dest_path: target.clone(),
            hash: Some(HashSpec::Sha1(mappings.sha1.clone())),
            expected_size: Some(mappings.size),
            allow_mirrors: true,
        });
    }
    Some(target)
}

pub(super) fn client_steps(
    processors: Vec<ProcessorSpec>,
    data_map: &BTreeMap<String, String>,
    pool: &SharedPool,
    mappings: Option<&Path>,
    known_sha1s: &mut BTreeMap<PathBuf, String>,
) -> DmcResult<(Vec<ProcessorStep>, BTreeSet<PathBuf>)> {
    let mut steps = Vec::new();
    let mut expected = BTreeSet::new();
    for spec in processors {
        if !applies_to_client(spec.sides.as_deref()) {
            continue;
        }
        if let Some(path) = mappings.filter(|_| is_download_mojmaps_step(&spec.args)) {
            expected.insert(path.to_owned());
            continue;
        }
        steps.push(resolve_processor(
            spec,
            data_map,
            pool,
            &mut expected,
            known_sha1s,
        )?);
    }
    Ok((steps, expected))
}

fn resolve_processor(
    spec: ProcessorSpec,
    data_map: &BTreeMap<String, String>,
    pool: &SharedPool,
    expected: &mut BTreeSet<PathBuf>,
    known_sha1s: &mut BTreeMap<PathBuf, String>,
) -> DmcResult<ProcessorStep> {
    let jar_path = pool.library_path(&maven_coord_to_rel_path(&spec.jar)?)?;
    let mut classpath = vec![jar_path.clone()];
    for cp_coord in &spec.classpath {
        let p = pool.library_path(&maven_coord_to_rel_path(cp_coord)?)?;
        if !classpath.contains(&p) {
            classpath.push(p);
        }
    }
    let resolved_args = spec
        .args
        .iter()
        .map(|arg| resolve_arg_token(arg, data_map, pool))
        .collect::<DmcResult<Vec<_>>>()?;
    let mut step_arg_outputs = BTreeSet::new();
    collect_output_args(&resolved_args, pool, &mut step_arg_outputs);
    expected.extend(step_arg_outputs.iter().cloned());

    let mut outputs = Vec::with_capacity(spec.outputs.len());
    for (raw_k, raw_v) in &spec.outputs {
        let out_path = PathBuf::from(resolve_arg_token(raw_k, data_map, pool)?);
        let sha1 = resolve_arg_token(raw_v, data_map, pool)?
            .trim_matches('\'')
            .to_owned();
        if out_path.starts_with(pool.libraries_dir()) {
            expected.insert(out_path.clone());
        }
        if !sha1.is_empty() {
            known_sha1s
                .entry(out_path.clone())
                .or_insert_with(|| sha1.clone());
        }
        outputs.push((out_path, sha1));
    }
    for arg_out in &step_arg_outputs {
        if let Some(sha1) = known_sha1s.get(arg_out) {
            if !outputs.iter().any(|(p, _)| p == arg_out) {
                outputs.push((arg_out.clone(), sha1.clone()));
            }
        }
    }
    Ok(ProcessorStep {
        label: spec.jar,
        jar_path,
        classpath,
        args: resolved_args,
        outputs,
        arg_outputs: step_arg_outputs.into_iter().collect(),
    })
}
