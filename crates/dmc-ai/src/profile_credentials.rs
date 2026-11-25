//! 校验模型服务地址，并将加密凭据绑定到规范化的服务源。

use std::collections::{BTreeMap, BTreeSet};

use dmc_core::security::{CredentialVault, VaultOp};
use dmc_core::{AiProfileMeta, AppCore, DmcError, DmcResult, RedactedSecret};
use url::Url;

fn base_url(base: &str) -> DmcResult<Url> {
    let invalid = || {
        DmcError::invalid_params("模型基础网址必须为不含内嵌凭据、查询参数或片段的 HTTP(S) 地址")
    };
    let url = Url::parse(base.trim()).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

/// 归一化协议、主机与有效端口，忽略服务路径。
pub(crate) fn canonical_origin(base: &str) -> DmcResult<String> {
    let url = base_url(base)?;
    let host = url.host().expect("已校验 HTTP(S) 主机");
    let port = url.port_or_known_default().expect("HTTP(S) 默认端口");
    Ok(format!("{}://{host}:{port}", url.scheme()))
}

/// 生成 OpenAI 兼容接口地址。
pub(crate) fn completion_url(base: &str) -> DmcResult<Url> {
    let mut url = base_url(base)?;
    let path = url.path().trim_end_matches('/');
    let next = if path.ends_with("/chat/completions") {
        path.to_owned()
    } else {
        format!("{path}/chat/completions")
    };
    url.set_path(&next);
    Ok(url)
}

/// 返回与原始密钥一同保存的服务源元数据键。
pub(crate) fn origin_key(key: &str) -> String {
    format!("{key}:origin")
}

/// 原子保存原始密钥及其规范化服务源。
pub(crate) async fn save_key(
    vault: &CredentialVault,
    key: &str,
    origin: String,
    raw: &str,
) -> DmcResult<()> {
    vault
        .update_batch_async(vec![
            VaultOp::set_tagged(key, RedactedSecret::new(raw), "api_key"),
            VaultOp::set(origin_key(key), RedactedSecret::new(origin)),
        ])
        .await?;
    Ok(())
}

/// 批量核对展示用的来源绑定，只返回按档案原序排列的密钥可用状态。
pub(crate) fn key_presence(
    profiles: &[AiProfileMeta],
    lookup: impl FnOnce(BTreeSet<&str>) -> DmcResult<BTreeMap<String, RedactedSecret>>,
) -> Vec<bool> {
    let bindings: Vec<_> = profiles
        .iter()
        .map(|p| {
            if p.cred_key.trim().is_empty() {
                return None;
            }
            Some((
                p.cred_key.as_str(),
                origin_key(&p.cred_key),
                canonical_origin(&p.base_url).ok()?,
            ))
        })
        .collect();
    let keys: BTreeSet<_> = bindings
        .iter()
        .flatten()
        .flat_map(|(key, binding, _)| [*key, binding.as_str()])
        .collect();
    if keys.is_empty() {
        return vec![false; profiles.len()];
    }
    let entries = lookup(keys).unwrap_or_default();
    bindings
        .into_iter()
        .map(|binding| {
            binding.is_some_and(|(key, binding, origin)| {
                has_bound_key(&entries, key, &binding, &origin)
            })
        })
        .collect()
}

fn has_bound_key(
    entries: &BTreeMap<String, RedactedSecret>,
    key: &str,
    binding: &str,
    origin: &str,
) -> bool {
    entries
        .get(binding)
        .is_some_and(|saved| saved.expose_secret() == origin)
        && entries
            .get(key)
            .is_some_and(|saved| !saved.expose_secret().is_empty())
}

/// 读取与请求源匹配的凭据，拒绝服务源无法证明的旧密钥。
pub(crate) fn load_key(
    core: &AppCore,
    saved: &AiProfileMeta,
    requested_base: &str,
) -> DmcResult<Option<RedactedSecret>> {
    if saved.cred_key.trim().is_empty() {
        return Ok(None);
    }
    let origin = canonical_origin(requested_base)?;
    let binding = origin_key(&saved.cred_key);
    let mut entries = core.vault()?.get_many([&saved.cred_key, &binding])?;
    if has_bound_key(&entries, &saved.cred_key, &binding, &origin) {
        return Ok(entries.remove(&saved.cred_key));
    }
    Err(DmcError::invalid_params(
        "模型凭据缺失或服务源无法确认，请为当前服务重新填写 API Key。",
    ))
}

/// 选择请求指定或当前启用的主档案，并加载绑定的密钥。
pub(crate) async fn active_profile(
    core: &AppCore,
    id: Option<&str>,
) -> DmcResult<(AiProfileMeta, Option<RedactedSecret>)> {
    let config = core.config_snapshot().await;
    if !config.ai_enabled {
        return Err(DmcError::invalid_params("AI 工作台未启用"));
    }
    let profile = config
        .ai_profiles
        .into_iter()
        .find(|profile| {
            id.map_or(profile.is_active && profile.role == "primary", |id| {
                profile.id == id
            })
        })
        .ok_or_else(|| DmcError::not_found("未找到模型配置"))?;
    let key = load_key(core, &profile, &profile.base_url)?;
    Ok((profile, key))
}
