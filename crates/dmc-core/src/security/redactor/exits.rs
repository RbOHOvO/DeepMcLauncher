//! Mask URL credentials and redact JSON values and keys before serialization.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use super::{RedactionExit, Redactor};
use crate::error::DmcResult;

// 注意：不排除 `<` 与 `>`，保证阶段一词典已替换出的 `<REDACTED:...>` 位于 URL 用户名/密码内时仍能完整跨过并合并为 `<REDACTED:proxy_auth>`。
static AUTHORITY_IN_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://)([^/\s?#"\\]+)"#).expect("valid URL authority regex")
});

fn userinfo_len(authority: &str) -> Option<usize> {
    let pos = authority.rfind('@')?;
    (&authority[..pos] != "<REDACTED:proxy_auth>").then_some(pos)
}

/// 仅当 URL 的 authority 存在未遮蔽账密时构造替换结果。
pub(super) fn redact_urls_cow(text: &str) -> Cow<'_, str> {
    if !text.contains('@') || !text.contains("://") {
        return Cow::Borrowed(text);
    }
    let spans = AUTHORITY_IN_TEXT.find_iter(text).filter_map(|m| {
        let (_, authority) = m.as_str().split_once("://")?;
        let start = m.end() - authority.len();
        Some((
            start..start + userinfo_len(authority)?,
            "<REDACTED:proxy_auth>",
        ))
    });
    super::rules::replace_ranges(text, spans)
}

/// 扫描任意文本中的所有 `<scheme>://<authority>` URL，按最后一个 `@` 遮蔽账密。
pub fn redact_urls_in_text(text: &str) -> String {
    redact_urls_cow(text).into_owned()
}

/// 对单条独立 URL 字符串按 authority 最后一个 `@` 遮蔽内嵌账密（幂等）。
pub fn redact_single_url(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let Some(len) = userinfo_len(authority) else {
        return url.to_owned();
    };
    let start = url.len() - rest.len();
    format!(
        "{}<REDACTED:proxy_auth>{}",
        &url[..start],
        &url[start + len..]
    )
}

#[derive(Clone, Copy)]
enum JsonKeys {
    Unstructured,
    Protocol,
    DynamicMap,
    MapOfMaps,
}

impl JsonKeys {
    fn child(self, key: &str) -> Self {
        match self {
            Self::Unstructured => Self::Unstructured,
            Self::DynamicMap => Self::Protocol,
            Self::MapOfMaps => Self::DynamicMap,
            Self::Protocol => match key {
                "alternative_ranges" => Self::MapOfMaps,
                "before_fingerprints"
                | "after_fingerprints"
                | "target_fingerprints"
                | "baseline_fingerprints"
                | "provided_versions"
                | "unless_ranges"
                | "hashes"
                | "resolved"
                | "classifiers"
                | "objects" => Self::DynamicMap,
                _ => Self::Protocol,
            },
        }
    }
}

impl Redactor {
    /// 在 JSON 序列化之前递归清洗 `serde_json::Value` 树中的全部字符串值与键，
    /// 防止含双引号或反斜杠的秘密在转义成 `\"` / `\\` 后绕过词典精确匹配。
    pub fn redact_json_value(&self, value: &mut Value) {
        self.redact_json_value_for_exit(RedactionExit::SessionJsonl, value);
    }

    /// 按指定对外出口递归清洗 `serde_json::Value` 树中的全部字符串值与对象键；
    /// 当多个不同键脱敏后发生碰撞时，按确定性序号追加 `#2`、`#3` 后缀，既不覆盖丢字段也不泄露原文。
    pub fn redact_json_value_for_exit(&self, exit: RedactionExit, value: &mut Value) {
        self.redact_tree(exit, value, JsonKeys::Unstructured);
    }

    /// Preserve protocol field names. Maps keyed by untrusted file paths and mod IDs still redact keys.
    pub(crate) fn redact_command_result(&self, value: &mut Value) {
        self.redact_tree(RedactionExit::ToolResult, value, JsonKeys::Protocol);
    }

    fn redact_tree(&self, exit: RedactionExit, value: &mut Value, keys: JsonKeys) {
        match value {
            Value::String(text) => {
                if let Cow::Owned(masked) = self.redact_for_exit_cow(exit, text) {
                    *text = masked;
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.redact_tree(exit, item, keys);
                }
            }
            Value::Object(map) => {
                for (key, entry) in map.iter_mut() {
                    self.redact_tree(exit, entry, keys.child(key));
                }
                if !matches!(keys, JsonKeys::Protocol) {
                    self.redact_object_keys(exit, map);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn redact_object_keys(&self, exit: RedactionExit, map: &mut Map<String, Value>) {
        if !map.keys().any(|key| {
            matches!(
                self.redact_for_exit_cow(exit, key),
                Cow::Owned(ref masked) if masked != key
            )
        }) {
            return;
        }
        // Reserve original keys first so a redacted key can never overwrite an existing field.
        let old = std::mem::take(map);
        let mut rebuilt = Map::with_capacity(old.len());
        let mut redacted_entries = Vec::new();
        for (k, v) in old {
            match self.redact_for_exit_cow(exit, &k) {
                Cow::Borrowed(_) => {
                    rebuilt.insert(k, v);
                }
                Cow::Owned(masked) if masked == k => {
                    rebuilt.insert(k, v);
                }
                Cow::Owned(masked) => {
                    redacted_entries.push((masked, v));
                }
            }
        }
        let mut next_suffix = std::collections::BTreeMap::<String, usize>::new();
        for (masked, v) in redacted_entries {
            let key = if !rebuilt.contains_key(&masked) {
                next_suffix.entry(masked.clone()).or_insert(2);
                masked
            } else {
                let idx = next_suffix.entry(masked.clone()).or_insert(2);
                loop {
                    let candidate = format!("{masked}#{}", *idx);
                    *idx += 1;
                    if !rebuilt.contains_key(&candidate) {
                        break candidate;
                    }
                }
            };
            rebuilt.insert(key, v);
        }
        *map = rebuilt;
    }

    /// 先通过 `redact_json_value` 递归清洗字符串值与键，再序列化为紧凑 JSON 字符串。
    pub fn to_redacted_json_string<T: serde::Serialize>(&self, value: &T) -> DmcResult<String> {
        let mut tree = serde_json::to_value(value)?;
        self.redact_json_value(&mut tree);
        Ok(serde_json::to_string(&tree)?)
    }
}
