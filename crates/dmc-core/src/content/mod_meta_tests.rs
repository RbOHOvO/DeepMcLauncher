//! `mod_meta` 离线 JAR 图标提取、路径回退、超 128 KiB 大图与套娃包装模组的单元测试。

use std::fs::File;
use std::io::{Cursor, Write};

use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::extract_mod_display_meta;

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE,
    0x42, 0x60, 0x82,
];

fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        for (name, data) in entries {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn open_temp_jar(entries: &[(&str, &[u8])]) -> (tempfile::TempDir, File) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.jar");
    std::fs::write(&path, build_zip_bytes(entries)).unwrap();
    (dir, File::open(&path).unwrap())
}

#[test]
fn accepts_icons_larger_than_128kib_up_to_1mib() {
    let mut big_png = TINY_PNG.to_vec();
    big_png.resize(240 * 1024, 0);
    let toml = br#"
[[mods]]
modId = "bigicon"
displayName = "Big Icon Mod"
logoFile = "icon.png"
"#;
    let (_dir, file) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", toml),
        ("icon.png", &big_png),
    ]);
    let meta = extract_mod_display_meta(file);
    assert_eq!(meta.mod_id.as_deref(), Some("bigicon"));
    assert!(meta
        .icon_data_url
        .as_deref()
        .is_some_and(|u| u.starts_with("data:image/png;base64,")));
}

#[test]
fn resolves_meta_inf_logo_and_assets_mod_id_fallback() {
    let toml_meta = br#"
[[mods]]
modId = "vanillabackport"
displayName = "VanillaBackport"
logoFile = "icon.png"
"#;
    let (_d1, f1) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", toml_meta),
        ("META-INF/icon.png", TINY_PNG),
    ]);
    assert!(extract_mod_display_meta(f1).icon_data_url.is_some());

    let toml_no_logo = br#"
[[mods]]
modId = "lithium"
displayName = "Lithium"
"#;
    let (_d2, f2) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", toml_no_logo),
        ("assets/lithium/lithium-icon.png", TINY_PNG),
    ]);
    assert!(extract_mod_display_meta(f2).icon_data_url.is_some());

    let toml_root_logo = br#"
[[mods]]
modId = "oceansdelight"
displayName = "Ocean's Delight"
"#;
    let (_d3, f3) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", toml_root_logo),
        ("oceans_delight_logo.png", TINY_PNG),
    ]);
    assert!(extract_mod_display_meta(f3).icon_data_url.is_some());
}

#[test]
fn ignores_gui_sprites_and_embedded_resourcepack_icons() {
    let toml = br#"
[[mods]]
modId = "ftblibrary"
displayName = "FTB Library"
"#;
    let (_dir, file) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", toml),
        ("assets/ftblibrary/textures/icons/accept.png", TINY_PNG),
        ("resourcepacks/old_fridge/pack.png", TINY_PNG),
        ("assets/ftblibrary/textures/item/doll_icon.png", TINY_PNG),
    ]);
    assert_eq!(extract_mod_display_meta(file).icon_data_url, None);
}

#[test]
fn extracts_wrapper_mod_metadata_and_icon_from_jarjar() {
    let inner_toml = br#"
[[mods]]
modId = "connector"
displayName = "Sinytra Connector"
version = "2.0.0"
logoFile = "logo.png"
"#;
    let inner_jar = build_zip_bytes(&[
        ("META-INF/neoforge.mods.toml", inner_toml),
        ("logo.png", TINY_PNG),
    ]);
    let (_dir, file) = open_temp_jar(&[
        ("META-INF/jarjar/runtime-1.0.0.jar", &build_zip_bytes(&[])),
        (
            "META-INF/jarjar/org.sinytra.connector-2.0.0-mod.jar",
            &inner_jar,
        ),
    ]);
    let meta = extract_mod_display_meta(file);
    assert_eq!(meta.mod_id.as_deref(), Some("connector"));
    assert_eq!(meta.display_name.as_deref(), Some("Sinytra Connector"));
    assert!(meta.icon_data_url.is_some());
}

#[test]
fn outer_mod_does_not_steal_nested_library_icon() {
    let outer_toml = br#"
[[mods]]
modId = "my_mod"
displayName = "My Mod"
"#;
    let inner_toml = br#"
[[mods]]
modId = "flywheel"
displayName = "Flywheel"
logoFile = "logo.png"
"#;
    let inner_jar = build_zip_bytes(&[
        ("META-INF/neoforge.mods.toml", inner_toml),
        ("logo.png", TINY_PNG),
    ]);
    let (_dir, file) = open_temp_jar(&[
        ("META-INF/neoforge.mods.toml", outer_toml),
        ("META-INF/jarjar/flywheel-1.0.jar", &inner_jar),
    ]);
    let meta = extract_mod_display_meta(file);
    assert_eq!(meta.mod_id.as_deref(), Some("my_mod"));
    assert_eq!(meta.icon_data_url, None);
}

#[test]
fn mixed_case_declared_icon_precedes_a_fallback_icon() {
    let metadata = br#"{"id":"example","icon":"art/Picker.PNG"}"#;
    let (_dir, file) = open_temp_jar(&[
        ("fabric.mod.json", metadata),
        ("art/picker.png", b"GIF89a"),
        ("icon.png", TINY_PNG),
    ]);
    let icon = extract_mod_display_meta(file).icon_data_url.unwrap();
    assert!(icon.starts_with("data:image/gif;base64,"));
}
