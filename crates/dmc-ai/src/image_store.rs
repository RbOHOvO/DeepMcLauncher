//! 会话绑定的多模态图片附件二进制存储、魔数校验、分叉复制与 Data URL 编码。

mod bound;
#[cfg(test)]
mod tests;

use std::path::Path;

use base64::Engine;
pub(crate) use bound::SessionDir;
use dmc_core::storage::FsPaths;
use dmc_core::{DmcError, DmcResult, ErrorCode};
use ulid::Ulid;

use crate::desktop_schema::AiImageInput;
use crate::diary::ImageAttachmentRef;

/// 单条玩家消息最多附带的图片张数。
pub const MAX_IMAGES_PER_MESSAGE: usize = 4;
/// 单张图片解码后的最大字节数（4 MiB）。
pub const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const SESSION_OWNER: &str = ".session-id";

/// 校验附件 ID 是否符合 `img_<ULID>` 格式。
pub(crate) fn is_valid_image_id(id: &str) -> bool {
    id.strip_prefix("img_")
        .is_some_and(|raw| Ulid::from_string(raw).is_ok_and(|ulid| ulid.to_string() == raw))
}

/// 将玩家附带的 Base64 图片解码、校验魔数并在会话专属产物目录中独占写入。
pub(crate) fn save_session_images(
    paths: &FsPaths,
    session_id: &str,
    inputs: &[AiImageInput],
) -> DmcResult<Vec<ImageAttachmentRef>> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if inputs.len() > MAX_IMAGES_PER_MESSAGE {
        return Err(DmcError::invalid_params(format!(
            "单条消息最多附带 {MAX_IMAGES_PER_MESSAGE} 张图片。"
        )));
    }
    let dir = SessionDir::open(&paths.data_root, session_id, true)?;
    let mut saved = Vec::with_capacity(inputs.len());
    for (idx, item) in inputs.iter().enumerate() {
        let (mime, ext) = normalize_mime(&item.mime_type)?;
        let raw_b64 = strip_data_url_prefix(item.data_base64.trim());
        if raw_b64.is_empty() {
            return Err(DmcError::invalid_params("图片数据不能为空。"));
        }
        if raw_b64.len() > MAX_IMAGE_BYTES * 2 {
            return Err(DmcError::invalid_params("单张图片超过 4 MiB 上限。"));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|_| DmcError::invalid_params("图片 Base64 编码无效。"))?;
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err(DmcError::invalid_params(
                "图片大小必须在 1 字节到 4 MiB 之间。",
            ));
        }
        verify_magic_bytes(mime, &bytes)?;
        let attachment_id = format!("img_{}", Ulid::new());
        if !dir.write_new(&format!("{attachment_id}.{ext}"), &bytes)? {
            return Err(DmcError::conflict("图片附件标识已存在。"));
        }
        let file_name = item
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sanitize_file_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("image-{}.{ext}", idx + 1));
        saved.push(ImageAttachmentRef {
            attachment_id,
            mime_type: mime.to_owned(),
            file_name,
            size_bytes: bytes.len() as u64,
            width: item.width,
            height: item.height,
        });
    }
    Ok(saved)
}

/// 按给定附件引用读取图片并编码为 OpenAI 兼容的 `data:<mime>;base64,...` 字符串。
pub(crate) fn read_session_image_data_url(
    paths: &FsPaths,
    session_id: &str,
    attachment_id: &str,
    mime_type: &str,
) -> DmcResult<String> {
    let (mime, ext) = normalize_mime(mime_type)?;
    if !is_valid_image_id(attachment_id) {
        return Err(DmcError::sandbox_violation("图片附件标识无效。"));
    }
    let dir = SessionDir::open(&paths.data_root, session_id, false)?;
    let bytes = read_image(&dir, &format!("{attachment_id}.{ext}"), mime)?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

/// 供界面按 `attachment_id` 回读会话图片，自动匹配扩展名并返回 `(mime_type, data_url)`。
pub(crate) fn read_session_image_any(
    paths: &FsPaths,
    session_id: &str,
    attachment_id: &str,
) -> DmcResult<(String, String)> {
    if !is_valid_image_id(attachment_id) {
        return Err(DmcError::sandbox_violation("图片附件标识无效。"));
    }
    let dir = SessionDir::open(&paths.data_root, session_id, false)?;
    for (mime, ext) in [
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
        ("image/gif", "gif"),
    ] {
        match read_image(&dir, &format!("{attachment_id}.{ext}"), mime) {
            Ok(bytes) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                return Ok((mime.to_owned(), format!("data:{mime};base64,{b64}")));
            }
            Err(err) if err.code == ErrorCode::NotFound => continue,
            Err(err) => return Err(err),
        }
    }
    Err(DmcError::not_found("图片附件不存在或已被清理。"))
}

/// 在分叉会话时安全复制前缀引用的图片附件至目标会话产物目录。
pub(crate) fn copy_session_images_for_fork(
    paths: &FsPaths,
    source_session: &str,
    dest_session: &str,
    refs: &[ImageAttachmentRef],
) -> DmcResult<()> {
    if refs.is_empty() {
        return Ok(());
    }
    let src_dir = SessionDir::open(&paths.data_root, source_session, false)?;
    let dst_dir = SessionDir::open(&paths.data_root, dest_session, true)?;
    for item in refs {
        if !is_valid_image_id(&item.attachment_id) {
            return Err(DmcError::invalid_params("分叉历史中的图片标识无效。"));
        }
        let (mime, ext) = normalize_mime(&item.mime_type)?;
        let file_name = format!("{}.{ext}", item.attachment_id);
        let bytes = read_image(&src_dir, &file_name, mime)?;
        if bytes.len() as u64 != item.size_bytes {
            return Err(DmcError::conflict("分叉图片大小已发生变化。"));
        }
        if !dst_dir.write_new(&file_name, &bytes)?
            && read_image(&dst_dir, &file_name, mime)? != bytes
        {
            return Err(DmcError::conflict("目标会话中的图片与来源不一致。"));
        }
    }
    Ok(())
}

fn read_image(dir: &SessionDir, name: &str, mime: &str) -> DmcResult<Vec<u8>> {
    let bytes = dir.read(name, MAX_IMAGE_BYTES)?;
    verify_magic_bytes(mime, &bytes)?;
    Ok(bytes)
}

fn normalize_mime(raw: &str) -> DmcResult<(&'static str, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => Ok(("image/png", "png")),
        "image/jpeg" | "image/jpg" => Ok(("image/jpeg", "jpg")),
        "image/webp" => Ok(("image/webp", "webp")),
        "image/gif" => Ok(("image/gif", "gif")),
        _ => Err(DmcError::invalid_params(
            "仅支持 PNG / JPEG / WebP / GIF 格式图片。",
        )),
    }
}

fn verify_magic_bytes(mime: &str, bytes: &[u8]) -> DmcResult<()> {
    let valid = match mime {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "image/jpeg" => bytes.len() >= 3 && bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(DmcError::invalid_params("图片文件头与声明的格式不匹配。"))
    }
}

fn strip_data_url_prefix(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("data:") {
        if let Some((_, payload)) = rest.split_once(";base64,") {
            return payload.trim();
        }
    }
    raw
}

fn sanitize_file_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(raw);
    base.chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .take(80)
        .collect()
}
