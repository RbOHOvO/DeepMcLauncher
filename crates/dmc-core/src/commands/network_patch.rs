//! Field-level config.update patch. An explicit null clears a nullable setting.

use schemars::JsonSchema;
use serde::Deserialize;

use super::schema_extra::present;
use crate::{NetworkSettings, ProxyKind};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NetworkConfigPatch {
    doh_enabled: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    doh_url: Option<Option<String>>,
    proxy_kind: Option<ProxyKind>,
    #[serde(default, deserialize_with = "present")]
    proxy_host: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    proxy_port: Option<Option<u16>>,
    #[serde(default, deserialize_with = "present")]
    proxy_cred_key: Option<Option<String>>,
    max_concurrency: Option<usize>,
    #[serde(default, deserialize_with = "present")]
    speed_limit_bytes_per_sec: Option<Option<u64>>,
    user_agent: Option<String>,
}

impl NetworkConfigPatch {
    pub(super) fn apply_to(&self, current: &NetworkSettings) -> NetworkSettings {
        NetworkSettings {
            doh_enabled: self.doh_enabled.unwrap_or(current.doh_enabled),
            doh_url: self
                .doh_url
                .clone()
                .unwrap_or_else(|| current.doh_url.clone()),
            proxy_kind: self.proxy_kind.unwrap_or(current.proxy_kind),
            proxy_host: self
                .proxy_host
                .clone()
                .unwrap_or_else(|| current.proxy_host.clone()),
            proxy_port: self.proxy_port.unwrap_or(current.proxy_port),
            proxy_cred_key: self
                .proxy_cred_key
                .clone()
                .unwrap_or_else(|| current.proxy_cred_key.clone()),
            max_concurrency: self.max_concurrency.unwrap_or(current.max_concurrency),
            speed_limit_bytes_per_sec: self
                .speed_limit_bytes_per_sec
                .unwrap_or(current.speed_limit_bytes_per_sec),
            user_agent: self
                .user_agent
                .clone()
                .unwrap_or_else(|| current.user_agent.clone()),
        }
    }
}
