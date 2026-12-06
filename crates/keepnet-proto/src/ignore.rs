//! Ignore patterns for the index. The hub stores the list and validates
//! edits; the agent applies it while walking and watching. Ignored entries are
//! neither indexed nor searchable. Browsing them still works.
//!
//! Syntax, one pattern per line:
//!
//! - Blank lines and lines starting with `#` are skipped.
//! - A trailing `/` makes the pattern match folders only.
//! - A pattern without `/` matches an entry *name* anywhere:
//!   `node_modules/`, `*.tmp`, `.DS_Store`.
//! - A pattern starting with `/` matches a full wire path: `/srv/data/scratch`,
//!   `/C:/Windows/Temp`.
//! - A pattern starting with `~/` matches a path under the agent user's home
//!   folder: `~/Library/Caches`.
//! - `*` matches any run of characters within one path segment, `?` one
//!   character. There is no `**`.
//!
//! An ignored folder is not descended into, so everything below it is
//! ignored too. Matching is case-insensitive on Windows and macOS agents and
//! case-sensitive elsewhere.

/// The ignore list a new hub starts with: build output, caches, VCS
/// internals, trash folders and OS clutter.
pub const DEFAULT_IGNORE: &[&str] = &[
    "node_modules/",
    ".git/",
    ".hg/",
    ".svn/",
    "target/",
    "__pycache__/",
    ".cache/",
    ".pytest_cache/",
    ".mypy_cache/",
    ".tox/",
    ".gradle/",
    ".next/",
    ".venv/",
    ".Trash-*/",
    ".keepnet-trash/",
    ".keepnet-partial*",
    "~/Library/Caches",
    "$Recycle.Bin/",
    "System Volume Information/",
    ".DS_Store",
    "Thumbs.db",
];

/// Most patterns in one list.
pub const MAX_PATTERNS: usize = 500;
/// Longest pattern, in bytes.
pub const MAX_PATTERN_LEN: usize = 1024;

/// Checks one pattern; the error says what is wrong in plain words.
pub fn validate_pattern(pattern: &str) -> Result<(), String> {
    parse(pattern, None, false).map(|_| ())
}

/// Validates a whole list (length limits plus every pattern). Blank lines
/// and comments are allowed and skipped.
pub fn validate_list(patterns: &[String]) -> Result<(), String> {
    if patterns.len() > MAX_PATTERNS {
        return Err(format!("at most {MAX_PATTERNS} patterns"));
    }
    for p in patterns {
        validate_pattern(p).map_err(|e| format!("{p:?}: {e}"))?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum Rule {
    /// Matches an entry name.
    Name { glob: String, dirs_only: bool },
    /// Matches a full wire path, segment by segment.
    Path {
        segments: Vec<String>,
        dirs_only: bool,
    },
}

/// Parses one pattern. `None` for blank lines and comments. `~/` patterns
/// need `home` (a wire path); without one they never match.
fn parse(raw: &str, home: Option<&str>, fold: bool) -> Result<Option<Rule>, String> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    if line.len() > MAX_PATTERN_LEN {
        return Err(format!("longer than {MAX_PATTERN_LEN} bytes"));
    }
    if line.contains('\0') {
        return Err("contains a NUL byte".into());
    }
    if line.contains("**") {
        return Err(
            "'**' isn't supported; a folder pattern already covers everything below it".into(),
        );
    }
    let (body, dirs_only) = match line.strip_suffix('/') {
        Some(b) => (b, true),
        None => (line, false),
    };
    if body.is_empty() || body == "~" {
        return Err("matches nothing (or everything)".into());
    }
    let norm = |s: &str| {
        if fold {
            s.to_lowercase()
        } else {
            s.to_string()
        }
    };
    if let Some(rest) = body.strip_prefix("~/") {
        let segs = split_segments(rest)?;
        let Some(home) = home else {
            // Valid, but this agent has no home folder to anchor it.
            return Ok(Some(Rule::Path {
                segments: vec!["\0".into()],
                dirs_only,
            }));
        };
        let mut segments: Vec<String> = home
            .split('/')
            .filter(|s| !s.is_empty())
            .map(norm)
            .collect();
        segments.extend(segs.iter().map(|s| norm(s)));
        return Ok(Some(Rule::Path {
            segments,
            dirs_only,
        }));
    }
    if let Some(rest) = body.strip_prefix('/') {
        let segs = split_segments(rest)?;
        return Ok(Some(Rule::Path {
            segments: segs.iter().map(|s| norm(s)).collect(),
            dirs_only,
        }));
    }
    if body.contains('/') {
        return Err(
            "a pattern with '/' must start with '/' (a full path) or '~/' (under the home folder)"
                .into(),
        );
    }
    if body == "." || body == ".." {
        return Err("'.' and '..' aren't entry names".into());
    }
    Ok(Some(Rule::Name {
        glob: norm(body),
        dirs_only,
    }))
}

fn split_segments(rest: &str) -> Result<Vec<&str>, String> {
    let segs: Vec<&str> = rest.split('/').collect();
    if segs.iter().any(|s| s.is_empty()) {
        return Err("has an empty path segment ('//')".into());
    }
    if segs.iter().any(|s| *s == "." || *s == "..") {
        return Err("'.' and '..' segments aren't allowed".into());
    }
    Ok(segs)
}

/// A compiled ignore list.
#[derive(Debug, Clone, Default)]
pub struct IgnoreRules {
    rules: Vec<Rule>,
    fold: bool,
}

impl IgnoreRules {
    /// Compiles `patterns`. `home` is the agent user's home folder as a wire
    /// path (for `~/` patterns). `case_insensitive` should be true on Windows
    /// and macOS. Invalid patterns are an error.
    pub fn new(
        patterns: &[String],
        home: Option<&str>,
        case_insensitive: bool,
    ) -> Result<Self, String> {
        let mut rules = Vec::new();
        for p in patterns {
            if let Some(r) = parse(p, home, case_insensitive).map_err(|e| format!("{p:?}: {e}"))? {
                rules.push(r);
            }
        }
        Ok(Self {
            rules,
            fold: case_insensitive,
        })
    }

    /// Like [`IgnoreRules::new`] but skips invalid patterns instead of
    /// failing (an agent applying a list from an older or newer hub).
    pub fn lenient(patterns: &[String], home: Option<&str>, case_insensitive: bool) -> Self {
        let rules = patterns
            .iter()
            .filter_map(|p| parse(p, home, case_insensitive).ok().flatten())
            .collect();
        Self {
            rules,
            fold: case_insensitive,
        }
    }

    /// The compiled defaults ([`DEFAULT_IGNORE`]).
    pub fn defaults(home: Option<&str>, case_insensitive: bool) -> Self {
        let list: Vec<String> = DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect();
        Self::lenient(&list, home, case_insensitive)
    }

    /// True when the entry at canonical wire path `path` is ignored. `is_dir`
    /// is whether it is a folder (folder-only patterns need it).
    pub fn is_ignored(&self, path: &str, is_dir: bool) -> bool {
        if self.rules.is_empty() || path == "/" {
            return false;
        }
        let folded;
        let path = if self.fold {
            folded = path.to_lowercase();
            folded.as_str()
        } else {
            path
        };
        let name = crate::path::file_name(path);
        for rule in &self.rules {
            match rule {
                Rule::Name { glob, dirs_only } => {
                    if (!*dirs_only || is_dir) && glob_match(glob, name) {
                        return true;
                    }
                }
                Rule::Path {
                    segments,
                    dirs_only,
                } => {
                    if *dirs_only && !is_dir {
                        continue;
                    }
                    let mut it = crate::path::segments(path);
                    let mut all = true;
                    for pat in segments {
                        match it.next() {
                            Some(seg) if glob_match(pat, seg) => {}
                            _ => {
                                all = false;
                                break;
                            }
                        }
                    }
                    // Exactly as deep: the walker never descends into an
                    // ignored folder, so deeper paths need no match.
                    if all && it.next().is_none() {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// Wildcard match of one segment: `*` any run, `?` one character.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(list: &[&str], fold: bool) -> IgnoreRules {
        let v: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        IgnoreRules::new(&v, Some("/home/me"), fold).unwrap()
    }

    #[test]
    fn defaults_are_valid() {
        let v: Vec<String> = DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect();
        validate_list(&v).unwrap();
    }

    #[test]
    fn name_patterns() {
        let r = rules(&["node_modules/", "*.tmp", ".DS_Store", "cache?"], false);
        assert!(r.is_ignored("/a/node_modules", true));
        assert!(!r.is_ignored("/a/node_modules", false), "folders only");
        assert!(r.is_ignored("/a/b/x.tmp", false));
        assert!(r.is_ignored("/a/.DS_Store", false));
        assert!(r.is_ignored("/a/cache1", true));
        assert!(!r.is_ignored("/a/cache12", true));
        assert!(!r.is_ignored("/a/notes.txt", false));
        assert!(!r.is_ignored("/", true));
    }

    #[test]
    fn path_patterns() {
        let r = rules(
            &["/srv/data/scratch", "~/Library/Caches", "/C:/Win*/Temp/"],
            false,
        );
        assert!(r.is_ignored("/srv/data/scratch", true));
        assert!(!r.is_ignored("/srv/data/scratch2", true));
        assert!(!r.is_ignored("/srv/data", true));
        assert!(r.is_ignored("/home/me/Library/Caches", true));
        assert!(!r.is_ignored("/home/you/Library/Caches", true));
        assert!(r.is_ignored("/C:/Windows/Temp", true));
        assert!(!r.is_ignored("/C:/Windows/Temp", false));
    }

    #[test]
    fn case_folding() {
        let r = rules(&["$Recycle.Bin/", "/C:/Temp"], true);
        assert!(r.is_ignored("/C:/$RECYCLE.BIN", true));
        assert!(r.is_ignored("/c:/temp", true));
        let r = rules(&["Thumbs.db"], false);
        assert!(!r.is_ignored("/x/thumbs.db", false));
    }

    #[test]
    fn home_patterns_without_home_never_match() {
        let v = vec!["~/Library/Caches".to_string()];
        let r = IgnoreRules::new(&v, None, false).unwrap();
        assert!(!r.is_ignored("/Library/Caches", true));
    }

    #[test]
    fn invalid_patterns() {
        for bad in [
            "a/b", "/a//b", "/a/../b", "**/x", "/", "~", "~/", ".", "..", "x\0",
        ] {
            assert!(validate_pattern(bad).is_err(), "{bad:?}");
        }
        for ok in ["# comment", "", "  ", "*.log", "/srv/x/", "~/x"] {
            assert!(validate_pattern(ok).is_ok(), "{ok:?}");
        }
        let many: Vec<String> = (0..=MAX_PATTERNS).map(|i| format!("x{i}")).collect();
        assert!(validate_list(&many).is_err());
    }

    #[test]
    fn lenient_skips_bad_patterns() {
        let v = vec!["a/b".to_string(), "*.tmp".to_string()];
        assert!(IgnoreRules::new(&v, None, false).is_err());
        let r = IgnoreRules::lenient(&v, None, false);
        assert!(r.is_ignored("/x.tmp", false));
    }

    #[test]
    fn globs() {
        assert!(glob_match("*", ""));
        assert!(glob_match("a*c", "abbbc"));
        assert!(glob_match("a*c*", "acx"));
        assert!(!glob_match("a*c", "ab"));
        assert!(glob_match("?b", "ab"));
        assert!(glob_match(".Trash-*", ".Trash-1000"));
        assert!(glob_match(".keepnet-partial*", ".keepnet-partial-3f2a"));
    }
}
