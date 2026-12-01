//! 离线崩溃规则的结构化字段提取与依赖上下文匹配辅助。

use std::collections::BTreeMap;

use regex::Regex;

use super::{
    architecture, is_macos_jna_abort, loader_id, matching_lines_for, pattern, CrashRuleId, Rule,
};
use CrashRuleId::*;

pub(super) fn dependency_matches<'a>(
    rule: &Rule,
    text: &'a str,
) -> (Vec<&'a str>, BTreeMap<String, String>) {
    if !rule.marker.is_match(text) {
        return (Vec::new(), BTreeMap::new());
    }
    let mut specific = Vec::new();
    let mut extracted = BTreeMap::new();
    let mut found_target = false;
    for line in text.lines() {
        let captures = pattern!(r#"(?i)\brequires\s+(?:(?P<version>[^\r\n]+?)\s+of\s+)?(?:mod\s+)?['"][^'"]+['"]\s*\((?P<mod_id>[\w.-]+)\)|\brequires\s+(?P<u_version>any\s+version|version\s+[^\r\n]+?)\s+of\s+(?:mod\s+)?['"]?(?P<u_id>[\w.-]+)['"]?|\bmod id:\s*['"]?(?P<forge_id>[\w.-]+)|\b(?:missing dependency:?|requires)\s+(?:mod\s+)?['"]?(?P<plain_id>[\w.-]+)['"]?(?:[\s:@]+(?:version\s+)?(?P<plain_version>(?:[~^<>=]+\s*)?\d[\w.*+-]*(?:\.[\w.*+-]+)*(?:\s+or\s+(?:above|later))?|\[\s*\d[^\]]*\]))?"#).captures(line);
        let Some(captures) = captures else { continue };
        let Some(target) = ["mod_id", "u_id", "forge_id", "plain_id"]
            .into_iter()
            .find_map(|key| captures.name(key).map(|m| m.as_str()))
            .filter(|id| {
                ![
                    "any", "at", "is", "listing", "missing", "mod", "of", "or", "version",
                ]
                .contains(&id.to_ascii_lowercase().as_str())
            })
        else {
            continue;
        };
        let target_is_loader = loader_id(&target.to_ascii_lowercase());
        found_target = true;
        if target_is_loader != (rule.id == LoaderOrMcTooOld) {
            continue;
        }
        extracted
            .entry("mod_id".to_owned())
            .or_insert_with(|| target.to_owned());
        if extracted.get("mod_id").is_some_and(|first| first == target) {
            let range = pattern!(r#"(?i)\bExpected range:\s*['"]([^'"]+)['"]"#).captures(line);
            if let Some(v) = ["version", "u_version", "plain_version"]
                .into_iter()
                .find_map(|k| captures.name(k).map(|m| m.as_str()))
                .or_else(|| range.as_ref().and_then(|m| m.get(1).map(|g| g.as_str())))
            {
                extracted
                    .entry("version_requirement".to_owned())
                    .or_insert_with(|| v.trim().to_owned());
            }
        }
        specific.push(line);
        if specific.len() == 4 {
            break;
        }
    }
    if rule.id == MissingDependency && (!specific.is_empty() || !found_target) {
        specific.extend(matching_lines_for(rule.id, text, rule.marker));
    }
    (specific, extracted)
}

pub(super) fn path_context<'a>(text: &'a str, marker: &Regex) -> &'a str {
    let at = marker.find(text).expect("matched rule").start();
    let start = text[..at]
        .rmatch_indices('\n')
        .nth(1)
        .map_or(0, |(pos, _)| pos + 1);
    let end = text[at..]
        .match_indices('\n')
        .nth(1)
        .map_or(text.len(), |(pos, _)| at + pos);
    &text[start..end]
}

pub(super) fn extract(id: CrashRuleId, text: &str) -> BTreeMap<String, String> {
    let re = match id {
        JavaVersionMismatch => pattern!(r"(?i)class file version\s+(?P<class_major>\d+)\.0\b"),
        DuplicateModId => pattern!(
            r#"(?im)Duplicate mod IDs?[:\s]+['"]?(?P<mod_id>[\w.-]+)|(?P<jar>[\w.+-]+\.jar)\b"#
        ),
        CorruptedJar => pattern!(r"(?i)(?P<jar>[\w.+-]+\.jar)\b"),
        MixinConflict => pattern!(
            r#"(?i)(?P<mixin_source>[\w.$+-]+\.mixins?\.json(?::[\w.$]+)?)|mixins?\s+(?P<mixin_class>[\w.$]+)\s+from mod\s+(?P<mixin_mod>[\w.-]+)|(?:->|\btarget(?: class)?[ :]+|\b(?:failed applying|during apply)[^\n]*?\bto\s+)\s*(?P<target_class>[\w.$/]+)"#
        ),
        MissingClassOrMethod => pattern!(
            r#"(?i)(?:ClassNotFoundException|NoClassDefFoundError|NoSuchMethodError|IncompatibleClassChangeError):\s*['"]?(?P<symbol>[^\r\n'"]+)"#
        ),
        TickingEntityOrBlock => pattern!(
            r"(?im)^[ \t]*(?:Entity Type|Block Type|Name|Block):\s*(?P<entity>[^\r\n]+)|(?:Block location:\s*(?:World:\s*)?|Entity's Exact location:\s*)\(?(?P<coordinates>-?\d+(?:\.\d+)?\s*,\s*-?\d+(?:\.\d+)?\s*,\s*-?\d+(?:\.\d+)?)"
        ),
        BrokenConfigSyntax => pattern!(
            r#"(?im)["'](?P<quoted_path>[^"'\r\n]+?\.(?:toml|json))["']|(?P<config_path>(?:<USER_HOME>|[A-Z]:)?(?:[^\s"'<>|:=,;()]+[/\\])*[^\s"'<>|:=,;()]+\.(?:toml|json))\b"#
        ),
        NativeJvmCrash => pattern!(
            r"(?im)Problematic frame:[^\r\n]*\r?\n(?:[# \t]*)[^\r\n]*?\[(?:[^\]\r\n]*[/\\])?(?P<native_library>[\w.+-]+\.(?:dll|dylib|so)(?:\.\d+)*)"
        ),
        MacOsThreadOrArchMismatch if is_macos_jna_abort(text) => {
            return BTreeMap::from([(
                "jna_compat".to_owned(),
                "macOS JNA <= 5.12.1 dispatch.c:74".to_owned(),
            )]);
        }
        MacOsThreadOrArchMismatch if architecture(text) => {
            return BTreeMap::from([("architecture".to_owned(), "wrong architecture".to_owned())]);
        }
        _ => return BTreeMap::new(),
    };
    let mut values = BTreeMap::new();
    for captures in re.captures_iter(text).take(12) {
        for key in re.capture_names().flatten() {
            if let Some(value) = captures.name(key) {
                let (key, value) = match key {
                    "quoted_path" => ("config_path", value.as_str().to_owned()),
                    "coordinates" => {
                        let parts: Vec<_> = value.as_str().split(',').map(str::trim).collect();
                        (key, format!("({})", parts.join(", ")))
                    }
                    _ => (key, value.as_str().trim().to_owned()),
                };
                let key = if key == "jar" && values.get("jar").is_some_and(|first| *first != value)
                {
                    "second_jar"
                } else {
                    key
                };
                values.entry(key.to_owned()).or_insert(value);
            }
        }
    }
    if let Some(java) = values
        .get("class_major")
        .and_then(|value| value.parse::<u32>().ok())
        .and_then(|major| major.checked_sub(44))
        .filter(|major| *major > 0)
    {
        values.insert("required_java_major".to_owned(), java.to_string());
    }
    values
}
