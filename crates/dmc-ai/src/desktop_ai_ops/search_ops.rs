//! 跨作用域会话全文检索与会话图片附件回读桌面指令（`ai.session_search` / `ai.read_image`）。

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use dmc_core::security::RedactionExit;
use dmc_core::storage::validate_id;
use dmc_core::DmcResult;
use serde::Deserialize;
use serde_json::{json, Value};

use super::sessions::scope_sessions_dir;
use crate::desktop_bridge::DesktopBridge;
use crate::desktop_schema::{AiReadImageParams, AiSessionSearchParams};
use crate::diary::{DiaryEvent, SessionScope};

const MAX_SEARCH_LIMIT: usize = 50;
const MAX_SCAN_FILE_BYTES: u64 = 32 * 1024 * 1024;
const SNIPPET_RADIUS_CHARS: usize = 42;

/// 跨全局与所有已安装版本（或指定作用域）检索会话正文与标题，返回脱敏片段与定位轮次。
pub(super) async fn session_search(
    bridge: &DesktopBridge,
    p: AiSessionSearchParams,
) -> DmcResult<Value> {
    let query = p.query.trim().to_owned();
    if query.is_empty() {
        return Ok(json!({ "query": "", "hits": [] }));
    }
    let limit = p.limit.unwrap_or(20).clamp(1, MAX_SEARCH_LIMIT);
    let needle = query.to_lowercase();
    let core = Arc::clone(&bridge.core);

    let hits = crate::blocking::run(move || {
        let paths = core.paths()?;
        let redactor = core.redactor();
        let mut scope_dirs: Vec<(SessionScope, String, PathBuf)> = Vec::new();
        match p.scope {
            Some(scope) => {
                let label = scope_display_name(&core, &scope);
                if let Ok(dir) = scope_sessions_dir(paths, &scope) {
                    scope_dirs.push((scope, label, dir));
                }
            }
            None => {
                if let Ok(dir) = scope_sessions_dir(paths, &SessionScope::Global) {
                    scope_dirs.push((SessionScope::Global, "全局助手".to_owned(), dir));
                }
                if let Ok(instances) = core.list_instances() {
                    for inst in instances {
                        let scope = SessionScope::Instance {
                            instance_id: inst.id,
                        };
                        if let Ok(dir) = scope_sessions_dir(paths, &scope) {
                            scope_dirs.push((scope, inst.name, dir));
                        }
                    }
                }
            }
        }

        let mut results: Vec<(i64, Value)> = Vec::new();
        for (scope, scope_name, dir) in scope_dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink()
                    || !meta.is_file()
                    || meta.len() > MAX_SCAN_FILE_BYTES
                {
                    continue;
                }
                let Some(session_id) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.strip_suffix(".jsonl"))
                else {
                    continue;
                };
                if validate_id(session_id).is_err() {
                    continue;
                }
                let modified_at = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                if let Some(hit) = scan_session_file(&path, &needle) {
                    let snippet = redactor.redact_for_exit(RedactionExit::ToolResult, &hit.snippet);
                    let preview = hit
                        .last_user_preview
                        .map(|s| redactor.redact_for_exit(RedactionExit::ToolResult, &s));
                    results.push((
                        modified_at,
                        json!({
                            "session_id": session_id,
                            "scope": scope,
                            "scope_name": scope_name,
                            "modified_at": modified_at,
                            "match_count": hit.match_count,
                            "matched_turn_id": hit.matched_turn_id,
                            "matched_role": hit.matched_role,
                            "snippet": snippet,
                            "last_user_preview": preview,
                        }),
                    ));
                }
            }
        }
        results.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        let hits: Vec<Value> = results.into_iter().take(limit).map(|(_, v)| v).collect();
        Ok(hits)
    })
    .await?;

    let mut response = json!({ "query": query });
    response["hits"] = Value::Array(hits);
    Ok(response)
}

/// 读取当前已登记会话的单个图片附件（返回可直接用于 `<img src>` 的 Data URL）。
pub(super) async fn read_image(bridge: &DesktopBridge, p: AiReadImageParams) -> DmcResult<Value> {
    validate_id(&p.session_id)?;
    let bridge = bridge.clone();
    crate::blocking::run(move || {
        bridge
            .workbench
            .validate_registered_session(&p.session_id)?;
        let (mime_type, data_url) = crate::image_store::read_session_image_any(
            bridge.core.paths()?,
            &p.session_id,
            &p.attachment_id,
        )?;
        Ok(json!({
            "session_id": p.session_id,
            "attachment_id": p.attachment_id,
            "mime_type": mime_type,
            "data_url": data_url,
        }))
    })
    .await
}

struct FileMatch {
    match_count: usize,
    matched_turn_id: String,
    matched_role: &'static str,
    snippet: String,
    last_user_preview: Option<String>,
}

// 跳过不参与搜索的记录和未命中的工具参数树。候选记录仍由 DiaryEvent 严格校验。
#[derive(Deserialize)]
struct SearchFields<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    #[serde(default, borrow)]
    text: Cow<'a, str>,
    #[serde(default, borrow)]
    message: Cow<'a, str>,
    #[serde(default, borrow)]
    tool_name: Cow<'a, str>,
}

fn scan_session_file(path: &Path, needle_lower: &str) -> Option<FileMatch> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut match_count = 0usize;
    let mut first_match = None;
    let mut last_user_text = None;

    loop {
        line.clear();
        if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
            break;
        }
        if !line.starts_with('{') {
            continue;
        }
        let Ok(fields) = serde_json::from_str::<SearchFields>(&line) else {
            continue;
        };
        let (role, text) = match fields.kind.as_ref() {
            "user_input" => ("user", fields.text),
            "assistant_text" => ("assistant", fields.text),
            "turn_error" => ("error", fields.message),
            "tool_call" => ("tool", fields.tool_name),
            _ => continue,
        };
        let lower = text.to_lowercase();
        let position = lower.find(needle_lower);
        let preview = role == "user" && !text.trim().is_empty();
        if position.is_none() && !preview {
            continue;
        }
        let turn_id = match serde_json::from_str::<DiaryEvent>(&line) {
            Ok(DiaryEvent::UserInput { turn_id, text, .. }) => {
                if preview {
                    last_user_text = Some(text);
                }
                turn_id
            }
            Ok(
                DiaryEvent::AssistantText { turn_id, .. }
                | DiaryEvent::TurnError { turn_id, .. }
                | DiaryEvent::ToolCall { turn_id, .. },
            ) => turn_id,
            _ => continue,
        };
        if let Some(offset) = position {
            match_count += 1;
            first_match.get_or_insert_with(|| {
                (
                    turn_id,
                    role,
                    extract_snippet(&text, &lower, offset, needle_lower.len()),
                )
            });
        }
    }
    let (turn_id, matched_role, snippet) = first_match?;
    Some(FileMatch {
        match_count,
        matched_turn_id: turn_id,
        matched_role,
        snippet,
        last_user_preview: last_user_text.map(|text| clip_preview(&text, 80)),
    })
}

fn strip_markdown_noise(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let mut s = line.trim();
        let trimmed_h = s.trim_start_matches('#');
        if trimmed_h.len() < s.len() && trimmed_h.starts_with(char::is_whitespace) {
            s = trimmed_h.trim_start();
        }
        while let Some(rest) = s.strip_prefix('>') {
            s = rest.trim_start();
        }
        for prefix in ["- ", "* ", "+ "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
                break;
            }
        }
        let cleaned = s.replace("**", "").replace("__", "").replace('`', "");
        for word in cleaned.split_whitespace() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
    }
    out
}

fn extract_snippet(original: &str, lower: &str, match_byte: usize, needle_len: usize) -> String {
    let char_pos = lower[..match_byte].chars().count();
    let needle_chars = lower[match_byte..(match_byte + needle_len).min(lower.len())]
        .chars()
        .count();
    let start = char_pos.saturating_sub(SNIPPET_RADIUS_CHARS);
    let mut chars = original.chars().skip(start);
    let body: String = chars
        .by_ref()
        .take(char_pos + needle_chars + SNIPPET_RADIUS_CHARS - start)
        .collect();
    let clean = strip_markdown_noise(&body);
    match (start > 0, chars.next().is_some()) {
        (true, true) => format!("…{clean}…"),
        (true, false) => format!("…{clean}"),
        (false, true) => format!("{clean}…"),
        (false, false) => clean,
    }
}

fn clip_preview(text: &str, max_chars: usize) -> String {
    let clean = strip_markdown_noise(text);
    match clean.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &clean[..cut]),
        None => clean,
    }
}

fn scope_display_name(core: &dmc_core::AppCore, scope: &SessionScope) -> String {
    match scope {
        SessionScope::Global => "全局助手".to_owned(),
        SessionScope::Instance { instance_id } => core
            .load_instance(instance_id)
            .map(|c| c.name)
            .unwrap_or_else(|_| instance_id.clone()),
    }
}

#[cfg(test)]
#[path = "search_ops_tests.rs"]
mod tests;
