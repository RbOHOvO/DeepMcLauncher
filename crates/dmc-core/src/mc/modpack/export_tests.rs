//! 整合包导出（`.mrpack` 与 MCBBS/PCL `.zip`）往返解析与隐私过滤单测。

use std::fs;

use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::{
    export_instance_modpack, export_instance_modpack_with_call_id, inspect_modpack_archive,
    ModpackExportFormat, ModpackExportOptions, ModpackFormat,
};
use crate::events::{EventBus, TOPIC_TASK_PROGRESS_BATCH};
use crate::types::{GameSpec, InstanceConfig, LoaderKind};

fn sample_instance() -> InstanceConfig {
    InstanceConfig::new(
        "inst-exp",
        "工业纪元",
        "2026-11-28T00:00:00Z",
        GameSpec {
            mc_version: "1.21.4".to_owned(),
            loader: LoaderKind::Fabric,
            loader_version: "0.16.10".to_owned(),
        },
    )
}

#[test]
fn export_mrpack_and_zip_roundtrip_and_skip_private_files() {
    let tmp = TempDir::new().unwrap();
    let inst_root = tmp.path().join("inst");
    fs::create_dir_all(inst_root.join("mods")).unwrap();
    fs::create_dir_all(inst_root.join("config")).unwrap();
    fs::create_dir_all(inst_root.join("saves/MyWorld")).unwrap();
    fs::create_dir_all(inst_root.join(".dmc/sessions")).unwrap();
    fs::write(inst_root.join("mods/sodium.jar"), b"fake-jar").unwrap();
    fs::write(inst_root.join("config/sodium.json"), b"{}").unwrap();
    fs::write(inst_root.join("options.txt"), b"fov:0.5").unwrap();
    fs::write(inst_root.join("saves/MyWorld/level.dat"), b"world").unwrap();
    fs::write(inst_root.join(".dmc/sessions/secret.jsonl"), b"private").unwrap();

    let inst = sample_instance();
    let out_mrpack = tmp.path().join("pack.mrpack");
    let report = export_instance_modpack(
        &inst,
        &inst_root,
        &out_mrpack,
        &ModpackExportOptions {
            format: ModpackExportFormat::Mrpack,
            name: "工业纪元".to_owned(),
            version: "1.0.0".to_owned(),
            summary: "测试导出".to_owned(),
            author: "Tester".to_owned(),
            include_resourcepacks: true,
            include_shaderpacks: true,
            include_options: true,
            include_saves: false,
        },
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(report.file_count, 3); // mods/sodium.jar, config/sodium.json, options.txt

    let preview = inspect_modpack_archive(&out_mrpack).unwrap();
    assert_eq!(preview.format, ModpackFormat::Modrinth);
    assert_eq!(preview.mc_version, "1.21.4");
    assert_eq!(preview.loader, LoaderKind::Fabric);
    assert_eq!(preview.loader_version, "0.16.10");
    assert_eq!(preview.override_file_count, 3);

    // 导出 MCBBS/PCL .zip 并验证可被同一解析器往返识别
    let out_zip = tmp.path().join("pack.zip");
    let zip_report = export_instance_modpack(
        &inst,
        &inst_root,
        &out_zip,
        &ModpackExportOptions {
            format: ModpackExportFormat::Zip,
            name: "工业纪元".to_owned(),
            version: "1.0.0".to_owned(),
            summary: "PCL 兼容包".to_owned(),
            author: "Tester".to_owned(),
            include_resourcepacks: false,
            include_shaderpacks: false,
            include_options: false,
            include_saves: true,
        },
        None,
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(zip_report.file_count, 3); // mods/sodium.jar, config/sodium.json, saves/MyWorld/level.dat
    let zip_preview = inspect_modpack_archive(&out_zip).unwrap();
    assert_eq!(zip_preview.format, ModpackFormat::Mcbbs);
    assert_eq!(zip_preview.loader, LoaderKind::Fabric);

    // 验证 call_id 透传到 task.progress_batch 帧
    let bus = EventBus::default();
    let mut rx = bus.subscribe();
    let out_call = tmp.path().join("pack_call.mrpack");
    export_instance_modpack_with_call_id(
        &inst,
        &inst_root,
        &out_call,
        &ModpackExportOptions {
            format: ModpackExportFormat::Mrpack,
            name: "工业纪元".to_owned(),
            version: "1.0.0".to_owned(),
            summary: String::new(),
            author: String::new(),
            include_resourcepacks: false,
            include_shaderpacks: false,
            include_options: false,
            include_saves: false,
        },
        Some("call_export_99"),
        Some(&bus),
        &CancellationToken::new(),
    )
    .unwrap();
    let frame = rx.try_recv().unwrap();
    assert_eq!(frame.topic, TOPIC_TASK_PROGRESS_BATCH);
    assert_eq!(frame.payload["tasks"][0]["call_id"], "call_export_99");
}
