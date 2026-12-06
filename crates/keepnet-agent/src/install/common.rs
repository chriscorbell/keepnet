//! Path and quoting helpers shared by the per-OS planners.
//!
//! Plans are pure and must be generated for any OS on any host, so paths are
//! handled as strings with the target OS's separator instead of `PathBuf`
//! joins (which would use the host's rules).

use super::Platform;
use anyhow::{Result, bail};
use std::path::Path;

/// A path as UTF-8 text. Service definitions are text files; a path that
/// isn't valid UTF-8 can't be written into them faithfully.
pub(crate) fn path_str(p: &Path) -> Result<String> {
    match p.to_str() {
        Some(s) => Ok(s.to_string()),
        None => bail!("the path {} is not valid UTF-8", p.display()),
    }
}

/// A path as text for `platform`'s service definitions. On Windows a
/// verbatim prefix (`\\?\C:\...`, which `canonicalize` produces) is dropped:
/// Task Scheduler and the service manager want the plain form.
pub(crate) fn platform_path(platform: Platform, p: &Path) -> Result<String> {
    let s = path_str(p)?;
    Ok(match platform {
        Platform::Windows => strip_verbatim(&s),
        _ => s,
    })
}

/// `\\?\C:\dir` becomes `C:\dir` and `\\?\UNC\server\share` becomes
/// `\\server\share`. Anything else is returned unchanged.
pub(crate) fn strip_verbatim(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 4 && rest.is_char_boundary(4) && rest[..4].eq_ignore_ascii_case("UNC\\") {
            return format!(r"\\{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
}

pub(crate) fn sep(platform: Platform) -> char {
    match platform {
        Platform::Windows => '\\',
        _ => '/',
    }
}

pub(crate) fn is_abs(platform: Platform, p: &str) -> bool {
    match platform {
        Platform::Windows => {
            let b = p.as_bytes();
            p.starts_with("\\\\")
                || (b.len() >= 3
                    && b[0].is_ascii_alphabetic()
                    && b[1] == b':'
                    && (b[2] == b'\\' || b[2] == b'/'))
        }
        _ => p.starts_with('/'),
    }
}

/// `base` + each of `parts`, separated with the target OS's separator.
pub(crate) fn join(platform: Platform, base: &str, parts: &[&str]) -> String {
    let s = sep(platform);
    let mut out = base.trim_end_matches(['/', '\\']).to_string();
    for part in parts {
        out.push(s);
        out.push_str(part);
    }
    out
}

/// The folder containing `p` (its text up to the last separator).
pub(crate) fn parent(platform: Platform, p: &str) -> String {
    let cut = match platform {
        Platform::Windows => p.rfind(['\\', '/']),
        _ => p.rfind('/'),
    };
    match cut {
        Some(0) => "/".to_string(),
        Some(i) => p[..i].to_string(),
        None => String::new(),
    }
}

/// True for places a binary is likely to be deleted from or moved out of
/// later: the service would then silently stop starting.
pub(crate) fn looks_temporary(p: &str) -> bool {
    let n = p.replace('\\', "/").to_lowercase();
    n.starts_with("/tmp/")
        || n.starts_with("/var/tmp/")
        || n.starts_with("/dev/shm/")
        || n.starts_with("/private/tmp/")
        || n.starts_with("/private/var/folders/")
        || n.contains("/downloads/")
        || n.contains("/temp/")
}

/// Quotes one word of a systemd `ExecStart=` line. systemd splits on
/// whitespace, understands double quotes and backslash escapes, and expands
/// `%` specifiers and `$` variables even inside quotes.
pub(crate) fn systemd_word(s: &str) -> Result<String> {
    if s.chars().any(|c| c.is_control()) {
        bail!("the value {s:?} contains a control character");
    }
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@".contains(c));
    if plain {
        return Ok(s.to_string());
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(out)
}

pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Wraps a Windows path or value in double quotes for a command line.
pub(crate) fn win_quote(s: &str) -> Result<String> {
    if s.contains('"') || s.chars().any(|c| c.is_control()) {
        bail!("the value {s:?} can't be quoted for a Windows command line");
    }
    Ok(format!("\"{s}\""))
}

/// A login name that is safe to write into a unit file.
pub(crate) fn valid_unix_user(name: &str) -> bool {
    let body = name.strip_suffix('$').unwrap_or(name);
    let mut chars = body.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || "_.-@".contains(c))
}
