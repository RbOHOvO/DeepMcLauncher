//! 精简高频市场、版本与模组列表类工具给 AI 的返回载荷，剥离图标、散列与冗余历史以消除无效产物外置分页。

use serde_json::{json, Map, Value};

/// 按工具命令名精简给 AI 消费的结构化结果（桌面端 UI 仍通过核心命令获得完整字段）。
pub(crate) fn compact_tool_output_for_ai(cmd: &str, value: Value) -> Value {
    match cmd {
        "mod.list" => compact_mod_list_for_ai(value),
        "content.search" => compact_content_search_for_ai(value),
        "content.list_versions" => compact_versions_for_ai(value),
        _ => value,
    }
}

fn compact_mod_list_for_ai(value: Value) -> Value {
    let Value::Array(items) = value else {
        return value;
    };
    let compact = items
        .into_iter()
        .map(|item| {
            let Value::Object(mut obj) = item else {
                return item;
            };
            let mut out = Map::new();
            for key in ["rel_path", "enabled", "mod_id", "display_name", "version"] {
                if let Some(val) = obj.remove(key).filter(|v| !v.is_null()) {
                    out.insert(key.to_owned(), val);
                }
            }
            if out.get("display_name") == out.get("mod_id") {
                out.remove("display_name");
            }
            Value::Object(out)
        })
        .collect();
    Value::Array(compact)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let clean = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn compact_content_search_for_ai(value: Value) -> Value {
    let Value::Object(mut root) = value else {
        return value;
    };
    if let Some(Value::Array(hits)) = root.get_mut("hits") {
        for hit in hits.iter_mut() {
            let Value::Object(mut obj) = std::mem::take(hit) else {
                continue;
            };
            let mut out = Map::new();
            for key in [
                "project_id",
                "slug",
                "title",
                "project_type",
                "source",
                "downloads",
                "curseforge_id",
                "mcmod_url",
                "website_url",
            ] {
                if let Some(v) = obj.remove(key).filter(|v| !v.is_null()) {
                    out.insert(key.to_owned(), v);
                }
            }
            if obj.get("allow_distribution") == Some(&Value::Bool(false)) {
                out.insert("allow_distribution".to_owned(), Value::Bool(false));
            }
            if let Some(Value::String(desc)) = obj.remove("description") {
                if !desc.trim().is_empty() {
                    out.insert(
                        "description".to_owned(),
                        Value::String(truncate_str(&desc, 120)),
                    );
                }
            }
            if let Some(Value::Array(mut vers)) = obj.remove("versions") {
                if vers.len() > 6 {
                    let keep_from = vers.len() - 6;
                    vers = vers.split_off(keep_from);
                }
                if !vers.is_empty() {
                    out.insert("versions".to_owned(), Value::Array(vers));
                }
            }
            *hit = Value::Object(out);
        }
    }
    if let Some(Value::Array(local)) = root.get_mut("local_hits") {
        local.truncate(8);
        for item in local.iter_mut() {
            let Value::Object(mut obj) = std::mem::take(item) else {
                continue;
            };
            let mut out = Map::new();
            for key in [
                "zh_name",
                "en_name",
                "modrinth_slug",
                "curseforge_id",
                "mcmod_id",
            ] {
                if let Some(v) = obj.remove(key).filter(|v| !v.is_null()) {
                    out.insert(key.to_owned(), v);
                }
            }
            *item = Value::Object(out);
        }
    }
    Value::Object(root)
}

fn compact_versions_for_ai(value: Value) -> Value {
    let Value::Array(items) = value else {
        return value;
    };
    let total = items.len();
    let compact: Vec<Value> = items
        .into_iter()
        .take(20)
        .map(|item| {
            let Value::Object(mut obj) = item else {
                return item;
            };
            let mut out = Map::new();
            for key in [
                "id",
                "version_number",
                "date_published",
                "loaders",
                "source",
                "external_download_url",
            ] {
                if let Some(v) = obj.remove(key).filter(|v| !v.is_null()) {
                    out.insert(key.to_owned(), v);
                }
            }
            if let Some(Value::Array(mut gv)) = obj.remove("game_versions") {
                gv.truncate(6);
                out.insert("game_versions".to_owned(), Value::Array(gv));
            }
            let third_party = obj
                .remove("third_party_download_allowed")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if !third_party {
                out.insert(
                    "third_party_download_allowed".to_owned(),
                    Value::Bool(false),
                );
                if let Some(url) = obj.remove("website_url").filter(|v| !v.is_null()) {
                    out.insert("website_url".to_owned(), url);
                }
            }
            if obj.get("requires_manual_download") == Some(&Value::Bool(true)) {
                out.insert("requires_manual_download".to_owned(), Value::Bool(true));
            }
            if let Some(Value::Array(files)) = obj.remove("files") {
                let primary = files
                    .iter()
                    .find(|f| f.get("primary") == Some(&Value::Bool(true)))
                    .or_else(|| files.first());
                if let Some(f) = primary {
                    if let Some(name) = f.get("filename").filter(|v| !v.is_null()) {
                        out.insert("file_name".to_owned(), name.clone());
                    }
                    if let Some(size) = f.get("size").filter(|v| !v.is_null()) {
                        out.insert("size".to_owned(), size.clone());
                    }
                }
            }
            Value::Object(out)
        })
        .collect();
    if total > compact.len() {
        json!({ "versions": compact, "total_versions": total, "truncated": true })
    } else {
        Value::Array(compact)
    }
}
