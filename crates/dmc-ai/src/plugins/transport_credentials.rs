//! Detect credentials in MCP transport fields which would otherwise be saved verbatim.

use dmc_core::{DmcError, DmcResult};
use url::Url;

fn credential_name(name: &str) -> bool {
    let lower = name.trim_matches(['-', '[', ']']).to_ascii_lowercase();
    // Split namespaced keys such as X-Amz-Signature and MCP_AUTH_TOKEN without
    // treating ordinary names ending in the same letters (e.g. "monkey") as keys.
    let last = lower.rsplit(['-', '_', '.']).next().unwrap_or_default();
    matches!(
        last,
        "key"
            | "apikey"
            | "token"
            | "accesstoken"
            | "auth"
            | "authorization"
            | "secret"
            | "clientsecret"
            | "password"
            | "passwd"
            | "pwd"
            | "bearer"
            | "sig"
            | "signature"
            | "credential"
            | "credentials"
            | "cookie"
    )
}

fn known_token(text: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
        .any(|word| {
            [
                "sk-",
                "sk_live_",
                "ghp_",
                "gho_",
                "ghs_",
                "ghu_",
                "ghr_",
                "github_pat_",
                "xoxb-",
                "xoxp-",
                "xapp-",
                "glpat-",
            ]
            .iter()
            .any(|prefix| word.starts_with(prefix))
        })
        || text.as_bytes().windows(7).enumerate().any(|(i, word)| {
            word[..6].eq_ignore_ascii_case(b"bearer")
                && word[6].is_ascii_whitespace()
                && (i == 0 || !text.as_bytes()[i - 1].is_ascii_alphanumeric())
        })
}

// Unlabelled long random credentials in a query can be just as revealing as ?token=.
// Restrict the entropy check to opaque token strings to keep prose and version selectors usable.
fn opaque_token(value: &str) -> bool {
    if value.len() < 24
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_+/=".contains(&b))
    {
        return false;
    }
    let mut counts = [0_usize; 128];
    for byte in value.bytes() {
        counts[usize::from(byte)] += 1;
    }
    let entropy: f64 = counts
        .into_iter()
        .filter(|&count| count != 0)
        .map(|count| {
            let p = count as f64 / value.len() as f64;
            -p * p.log2()
        })
        .sum();
    // Plain words and lower-case release slugs are less ambiguous at a higher threshold.
    let threshold = if value
        .bytes()
        .any(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
    {
        3.5
    } else {
        4.2
    };
    entropy >= threshold
}

pub(super) fn secret_query(url: &Url) -> bool {
    url.query_pairs().any(|(key, value)| {
        credential_name(&key)
            || known_token(&key)
            || known_token(&value)
            || opaque_token(&value)
            || (value.is_empty() && opaque_token(&key))
    })
}

fn credential_arg(arg: &str) -> bool {
    let arg = arg.trim_matches(['\'', '"']);
    let (name, value) = arg.split_once('=').unwrap_or((arg, ""));
    if (arg.starts_with('-') || arg.contains('=')) && (name == "-k" || credential_name(name)) {
        return true;
    }
    // A plain URL can contain '=' in its password or query. Also handle --endpoint=URL.
    [arg, value]
        .into_iter()
        .filter(|item| item.contains("://"))
        .any(|item| {
            Url::parse(item).is_ok_and(|url| {
                !url.username().is_empty() || url.password().is_some() || secret_query(&url)
            })
        })
}

pub(super) fn validate_stdio_args(args: &[String]) -> DmcResult<()> {
    if args
        .iter()
        .any(|arg| known_token(arg) || arg.split_ascii_whitespace().any(credential_arg))
    {
        return Err(DmcError::invalid_params(
            "Stdio 参数不能包含明文凭据。请将密钥配置为加密 env 环境变量，保存至 credentials.enc。",
        ));
    }
    Ok(())
}
