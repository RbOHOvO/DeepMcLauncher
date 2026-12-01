//! `level.dat` NBT 解析、防炸弹限制与 `icon.png` 缩略图编码单元测试。

use std::io::Write;

use flate2::write::GzEncoder;
use flate2::Compression;

use super::*;
use crate::error::ErrorCode;
use crate::mc::saves::list_saves;

fn put_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_be_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn put_named(buf: &mut Vec<u8>, tag: u8, name: &str) {
    buf.push(tag);
    put_str(buf, name);
}

fn gzip_bytes(raw: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap()
}

fn build_sample_level_dat(use_worldgen_seed: bool, use_random_seed: bool) -> Vec<u8> {
    let mut raw = Vec::new();
    // Root TAG_Compound ""
    put_named(&mut raw, 10, "");
    // Extra sibling compound to verify skipping works cleanly
    put_named(&mut raw, 10, "Ignored");
    put_named(&mut raw, 7, "bytes");
    raw.extend_from_slice(&3i32.to_be_bytes());
    raw.extend_from_slice(&[1, 2, 3]);
    put_named(&mut raw, 11, "ints");
    raw.extend_from_slice(&2i32.to_be_bytes());
    raw.extend_from_slice(&10i32.to_be_bytes());
    raw.extend_from_slice(&20i32.to_be_bytes());
    put_named(&mut raw, 12, "longs");
    raw.extend_from_slice(&1i32.to_be_bytes());
    raw.extend_from_slice(&99i64.to_be_bytes());
    put_named(&mut raw, 9, "list");
    raw.push(8); // TAG_String
    raw.extend_from_slice(&2i32.to_be_bytes());
    put_str(&mut raw, "alpha");
    put_str(&mut raw, "beta");
    raw.push(0); // End Ignored

    // Data compound
    put_named(&mut raw, 10, "Data");
    put_named(&mut raw, 8, "LevelName");
    put_str(&mut raw, "机械动力生存");
    put_named(&mut raw, 3, "GameType");
    raw.extend_from_slice(&1i32.to_be_bytes());
    put_named(&mut raw, 1, "hardcore");
    raw.push(1);
    put_named(&mut raw, 1, "allowCommands");
    raw.push(1);
    if use_random_seed {
        put_named(&mut raw, 4, "RandomSeed");
        raw.extend_from_slice(&123456789i64.to_be_bytes());
    }
    if use_worldgen_seed {
        put_named(&mut raw, 10, "WorldGenSettings");
        put_named(&mut raw, 1, "bonus_chest");
        raw.push(0);
        put_named(&mut raw, 4, "seed");
        raw.extend_from_slice(&(-718923471289347123i64).to_be_bytes());
        raw.push(0); // End WorldGenSettings
    }
    put_named(&mut raw, 10, "Version");
    put_named(&mut raw, 3, "Id");
    raw.extend_from_slice(&3955i32.to_be_bytes());
    put_named(&mut raw, 8, "Name");
    put_str(&mut raw, "1.21.1");
    raw.push(0); // End Version
    raw.push(0); // End Data
    raw.push(0); // End Root
    gzip_bytes(&raw)
}

#[test]
fn parses_standard_level_dat_and_prefers_worldgen_seed_over_random_seed() {
    let gz = build_sample_level_dat(true, true);
    let meta = parse_level_dat_bytes(&gz).unwrap();
    assert_eq!(meta.level_name.as_deref(), Some("机械动力生存"));
    assert_eq!(meta.game_type, Some(1));
    assert!(meta.hardcore);
    assert!(meta.allow_commands);
    assert_eq!(meta.seed.as_deref(), Some("-718923471289347123"));
    assert_eq!(meta.version_name.as_deref(), Some("1.21.1"));

    let fallback_gz = build_sample_level_dat(false, true);
    let fallback = parse_level_dat_bytes(&fallback_gz).unwrap();
    assert_eq!(fallback.seed.as_deref(), Some("123456789"));
}

#[test]
fn rejects_gzip_decompression_bomb_and_excessive_nbt_depth_and_list_bomb() {
    // 1. > 4 MiB decompressed payload
    let bomb = gzip_bytes(&vec![0u8; MAX_LEVEL_DAT_DECOMPRESSED_BYTES + 1024]);
    assert_eq!(
        parse_level_dat_bytes(&bomb).unwrap_err().code,
        ErrorCode::InvalidParams
    );

    // 2. Depth > 32 nested compounds
    let mut deep = Vec::new();
    for _ in 0..=MAX_NBT_DEPTH + 2 {
        put_named(&mut deep, 10, "d");
    }
    deep.extend(std::iter::repeat_n(0, MAX_NBT_DEPTH + 3));
    assert_eq!(
        parse_level_dat_bytes(&gzip_bytes(&deep)).unwrap_err().code,
        ErrorCode::InvalidParams
    );

    // 3. TAG_List of TAG_End with huge count
    let mut list_bomb = Vec::new();
    put_named(&mut list_bomb, 10, "");
    put_named(&mut list_bomb, 9, "bad");
    list_bomb.push(0); // TAG_End element type
    list_bomb.extend_from_slice(&1_000_000i32.to_be_bytes());
    list_bomb.push(0);
    assert_eq!(
        parse_level_dat_bytes(&gzip_bytes(&list_bomb))
            .unwrap_err()
            .code,
        ErrorCode::InvalidParams
    );
}

#[test]
fn reads_valid_icon_png_and_populates_save_summary_in_scan() {
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = tmp.path().join("saves/MyWorld");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(
        save_dir.join("level.dat"),
        build_sample_level_dat(true, false),
    )
    .unwrap();
    let png_bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRfake";
    fs::write(save_dir.join("icon.png"), png_bytes).unwrap();

    // Also create a world with corrupt level.dat and invalid icon to verify graceful fallback.
    let broken_dir = tmp.path().join("saves/BrokenWorld");
    fs::create_dir_all(&broken_dir).unwrap();
    fs::write(broken_dir.join("level.dat"), b"not-gzip").unwrap();
    fs::write(broken_dir.join("icon.png"), b"not-a-png").unwrap();

    let saves = list_saves(tmp.path()).unwrap();
    assert_eq!(saves.len(), 2);

    let broken = saves.iter().find(|s| s.name == "BrokenWorld").unwrap();
    assert!(broken.has_level_dat);
    assert!(broken.level_name.is_none());
    assert!(broken.icon_data_url.is_none());

    let valid = saves.iter().find(|s| s.name == "MyWorld").unwrap();
    assert_eq!(valid.level_name.as_deref(), Some("机械动力生存"));
    assert_eq!(valid.game_type, Some(1));
    assert!(valid.hardcore);
    assert!(valid.allow_commands);
    assert_eq!(valid.seed.as_deref(), Some("-718923471289347123"));
    assert_eq!(valid.version_name.as_deref(), Some("1.21.1"));
    assert_eq!(
        valid.icon_data_url.as_deref(),
        Some(
            format!(
                "data:image/png;base64,{}",
                BASE64_STANDARD.encode(png_bytes)
            )
            .as_str()
        )
    );
}

#[test]
fn icon_reader_rejects_oversized_invalid_and_symlink_icons() {
    let tmp = tempfile::tempdir().unwrap();
    let bad_header = tmp.path().join("bad.png");
    fs::write(&bad_header, b"JPEGDATA").unwrap();
    assert_eq!(
        read_save_icon_png(&bad_header).unwrap_err().code,
        ErrorCode::InvalidParams
    );

    let oversized = tmp.path().join("big.png");
    let mut big = Vec::with_capacity(MAX_SAVE_ICON_BYTES + 16);
    big.extend_from_slice(PNG_MAGIC);
    big.resize(MAX_SAVE_ICON_BYTES + 1, 0);
    fs::write(&oversized, big).unwrap();
    assert_eq!(
        read_save_icon_png(&oversized).unwrap_err().code,
        ErrorCode::InvalidParams
    );

    #[cfg(unix)]
    {
        let real = tmp.path().join("real.png");
        fs::write(&real, PNG_MAGIC).unwrap();
        let link = tmp.path().join("link.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            read_save_icon_png(&link).unwrap_err().code,
            ErrorCode::SandboxViolation
        );
    }
}
