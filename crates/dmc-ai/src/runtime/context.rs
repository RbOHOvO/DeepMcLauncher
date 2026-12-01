//! 自动采集当前绑定实例（或全局作用域）的只读概览并注入第 2 层开聊快照（严守白名单脱敏与零宿主路径泄露）。

mod workspace;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use dmc_core::content::inspector::{inspect_instance, InspectInstanceRequest, InspectionReport};
use dmc_core::security::{RedactionExit, Redactor};
use dmc_core::{AppCore, DmcResult, InstanceConfig};
use serde_json::{json, Value};

use crate::diary::SessionScope;

const MAX_DISABLED_JARS: usize = 40;
const MAX_COMPACT_VIEW_CHARS: usize = 6_000;

/// 按会话作用域采集只读背景摘要，写入第 2 层冻结上下文；可选复用异步预取的体检缓存报告。
pub(crate) fn collect_scope_context(
    core: &AppCore,
    scope: &SessionScope,
    instance: Option<&InstanceConfig>,
    redactor: &Redactor,
    precomputed_inspection: Option<DmcResult<InspectionReport>>,
) -> BTreeMap<String, Value> {
    let mut extra = BTreeMap::new();
    match scope {
        SessionScope::Instance { instance_id } => {
            if let Some(cfg) = instance {
                if let Some(overview) = collect_instance_overview(
                    core,
                    instance_id,
                    cfg,
                    redactor,
                    precomputed_inspection,
                ) {
                    extra.insert("instance_overview".to_owned(), overview);
                }
            }
        }
        SessionScope::Global => {
            if let Ok(instances) = core.list_instances() {
                let items: Vec<Value> = instances
                    .iter()
                    .take(50)
                    .map(|cfg| {
                        json!({
                            "id": cfg.id,
                            "name": cfg.name,
                            "group": cfg.group,
                            "mc_version": cfg.game.mc_version,
                            "loader": cfg.game.loader,
                            "loader_version": cfg.game.loader_version,
                            "mutation_rev": cfg.mutation_rev,
                        })
                    })
                    .collect();
                extra.insert(
                    "installed_instances".to_owned(),
                    json!({
                        "total_count": instances.len(),
                        "instances": items,
                    }),
                );
            }
        }
    }
    if let Ok(note) = crate::memory_store::read_global_memory(core) {
        if !note.content.trim().is_empty() {
            extra.insert("global_memory".to_owned(), Value::String(note.content));
        }
    }
    if let Some(skills) = crate::plugins::active_skills_for_scope(core, scope, redactor) {
        extra.insert("active_skills".to_owned(), skills);
    }
    extra
}

fn collect_instance_overview(
    core: &AppCore,
    instance_id: &str,
    config: &InstanceConfig,
    redactor: &Redactor,
    precomputed_inspection: Option<DmcResult<InspectionReport>>,
) -> Option<Value> {
    let root = core.instance_dir(instance_id).ok()?;
    let canonical_root = root.canonicalize().ok()?;
    let inspection = match precomputed_inspection {
        Some(Ok(report)) => format_inspection_report(&report, redactor),
        Some(Err(err)) => json!({
            "error": redactor.redact_for_exit(RedactionExit::LlmRequest, &err.message),
        }),
        None => inspect_mods_summary(&root, &canonical_root, config, redactor),
    };
    Some(json!({
        "inspection": inspection,
        "workspace": workspace::overview(&root, &canonical_root)
    }))
}

fn inspect_mods_summary(
    root: &Path,
    canonical_root: &Path,
    config: &InstanceConfig,
    redactor: &Redactor,
) -> Value {
    let Some(mods_dir) = workspace::safe_subpath(root, canonical_root, "mods") else {
        return json!({ "error": "mods 目录超出实例沙盒范围" });
    };
    let request = InspectInstanceRequest {
        mods_dir,
        mc_version: config.game.mc_version.clone(),
        java_major: infer_java_major(&config.game.mc_version),
        loader: config.game.loader,
        loader_version: config.game.loader_version.clone(),
        budget: Default::default(),
    };
    match inspect_instance(&request) {
        Ok(report) => format_inspection_report(&report, redactor),
        Err(err) => json!({
            "error": redactor.redact_for_exit(RedactionExit::LlmRequest, &err.message),
        }),
    }
}

fn format_inspection_report(report: &InspectionReport, redactor: &Redactor) -> Value {
    let raw_compact = report.to_redacted_ai_compact_view(redactor);
    let compact_view = truncate_chars(raw_compact, MAX_COMPACT_VIEW_CHARS);
    let disabled_jars = &report.disabled_jars[..report.disabled_jars.len().min(MAX_DISABLED_JARS)];
    json!({
        "summary": report.summary,
        "compact_view": compact_view,
        "disabled_jars": disabled_jars,
    })
}

fn infer_java_major(mc: &str) -> u32 {
    let mut parts = mc
        .split(['.', '-', '+'])
        .filter_map(|p| p.parse::<u32>().ok());
    let major = parts.next().unwrap_or(1);
    let minor = parts.next().unwrap_or(21);
    let patch = parts.next().unwrap_or(0);
    if (major, minor) >= (26, 1) {
        25
    } else if major == 1 && (minor, patch) >= (20, 5) {
        21
    } else if major == 1 && minor >= 18 {
        17
    } else if major == 1 && minor == 17 {
        16
    } else {
        8
    }
}

fn truncate_chars(mut text: String, max_chars: usize) -> String {
    const SUFFIX: &str = "\n…（更多模组可通过 mod.list / jar.inspect 查询）";
    let Some((cutoff, _)) = text.char_indices().nth(max_chars) else {
        return text;
    };
    text.truncate(cutoff);
    text.push_str(SUFFIX);
    text
}

/// 计算共享 `LlmClient` 缓存指纹：含网络配置及代理凭据场景下 `credentials.enc` 随机头，
/// 确保仅旋转代理密码（`config.toml` 未变）时立即失效旧连接池。
pub(crate) async fn llm_pool_fingerprint(core: &AppCore) -> String {
    let cfg = core.config_snapshot().await;
    let mut fp = serde_json::to_string(&cfg.network).unwrap_or_default();
    let uses_proxy_creds = cfg.network.proxy_cred_key.is_some()
        || matches!(
            cfg.network.proxy_kind,
            dmc_core::ProxyKind::Http | dmc_core::ProxyKind::Socks5
        );
    if uses_proxy_creds {
        if let Ok(paths) = core.paths() {
            let vault_path = paths.app_dir.join("credentials.enc");
            if let Ok(Some(stamp)) = crate::blocking::run(move || {
                use std::io::Read;
                let Ok(mut file) = fs::File::open(vault_path) else {
                    return Ok(None);
                };
                let mut header = [0u8; 45];
                let n = file.read(&mut header).unwrap_or(0);
                Ok((n > 0).then(|| hex::encode(&header[..n])))
            })
            .await
            {
                fp.push('|');
                fp.push_str(&stamp);
            }
        }
    }
    fp
}
