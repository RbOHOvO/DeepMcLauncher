//! 将已拼装的 JVM 启动规格脱敏导出为 POSIX 或 Windows 独立脚本，并原子落盘。

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::Path;

use super::LaunchCommandSpec;
use crate::error::{DmcError, DmcResult};
use crate::security::{RedactionExit, Redactor};

/// 独立启动脚本的目标平台，与导出时所在系统无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptPlatform {
    /// macOS 与 Linux 使用的 POSIX `sh` 脚本。
    PosixSh,
    /// Windows `cmd.exe` 使用的批处理脚本。
    WindowsBat,
}

const HOME_MARKER: &str = "<USER_HOME>";
const HOW_TO_RUN: &str =
    "Set DMC_ACCESS_TOKEN in your environment for online play. Offline play defaults to 0.";
const ENV_HINT: &str =
    "Set any additional launch environment variables before running this script.";

enum ScriptArg {
    Literal(String),
    AccessToken { inline: bool },
}

/// 按目标平台导出启动脚本。登录令牌从运行时环境读取，其余附加环境变量由调用者预先设置。
pub fn export_launch_script(
    spec: &LaunchCommandSpec,
    platform: ScriptPlatform,
    redactor: &Redactor,
) -> DmcResult<String> {
    let (args, mut secrets) = classify_args(&spec.args);
    secrets.extend(
        spec.env
            .iter()
            .filter(|(key, value)| should_register_env_secret(key, value))
            .map(|(_, value)| ("environment", value.as_str())),
    );
    let local = Redactor::with_home("");
    local.register_batch(&secrets);
    let redact = |text: &str| {
        let masked = local.redact_for_exit(RedactionExit::ToolResult, text);
        redactor.redact_for_exit(RedactionExit::ToolResult, &masked)
    };
    let program = redact_path(&spec.program, redact)?;
    let working_dir = redact_path(&spec.working_dir, redact)?;
    let args = args
        .into_iter()
        .map(|arg| match arg {
            ScriptArg::Literal(text) => ScriptArg::Literal(redact(&text)),
            token => token,
        })
        .collect::<Vec<_>>();
    let mut comments = vec![redact(HOW_TO_RUN)];
    if !spec.env.is_empty() {
        comments.push(redact(ENV_HINT));
    }
    let literals = [&program, &working_dir]
        .into_iter()
        .chain(args.iter().filter_map(|arg| match arg {
            ScriptArg::Literal(text) => Some(text),
            ScriptArg::AccessToken { .. } => None,
        }));
    for literal in literals {
        if literal.contains('\0')
            || (platform == ScriptPlatform::WindowsBat && literal.contains(['\r', '\n', '\u{1a}']))
        {
            return Err(DmcError::invalid_params(
                "The launch script contains an unsupported control character",
            ));
        }
    }
    match platform {
        ScriptPlatform::PosixSh => Ok(posix_script(&program, &working_dir, &args, &comments)),
        ScriptPlatform::WindowsBat => windows_script(&program, &working_dir, &args, &comments),
    }
}

fn redact_path(path: &Path, redact: impl Fn(&str) -> String) -> DmcResult<String> {
    let path = path
        .to_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            DmcError::invalid_params("The launch script requires nonempty UTF-8 paths")
        })?;
    Ok(redact(path))
}

fn normalize_key(key: &str) -> String {
    key.bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect()
}

fn should_register_env_secret(key: &str, value: &str) -> bool {
    if value.is_empty() || value == "0" {
        return false;
    }
    let norm = normalize_key(key);
    const SENSITIVE: &[&str] = &[
        "secret",
        "token",
        "password",
        "passwd",
        "apikey",
        "auth",
        "cred",
        "proxy",
        "cookie",
        "session",
        "privatekey",
    ];
    if SENSITIVE.iter().any(|p| norm.contains(p)) || norm.ends_with("key") {
        return true;
    }
    const BENIGN: &[&str] = &[
        "driprime",
        "lang",
        "lcall",
        "display",
        "waylanddisplay",
        "term",
        "shell",
        "tz",
        "pwd",
        "path",
        "home",
        "user",
        "username",
        "tmpdir",
        "temp",
        "tmp",
        "enablevkbasalt",
        "sdlaudiodriver",
        "glxvendorlibraryname",
    ];
    const BENIGN_PREFIX: &[&str] = &["lc", "xdg", "mesa", "vk", "gl", "nv"];
    let benign =
        BENIGN.contains(&norm.as_str()) || BENIGN_PREFIX.iter().any(|p| norm.starts_with(p));
    !benign && value.len() >= 8
}

fn secret_option(arg: &str) -> Option<(&str, Option<&str>, &'static str)> {
    let flag = arg.strip_prefix("--").or_else(|| arg.strip_prefix("-D"))?;
    let split = flag.find(|ch: char| ch == '=' || ch.is_ascii_whitespace());
    let (key, value) = match split {
        Some(index) => (&flag[..index], Some(flag[index + 1..].trim_start())),
        None => (flag, None),
    };
    let normalized = normalize_key(key);
    let kind = match normalized.as_str() {
        "accesstoken" if arg.starts_with("--") => "mc_token",
        normalized
            if [
                "proxyuser",
                "proxyusername",
                "proxypass",
                "proxypassword",
                "proxycredentials",
                "proxyauth",
            ]
            .iter()
            .any(|suffix| normalized.ends_with(suffix)) =>
        {
            "proxy_auth"
        }
        normalized if normalized.ends_with("apikey") || normalized.ends_with("clientsecret") => {
            "api_key"
        }
        normalized
            if ["token", "password", "passwd", "secret", "authorization"]
                .iter()
                .any(|suffix| normalized.ends_with(suffix)) =>
        {
            "secret"
        }
        _ => return None,
    };
    Some((&arg[..arg.len() - flag.len() + key.len()], value, kind))
}

fn classify_args(args: &[String]) -> (Vec<ScriptArg>, Vec<(&'static str, &str)>) {
    let mut input = args.iter().map(String::as_str).peekable();
    let mut output = Vec::with_capacity(args.len());
    let mut secrets = Vec::new();
    while let Some(arg) = input.next() {
        let Some((key, inline, kind)) = secret_option(arg) else {
            output.push(ScriptArg::Literal(arg.to_owned()));
            continue;
        };
        let value = inline.or_else(|| input.next_if(|next| secret_option(next).is_none()));
        if let Some(value) = value.filter(|value| !value.is_empty() && *value != "0") {
            secrets.push((kind, value));
        }
        if kind == "mc_token" {
            if inline.is_none() {
                output.push(ScriptArg::Literal("--accessToken".to_owned()));
            }
            output.push(ScriptArg::AccessToken {
                inline: inline.is_some(),
            });
        } else if inline.is_some() {
            output.push(ScriptArg::Literal(format!("{key}=<REDACTED:{kind}>")));
        } else {
            output.push(ScriptArg::Literal(key.to_owned()));
            output.push(ScriptArg::Literal(format!("<REDACTED:{kind}>")));
        }
    }
    (output, secrets)
}

fn posix_arg(value: &str) -> String {
    value
        .split(HOME_MARKER)
        .map(|part| format!("'{}'", part.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\"${HOME:?Set HOME before running the script}\"")
}

fn posix_script(
    program: &str,
    working_dir: &str,
    args: &[ScriptArg],
    comments: &[String],
) -> String {
    let mut script = String::from("#!/bin/sh\n");
    for comment in comments {
        for line in comment.lines() {
            writeln!(script, "# {line}").unwrap();
        }
    }
    writeln!(script, "CDPATH= cd -- {} || exit 1", posix_arg(working_dir)).unwrap();
    write!(script, "exec {}", posix_arg(program)).unwrap();
    for arg in args {
        match arg {
            ScriptArg::Literal(text) => write!(script, " {}", posix_arg(text)).unwrap(),
            ScriptArg::AccessToken { inline } => {
                let prefix = if *inline { "--accessToken=" } else { "" };
                write!(script, " \"{prefix}${{DMC_ACCESS_TOKEN:-0}}\"").unwrap();
            }
        }
    }
    script.push('\n');
    script
}

// 常量通过禁用延迟展开的 SET 保存；命令行在元字符解析完成后才展开这些值。
fn batch_escape(value: &str) -> String {
    let mut escaped = String::new();
    for ch in value.chars() {
        match ch {
            '%' => escaped.push('%'),
            '^' | '"' | '&' | '|' | '<' | '>' | '(' | ')' => escaped.push('^'),
            _ => {}
        }
        escaped.push(ch);
    }
    escaped
}

fn windows_quote(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            quoted.extend(std::iter::repeat_n('\\', slashes + 1));
        }
        quoted.extend(std::iter::repeat_n('\\', slashes));
        slashes = 0;
        quoted.push(ch);
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

fn batch_bind(script: &mut String, next: &mut usize, literal: &str) -> String {
    let mut operand = String::new();
    for (index, part) in literal.split(HOME_MARKER).enumerate() {
        if index > 0 {
            operand.push_str("!USERPROFILE!");
        }
        if !part.is_empty() {
            let name = format!("DMC_SCRIPT_PART_{next}");
            *next += 1;
            writeln!(script, "set {name}={}\r", batch_escape(part)).unwrap();
            write!(operand, "!{name}!").unwrap();
        }
    }
    operand
}

fn windows_script(
    program: &str,
    working_dir: &str,
    args: &[ScriptArg],
    comments: &[String],
) -> DmcResult<String> {
    if program.contains('"') || working_dir.contains('"') {
        return Err(DmcError::invalid_params(
            "Windows launch paths cannot contain double quotes",
        ));
    }
    let mut script = String::from(
        "@echo off\r\nsetlocal EnableExtensions DisableDelayedExpansion\r\nchcp 65001 >nul\r\n",
    );
    for comment in comments {
        for line in comment.lines() {
            writeln!(script, "rem {}\r", batch_escape(line)).unwrap();
        }
    }
    let mut next = 0;
    let program = batch_bind(&mut script, &mut next, &format!("\"{program}\""));
    let working_dir = batch_bind(&mut script, &mut next, &format!("\"{working_dir}\""));
    let mut operands = Vec::with_capacity(args.len());
    for arg in args {
        match arg {
            ScriptArg::Literal(text) => {
                operands.push(batch_bind(&mut script, &mut next, &windows_quote(text)))
            }
            ScriptArg::AccessToken { inline } => {
                let prefix = if *inline { "--accessToken=" } else { "" };
                operands.push(format!("\"{prefix}%DMC_ACCESS_TOKEN%\""));
            }
        }
    }
    script.push_str("setlocal EnableDelayedExpansion\r\n");
    if args
        .iter()
        .any(|arg| matches!(arg, ScriptArg::AccessToken { .. }))
    {
        // 在百分号展开前，用延迟展开验证令牌字符。后者不会重新解释批处理元字符。
        script.push_str(concat!(
            "if not defined DMC_ACCESS_TOKEN set DMC_ACCESS_TOKEN=0\r\n",
            "set DMC_TOKEN_CHECK=!DMC_ACCESS_TOKEN!\r\n",
            "for %%C in (a b c d e f g h i j k l m n o p q r s t u v w x y z ",
            "0 1 2 3 4 5 6 7 8 9 - _ . + /) do if defined DMC_TOKEN_CHECK set DMC_TOKEN_CHECK=!DMC_TOKEN_CHECK:%%C=!\r\n",
            "if defined DMC_TOKEN_CHECK (\r\n",
            "  echo Invalid DMC_ACCESS_TOKEN format. 1>&2\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
        ));
    }
    writeln!(script, "pushd {working_dir} || exit /b 1\r").unwrap();
    script.push_str("set \"ERRORLEVEL=\"\r\n");
    writeln!(script, "{program} {}\r", operands.join(" ")).unwrap();
    script
        .push_str("set \"DMC_SCRIPT_EXIT=%ERRORLEVEL%\"\r\npopd\r\nexit /b %DMC_SCRIPT_EXIT%\r\n");
    Ok(script)
}

/// 在目标目录写入唯一临时文件后原子替换脚本，Unix 上为 POSIX 脚本设置 `0755` 权限。
pub fn write_launch_script_file(
    path: &Path,
    spec: &LaunchCommandSpec,
    platform: ScriptPlatform,
    redactor: &Redactor,
) -> DmcResult<()> {
    let contents = export_launch_script(spec, platform, redactor)?;
    let temp = path.with_file_name(format!(".launch-{}.tmp", ulid::Ulid::new()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| -> DmcResult<()> {
        file.write_all(contents.as_bytes())?;
        #[cfg(unix)]
        if platform == ScriptPlatform::PosixSh {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
