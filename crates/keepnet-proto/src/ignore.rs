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
/// internals, trash folders and OS clutter, plus the folders an operating
/// system or package manager owns (system software, package databases and
/// caches, container image storage, application installs).
///
/// Everything here is hub-wide, so each pattern is written to match only
/// where it means something: absolute patterns are anchored at the wire root
/// (`/usr` is the Unix folder; a Windows wire path always starts with a drive
/// segment, so it can't collide) and the Windows ones start with `/*:/`, which
/// matches the drive segment of every drive. Folders where people keep their
/// own files (`/home`, `/srv`, `/mnt`, `/media`, `/opt`, `/data`, `/run/media`,
/// `/var/lib/docker/volumes`, `/Users`, `AppData\Roaming`) are not listed. A
/// root configured *below* a listed folder is still indexed: only entries
/// between the root and the entry are checked.
pub const DEFAULT_IGNORE: &[&str] = &[
    // Build output, caches, VCS internals, trash and clutter (anywhere).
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
    // Linux: system software and its package databases and caches. `/proc`,
    // `/sys` and `/dev` are also skipped as pseudo filesystems; they are here
    // for agents that can't read the mount table. `/run` is left out on
    // purpose: desktop systems mount removable disks under `/run/media`.
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/boot",
    "/proc",
    "/sys",
    "/dev",
    "/snap",
    "/swapfile",
    "/swap.img",
    "/var/cache",
    "/var/lib/dpkg",
    "/var/lib/apt",
    "/var/lib/rpm",
    "/var/lib/pacman",
    "/var/lib/snapd",
    "/var/lib/flatpak",
    "~/.local/share/flatpak",
    "/nix/store",
    "/home/linuxbrew/.linuxbrew",
    "lost+found/",
    // Container image and layer storage (Docker, Podman, containerd). Named
    // volumes (`/var/lib/docker/volumes`) hold user data and stay indexed.
    "/var/lib/docker/overlay2",
    "/var/lib/docker/overlay",
    "/var/lib/docker/image",
    "/var/lib/docker/containers",
    "/var/lib/docker/buildkit",
    "/var/lib/docker/aufs",
    "/var/lib/docker/btrfs",
    "/var/lib/docker/devicemapper",
    "/var/lib/docker/vfs",
    "/var/lib/docker/zfs",
    "/var/lib/containerd",
    "/var/lib/containers/storage/overlay*",
    "/var/lib/containers/storage/vfs*",
    "~/.local/share/containers/storage/overlay*",
    "~/.local/share/containers/storage/vfs*",
    // macOS: the system volume, system-wide state and caches, developer
    // tools, Homebrew, and the insides of application bundles (the `.app`
    // itself stays searchable). `/var` is a link to `/private/var`.
    "/System",
    "/private/var",
    "/Library/Caches",
    "/Library/Developer",
    "/Library/Frameworks",
    "/Library/Java",
    "/Library/Apple",
    "/opt/homebrew",
    "~/Library/Developer/Xcode/DerivedData",
    "~/Library/Developer/CoreSimulator",
    "/Applications/*.app/*",
    "/Applications/*/*.app/*",
    "~/Applications/*.app/*",
    "~/Applications/*/*.app/*",
    ".Spotlight-V100/",
    ".fseventsd/",
    ".DocumentRevisions-V100/",
    ".TemporaryItems/",
    ".Trashes/",
    // Windows: the OS, installed programs, machine-wide and per-user
    // application state, setup and recovery leftovers, and the paging files.
    // `*:` matches any drive segment (`/C:`, `/D:`). `AppData\Local` and
    // `LocalLow` hold per-user installs and caches (browser profiles, package
    // caches, store apps); `AppData\Roaming` is left indexed.
    "/*:/Windows/",
    "/*:/Windows.old/",
    "/*:/Program Files/",
    "/*:/Program Files (x86)/",
    "/*:/Program Files (Arm)/",
    "/*:/ProgramData/",
    "/*:/Recovery/",
    "/*:/$WinREAgent/",
    "/*:/$Windows.~*/",
    "/*:/$SysReset/",
    "/*:/$GetCurrent/",
    "/*:/Config.Msi/",
    "/*:/Users/*/AppData/Local/",
    "/*:/Users/*/AppData/LocalLow/",
    "/*:/pagefile.sys",
    "/*:/hiberfil.sys",
    "/*:/swapfile.sys",
];

/// The list a v0.1.0-rc1 hub started with. A hub that saved its list before
/// the OS-managed defaults existed is treated as having been offered exactly
/// these, so a default it deleted on purpose isn't added back (see the hub's
/// `index::settings::offer_new_defaults`).
pub const RC1_DEFAULT_IGNORE: &[&str] = &[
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
        // A path rule matches only a path exactly as deep as it (see below),
        // so most of a long default list is skipped by one comparison.
        let depth = crate::path::segments(path).count();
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
                    if (*dirs_only && !is_dir) || segments.len() != depth {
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
    if !pattern.contains(['*', '?']) {
        return pattern == text;
    }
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

    fn default_rules(home: &str, fold: bool) -> IgnoreRules {
        IgnoreRules::defaults(Some(home), fold)
    }

    #[test]
    fn rc1_defaults_are_a_prefix_of_the_current_ones() {
        assert_eq!(
            &DEFAULT_IGNORE[..RC1_DEFAULT_IGNORE.len()],
            RC1_DEFAULT_IGNORE
        );
        let mut seen = std::collections::HashSet::new();
        for p in DEFAULT_IGNORE {
            assert!(seen.insert(*p), "duplicate default {p:?}");
        }
        assert!(DEFAULT_IGNORE.len() < MAX_PATTERNS / 2);
    }

    #[test]
    fn linux_system_folders_are_ignored_and_user_folders_are_not() {
        let r = default_rules("/home/alice", false);
        for dir in [
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib32",
            "/lib64",
            "/libx32",
            "/boot",
            "/proc",
            "/sys",
            "/dev",
            "/snap",
            "/var/cache",
            "/var/lib/dpkg",
            "/var/lib/apt",
            "/var/lib/rpm",
            "/var/lib/pacman",
            "/var/lib/snapd",
            "/var/lib/flatpak",
            "/nix/store",
            "/home/linuxbrew/.linuxbrew",
            "/home/alice/.local/share/flatpak",
            "/mnt/data/lost+found",
            "/lost+found",
        ] {
            assert!(r.is_ignored(dir, true), "{dir} should be ignored");
        }
        for (path, is_dir) in [("/swapfile", false), ("/swap.img", false)] {
            assert!(r.is_ignored(path, is_dir), "{path}");
        }
        for dir in [
            "/",
            "/home",
            "/home/alice",
            "/home/alice/Documents",
            "/home/bob/.local/share/flatpak",
            "/srv",
            "/srv/usr",
            "/mnt",
            "/mnt/usr",
            "/media",
            "/opt",
            "/opt/app",
            "/data",
            "/data/lib",
            "/etc",
            "/tmp",
            "/var",
            "/var/lib",
            "/var/lib/mysql",
            "/var/log",
            "/var/www",
            "/var/backups",
            "/run",
            "/run/media",
            "/run/media/alice/disk",
            "/library",
            "/nix",
            "/usr2",
            "/lib-backup",
            "/var/lib/docker",
            "/var/lib/docker/volumes",
            "/var/lib/docker/volumes/data/_data",
            "/var/lib/containers",
            "/var/lib/containers/storage/volumes",
        ] {
            assert!(!r.is_ignored(dir, true), "{dir} should stay indexed");
        }
        // Case matters on Linux.
        assert!(!r.is_ignored("/Usr", true));
        assert!(
            r.is_ignored("/System", true),
            "the macOS folder, spelled as on macOS"
        );
        assert!(!r.is_ignored("/system", true));
    }

    #[test]
    fn a_root_below_an_ignored_folder_keeps_its_children() {
        // The matcher is exact-depth: only `/usr` itself is ignored, so the
        // walker (which checks a root's descendants, never the root) walks a
        // root such as `/usr/local/data`.
        let r = default_rules("/home/alice", false);
        assert!(r.is_ignored("/usr", true));
        assert!(!r.is_ignored("/usr/local", true));
        assert!(!r.is_ignored("/usr/local/data/reports", true));
        let r = default_rules("/Users/alice", true);
        assert!(r.is_ignored("/private/var", true));
        assert!(!r.is_ignored("/private/var/folders", true));
        assert!(!r.is_ignored("/private/var/folders/zz/T/keepnet-test/a", true));
    }

    #[test]
    fn container_storage_is_ignored_but_volumes_are_not() {
        let r = default_rules("/home/alice", false);
        for dir in [
            "/var/lib/docker/overlay2",
            "/var/lib/docker/overlay",
            "/var/lib/docker/image",
            "/var/lib/docker/containers",
            "/var/lib/docker/buildkit",
            "/var/lib/docker/aufs",
            "/var/lib/docker/btrfs",
            "/var/lib/docker/devicemapper",
            "/var/lib/docker/vfs",
            "/var/lib/docker/zfs",
            "/var/lib/containerd",
            "/var/lib/containers/storage/overlay",
            "/var/lib/containers/storage/overlay-images",
            "/var/lib/containers/storage/overlay-layers",
            "/var/lib/containers/storage/overlay-containers",
            "/var/lib/containers/storage/vfs",
            "/var/lib/containers/storage/vfs-layers",
            "/home/alice/.local/share/containers/storage/overlay",
            "/home/alice/.local/share/containers/storage/overlay-layers",
            "/home/alice/.local/share/containers/storage/vfs-images",
        ] {
            assert!(r.is_ignored(dir, true), "{dir}");
        }
        for dir in [
            "/var/lib/docker/volumes",
            "/var/lib/docker/overlay2/abc",
            "/home/alice/.local/share/containers/storage/volumes",
            "/home/alice/.local/share/containers",
            "/home/bob/.local/share/containers/storage/overlay",
        ] {
            // Deeper paths need no match (the walker never gets there), and
            // volumes and other users' homes are not covered.
            assert!(!r.is_ignored(dir, true), "{dir}");
        }
    }

    #[test]
    fn macos_system_and_application_folders() {
        let r = default_rules("/Users/alice", true);
        for dir in [
            "/System",
            "/system",
            "/usr",
            "/bin",
            "/sbin",
            "/private/var",
            "/Private/Var",
            "/Library/Caches",
            "/Library/Developer",
            "/Library/Frameworks",
            "/Library/Java",
            "/Library/Apple",
            "/opt/homebrew",
            "/Users/alice/Library/Caches",
            "/Users/alice/Library/Developer/Xcode/DerivedData",
            "/Users/alice/Library/Developer/CoreSimulator",
            "/Applications/Safari.app/Contents",
            "/Applications/Utilities/Terminal.app/Contents",
            "/Applications/Adobe Suite/Photoshop.app/Contents",
            "/Applications/safari.APP/contents",
            "/Users/alice/Applications/Tool.app/Contents",
            "/Users/alice/Applications/Group/Tool.app/Contents",
            "/Volumes/Backup/.Spotlight-V100",
            "/.fseventsd",
            "/.DocumentRevisions-V100",
            "/.TemporaryItems",
            "/.Trashes",
        ] {
            assert!(r.is_ignored(dir, true), "{dir}");
        }
        for dir in [
            "/",
            "/Users",
            "/Users/alice",
            "/Users/alice/Documents",
            "/Users/alice/Library",
            "/Users/alice/Library/Application Support",
            "/Users/alice/Library/Developer",
            "/Users/alice/Library/Developer/Xcode",
            "/Users/bob/Library/Caches",
            "/Library",
            "/Library/Fonts",
            "/Library/Application Support",
            "/Applications",
            // The app bundle itself stays searchable.
            "/Applications/Safari.app",
            "/Applications/Utilities",
            "/Applications/Utilities/Terminal.app",
            "/Applications/Utilities/Terminal.app/Contents/MacOS",
            "/Users/alice/Applications/Tool.app",
            "/opt",
            "/opt/local",
            "/Volumes",
            "/Volumes/Backup",
            "/Volumes/Backup/Projects",
            "/private",
            "/private/tmp",
            "/var",
            "/Users/alice/Documents/Something.app/Contents",
        ] {
            assert!(!r.is_ignored(dir, true), "{dir} should stay indexed");
        }
        // A plain file inside a bundle's top level is covered too.
        assert!(r.is_ignored("/Applications/Safari.app/Info.plist", false));
    }

    #[test]
    fn windows_system_and_program_folders() {
        let r = default_rules("/C:/Users/alice", true);
        for dir in [
            "/C:/Windows",
            "/c:/windows",
            "/D:/Windows",
            "/C:/Windows.old",
            "/C:/Program Files",
            "/C:/PROGRAM FILES",
            "/C:/Program Files (x86)",
            "/E:/Program Files (x86)",
            "/C:/Program Files (Arm)",
            "/C:/ProgramData",
            "/C:/Recovery",
            "/C:/$WinREAgent",
            "/C:/$Windows.~BT",
            "/C:/$Windows.~WS",
            "/C:/$SysReset",
            "/C:/$GetCurrent",
            "/C:/Config.Msi",
            "/C:/$Recycle.Bin",
            "/C:/System Volume Information",
            "/C:/Users/alice/AppData/Local",
            "/C:/Users/Bob/AppData/Local",
            "/D:/Users/alice/AppData/LocalLow",
            "/C:/Users/alice/appdata/local",
        ] {
            assert!(r.is_ignored(dir, true), "{dir}");
        }
        for file in [
            "/C:/pagefile.sys",
            "/C:/hiberfil.sys",
            "/C:/swapfile.sys",
            "/d:/PageFile.sys",
        ] {
            assert!(r.is_ignored(file, false), "{file}");
        }
        for dir in [
            "/",
            "/C:",
            "/C:/Users",
            "/C:/Users/alice",
            "/C:/Users/alice/Documents",
            "/C:/Users/alice/Desktop",
            "/C:/Users/alice/OneDrive",
            "/C:/Users/alice/AppData",
            "/C:/Users/alice/AppData/Roaming",
            "/C:/Users/alice/AppData/Local/Programs",
            "/C:/Data",
            "/C:/Data/Windows",
            "/C:/Work/Program Files",
            "/D:/Backups",
            "/D:/Backups/Windows",
            "/C:/WindowsBackup",
            "/C:/Program Files Archive",
            "/UNC/server/share/Windows",
        ] {
            // Deeper paths and look-alikes are not matched here.
            assert!(!r.is_ignored(dir, true), "{dir} should stay indexed");
        }
        // The Windows patterns don't match on other systems.
        assert!(!rules(&["/*:/Windows/"], false).is_ignored("/srv/Windows", true));
    }

    #[test]
    fn windows_patterns_cannot_hide_unix_data() {
        let r = default_rules("/home/alice", false);
        for dir in [
            "/home/alice/Windows",
            "/srv/Program Files",
            "/mnt/windows/Windows",
            "/mnt/c/Windows",
            "/Users/alice/AppData/Local",
            "/data/ProgramData",
        ] {
            assert!(!r.is_ignored(dir, true), "{dir}");
        }
    }

    #[test]
    fn unix_patterns_cannot_hide_windows_data() {
        let r = default_rules("/C:/Users/alice", true);
        for dir in [
            "/C:/usr",
            "/C:/bin",
            "/C:/lib",
            "/C:/System",
            "/C:/Applications/App.app/Contents",
            "/C:/opt/homebrew",
            "/C:/var/cache",
            "/C:/boot",
            "/C:/dev",
        ] {
            assert!(!r.is_ignored(dir, true), "{dir}");
        }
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
