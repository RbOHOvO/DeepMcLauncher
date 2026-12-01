//! Encode and read the bounded v1 TOML document: scalars, the builtins table and preset records.

use dmc_core::{DmcError, DmcResult};
use serde_json::{Map, Value};

use super::store::State;

fn invalid() -> DmcError {
    // Parse errors must never echo a potentially sensitive template.
    DmcError::invalid_params("presets.toml 格式无效。")
}

pub(super) fn encode(state: &State) -> DmcResult<String> {
    let mut out = format!(
        "schema_version = 1\nrevision = {}\n\n[builtins]\ndisabled = {}\n",
        state.revision,
        serde_json::to_string(&state.builtins.disabled)?
    );
    for record in &state.presets {
        out.push_str("\n[[presets]]\n");
        let value = serde_json::to_value(record)?;
        let obj = value.as_object().ok_or_else(invalid)?;
        for key in [
            "id",
            "name",
            "cmd",
            "scope",
            "system_template",
            "template_revision",
        ] {
            out.push_str(key);
            out.push_str(" = ");
            out.push_str(&obj[key].to_string().replace('\u{7f}', "\\u007f"));
            out.push('\n');
        }
    }
    Ok(out)
}

pub(super) fn decode(text: &str) -> DmcResult<State> {
    let mut root = Map::new();
    let mut records = Vec::new();
    let mut builtins = None;
    let mut dest = &mut root;
    let mut input = Input(text);
    while let Some(line) = input.statement() {
        match line {
            "[builtins]" => {
                if builtins.is_some() {
                    return Err(invalid());
                }
                dest = builtins.insert(Map::new());
            }
            "[[presets]]" => {
                records.push(Map::new());
                dest = records.last_mut().ok_or_else(invalid)?;
            }
            _ => {
                let (key, raw) = line.split_once('=').ok_or_else(invalid)?;
                let key = key.trim();
                let value = input.value(raw.trim())?;
                if dest.insert(key.to_owned(), value).is_some() {
                    return Err(invalid());
                }
            }
        }
    }
    if let Some(table) = builtins {
        if root
            .insert("builtins".into(), Value::Object(table))
            .is_some()
        {
            return Err(invalid());
        }
    }
    if !records.is_empty()
        && root
            .insert(
                "presets".into(),
                Value::Array(records.into_iter().map(Value::Object).collect()),
            )
            .is_some()
    {
        return Err(invalid());
    }
    serde_json::from_value(Value::Object(root)).map_err(|_| invalid())
}

/// Cursor over the small set of TOML value types in the preset schema. Multiline
/// templates and literal strings are accepted for hand-edited files.
struct Input<'a>(&'a str);

impl<'a> Input<'a> {
    fn line(&mut self) -> Option<&'a str> {
        if self.0.is_empty() {
            return None;
        }
        let (line, rest) = self.0.split_once('\n').unwrap_or((self.0, ""));
        self.0 = rest;
        Some(line.trim_end_matches('\r'))
    }

    fn statement(&mut self) -> Option<&'a str> {
        while let Some(line) = self.line() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                return Some(if line.starts_with('[') {
                    line.split('#').next()?.trim_end()
                } else {
                    line
                });
            }
        }
        None
    }

    fn value(&mut self, raw: &str) -> DmcResult<Value> {
        for delimiter in ["\"\"\"", "'''"] {
            if let Some(first) = raw.strip_prefix(delimiter) {
                return self.multiline(first, delimiter);
            }
        }
        if let Some(rest) = raw.strip_prefix('\'') {
            let (text, tail) = rest.split_once('\'').ok_or_else(invalid)?;
            if valid_suffix(tail) {
                return Ok(Value::String(text.into()));
            }
            return Err(invalid());
        }
        if let Some(first) = raw.strip_prefix('[') {
            return self.id_array(first);
        }
        let mut stream = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
        let value = stream.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
        if !valid_suffix(&raw[stream.byte_offset()..]) {
            return Err(invalid());
        }
        Ok(value)
    }

    fn multiline(&mut self, first: &str, delimiter: &str) -> DmcResult<Value> {
        let mut line = first;
        let mut body = String::new();
        loop {
            if let Some((text, suffix)) = line.rsplit_once(delimiter) {
                if !valid_suffix(suffix) {
                    return Err(invalid());
                }
                body.push_str(text);
                let text = body.strip_prefix('\n').unwrap_or(&body);
                let value = if delimiter == "'''" {
                    text.to_owned()
                } else {
                    basic_multiline(text)?
                };
                return Ok(Value::String(value));
            }
            body.push_str(line);
            body.push('\n');
            if body.len() > 32 * 1024 {
                return Err(invalid());
            }
            line = self.line().ok_or_else(invalid)?;
        }
    }

    fn id_array(&mut self, first: &str) -> DmcResult<Value> {
        let mut ids = Vec::new();
        let mut rest = first.trim_start();
        loop {
            if rest.is_empty() || rest.starts_with('#') {
                rest = self.line().ok_or_else(invalid)?.trim_start();
                continue;
            }
            if let Some(tail) = rest.strip_prefix(']') {
                return if valid_suffix(tail) {
                    Ok(Value::Array(ids))
                } else {
                    Err(invalid())
                };
            }
            let quote = rest
                .chars()
                .next()
                .filter(|c| *c == '"' || *c == '\'')
                .ok_or_else(invalid)?;
            let (id, after) = rest[1..].split_once(quote).ok_or_else(invalid)?;
            ids.push(Value::String(id.into()));
            rest = after.trim_start();
            if let Some(after) = rest.strip_prefix(',') {
                rest = after.trim_start();
            } else if !rest.starts_with(']') {
                return Err(invalid());
            }
        }
    }
}

fn valid_suffix(text: &str) -> bool {
    let text = text.trim_start();
    text.is_empty() || text.starts_with('#')
}

fn basic_multiline(text: &str) -> DmcResult<String> {
    let mut quoted = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '"' => quoted.push_str("\\\""),
            '\\' if chars.peek() == Some(&'\n') => {
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
            }
            '\\' => {
                quoted.push(c);
                quoted.push(chars.next().ok_or_else(invalid)?);
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    serde_json::from_str(&quoted).map_err(|_| invalid())
}
