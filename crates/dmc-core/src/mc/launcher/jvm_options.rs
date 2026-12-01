//! Compose effective JVM options in launcher order for both launch and offline diagnostics.

use std::collections::BTreeMap;

use crate::java::HostPlatform;
use crate::mc::RuleContext;
use crate::types::{LoaderProfilePatch, MemoryMode, RuntimeSpec};

use super::command::compute_auto_memory_mb;

pub(crate) fn compose_jvm_options(
    runtime: &RuntimeSpec,
    global_memory_mb: Option<u32>,
    host_mib: Option<u64>,
    manifest_args: &[String],
    patch: Option<&LoaderProfilePatch>,
    auth_args: &[String],
    vars: &BTreeMap<&str, &str>,
) -> Vec<String> {
    let configured = match runtime.memory_mode {
        MemoryMode::Global => global_memory_mb,
        MemoryMode::Fixed => Some(runtime.max_memory_mb),
        MemoryMode::Auto => None,
    };
    let max_mib = configured
        .filter(|mb| *mb >= 512)
        .unwrap_or_else(|| compute_auto_memory_mb(host_mib.unwrap_or_default()));
    let mut args = vec![format!("-Xmx{max_mib}M"), "-Xms512M".to_owned()];
    let patch_args = patch.map_or(&[][..], |p| &p.extra_jvm_args);
    for arg in manifest_args
        .iter()
        .chain(patch_args)
        .chain(auth_args)
        .chain(&runtime.extra_jvm_args)
    {
        args.push(substitute_vars(arg, vars));
    }
    args
}

pub(crate) fn launch_rules(
    runtime: &RuntimeSpec,
    host: HostPlatform,
    singleplayer: bool,
    multiplayer: bool,
) -> RuleContext {
    let ctx = RuleContext::for_platform(host)
        .with_feature(
            "has_custom_resolution",
            runtime.window_width > 0 && runtime.window_height > 0,
        )
        .with_feature("is_demo_user", false);
    if singleplayer {
        ctx.with_feature("is_quick_play_singleplayer", true)
    } else if multiplayer {
        ctx.with_feature("is_quick_play_multiplayer", true)
    } else {
        ctx
    }
}

/// 单遍 `${...}` 占位符展开器：绝不对替换后的值做二次扫描，防止凭据注入。
pub(crate) fn substitute_vars(template: &str, vars: &BTreeMap<&str, &str>) -> String {
    if !template.contains("${") {
        return template.to_string();
    }
    let (mut out, mut rest) = (String::with_capacity(template.len() + 32), template);
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end_brace) = after.find('}') else {
            out.push_str(after);
            return out;
        };
        let token = &after[..=end_brace];
        out.push_str(vars.get(token).copied().unwrap_or(token));
        rest = &after[end_brace + 1..];
    }
    out.push_str(rest);
    out
}
