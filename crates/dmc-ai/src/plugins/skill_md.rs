//! 标准 `SKILL.md`（YAML Frontmatter + Markdown 正文）解析、导出与安全 slug 生成。

use dmc_core::{DmcError, DmcResult};

use super::SkillRecord;

/// 从 `SKILL.md` 解析出的结构化草稿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSkillMd {
    /// 技能标识（若 frontmatter 未指定，从 `name` 推导）。
    pub id: String,
    /// 展示名称。
    pub name: String,
    /// 一句话描述。
    pub description: String,
    /// 触发关键词列表。
    pub triggers: Vec<String>,
    /// Markdown 正文。
    pub instructions: String,
}

/// 将任意名称规范化为合法插件 ID slug（小写字母/数字/单连字符）。
pub fn slugify_plugin_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if matches!(ch, '-' | '_' | ' ' | '.' | '/') && !out.is_empty() && !prev_sep {
            out.push('-');
            prev_sep = true;
        }
        if out.len() >= 44 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_').to_owned();
    if trimmed.is_empty() {
        "skill-custom".to_owned()
    } else {
        trimmed
    }
}

/// 解析标准 `SKILL.md` 文本（支持可选 `---` YAML frontmatter，兼容单行键值与内联/多行列表）。
pub fn parse_skill_md(raw: &str) -> DmcResult<ParsedSkillMd> {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(DmcError::invalid_params("SKILL.md 内容不能为空。"));
    }
    let (frontmatter, body) = split_frontmatter(trimmed);
    let mut id = String::new();
    let mut name = String::new();
    let mut description = String::new();
    let mut triggers = Vec::new();

    if let Some(fm) = frontmatter {
        let mut in_triggers_list = false;
        for line in fm.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            if in_triggers_list {
                if let Some(item) = l.strip_prefix("- ") {
                    let clean = unquote(item.trim());
                    if !clean.is_empty() {
                        triggers.push(clean);
                    }
                    continue;
                }
                in_triggers_list = false;
            }
            let Some((k, v)) = l.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "id" | "slug" => id = unquote(val),
                "name" | "title" => name = unquote(val),
                "description" | "desc" => description = unquote(val),
                "triggers" | "tags" => {
                    if val.is_empty() {
                        in_triggers_list = true;
                    } else {
                        triggers.extend(parse_inline_list(val));
                    }
                }
                _ => {}
            }
        }
    }

    let instructions = body.trim().to_owned();
    if instructions.is_empty() {
        return Err(DmcError::invalid_params(
            "SKILL.md 缺少 Markdown 技能正文。",
        ));
    }
    if name.is_empty() {
        name = instructions
            .lines()
            .find_map(|line| line.trim().strip_prefix("# ").map(str::trim))
            .filter(|h| !h.is_empty())
            .unwrap_or("自定义技能")
            .to_owned();
    }
    if id.is_empty() {
        id = slugify_plugin_id(&name);
    }
    Ok(ParsedSkillMd {
        id,
        name,
        description,
        triggers,
        instructions,
    })
}

/// 将 `SkillRecord` 导出为标准 `SKILL.md` 字符串。
pub fn format_skill_md(skill: &SkillRecord) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("id: {}\n", skill.id));
    out.push_str(&format!("name: {}\n", quote_yaml(&skill.name)));
    if !skill.description.is_empty() {
        out.push_str(&format!(
            "description: {}\n",
            quote_yaml(&skill.description)
        ));
    }
    if !skill.triggers.is_empty() {
        let joined: Vec<String> = skill.triggers.iter().map(|t| quote_yaml(t)).collect();
        out.push_str(&format!("triggers: [{}]\n", joined.join(", ")));
    }
    out.push_str("---\n\n");
    out.push_str(skill.instructions.trim());
    out.push('\n');
    out
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix("---\n") else {
        return (None, text);
    };
    if let Some(pos) = rest.find("\n---") {
        let fm = &rest[..pos];
        let after = &rest[pos + 4..];
        let body = after.strip_prefix('\n').unwrap_or(after);
        return (Some(fm), body);
    }
    (None, text)
}

fn unquote(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn parse_inline_list(val: &str) -> Vec<String> {
    let inner = val
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(val);
    inner
        .split([',', '，'])
        .map(unquote)
        .filter(|s| !s.is_empty())
        .collect()
}

fn quote_yaml(s: &str) -> String {
    if s.contains([':', '#', '"', '\'', '[', ']', ',', '\n']) {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        s.to_owned()
    }
}
