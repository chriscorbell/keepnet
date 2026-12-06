//! Wire paths and locations.
//!
//! Every path on the wire is an absolute, `/`-separated "wire path":
//!
//! - Unix: the native absolute path, e.g. `/home/user/a.txt`.
//! - Windows: the drive letter becomes the first segment, upper-cased:
//!   `C:\Users\me\a.txt` is `/C:/Users/me/a.txt`, and the drive root `C:\`
//!   is `/C:`. UNC paths `\\server\share\x` are `/UNC/server/share/x`.
//!   On a Windows node the wire root `/` is a virtual folder listing drives.
//!
//! Canonical wire paths start with `/`, have no empty, `.` or `..` segments,
//! no trailing slash (except the root `/`), and no NUL bytes.
//!
//! A [`Location`] is a node name plus a wire path, written `node:/path`.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Why a path or location was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    NotAbsolute,
    /// Contains `.` or `..` segments.
    Traversal,
    /// Contains a NUL byte or another forbidden character.
    InvalidCharacter,
    /// Not a valid `node:/path` location.
    InvalidLocation,
    /// Invalid node name (see [`validate_node_name`]).
    InvalidNodeName,
    /// Wire path can't be expressed as a native Windows path (e.g. `/`).
    NotAWindowsPath,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            PathError::NotAbsolute => "path must be absolute and start with '/'",
            PathError::Traversal => "path must not contain '.' or '..' segments",
            PathError::InvalidCharacter => "path contains a forbidden character",
            PathError::InvalidLocation => "location must look like node:/path",
            PathError::InvalidNodeName => {
                "node names use 1-63 lowercase letters, digits and '-', not starting or ending with '-'"
            }
            PathError::NotAWindowsPath => "path has no Windows equivalent",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PathError {}

/// Validates and canonicalizes a wire path: collapses repeated slashes,
/// strips a trailing slash, upper-cases a Windows drive letter, and rejects
/// relative paths, `.`/`..` segments and NUL bytes.
pub fn normalize(path: &str) -> Result<String, PathError> {
    if !path.starts_with('/') {
        return Err(PathError::NotAbsolute);
    }
    if path.contains('\0') {
        return Err(PathError::InvalidCharacter);
    }
    let mut out = String::with_capacity(path.len());
    for (i, seg) in path.split('/').filter(|s| !s.is_empty()).enumerate() {
        if seg == "." || seg == ".." {
            return Err(PathError::Traversal);
        }
        out.push('/');
        if i == 0 && is_drive_segment(seg) {
            out.push(seg.as_bytes()[0].to_ascii_uppercase() as char);
            out.push(':');
        } else {
            out.push_str(seg);
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    Ok(out)
}

/// True for a Windows drive segment like `C:` (any letter case).
pub fn is_drive_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Joins a canonical wire path and a single entry name.
pub fn join(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// The parent of a canonical wire path, or `None` for `/`.
pub fn parent(path: &str) -> Option<&str> {
    if path == "/" {
        return None;
    }
    match path.rfind('/') {
        Some(0) => Some("/"),
        Some(i) => Some(&path[..i]),
        None => None,
    }
}

/// The last segment of a canonical wire path (`""` for `/`).
pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}

/// Iterates the segments of a canonical wire path (none for `/`).
pub fn segments(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|s| !s.is_empty())
}

/// Returns true if `name` is usable as a single entry name on the wire.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// Converts a native Windows path to a wire path. Pure string logic, so it
/// can be tested on any OS.
///
/// Accepts `C:\x`, `c:/x`, `\\?\C:\x`, `\\server\share\x` and
/// `\\?\UNC\server\share\x`. Returns `None` for relative or drive-relative
/// paths like `x\y` or `C:x`.
pub fn windows_to_wire(native: &str) -> Option<String> {
    let p = native.replace('\\', "/");
    let p = if let Some(rest) = p.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = p.strip_prefix("//?/") {
        rest.to_string()
    } else {
        p
    };
    if let Some(rest) = p.strip_prefix("//") {
        // UNC: //server/share/...
        let mut segs = rest.split('/').filter(|s| !s.is_empty());
        let server = segs.next()?;
        let share = segs.next()?;
        let mut out = format!("/UNC/{server}/{share}");
        for s in segs {
            out.push('/');
            out.push_str(s);
        }
        return normalize(&out).ok();
    }
    let b = p.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let rest = &p[2..];
        if !rest.is_empty() && !rest.starts_with('/') {
            return None; // drive-relative, like C:foo
        }
        return normalize(&format!("/{}{}", &p[..2], rest)).ok();
    }
    None
}

/// Converts a canonical wire path to a native Windows path: `/C:/x` becomes
/// `C:\x`, `/C:` becomes `C:\`, `/UNC/server/share/x` becomes
/// `\\server\share\x`. Fails for `/` (the virtual drive list) and for paths
/// whose first segment is neither a drive nor `UNC`.
pub fn wire_to_windows(wire: &str) -> Result<String, PathError> {
    let wire = normalize(wire)?;
    let mut segs = segments(&wire);
    let first = segs.next().ok_or(PathError::NotAWindowsPath)?;
    let rest: Vec<&str> = segs.collect();
    if rest
        .iter()
        .any(|s| s.contains(['\\', ':', '*', '?', '"', '<', '>', '|']))
    {
        return Err(PathError::InvalidCharacter);
    }
    if is_drive_segment(first) {
        Ok(format!("{first}\\{}", rest.join("\\")))
    } else if first == "UNC" && rest.len() >= 2 {
        Ok(format!("\\\\{}", rest.join("\\")))
    } else {
        Err(PathError::NotAWindowsPath)
    }
}

/// Validates a node name: 1-63 characters of `a-z`, `0-9` and `-`, not
/// starting or ending with `-`.
pub fn validate_node_name(name: &str) -> Result<(), PathError> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(PathError::InvalidNodeName)
    }
}

/// Turns a hostname (or any label) into a valid node name, e.g.
/// `"My-PC.local"` becomes `"my-pc-local"`. Returns `"node"` if nothing usable
/// remains.
pub fn slugify_node_name(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let mut out: String = out.trim_matches('-').chars().take(63).collect();
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "node".to_string()
    } else {
        out
    }
}

/// A node plus a canonical wire path, written `node:/path`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Location {
    pub node: String,
    pub path: String,
}

impl Location {
    pub fn new(node: impl Into<String>, path: &str) -> Result<Self, PathError> {
        let node = node.into();
        validate_node_name(&node)?;
        Ok(Self {
            node,
            path: normalize(path)?,
        })
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.node, self.path)
    }
}

impl std::str::FromStr for Location {
    type Err = PathError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (node, path) = s.split_once(':').ok_or(PathError::InvalidLocation)?;
        if !path.starts_with('/') {
            return Err(PathError::InvalidLocation);
        }
        Location::new(node, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rules() {
        assert_eq!(normalize("/").unwrap(), "/");
        assert_eq!(normalize("//a//b/").unwrap(), "/a/b");
        assert_eq!(normalize("/c:/Users").unwrap(), "/C:/Users");
        assert_eq!(normalize("/C:/").unwrap(), "/C:");
        assert_eq!(normalize("/a/c:/x").unwrap(), "/a/c:/x");
        assert_eq!(normalize("a/b"), Err(PathError::NotAbsolute));
        assert_eq!(normalize("/a/../b"), Err(PathError::Traversal));
        assert_eq!(normalize("/a/./b"), Err(PathError::Traversal));
        assert_eq!(normalize("/a\0b"), Err(PathError::InvalidCharacter));
        assert_eq!(normalize("/a/b..c").unwrap(), "/a/b..c");
    }

    #[test]
    fn join_parent_name() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(parent("/a/b"), Some("/a"));
        assert_eq!(parent("/a"), Some("/"));
        assert_eq!(parent("/"), None);
        assert_eq!(file_name("/a/b.txt"), "b.txt");
        assert_eq!(file_name("/"), "");
        assert_eq!(segments("/C:/x").collect::<Vec<_>>(), vec!["C:", "x"]);
        assert!(is_valid_name("a b.txt"));
        assert!(!is_valid_name("a/b"));
        assert!(!is_valid_name(".."));
    }

    #[test]
    fn windows_paths() {
        assert_eq!(
            windows_to_wire(r"C:\Users\me\a.txt").unwrap(),
            "/C:/Users/me/a.txt"
        );
        assert_eq!(windows_to_wire(r"c:\").unwrap(), "/C:");
        assert_eq!(windows_to_wire("d:").unwrap(), "/D:");
        assert_eq!(windows_to_wire(r"\\?\C:\Data\x").unwrap(), "/C:/Data/x");
        assert_eq!(
            windows_to_wire(r"\\fileserver\share\dir").unwrap(),
            "/UNC/fileserver/share/dir"
        );
        assert_eq!(
            windows_to_wire(r"\\?\UNC\fileserver\share").unwrap(),
            "/UNC/fileserver/share"
        );
        assert_eq!(windows_to_wire(r"relative\path"), None);
        assert_eq!(windows_to_wire("C:foo"), None);

        assert_eq!(wire_to_windows("/C:/Users/me").unwrap(), r"C:\Users\me");
        assert_eq!(wire_to_windows("/c:").unwrap(), r"C:\");
        assert_eq!(
            wire_to_windows("/UNC/fileserver/share/x").unwrap(),
            r"\\fileserver\share\x"
        );
        assert_eq!(wire_to_windows("/"), Err(PathError::NotAWindowsPath));
        assert_eq!(wire_to_windows("/home/x"), Err(PathError::NotAWindowsPath));
        assert_eq!(wire_to_windows("/C:/a:b"), Err(PathError::InvalidCharacter));
        assert_eq!(wire_to_windows("/C:/a/../b"), Err(PathError::Traversal));

        for native in [r"C:\Users\me\x y.txt", r"E:\", r"\\srv\share\a\b"] {
            let wire = windows_to_wire(native).unwrap();
            assert_eq!(wire_to_windows(&wire).unwrap(), native);
        }
    }

    #[test]
    fn node_names() {
        assert!(validate_node_name("node-a").is_ok());
        assert!(validate_node_name("a").is_ok());
        assert!(validate_node_name("").is_err());
        assert!(validate_node_name("-a").is_err());
        assert!(validate_node_name("Node").is_err());
        assert!(validate_node_name("a_b").is_err());
        assert!(validate_node_name(&"a".repeat(64)).is_err());
        assert_eq!(slugify_node_name("My-PC.local"), "my-pc-local");
        assert_eq!(slugify_node_name("__"), "node");
        assert_eq!(slugify_node_name("Büro PC"), "b-ro-pc");
    }

    #[test]
    fn locations() {
        let loc: Location = "node-a:/C:/Users".parse().unwrap();
        assert_eq!(loc.node, "node-a");
        assert_eq!(loc.path, "/C:/Users");
        assert_eq!(loc.to_string(), "node-a:/C:/Users");
        assert!("node-a".parse::<Location>().is_err());
        assert!("node-a:rel".parse::<Location>().is_err());
        assert!("Bad:/x".parse::<Location>().is_err());
        let json = serde_json::to_string(&loc).unwrap();
        assert_eq!(serde_json::from_str::<Location>(&json).unwrap(), loc);
    }
}
