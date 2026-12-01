//! 解析 Minecraft Java 版存档 `level.dat`（Gzip + Big-Endian NBT）与缩略图 `icon.png`。
//!
//! 严格限制解压上限（4 MiB）、NBT 最大嵌套深度（32 层）与缩略图体积（256 KiB），
//! 拒绝软链与畸形炸弹输入，并在文件缺失或损坏时安全回退而不中断存档列表扫描。

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use flate2::read::GzDecoder;

use crate::error::{DmcError, DmcResult};
use crate::storage::paths::is_symlink_or_reparse;

/// 解压后 `level.dat` 的最大字节上限（4 MiB），防止 Gzip 解压炸弹。
pub(crate) const MAX_LEVEL_DAT_DECOMPRESSED_BYTES: usize = 4 * 1024 * 1024;
/// NBT 复合/列表标签最大嵌套深度，防止栈溢出或畸形炸弹。
pub(crate) const MAX_NBT_DEPTH: usize = 32;
/// 单个 NBT 列表允许的最大元素数，拦截 TAG_End 空负载超大计数炸弹。
const MAX_NBT_LIST_LEN: usize = 256 * 1024;
/// 存档缩略图 `icon.png` 最大字节上限（256 KiB）。
pub(crate) const MAX_SAVE_ICON_BYTES: usize = 256 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// 从存档 `level.dat` 的 `Data` 复合标签提取的核心世界元数据。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SaveWorldMetadata {
    pub(crate) level_name: Option<String>,
    pub(crate) game_type: Option<u8>,
    pub(crate) hardcore: bool,
    pub(crate) allow_commands: bool,
    pub(crate) seed: Option<String>,
    pub(crate) version_name: Option<String>,
}

/// 尽最大努力读取存档目录的 `level.dat` 元数据；缺失或损坏时返回默认值。
pub(crate) fn read_save_metadata_best_effort(save_dir: &Path) -> SaveWorldMetadata {
    read_level_dat(&save_dir.join("level.dat")).unwrap_or_default()
}

/// 尽最大努力读取存档目录的 `icon.png` 并编码为 PNG Data URL；无效、超限或软链时返回 `None`。
pub(crate) fn read_save_icon_best_effort(save_dir: &Path) -> Option<String> {
    read_save_icon_png(&save_dir.join("icon.png"))
        .ok()
        .flatten()
}

/// 校验并读取指定路径的 `level.dat` 文件（拒绝软链并强制 4 MiB 解压上限与 32 层深度上限）。
pub(crate) fn read_level_dat(path: &Path) -> DmcResult<SaveWorldMetadata> {
    let meta = fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(DmcError::sandbox_violation("level.dat 必须是普通文件。"));
    }
    let file = File::open(path)?;
    parse_level_dat_reader(file)
}

/// 从 Gzip 压缩的 `level.dat` 字节流解析世界元数据。
#[cfg(test)]
pub(crate) fn parse_level_dat_bytes(gzipped: &[u8]) -> DmcResult<SaveWorldMetadata> {
    parse_level_dat_reader(gzipped)
}

fn parse_level_dat_reader<R: Read>(reader: R) -> DmcResult<SaveWorldMetadata> {
    let mut decoder = GzDecoder::new(reader);
    let mut raw = Vec::new();
    let cap = (MAX_LEVEL_DAT_DECOMPRESSED_BYTES as u64) + 1;
    decoder
        .by_ref()
        .take(cap)
        .read_to_end(&mut raw)
        .map_err(|_| DmcError::invalid_params("无法解压 level.dat Gzip 数据。"))?;
    if raw.len() > MAX_LEVEL_DAT_DECOMPRESSED_BYTES {
        return Err(DmcError::invalid_params(
            "level.dat 解压体积超过 4 MiB 安全上限。",
        ));
    }
    parse_nbt_root(&raw)
}

/// 校验并读取非软链 `icon.png`（最大 256 KiB，校验 PNG 魔数）并编码为 `data:image/png;base64,...`。
pub(crate) fn read_save_icon_png(path: &Path) -> DmcResult<Option<String>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(DmcError::sandbox_violation("icon.png 必须是普通文件。"));
    }
    if meta.len() > MAX_SAVE_ICON_BYTES as u64 {
        return Err(DmcError::invalid_params("icon.png 体积超过 256 KiB 上限。"));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((MAX_SAVE_ICON_BYTES as u64) + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_SAVE_ICON_BYTES {
        return Err(DmcError::invalid_params("icon.png 体积超过 256 KiB 上限。"));
    }
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(DmcError::invalid_params("icon.png 缺少合法的 PNG 文件头。"));
    }
    Ok(Some(format!(
        "data:image/png;base64,{}",
        BASE64_STANDARD.encode(&bytes)
    )))
}

struct NbtReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> NbtReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> DmcResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&end| end <= self.buf.len())
            .ok_or_else(|| DmcError::invalid_params("NBT 数据意外截断。"))?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn take_array<const N: usize>(&mut self) -> DmcResult<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| DmcError::invalid_params("NBT 数据意外截断。"))
    }

    fn read_u8(&mut self) -> DmcResult<u8> {
        Ok(self.take_array::<1>()?[0])
    }

    fn read_u16(&mut self) -> DmcResult<u16> {
        Ok(u16::from_be_bytes(self.take_array()?))
    }

    fn read_i32(&mut self) -> DmcResult<i32> {
        Ok(i32::from_be_bytes(self.take_array()?))
    }

    fn read_i64(&mut self) -> DmcResult<i64> {
        Ok(i64::from_be_bytes(self.take_array()?))
    }

    fn read_str_cow(&mut self) -> DmcResult<Cow<'a, str>> {
        let len = usize::from(self.read_u16()?);
        let bytes = self.take(len)?;
        Ok(String::from_utf8_lossy(bytes))
    }

    fn read_string(&mut self) -> DmcResult<String> {
        Ok(self.read_str_cow()?.into_owned())
    }

    fn skip_payload(&mut self, tag: u8, depth: usize) -> DmcResult<()> {
        match tag {
            0 => Ok(()),
            1 => self.take(1).map(|_| ()),
            2 => self.take(2).map(|_| ()),
            3 | 5 => self.take(4).map(|_| ()),
            4 | 6 => self.take(8).map(|_| ()),
            7 => {
                let len = self.read_non_negative_len()?;
                self.take(len).map(|_| ())
            }
            8 => {
                let len = usize::from(self.read_u16()?);
                self.take(len).map(|_| ())
            }
            9 => {
                let next_depth = check_depth(depth)?;
                let elem_tag = self.read_u8()?;
                let count = self.read_non_negative_len()?;
                if count > MAX_NBT_LIST_LEN || (elem_tag == 0 && count > 0) {
                    return Err(DmcError::invalid_params("NBT 列表元素数异常或非法。"));
                }
                let fixed_stride = match elem_tag {
                    1 => Some(1usize),
                    2 => Some(2),
                    3 | 5 => Some(4),
                    4 | 6 => Some(8),
                    _ => None,
                };
                if let Some(stride) = fixed_stride {
                    let bytes = count
                        .checked_mul(stride)
                        .ok_or_else(|| DmcError::invalid_params("NBT 列表字节数溢出。"))?;
                    return self.take(bytes).map(|_| ());
                }
                for _ in 0..count {
                    self.skip_payload(elem_tag, next_depth)?;
                }
                Ok(())
            }
            10 => {
                let next_depth = check_depth(depth)?;
                loop {
                    let child_tag = self.read_u8()?;
                    if child_tag == 0 {
                        return Ok(());
                    }
                    let name_len = usize::from(self.read_u16()?);
                    self.take(name_len)?;
                    self.skip_payload(child_tag, next_depth)?;
                }
            }
            11 => {
                let len = self.read_non_negative_len()?;
                let bytes = len
                    .checked_mul(4)
                    .ok_or_else(|| DmcError::invalid_params("NBT IntArray 长度溢出。"))?;
                self.take(bytes).map(|_| ())
            }
            12 => {
                let len = self.read_non_negative_len()?;
                let bytes = len
                    .checked_mul(8)
                    .ok_or_else(|| DmcError::invalid_params("NBT LongArray 长度溢出。"))?;
                self.take(bytes).map(|_| ())
            }
            _ => Err(DmcError::invalid_params(format!(
                "未知 NBT 标签类型 {tag}。"
            ))),
        }
    }

    fn read_non_negative_len(&mut self) -> DmcResult<usize> {
        let len = self.read_i32()?;
        usize::try_from(len).map_err(|_| DmcError::invalid_params("NBT 长度为负数。"))
    }
}

fn check_depth(depth: usize) -> DmcResult<usize> {
    let next = depth + 1;
    if next > MAX_NBT_DEPTH {
        return Err(DmcError::invalid_params("NBT 嵌套深度超过 32 层安全上限。"));
    }
    Ok(next)
}

fn parse_nbt_root(raw: &[u8]) -> DmcResult<SaveWorldMetadata> {
    let mut reader = NbtReader::new(raw);
    let root_tag = reader.read_u8()?;
    if root_tag != 10 {
        return Err(DmcError::invalid_params(
            "level.dat 根标签必须是 TAG_Compound。",
        ));
    }
    let _root_name = reader.read_str_cow()?;
    let depth = check_depth(0)?;
    let mut meta = SaveWorldMetadata::default();
    loop {
        let tag = reader.read_u8()?;
        if tag == 0 {
            break;
        }
        let name = reader.read_str_cow()?;
        if tag == 10 && name.as_ref() == "Data" {
            parse_data_compound(&mut reader, depth, &mut meta)?;
        } else {
            reader.skip_payload(tag, depth)?;
        }
    }
    Ok(meta)
}

fn parse_data_compound(
    reader: &mut NbtReader<'_>,
    depth: usize,
    meta: &mut SaveWorldMetadata,
) -> DmcResult<()> {
    let next_depth = check_depth(depth)?;
    let mut worldgen_seed: Option<i64> = None;
    let mut random_seed: Option<i64> = None;
    loop {
        let tag = reader.read_u8()?;
        if tag == 0 {
            break;
        }
        let name = reader.read_str_cow()?;
        match (tag, name.as_ref()) {
            (8, "LevelName") => {
                let s = reader.read_string()?;
                if !s.is_empty() {
                    meta.level_name = Some(s);
                }
            }
            (3, "GameType") => {
                meta.game_type = u8::try_from(reader.read_i32()?).ok();
            }
            (1, "hardcore") => {
                meta.hardcore = reader.read_u8()? != 0;
            }
            (1, "allowCommands") => {
                meta.allow_commands = reader.read_u8()? != 0;
            }
            (4, "RandomSeed") => {
                random_seed = Some(reader.read_i64()?);
            }
            (10, "WorldGenSettings") => {
                parse_worldgen_settings(reader, next_depth, &mut worldgen_seed)?;
            }
            (10, "Version") => {
                parse_version_compound(reader, next_depth, &mut meta.version_name)?;
            }
            _ => reader.skip_payload(tag, next_depth)?,
        }
    }
    meta.seed = worldgen_seed.or(random_seed).map(|seed| seed.to_string());
    Ok(())
}

fn parse_worldgen_settings(
    reader: &mut NbtReader<'_>,
    depth: usize,
    seed_out: &mut Option<i64>,
) -> DmcResult<()> {
    let next_depth = check_depth(depth)?;
    loop {
        let tag = reader.read_u8()?;
        if tag == 0 {
            return Ok(());
        }
        let name = reader.read_str_cow()?;
        if tag == 4 && name.as_ref() == "seed" {
            *seed_out = Some(reader.read_i64()?);
        } else {
            reader.skip_payload(tag, next_depth)?;
        }
    }
}

fn parse_version_compound(
    reader: &mut NbtReader<'_>,
    depth: usize,
    version_name: &mut Option<String>,
) -> DmcResult<()> {
    let next_depth = check_depth(depth)?;
    loop {
        let tag = reader.read_u8()?;
        if tag == 0 {
            return Ok(());
        }
        let name = reader.read_str_cow()?;
        if tag == 8 && name.as_ref() == "Name" {
            let s = reader.read_string()?;
            if !s.is_empty() {
                *version_name = Some(s);
            }
        } else {
            reader.skip_payload(tag, next_depth)?;
        }
    }
}

#[cfg(test)]
#[path = "saves_nbt_tests.rs"]
mod tests;
