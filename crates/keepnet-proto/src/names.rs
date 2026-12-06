//! File and folder name rules shared by the hub (early, friendly errors) and
//! the agent (the real check).
//!
//! - [`validate_name`]: is this a usable single path segment on the node's OS?
//! - [`numbered_name`]: the "keep both" name, `report (1).pdf`.
//! - [`is_internal_name`]: names Keepnet keeps for itself (`.keepnet-trash`,
//!   `.keepnet-partial-*`). Users can't create, rename to, or upload them.

/// Folder that holds trashed items, at a volume root, a home folder or a
/// configured trash root.
pub const TRASH_DIR_NAME: &str = ".keepnet-trash";
/// Prefix of partial files and folders that become real once complete.
pub const PARTIAL_PREFIX: &str = ".keepnet-partial";
/// Longest name in bytes (the common filesystem limit).
pub const MAX_NAME_BYTES: usize = 255;

/// True for names Keepnet reserves: `.keepnet-trash` and anything starting
/// with `.keepnet-partial` (compared case-insensitively, so a
/// case-insensitive filesystem can't be used to sneak one in).
pub fn is_internal_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == TRASH_DIR_NAME || lower.starts_with(PARTIAL_PREFIX)
}

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Checks a new file or folder name (one path segment). `windows` applies
/// the Windows rules too (forbidden characters, reserved device names, no
/// trailing dot or space). The error is a plain sentence for the UI.
pub fn validate_name(name: &str, windows: bool) -> Result<(), String> {
    if name.is_empty() || name.trim().is_empty() {
        return Err("The name can't be empty.".into());
    }
    if name == "." || name == ".." {
        return Err("\".\" and \"..\" aren't usable names.".into());
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(format!(
            "The name is too long (at most {MAX_NAME_BYTES} bytes)."
        ));
    }
    if name.contains('/') || name.contains('\0') {
        return Err("Names can't contain \"/\".".into());
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("Names can't contain control characters.".into());
    }
    if is_internal_name(name) {
        return Err(format!("\"{name}\" is reserved for Keepnet."));
    }
    if windows {
        if let Some(c) = name
            .chars()
            .find(|c| matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        {
            return Err(format!("Windows doesn't allow \"{c}\" in names."));
        }
        if name.ends_with('.') || name.ends_with(' ') {
            return Err("Windows doesn't allow names that end with a dot or a space.".into());
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end();
        if WINDOWS_RESERVED
            .iter()
            .any(|r| r.eq_ignore_ascii_case(stem))
        {
            return Err(format!("\"{stem}\" is a reserved name on Windows."));
        }
    }
    Ok(())
}

/// Compound extensions kept together by [`numbered_name`].
const COMPOUND_EXTENSIONS: &[&str] = &[".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"];

/// The `n`th "keep both" variant of `name`: `report.pdf` becomes
/// `report (1).pdf`, `photos` becomes `photos (1)`, `.bashrc` becomes
/// `.bashrc (1)`, and `backup.tar.gz` becomes `backup (1).tar.gz`. Folders
/// (`is_dir`) never split off an extension.
pub fn numbered_name(name: &str, n: u32, is_dir: bool) -> String {
    if is_dir {
        return format!("{name} ({n})");
    }
    let lower = name.to_ascii_lowercase();
    if let Some(ext) = COMPOUND_EXTENSIONS
        .iter()
        .find(|e| lower.ends_with(*e) && lower.len() > e.len())
    {
        let split = name.len() - ext.len();
        return format!("{} ({n}){}", &name[..split], &name[split..]);
    }
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated() {
        for ok in ["a.txt", "Report 2024.pdf", ".bashrc", "日本語", "a b"] {
            assert!(validate_name(ok, true).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "  ",
            ".",
            "..",
            "a/b",
            "a\0b",
            "a\nb",
            ".keepnet-trash",
            ".Keepnet-Partial-x",
        ] {
            assert!(validate_name(bad, false).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"x".repeat(256), false).is_err());
        // Windows-only rules.
        for bad in [
            "a:b",
            "a\\b",
            "what?",
            "trailing.",
            "trailing ",
            "CON",
            "nul.txt",
            "Com1",
        ] {
            assert!(validate_name(bad, true).is_err(), "{bad:?}");
            assert!(validate_name(bad, false).is_ok(), "{bad:?} is fine on Unix");
        }
        assert!(validate_name("console.txt", true).is_ok());
    }

    #[test]
    fn numbered_names() {
        assert_eq!(numbered_name("report.pdf", 1, false), "report (1).pdf");
        assert_eq!(numbered_name("photos", 2, true), "photos (2)");
        assert_eq!(numbered_name("v1.2", 1, true), "v1.2 (1)");
        assert_eq!(numbered_name(".bashrc", 1, false), ".bashrc (1)");
        assert_eq!(numbered_name("README", 3, false), "README (3)");
        assert_eq!(
            numbered_name("backup.tar.gz", 1, false),
            "backup (1).tar.gz"
        );
        assert_eq!(numbered_name("a.b.c", 1, false), "a.b (1).c");
    }

    #[test]
    fn internal_names() {
        assert!(is_internal_name(".keepnet-trash"));
        assert!(is_internal_name(".keepnet-partial-abc"));
        assert!(is_internal_name(".KEEPNET-TRASH"));
        assert!(!is_internal_name(".keepnet-trash2"));
        assert!(!is_internal_name("keepnet-trash"));
    }
}
