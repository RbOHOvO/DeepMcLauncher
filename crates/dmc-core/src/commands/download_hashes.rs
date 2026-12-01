//! 单遍计算下载文件的摘要，并校验来源声明的全部哈希。

use std::{fs::File, path::Path};

use sha2::{Digest, Sha512};

use crate::content::mods::hash_mod_stream;
use crate::storage::sha256_file_sync;
use crate::{DmcError, DmcResult};

use super::mod_download::ResolvedModDownload;

impl ResolvedModDownload {
    pub(super) fn verify(&self, path: &Path) -> DmcResult<String> {
        verify_spec_hashes(
            path,
            self.sha256.as_deref(),
            self.sha1.as_deref(),
            self.sha512.as_deref(),
            self.allow_missing_hash,
        )
    }
}

pub(super) fn verify_spec_hashes(
    path: &Path,
    exp_sha256: Option<&str>,
    exp_sha1: Option<&str>,
    exp_sha512: Option<&str>,
    allow_missing_hash: bool,
) -> DmcResult<String> {
    if allow_missing_hash && exp_sha256.is_none() && exp_sha1.is_none() && exp_sha512.is_none() {
        return sha256_file_sync(path);
    }
    verify_downloaded_hashes(path, exp_sha256, exp_sha1, exp_sha512)
}

pub(in crate::commands) fn verify_downloaded_hashes(
    path: &Path,
    exp_sha256: Option<&str>,
    exp_sha1: Option<&str>,
    exp_sha512: Option<&str>,
) -> DmcResult<String> {
    if exp_sha256.is_none() && exp_sha1.is_none() && exp_sha512.is_none() {
        return Err(DmcError::hash_mismatch(
            "缺少远端可信摘要（SHA-256/SHA-512/SHA-1），拒绝跳过完整性校验。",
        ));
    }
    let mut sha1 = exp_sha1.map(|_| sha1::Sha1::new());
    let mut sha512 = exp_sha512.map(|_| Sha512::new());
    let (actual_sha256, _) = hash_mod_stream(File::open(path)?, |chunk| {
        if let Some(hasher) = &mut sha1 {
            hasher.update(chunk);
        }
        if let Some(hasher) = &mut sha512 {
            hasher.update(chunk);
        }
    })?;
    if let Some(exp) = exp_sha256 {
        if !actual_sha256.eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-256 校验不匹配。"));
        }
    }
    if let Some((hasher, exp)) = sha1.zip(exp_sha1) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-1 校验不匹配。"));
        }
    }
    if let Some((hasher, exp)) = sha512.zip(exp_sha512) {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(exp) {
            return Err(DmcError::hash_mismatch("下载 Mod 的 SHA-512 校验不匹配。"));
        }
    }
    Ok(actual_sha256)
}
