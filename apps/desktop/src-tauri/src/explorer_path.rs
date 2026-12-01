//! Convert canonical DOS and UNC directory names to Explorer arguments.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};

pub(super) fn directory_arg(path: &OsStr) -> Result<Cow<'_, OsStr>, &'static str> {
    let Some(rest) = path.as_encoded_bytes().strip_prefix(br"\\?\") else {
        return Ok(Cow::Borrowed(path));
    };
    let unsupported = "系统文件管理器无法表示此目录路径。";
    let unc = rest.strip_prefix(br"UNC\");
    if unc.is_none() && !matches!(rest, [b'a'..=b'z' | b'A'..=b'Z', b':', b'\\', ..]) {
        return Err(unsupported);
    }
    let body = unc.unwrap_or(rest);
    if body
        .split(|&ch| ch == b'\\')
        .any(|s| matches!(s.last(), Some(b' ' | b'.')))
    {
        return Err(unsupported);
    }
    // SAFETY: body is a suffix of this OsStr split immediately after an ASCII backslash.
    let tail = unsafe { OsStr::from_encoded_bytes_unchecked(body) };
    if unc.is_some() {
        let mut arg = OsString::from(r"\\");
        arg.push(tail);
        return Ok(Cow::Owned(arg));
    }
    Ok(Cow::Borrowed(tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_directory_spelling_preserves_the_target() {
        for (input, expected) in [
            (r"\\?\C:\版本\mods", r"C:\版本\mods"),
            (r"\\?\UNC\server\share\worlds", r"\\server\share\worlds"),
            (r"C:\ordinary path", r"C:\ordinary path"),
        ] {
            assert_eq!(
                &*directory_arg(OsStr::new(input)).unwrap(),
                OsStr::new(expected)
            );
        }
        assert!(directory_arg(OsStr::new(r"\\?\C:\different.")).is_err());
        assert!(directory_arg(OsStr::new(r"\\?\Volume{example}\")).is_err());
    }
}
