//! Filesystem entries and volumes, as reported by agents and shown in the UI.

use serde::{Deserialize, Serialize};

/// What a directory entry is. For a symlink this is the kind of its target
/// (see [`FileEntry::is_symlink`]); a dangling link is [`EntryKind::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
    /// Devices, sockets, FIFOs, dangling links and anything else.
    Other,
    /// A kind from a newer peer. Treat like `Other`; never sent.
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

/// A coarse file type used for icons, the "kind" column and search filters.
/// Derived from the name with [`FileCategory::from_name`], so the agent, hub
/// and UI agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum FileCategory {
    Folder,
    Image,
    Video,
    Audio,
    Document,
    Code,
    Archive,
    Other,
    /// A category from a newer peer. Treat like `Other`; never sent.
    #[doc(hidden)]
    #[serde(other)]
    #[cfg_attr(feature = "ts", ts(skip))]
    Unknown,
}

impl FileCategory {
    /// Classifies an entry by kind and file extension (case-insensitive).
    pub fn from_name(name: &str, kind: EntryKind) -> Self {
        if kind == EntryKind::Dir {
            return FileCategory::Folder;
        }
        let ext = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
            _ => return FileCategory::Other,
        };
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "avif" | "heic" | "heif" | "bmp" | "tif"
            | "tiff" | "svg" | "ico" | "psd" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng"
            | "orf" | "rw2" | "raf" | "srw" | "pef" | "jxl" => FileCategory::Image,
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg"
            | "m2ts" | "mts" | "ts" | "3gp" | "ogv" => FileCategory::Video,
            "mp3" | "m4a" | "aac" | "flac" | "wav" | "ogg" | "oga" | "opus" | "wma" | "aiff"
            | "aif" | "alac" => FileCategory::Audio,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
            | "rtf" | "txt" | "md" | "markdown" | "csv" | "tsv" | "epub" | "pages" | "numbers"
            | "key" => FileCategory::Document,
            "rs" | "js" | "mjs" | "cjs" | "jsx" | "tsx" | "py" | "rb" | "go" | "java" | "kt"
            | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "swift" | "php" | "sh" | "bash" | "zsh"
            | "fish" | "ps1" | "lua" | "sql" | "html" | "htm" | "css" | "scss" | "json"
            | "yaml" | "yml" | "toml" | "xml" | "ini" | "conf" | "cfg" | "dockerfile" | "vue"
            | "svelte" | "zig" | "nix" | "ex" | "exs" | "hs" | "ml" | "scala" | "dart" | "r"
            | "pl" => FileCategory::Code,
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "7z" | "rar" | "iso" | "dmg"
            | "deb" | "rpm" | "apk" | "jar" | "cab" | "lz" | "lzma" => FileCategory::Archive,
            _ => FileCategory::Other,
        }
    }
}

/// One entry in a folder listing, or the result of a stat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileEntry {
    /// The final path segment. On Windows drive roots this is like `C:`.
    pub name: String,
    /// Absolute wire path (see [`crate::path`]), e.g. `/home/user/a.txt` or
    /// `/C:/Users/user/a.txt`.
    pub path: String,
    pub kind: EntryKind,
    pub category: FileCategory,
    /// Size in bytes (0 for folders).
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub size: u64,
    /// Last modification time, Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub mtime_ms: Option<i64>,
    /// The entry is a symbolic link; `kind`, `size` and `mtime_ms` describe
    /// its target.
    #[serde(default, skip_serializing_if = "is_false")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub is_symlink: bool,
    /// The link target as stored in the link, when `is_symlink`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub link_target: Option<String>,
    /// Dotfile on Unix, hidden attribute on Windows.
    #[serde(default, skip_serializing_if = "is_false")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub hidden: bool,
    /// The agent can't read this entry (listing succeeded, open won't).
    #[serde(default, skip_serializing_if = "is_false")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub unreadable: bool,
}

impl FileEntry {
    /// Convenience constructor that fills `category` from the name.
    pub fn new(
        name: impl Into<String>,
        path: impl Into<String>,
        kind: EntryKind,
        size: u64,
    ) -> Self {
        let name = name.into();
        let category = FileCategory::from_name(&name, kind);
        Self {
            name,
            path: path.into(),
            kind,
            category,
            size,
            mtime_ms: None,
            is_symlink: false,
            link_target: None,
            hidden: false,
            unreadable: false,
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A folder worth a shortcut on a node: its user's home, a well-known user
/// folder, or one from the agent config's `places`. Mounted volumes and
/// shares are not places; they come from [`Volume`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Place {
    /// Display name: "Home", "Documents", or the config entry's `name`.
    pub name: String,
    /// Wire path of the folder.
    pub path: String,
    pub kind: PlaceKind,
}

/// What a [`Place`] is, for its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PlaceKind {
    Home,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Custom,
}

/// What the Details pane shows about one file or folder beyond its
/// [`FileEntry`]. Every field is optional: an agent fills what its OS and
/// filesystem report and leaves the rest out.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct EntryDetails {
    /// Creation (birth) time, Unix milliseconds, where the filesystem keeps
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub created_ms: Option<i64>,
    /// The owning user's name (Unix: from the uid, or the uid as a number
    /// when it has no name; Windows: the owner account when it can be read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub owner: Option<String>,
    /// The owning group's name (Unix only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub group: Option<String>,
    /// Unix permission bits (`0o644` is 420); not set on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub mode: Option<u32>,
    /// The read-only attribute (Windows) or no write permission for anyone
    /// (Unix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub read_only: Option<bool>,
    /// For a folder: how many entries it holds directly (hidden ones
    /// included). Not set for a folder the agent may not open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub item_count: Option<u64>,
    /// For an image: its width in pixels, read from the file's header (never
    /// by decoding it). Not set when the format isn't recognized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub width: Option<u32>,
    /// For an image: its height in pixels (see `width`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub height: Option<u32>,
}

/// A mounted filesystem or drive on a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Volume {
    /// Wire path of the mount point: `/`, `/home`, `/C:`.
    pub mount_point: String,
    /// Display label (volume label, or the mount point when there is none).
    pub label: String,
    /// Filesystem type as the OS reports it (`ext4`, `apfs`, `NTFS`, ...).
    pub fs_type: String,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub total_bytes: u64,
    /// Bytes available to the agent's user.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub free_bytes: u64,
    /// `total_bytes - free_bytes` as the OS counts it.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub used_bytes: u64,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub read_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories() {
        assert_eq!(
            FileCategory::from_name("a.JPG", EntryKind::File),
            FileCategory::Image
        );
        assert_eq!(
            FileCategory::from_name("clip.webm", EntryKind::File),
            FileCategory::Video
        );
        assert_eq!(
            FileCategory::from_name("x.tar.gz", EntryKind::File),
            FileCategory::Archive
        );
        assert_eq!(
            FileCategory::from_name("photos.jpg", EntryKind::Dir),
            FileCategory::Folder
        );
        assert_eq!(
            FileCategory::from_name(".bashrc", EntryKind::File),
            FileCategory::Other
        );
        assert_eq!(
            FileCategory::from_name("README", EntryKind::File),
            FileCategory::Other
        );
        assert_eq!(
            FileCategory::from_name("main.rs", EntryKind::File),
            FileCategory::Code
        );
    }

    #[test]
    fn entry_round_trip_and_defaults() {
        let mut e = FileEntry::new("a.mp4", "/srv/data/a.mp4", EntryKind::File, 42);
        e.mtime_ms = Some(1_700_000_000_000);
        let json = serde_json::to_string(&e).unwrap();
        assert!(
            !json.contains("is_symlink"),
            "false flags are omitted: {json}"
        );
        let back: FileEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(back, e);
        // A newer peer's unknown kind decodes as Other.
        let odd: EntryKind = serde_json::from_str("\"whiteout\"").unwrap();
        assert_eq!(odd, EntryKind::Unknown);
    }
}
