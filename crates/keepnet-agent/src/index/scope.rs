//! What the index covers: the roots, the mounts that are left out (pseudo and
//! temporary filesystems, container layers, network shares the owner didn't
//! opt in to) and the ignore rules. Everything here is pure except
//! [`discover_mounts`], so it is tested with sample mount tables.

use crate::ops::volumes::PSEUDO_FS;
use crate::paths::Flavor;
use crate::tcc::Policy;
use keepnet_proto::agent::index::{ExcludedMount, ExclusionReason, IndexSettings, NetworkMount};
use keepnet_proto::ignore::{DEFAULT_IGNORE, IgnoreRules};
use keepnet_proto::path;
use std::collections::{BTreeSet, HashMap};

/// What kind of filesystem a mount point holds, as far as indexing cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountKind {
    Local,
    Pseudo,
    Overlay,
    Network,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// Wire path of the mount point.
    pub mount_point: String,
    pub fs_type: String,
    pub kind: MountKind,
}

const OVERLAY_FS: &[&str] = &[
    "overlay",
    "overlayfs",
    "aufs",
    "fuse-overlayfs",
    "fuse.fuse-overlayfs",
];

const NETWORK_FS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smbfs",
    "smb3",
    "smb",
    "afpfs",
    "afp",
    "sshfs",
    "fuse.sshfs",
    "9p",
    "davfs",
    "fuse.davfs",
    "fuse.davfs2",
    "webdav",
    "fuse.rclone",
    "fuse.s3fs",
    "fuse.gcsfuse",
    "ceph",
    "fuse.ceph",
    "glusterfs",
    "fuse.glusterfs",
    "lustre",
    "ncpfs",
    "coda",
    "afs",
    "fuse.curlftpfs",
    "ftp",
];

const EXTRA_PSEUDO_FS: &[&str] = &[
    "rootfs",
    "anon_inodefs",
    "bdev",
    "sockfs",
    "pipefs",
    "binder",
    "fuse.snapfuse",
];

/// Classifies a filesystem type name (case-insensitive).
pub fn classify_fs(fs_type: &str) -> MountKind {
    let fs = fs_type.trim().to_ascii_lowercase();
    if OVERLAY_FS.contains(&fs.as_str()) {
        MountKind::Overlay
    } else if NETWORK_FS.contains(&fs.as_str()) || fs.starts_with("nfs") {
        MountKind::Network
    } else if PSEUDO_FS.contains(&fs.as_str())
        || EXTRA_PSEUDO_FS.contains(&fs.as_str())
        || fs.starts_with("cgroup")
    {
        MountKind::Pseudo
    } else {
        MountKind::Local
    }
}

/// Undoes the octal escapes (`\040` for a space) of `/proc/self/mountinfo`.
fn unescape_mountinfo(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses `/proc/self/mountinfo` into `(mount point, fs type)` pairs. The
/// mount point is a native path; lines that don't parse are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            // id parent major:minor root mount-point opts [optional...] - fstype source opts
            let dash = fields.iter().position(|f| *f == "-")?;
            let mount_point = unescape_mountinfo(fields.get(4)?);
            let fs_type = fields.get(dash + 1)?.to_string();
            Some((mount_point, fs_type))
        })
        .collect()
}

/// Mount points macOS uses for system volumes that are also visible under `/`.
fn is_macos_system_volume(mount: &str) -> bool {
    mount.starts_with("/System/Volumes/") || mount.starts_with("/private/var/vm")
}

/// Turns raw `(native mount point, fs type)` pairs into classified mounts with
/// wire-path mount points. Duplicates (stacked mounts) keep the last entry,
/// which is the one that is visible.
pub fn classify_mounts(raw: &[(String, String)], flavor: Flavor, macos: bool) -> Vec<Mount> {
    let mut by_point: HashMap<String, Mount> = HashMap::new();
    let mut order = Vec::new();
    for (point, fs) in raw {
        let Some(wire) = crate::paths::native_to_wire(flavor, point) else {
            continue;
        };
        let mut kind = classify_fs(fs);
        if macos && kind == MountKind::Local && is_macos_system_volume(&wire) {
            kind = MountKind::Pseudo;
        }
        if !by_point.contains_key(&wire) {
            order.push(wire.clone());
        }
        by_point.insert(
            wire.clone(),
            Mount {
                mount_point: wire,
                fs_type: fs.clone(),
                kind,
            },
        );
    }
    order
        .into_iter()
        .filter_map(|p| by_point.remove(&p))
        .collect()
}

/// Reads the machine's mounts. Blocking.
pub fn discover_mounts() -> Vec<Mount> {
    imp::discover()
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    pub fn discover() -> Vec<Mount> {
        match std::fs::read_to_string("/proc/self/mountinfo") {
            Ok(text) => classify_mounts(&parse_mountinfo(&text), Flavor::Unix, false),
            Err(_) => Vec::new(),
        }
    }
}

/// macOS: the kernel's mount table, read without touching any mount point
/// (asking about a network or removable volume can make macOS ask on screen).
#[cfg(target_os = "macos")]
mod imp {
    use super::*;
    pub fn discover() -> Vec<Mount> {
        let raw: Vec<(String, String)> = crate::ops::volumes::mount_table()
            .into_iter()
            .map(|d| (d.mount_point, d.fs_type))
            .collect();
        classify_mounts(&raw, Flavor::Unix, true)
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
mod imp {
    use super::*;
    pub fn discover() -> Vec<Mount> {
        let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else {
            return Vec::new();
        };
        let raw: Vec<(String, String)> = disks
            .iter()
            .map(|d| {
                (
                    d.mount_point().to_string_lossy().into_owned(),
                    d.file_system().to_string_lossy().into_owned(),
                )
            })
            .collect();
        classify_mounts(&raw, Flavor::Unix, false)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE};

    /// Fixed drives are local; remote (mapped) drives are network mounts.
    /// Removable media and optical drives aren't indexed.
    pub fn discover() -> Vec<Mount> {
        // SAFETY: no arguments; returns a bitmask.
        let mask = unsafe { GetLogicalDrives() };
        let mut out = Vec::new();
        for i in 0..26u32 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let letter = (b'A' + i as u8) as char;
            let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
            // SAFETY: `root` is a NUL-terminated UTF-16 string.
            let ty = unsafe { GetDriveTypeW(root.as_ptr()) };
            let (kind, fs) = match ty {
                DRIVE_FIXED => (MountKind::Local, "fixed"),
                DRIVE_REMOTE => (MountKind::Network, "remote"),
                _ => continue,
            };
            out.push(Mount {
                mount_point: format!("/{letter}:"),
                fs_type: fs.to_string(),
                kind,
            });
        }
        out
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;
    pub fn discover() -> Vec<Mount> {
        Vec::new()
    }
}

/// True when `path` is `prefix` or lies below it (segment-wise).
pub fn is_within(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'/')
}

/// Inputs for [`Scope::build`].
pub struct ScopeSpec<'a> {
    pub flavor: Flavor,
    /// `[index] roots` as wire paths; empty means the default scope.
    pub configured_roots: &'a [String],
    pub mounts: Vec<Mount>,
    /// The ignore list and network opt-ins pushed by the hub (or the
    /// defaults before any arrived).
    pub settings: &'a IndexSettings,
    /// The agent user's home folder as a wire path.
    pub home: Option<String>,
}

/// The resolved index scope. Cheap to share (`Arc<Scope>`); a new one is built
/// whenever mounts or settings change.
#[derive(Debug)]
pub struct Scope {
    pub flavor: Flavor,
    /// Wire paths the walk starts from (no root inside another).
    pub roots: Vec<String>,
    /// The roots come from `[index] roots`.
    pub explicit: bool,
    /// Windows default scope: the drives named in the listing of `/`.
    pub virtual_root: bool,
    /// Excluded mounts below a root, by mount point.
    excluded: HashMap<String, ExcludedMount>,
    /// Local mounts the roots don't reach (only with explicit roots).
    outside: Vec<ExcludedMount>,
    /// Every network mount the agent can see.
    pub network: Vec<NetworkMount>,
    /// Opted-in network mounts that are inside the scope (not watched,
    /// rescanned on a schedule).
    pub enabled_network: Vec<String>,
    rules: IgnoreRules,
    /// `(real path, configured path)` for configured roots that go through a
    /// symlink: change events report the real path.
    aliases: Vec<(String, String)>,
    /// The macOS privacy rules this scope was built under: while they
    /// enforce (no Full Disk Access), protected locations are left out.
    tcc: Policy,
    /// The protected locations below a root that the walk leaves out (and
    /// clears from the index), by path.
    tcc_points: BTreeSet<String>,
}

impl Scope {
    /// Builds the scope under this process's macOS privacy rules
    /// ([`Policy::current`]).
    pub fn build(spec: ScopeSpec<'_>) -> Self {
        Self::build_with(spec, Policy::current())
    }

    /// [`Self::build`] under explicit privacy rules (tests).
    pub fn build_with(spec: ScopeSpec<'_>, tcc: Policy) -> Self {
        let ScopeSpec {
            flavor,
            configured_roots,
            mounts,
            settings,
            home,
        } = spec;
        let case_insensitive = flavor == Flavor::Windows || cfg!(target_os = "macos");
        let rules = IgnoreRules::lenient(&settings.ignore, home.as_deref(), case_insensitive);

        let opted_in = |m: &Mount| settings.network_mounts.contains(&m.mount_point);
        let network: Vec<NetworkMount> = mounts
            .iter()
            .filter(|m| m.kind == MountKind::Network)
            .map(|m| NetworkMount {
                mount_point: m.mount_point.clone(),
                fs_type: m.fs_type.clone(),
                enabled: opted_in(m),
            })
            .collect();

        let explicit = !configured_roots.is_empty();
        let mut raw_roots: Vec<String> = if explicit {
            configured_roots.to_vec()
        } else if flavor == Flavor::Windows {
            mounts
                .iter()
                .filter(|m| {
                    m.kind == MountKind::Local || (m.kind == MountKind::Network && opted_in(m))
                })
                .map(|m| m.mount_point.clone())
                .collect()
        } else {
            vec!["/".to_string()]
        };
        // A configured root inside a protected location can't be walked
        // until Full Disk Access is there (the roots change then, which
        // starts a new walk).
        // Judged by where the root really leads: a link to a protected
        // folder is just as protected (this reads links, never anything
        // inside a protected place).
        raw_roots.retain(|r| {
            tcc.blocked(r).is_none() && crate::tcc::blocked_via_links(&tcc, r).is_none()
        });
        raw_roots.sort();
        raw_roots.dedup();
        // A root inside another root would be walked twice.
        let roots: Vec<String> = raw_roots
            .iter()
            .filter(|r| !raw_roots.iter().any(|o| o != *r && is_within(o, r)))
            .cloned()
            .collect();

        let mut excluded = HashMap::new();
        let mut outside = Vec::new();
        let mut enabled_network = Vec::new();
        for m in &mounts {
            let below_root = roots
                .iter()
                .any(|r| m.mount_point != *r && is_within(r, &m.mount_point));
            let is_root = roots.contains(&m.mount_point);
            let reason = match m.kind {
                MountKind::Local => None,
                MountKind::Pseudo => Some(ExclusionReason::Pseudo),
                MountKind::Overlay => Some(ExclusionReason::Overlay),
                MountKind::Network if opted_in(m) => {
                    if below_root || is_root {
                        enabled_network.push(m.mount_point.clone());
                    }
                    None
                }
                MountKind::Network => Some(ExclusionReason::Network),
            };
            if below_root {
                if let Some(reason) = reason {
                    excluded.insert(
                        m.mount_point.clone(),
                        ExcludedMount {
                            mount_point: m.mount_point.clone(),
                            fs_type: m.fs_type.clone(),
                            reason,
                        },
                    );
                }
            } else if explicit && !is_root && !roots.iter().any(|r| is_within(&m.mount_point, r)) {
                // A mount the configured roots don't touch at all.
                outside.push(ExcludedMount {
                    mount_point: m.mount_point.clone(),
                    fs_type: m.fs_type.clone(),
                    reason: reason.unwrap_or(ExclusionReason::Config),
                });
            }
        }
        let mut aliases = Vec::new();
        if explicit && flavor == Flavor::CURRENT {
            for r in &roots {
                let real = crate::paths::resolve(flavor, r)
                    .ok()
                    .and_then(|t| match t {
                        crate::paths::Target::Path { native, .. } => {
                            std::fs::canonicalize(native).ok()
                        }
                        _ => None,
                    })
                    .and_then(|p| crate::paths::native_to_wire(flavor, p.to_str()?));
                if let Some(real) = real.filter(|real| real != r) {
                    aliases.push((real, r.clone()));
                }
            }
        }
        enabled_network.sort();
        outside.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
        let tcc_points: BTreeSet<String> = tcc
            .index_points(mounts.iter().map(|m| m.mount_point.as_str()))
            .into_iter()
            .filter(|p| roots.iter().any(|r| is_within(r, p)))
            .collect();

        Self {
            flavor,
            virtual_root: flavor == Flavor::Windows && !explicit,
            roots,
            explicit,
            excluded,
            outside,
            network,
            enabled_network,
            rules,
            aliases,
            tcc,
            tcc_points,
        }
    }

    /// Maps a path a watcher reported back under the configured root it
    /// belongs to (they differ when a root is reached through a symlink).
    pub fn unalias(&self, wire: String) -> String {
        for (real, configured) in &self.aliases {
            if is_within(real, &wire) {
                return format!("{configured}{}", &wire[real.len()..]);
            }
        }
        wire
    }

    /// The settings to use before the hub has pushed any.
    pub fn default_settings() -> IndexSettings {
        IndexSettings {
            ignore: DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect(),
            network_mounts: Vec::new(),
        }
    }

    /// Excluded mounts for the status report, sorted by mount point.
    pub fn excluded_mounts(&self) -> Vec<ExcludedMount> {
        let mut v: Vec<_> = self.excluded.values().cloned().collect();
        v.extend(self.outside.iter().cloned());
        v.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
        v
    }

    /// Why `wire` is a mount point the index doesn't descend into.
    pub fn excluded_reason(&self, wire: &str) -> Option<ExclusionReason> {
        self.excluded.get(wire).map(|m| m.reason)
    }

    /// True when the ignore list covers `wire`, or its name is one Keepnet
    /// keeps for itself (`.keepnet-trash`, `.keepnet-partial*`): those never
    /// enter the index, whatever the ignore list says.
    pub fn is_ignored(&self, wire: &str, is_dir: bool) -> bool {
        keepnet_proto::names::is_internal_name(path::file_name(wire))
            || self.rules.is_ignored(wire, is_dir)
    }

    /// The mount points below a root that the walk leaves out, and (on a Mac
    /// without Full Disk Access) the protected locations.
    pub fn excluded_points(&self) -> BTreeSet<String> {
        let mut out: BTreeSet<String> = self.excluded.keys().cloned().collect();
        out.extend(self.tcc_points.iter().cloned());
        out
    }

    /// True when the walk must not descend into the folder at `wire`: an
    /// excluded mount, or a macOS-protected location while Full Disk Access
    /// isn't there.
    pub fn left_out(&self, wire: &str) -> bool {
        self.excluded.contains_key(wire) || self.protected_at(wire).is_some()
    }

    /// The protected macOS location `wire` is, or is inside, while Full Disk
    /// Access isn't there: under the rules this scope was built with, and
    /// under the rules as they are now (a grant taken away since stops a
    /// running walk and the jobs queued with this scope at once). The grant
    /// appearing is picked up by building a new scope.
    fn protected_at(&self, wire: &str) -> Option<String> {
        self.tcc
            .blocked(wire)
            .or_else(|| crate::tcc::blocked_now(wire))
    }

    /// True when `wire` is a root of this scope.
    pub fn is_root(&self, wire: &str) -> bool {
        self.roots.iter().any(|r| r == wire)
    }

    /// True when this scope leaves out protected macOS locations that lie
    /// below its roots (Full Disk Access isn't there).
    pub fn leaves_out_protected(&self) -> bool {
        !self.tcc_points.is_empty()
    }

    /// True when `wire` is strictly inside a protected location that is left
    /// out (the location itself still counts as an entry of its parent).
    pub fn inside_protected(&self, wire: &str) -> bool {
        self.protected_at(wire)
            .is_some_and(|root| !root.eq_ignore_ascii_case(wire))
    }

    /// True when a change at `wire` could matter to the index, without knowing
    /// whether it is a folder or a file (it may be gone already): inside a
    /// root, not below an excluded mount, no ignored folder on the way down,
    /// and not ignored both as a file and as a folder. Used to drop watcher
    /// events and removals of ignored paths (`node_modules`, `.git`).
    pub fn relevant(&self, wire: &str) -> bool {
        let Some(root) = self.root_of(wire) else {
            return false;
        };
        if !self.excluded.is_empty()
            && self
                .excluded
                .keys()
                .any(|m| m != wire && is_within(m, wire))
        {
            return false;
        }
        if self.inside_protected(wire) {
            return false;
        }
        if wire != root {
            let mut pos = if root == "/" { 1 } else { root.len() + 1 };
            while let Some(i) = wire[pos..].find('/') {
                let end = pos + i;
                if self.is_ignored(&wire[..end], true) {
                    return false;
                }
                pos = end + 1;
            }
            if self.is_ignored(wire, true) && self.is_ignored(wire, false) {
                return false;
            }
        }
        true
    }

    /// The root that contains `wire`.
    pub fn root_of(&self, wire: &str) -> Option<&str> {
        self.roots
            .iter()
            .filter(|r| is_within(r, wire))
            .max_by_key(|r| r.len())
            .map(String::as_str)
    }

    /// True when `wire` is in the index scope: inside a root, with no ignored
    /// folder on the way down (and not itself ignored), and not inside (or at)
    /// an excluded mount.
    pub fn allows(&self, wire: &str, is_dir: bool) -> bool {
        let Some(root) = self.root_of(wire) else {
            return false;
        };
        if !self.excluded.is_empty() && self.excluded.keys().any(|m| is_within(m, wire)) {
            return false;
        }
        if self.protected_at(wire).is_some() {
            return false;
        }
        if wire == root {
            return true;
        }
        // Every folder between the root and the entry, then the entry.
        let rest_start = if root == "/" { 1 } else { root.len() + 1 };
        let mut pos = rest_start;
        while let Some(i) = wire[pos..].find('/') {
            let end = pos + i;
            if self.is_ignored(&wire[..end], true) {
                return false;
            }
            pos = end + 1;
        }
        !self.is_ignored(wire, is_dir)
    }

    /// True when `wire` is inside an opted-in network mount: never watched.
    pub fn under_network_mount(&self, wire: &str) -> bool {
        self.enabled_network.iter().any(|m| is_within(m, wire))
    }

    /// For explicit roots: every folder from the top down to and including
    /// `root`, as wire paths (`/srv`, `/srv/data`).
    pub fn chain_to(root: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        for seg in path::segments(root) {
            cur.push('/');
            cur.push_str(seg);
            out.push(cur.clone());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:5 / /dev rw,nosuid shared:2 - devtmpfs devtmpfs rw,size=8k
24 22 0:21 / /proc rw,nosuid,nodev,noexec shared:12 - proc proc rw
25 22 0:22 / /sys rw,nosuid,nodev,noexec shared:3 - sysfs sysfs rw
26 22 0:23 / /run rw,nosuid,nodev shared:5 - tmpfs tmpfs rw,mode=755
27 22 8:1 / /boot/efi rw,relatime shared:40 - vfat /dev/sda1 rw
28 22 0:40 / /mnt/share rw,relatime shared:50 - cifs //files.example.lan/share rw,vers=3.1.1
29 22 0:41 / /mnt/nfs rw,relatime shared:51 - nfs4 hub.example.lan:/export rw
30 22 0:42 / /var/lib/docker/overlay2/abc/merged rw,relatime - overlay overlay rw,lowerdir=/x
31 22 8:3 / /mnt/my\\040disk rw,relatime shared:60 - ext4 /dev/sdb1 rw
32 22 0:43 / /mnt/rclone rw,nosuid,nodev - fuse.rclone remote: rw
33 22 0:44 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw
garbage line
";

    #[test]
    fn mountinfo_parses_and_unescapes() {
        let raw = parse_mountinfo(MOUNTINFO);
        assert_eq!(raw.len(), 12);
        assert_eq!(raw[0], ("/".to_string(), "ext4".to_string()));
        assert!(raw.contains(&("/mnt/my disk".to_string(), "ext4".to_string())));
        assert!(raw.contains(&("/mnt/share".to_string(), "cifs".to_string())));
    }

    #[test]
    fn filesystems_are_classified() {
        for (fs, kind) in [
            ("ext4", MountKind::Local),
            ("btrfs", MountKind::Local),
            ("vfat", MountKind::Local),
            ("zfs", MountKind::Local),
            ("tmpfs", MountKind::Pseudo),
            ("proc", MountKind::Pseudo),
            ("sysfs", MountKind::Pseudo),
            ("devtmpfs", MountKind::Pseudo),
            ("cgroup2", MountKind::Pseudo),
            ("cgroup", MountKind::Pseudo),
            ("squashfs", MountKind::Pseudo),
            ("overlay", MountKind::Overlay),
            ("aufs", MountKind::Overlay),
            ("fuse-overlayfs", MountKind::Overlay),
            ("nfs", MountKind::Network),
            ("NFS4", MountKind::Network),
            ("cifs", MountKind::Network),
            ("smbfs", MountKind::Network),
            ("afpfs", MountKind::Network),
            ("9p", MountKind::Network),
            ("fuse.sshfs", MountKind::Network),
            ("fuse.rclone", MountKind::Network),
            ("webdav", MountKind::Network),
            ("ceph", MountKind::Network),
            ("glusterfs", MountKind::Network),
            ("lustre", MountKind::Network),
        ] {
            assert_eq!(classify_fs(fs), kind, "{fs}");
        }
    }

    #[test]
    fn mounts_become_wire_paths_and_stacked_mounts_collapse() {
        let raw = vec![
            ("/mnt/a".to_string(), "ext4".to_string()),
            ("/mnt/a/".to_string(), "tmpfs".to_string()),
            ("relative".to_string(), "ext4".to_string()),
        ];
        let m = classify_mounts(&raw, Flavor::Unix, false);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].mount_point, "/mnt/a");
        assert_eq!(
            m[0].kind,
            MountKind::Pseudo,
            "the visible (last) mount wins"
        );

        let raw = vec![
            ("/".to_string(), "apfs".to_string()),
            ("/System/Volumes/Data".to_string(), "apfs".to_string()),
            ("/Volumes/Backup".to_string(), "apfs".to_string()),
            ("/Volumes/Share".to_string(), "smbfs".to_string()),
        ];
        let m = classify_mounts(&raw, Flavor::Unix, true);
        let kinds: Vec<_> = m.iter().map(|m| m.kind).collect();
        assert_eq!(
            kinds,
            [
                MountKind::Local,
                MountKind::Pseudo,
                MountKind::Local,
                MountKind::Network
            ]
        );
        let raw = vec![(r"C:\".to_string(), "ntfs".to_string())];
        let w = classify_mounts(&raw, Flavor::Windows, false);
        assert_eq!(w[0].mount_point, "/C:");
    }

    fn linux_mounts() -> Vec<Mount> {
        classify_mounts(&parse_mountinfo(MOUNTINFO), Flavor::Unix, false)
    }

    fn settings(network: &[&str]) -> IndexSettings {
        IndexSettings {
            ignore: vec![
                "node_modules/".into(),
                "*.tmp".into(),
                "/srv/data/scratch".into(),
            ],
            network_mounts: network.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn build(roots: &[&str], network: &[&str]) -> Scope {
        let roots: Vec<String> = roots.iter().map(|s| s.to_string()).collect();
        Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
            configured_roots: &roots,
            mounts: linux_mounts(),
            settings: &settings(network),
            home: Some("/home/me".into()),
        })
    }

    #[test]
    fn default_scope_excludes_pseudo_overlay_and_network_mounts() {
        let s = build(&[], &[]);
        assert_eq!(s.roots, ["/"]);
        assert!(!s.explicit);
        let reasons: HashMap<_, _> = s
            .excluded_mounts()
            .into_iter()
            .map(|m| (m.mount_point, m.reason))
            .collect();
        assert_eq!(reasons["/proc"], ExclusionReason::Pseudo);
        assert_eq!(reasons["/sys"], ExclusionReason::Pseudo);
        assert_eq!(reasons["/dev"], ExclusionReason::Pseudo);
        assert_eq!(reasons["/run"], ExclusionReason::Pseudo);
        assert_eq!(reasons["/mnt/share"], ExclusionReason::Network);
        assert_eq!(reasons["/mnt/nfs"], ExclusionReason::Network);
        assert_eq!(reasons["/mnt/rclone"], ExclusionReason::Network);
        assert_eq!(
            reasons["/var/lib/docker/overlay2/abc/merged"],
            ExclusionReason::Overlay
        );
        // Local filesystems stay in.
        assert!(!reasons.contains_key("/"));
        assert!(!reasons.contains_key("/boot/efi"));
        assert!(!reasons.contains_key("/mnt/my disk"));
        assert_eq!(s.excluded_reason("/proc"), Some(ExclusionReason::Pseudo));
        assert_eq!(s.excluded_reason("/boot/efi"), None);
        // Every network mount is reported, none enabled.
        assert_eq!(s.network.len(), 3);
        assert!(s.network.iter().all(|n| !n.enabled));
        assert!(s.enabled_network.is_empty());
    }

    #[test]
    fn opting_a_network_mount_in_includes_it() {
        let s = build(&[], &["/mnt/share"]);
        assert_eq!(s.excluded_reason("/mnt/share"), None);
        assert_eq!(
            s.excluded_reason("/mnt/nfs"),
            Some(ExclusionReason::Network)
        );
        assert_eq!(s.enabled_network, ["/mnt/share"]);
        let n = s
            .network
            .iter()
            .find(|n| n.mount_point == "/mnt/share")
            .unwrap();
        assert!(n.enabled);
        assert!(s.under_network_mount("/mnt/share/docs/a.txt"));
        assert!(s.under_network_mount("/mnt/share"));
        assert!(!s.under_network_mount("/mnt/sharex"));
        assert!(s.allows("/mnt/share/docs/a.txt", false));
        assert!(!s.allows("/mnt/nfs/docs/a.txt", false));
    }

    #[test]
    fn explicit_roots_override_and_honor_a_root_inside_a_pseudo_fs() {
        // A root that lives in tmpfs (like a temp dir) is walked: the user
        // asked for it. Only mounts *below* a root are left out.
        let s = build(&["/run/data"], &[]);
        assert_eq!(s.roots, ["/run/data"]);
        assert!(s.explicit);
        assert!(s.excluded_mounts().iter().all(|m| m.mount_point != "/run"));
        assert!(s.allows("/run/data/a.txt", false));
        assert!(!s.allows("/etc/passwd", false), "outside the roots");
        // Mounts the roots don't touch are reported as outside the config.
        let outside: HashMap<_, _> = s
            .excluded_mounts()
            .into_iter()
            .map(|m| (m.mount_point, m.reason))
            .collect();
        assert_eq!(outside["/boot/efi"], ExclusionReason::Config);
        assert_eq!(outside["/proc"], ExclusionReason::Pseudo);
        assert!(!outside.contains_key("/"), "the root fs holds the root");
        assert!(
            !outside.contains_key("/run"),
            "the pseudo mount holds the root"
        );
    }

    #[test]
    fn a_pseudo_mount_below_an_explicit_root_is_excluded() {
        let s = build(&["/mnt"], &[]);
        assert_eq!(
            s.excluded_reason("/mnt/share"),
            Some(ExclusionReason::Network)
        );
        assert_eq!(s.excluded_reason("/mnt/my disk"), None);
        assert!(!s.allows("/mnt/share", true));
        assert!(!s.allows("/mnt/share/x", false));
        assert!(s.allows("/mnt/my disk/x", false));
    }

    #[test]
    fn nested_and_duplicate_roots_collapse() {
        let s = build(
            &["/srv/data/photos", "/srv/data", "/srv/data", "/mnt/my disk"],
            &[],
        );
        assert_eq!(s.roots, ["/mnt/my disk", "/srv/data"]);
        assert_eq!(s.root_of("/srv/data/photos/a.jpg"), Some("/srv/data"));
        assert_eq!(s.root_of("/srv/other"), None);
        assert_eq!(s.root_of("/srv/data"), Some("/srv/data"));
    }

    #[test]
    fn ignore_rules_apply_to_every_folder_on_the_way_down() {
        let s = build(&["/srv/data"], &[]);
        assert!(s.allows("/srv/data/docs/a.txt", false));
        assert!(!s.allows("/srv/data/node_modules", true));
        assert!(
            !s.allows("/srv/data/node_modules/x/y.js", false),
            "ignored ancestor"
        );
        assert!(!s.allows("/srv/data/docs/x.tmp", false));
        assert!(!s.allows("/srv/data/scratch/deep/file", false));
        // A folder-only pattern doesn't hide a file with that name.
        assert!(s.allows("/srv/data/docs/node_modules", false));
        assert!(s.allows("/srv/data", true), "the root itself");
        // The home pattern anchors at the agent user's home.
        let roots = vec!["/home/me".to_string()];
        let s = Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
            configured_roots: &roots,
            mounts: vec![],
            settings: &IndexSettings {
                ignore: vec!["~/Library/Caches".into()],
                network_mounts: vec![],
            },
            home: Some("/home/me".into()),
        });
        assert!(!s.allows("/home/me/Library/Caches/x", false));
        assert!(s.allows("/home/me/Library/Application Support/x", false));
    }

    #[test]
    fn windows_default_scope_is_the_local_drives() {
        let mounts = vec![
            Mount {
                mount_point: "/C:".into(),
                fs_type: "fixed".into(),
                kind: MountKind::Local,
            },
            Mount {
                mount_point: "/D:".into(),
                fs_type: "fixed".into(),
                kind: MountKind::Local,
            },
            Mount {
                mount_point: "/Z:".into(),
                fs_type: "remote".into(),
                kind: MountKind::Network,
            },
        ];
        let st = IndexSettings {
            ignore: vec!["$Recycle.Bin/".into()],
            network_mounts: vec![],
        };
        let s = Scope::build(ScopeSpec {
            flavor: Flavor::Windows,
            configured_roots: &[],
            mounts: mounts.clone(),
            settings: &st,
            home: None,
        });
        assert_eq!(s.roots, ["/C:", "/D:"]);
        assert!(s.virtual_root);
        assert!(!s.allows("/Z:/x", false));
        assert!(s.allows("/C:/Users/me/a.txt", false));
        assert!(
            !s.allows("/C:/$recycle.bin/S-1/x", false),
            "case-insensitive on Windows"
        );
        // Opting the share in adds its drive as a root.
        let st = IndexSettings {
            network_mounts: vec!["/Z:".into()],
            ..st
        };
        let s = Scope::build(ScopeSpec {
            flavor: Flavor::Windows,
            configured_roots: &[],
            mounts,
            settings: &st,
            home: None,
        });
        assert_eq!(s.roots, ["/C:", "/D:", "/Z:"]);
        assert_eq!(s.enabled_network, ["/Z:"]);
    }

    #[test]
    fn chains_run_from_the_top_down() {
        assert_eq!(Scope::chain_to("/srv/data"), ["/srv", "/srv/data"]);
        assert_eq!(Scope::chain_to("/C:/Data"), ["/C:", "/C:/Data"]);
        assert!(Scope::chain_to("/").is_empty());
    }

    #[test]
    fn a_root_behind_a_symlink_maps_real_paths_back() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = t.path().join("link");
        crate::paths::symlink(&real, &link).unwrap();
        let link_wire = crate::paths::wire(&link);
        let s = Scope::build(ScopeSpec {
            flavor: Flavor::CURRENT,
            configured_roots: std::slice::from_ref(&link_wire),
            mounts: vec![],
            settings: &IndexSettings::default(),
            home: None,
        });
        let canon = std::fs::canonicalize(&real).unwrap();
        let reported = format!("{}/docs/a.txt", crate::paths::wire(&canon));
        assert_eq!(s.unalias(reported), format!("{link_wire}/docs/a.txt"));
        assert_eq!(s.unalias("/elsewhere/x".into()), "/elsewhere/x");
    }

    #[test]
    fn is_within_respects_segments() {
        assert!(is_within("/", "/a"));
        assert!(is_within("/a", "/a"));
        assert!(is_within("/a", "/a/b"));
        assert!(!is_within("/a", "/ab"));
        assert!(!is_within("/a/b", "/a"));
    }

    #[test]
    fn relevance_ignores_ignored_and_excluded_paths_without_knowing_the_kind() {
        let settings = IndexSettings {
            ignore: vec!["node_modules/".into(), "*.tmp".into(), ".git/".into()],
            network_mounts: vec![],
        };
        let mounts = vec![Mount {
            mount_point: "/srv/data/scratch".into(),
            fs_type: "tmpfs".into(),
            kind: MountKind::Pseudo,
        }];
        let sc = Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
            configured_roots: &["/srv/data".to_string()],
            mounts,
            settings: &settings,
            home: None,
        });
        assert!(sc.relevant("/srv/data"));
        assert!(sc.relevant("/srv/data/docs/a.txt"));
        // Below an ignored folder, or ignored as both a file and a folder.
        assert!(!sc.relevant("/srv/data/app/node_modules/pkg/i.js"));
        assert!(!sc.relevant("/srv/data/app/.git/objects/ab"));
        assert!(!sc.relevant("/srv/data/x.tmp"));
        // `node_modules/` only ignores folders: a file of that name counts.
        assert!(sc.relevant("/srv/data/app/node_modules"));
        // The mount point itself matters (it may disappear); what is below
        // it, and anything outside the roots, doesn't.
        assert!(sc.relevant("/srv/data/scratch"));
        assert!(!sc.relevant("/srv/data/scratch/f"));
        assert!(!sc.relevant("/srv/other/f"));
        assert!(!sc.relevant("/srv"));
        assert_eq!(
            sc.excluded_points().into_iter().collect::<Vec<_>>(),
            ["/srv/data/scratch"]
        );
    }

    #[test]
    fn internal_names_are_never_indexed_whatever_the_ignore_list_says() {
        let settings = IndexSettings {
            ignore: vec![],
            network_mounts: vec![],
        };
        let sc = Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
            configured_roots: &["/srv/data".to_string()],
            mounts: vec![],
            settings: &settings,
            home: None,
        });
        for p in [
            "/srv/data/.keepnet-trash",
            "/srv/data/a/.keepnet-partial-0123456789abcdef",
            "/srv/data/.KEEPNET-TRASH/12-ab/x.txt",
        ] {
            assert!(!sc.allows(p, true), "{p}");
            assert!(!sc.allows(p, false), "{p}");
            assert!(!sc.relevant(p), "{p}");
        }
        assert!(sc.allows("/srv/data/.keepnet-trash2", false));
    }

    fn mac_policy(granted: bool) -> Policy {
        Policy {
            macos: true,
            home: Some("/Users/alice".to_string()),
            home_resolved: None,
            granted,
        }
    }

    fn mac_scope(roots: &[&str], mounts: Vec<Mount>, granted: bool) -> Scope {
        let settings = IndexSettings {
            ignore: vec![],
            network_mounts: vec![],
        };
        let roots: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
        Scope::build_with(
            ScopeSpec {
                flavor: Flavor::Unix,
                configured_roots: &roots,
                mounts,
                settings: &settings,
                home: Some("/Users/alice".to_string()),
            },
            mac_policy(granted),
        )
    }

    fn local(mount: &str) -> Mount {
        Mount {
            mount_point: mount.to_string(),
            fs_type: "apfs".to_string(),
            kind: MountKind::Local,
        }
    }

    #[test]
    fn without_full_disk_access_protected_locations_are_out_of_scope() {
        let sc = mac_scope(&["/"], vec![local("/"), local("/Volumes/Backup")], false);
        assert!(sc.leaves_out_protected());
        // Folders and everything inside them.
        for p in [
            "/Users/alice/Documents",
            "/Users/alice/Documents/a/b.txt",
            "/Users/alice/Desktop/x",
            "/Users/alice/Library/Mail/V10",
            "/Users/alice/Pictures/Photos Library.photoslibrary/db",
            "/Volumes/Backup/photos",
        ] {
            assert!(!sc.allows(p, true), "{p}");
            assert!(!sc.allows(p, false), "{p}");
        }
        assert!(sc.left_out("/Users/alice/Documents"));
        assert!(sc.left_out("/Volumes/Backup"));
        assert!(sc.left_out("/users/ALICE/downloads"), "case-insensitive");
        // Events inside are dropped; the folder's own entry still matters.
        assert!(!sc.relevant("/Users/alice/Documents/a.txt"));
        assert!(sc.relevant("/Users/alice/Documents"));
        // Everything else is indexed as before.
        for p in [
            "/Users/alice/projects/app",
            "/Users/alice/Pictures/holiday.jpg",
            "/Users/alice/Library/Application Support/Code",
            "/Volumes",
            "/srv/data",
        ] {
            assert!(sc.allows(p, true), "{p}");
            assert!(!sc.left_out(p), "{p}");
        }
        // The walk clears these folders like excluded mounts.
        let points = sc.excluded_points();
        assert!(points.contains("/Users/alice/Documents"));
        assert!(points.contains("/Users/alice/Library/Containers"));
        assert!(points.contains("/Volumes/Backup"));
        assert!(!points.contains("/"));
    }

    #[test]
    fn with_full_disk_access_nothing_extra_is_left_out() {
        // The live policy is consulted too: make it a granted Mac (on a real
        // Mac without the grant it would otherwise leave these out).
        let _live = crate::tcc::force_policy_for_tests(std::path::Path::new("/Users/alice"), true);
        let sc = mac_scope(&["/"], vec![local("/"), local("/Volumes/Backup")], true);
        assert!(!sc.leaves_out_protected());
        assert!(sc.excluded_points().is_empty());
        assert!(sc.allows("/Users/alice/Documents/a.txt", false));
        assert!(sc.relevant("/Volumes/Backup/x"));
        assert!(!sc.left_out("/Users/alice/Desktop"));
    }

    #[test]
    fn the_grant_changes_what_the_scope_leaves_out() {
        let denied = mac_scope(&["/"], vec![], false);
        let granted = mac_scope(&["/"], vec![], true);
        let (was, now) = (denied.excluded_points(), granted.excluded_points());
        // What `apply_scope_change` clears when the grant goes away, and
        // lists again when it comes.
        assert!(!was.is_empty());
        assert!(now.is_empty());
        assert!(was.difference(&now).any(|p| p == "/Users/alice/Downloads"));
    }

    #[test]
    fn a_configured_root_inside_a_protected_location_waits_for_the_grant() {
        let _serial = crate::tcc::serialize_for_tests();
        let roots = ["/srv/data", "/Users/alice/Documents/work"];
        let sc = mac_scope(&roots, vec![], false);
        assert_eq!(sc.roots, ["/srv/data"]);
        assert!(!sc.allows("/Users/alice/Documents/work/a", false));
        let sc = mac_scope(&roots, vec![], true);
        assert_eq!(sc.roots, ["/Users/alice/Documents/work", "/srv/data"]);
        // A root that merely holds protected folders stays, minus those.
        let sc = mac_scope(&["/Users/alice"], vec![], false);
        assert_eq!(sc.roots, ["/Users/alice"]);
        assert!(sc.excluded_points().contains("/Users/alice/Documents"));
        assert!(sc.allows("/Users/alice/src/a.rs", false));
    }

    #[test]
    fn a_grant_taken_away_after_the_scope_was_built_still_leaves_places_out() {
        // Built while the grant was there: it leaves nothing out itself.
        let sc = mac_scope(&["/"], vec![local("/")], true);
        let docs = "/Users/alice/Documents";
        let inside = "/Users/alice/Documents/a/b.txt";
        let guard = crate::tcc::force_policy_for_tests(std::path::Path::new("/Users/alice"), true);
        assert!(!sc.left_out(docs) && sc.allows(inside, false));
        assert!(sc.relevant(inside));
        // The grant is revoked while the walk (or a queued job) holds the
        // old scope: the live rules apply at once.
        guard.set_granted(false);
        assert!(sc.left_out(docs));
        assert!(sc.left_out("/Volumes/Backup"));
        assert!(!sc.allows(inside, false));
        assert!(!sc.relevant(inside));
        assert!(sc.inside_protected(inside));
        // The folder itself still counts as an entry of its parent.
        assert!(sc.relevant(docs) && !sc.inside_protected(docs));
        assert!(sc.allows("/Users/alice/projects/app", true));
        assert!(!sc.left_out("/srv/data"));
        // And the grant coming back is only picked up by a new scope: this
        // one never opens more than it was built with, but isn't blocked
        // by the live rules any more.
        guard.set_granted(true);
        assert!(!sc.left_out(docs));
    }

    // Unix only: the macOS protection reads a link's own text, and its
    // link reader takes a wire path as a native one, which only Unix has.
    #[cfg(unix)]
    #[test]
    fn a_configured_root_that_is_a_link_into_a_protected_place_is_not_walked() {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let home = base.join("home");
        std::fs::create_dir_all(home.join("Documents/work")).unwrap();
        std::fs::create_dir_all(base.join("srv/data")).unwrap();
        crate::paths::symlink(home.join("Documents/work"), base.join("srv/shortcut")).unwrap();
        let home_wire = crate::paths::wire(&home);
        let roots = [
            crate::paths::wire(&base.join("srv/data")),
            crate::paths::wire(&base.join("srv/shortcut")),
        ];
        let build = |granted: bool| {
            Scope::build_with(
                ScopeSpec {
                    flavor: Flavor::CURRENT,
                    configured_roots: &roots,
                    mounts: vec![],
                    settings: &IndexSettings {
                        ignore: vec![],
                        network_mounts: vec![],
                    },
                    home: Some(home_wire.clone()),
                },
                Policy {
                    macos: true,
                    home: Some(home_wire.clone()),
                    home_resolved: None,
                    granted,
                },
            )
        };
        // The link is spelled like an ordinary place but leads into
        // Documents: left out, and never canonicalized for an alias.
        let denied = build(false);
        assert_eq!(denied.roots, [roots[0].clone()]);
        assert!(denied.aliases.is_empty());
        // With the grant it is a root like any other.
        let granted = build(true);
        assert_eq!(granted.roots.len(), 2);
    }

    #[test]
    fn other_systems_never_leave_anything_out() {
        let sc = Scope::build_with(
            ScopeSpec {
                flavor: Flavor::Unix,
                configured_roots: &["/".to_string()],
                mounts: vec![local("/"), local("/Volumes/Backup")],
                settings: &IndexSettings {
                    ignore: vec![],
                    network_mounts: vec![],
                },
                home: Some("/home/alice".to_string()),
            },
            Policy {
                macos: false,
                home: Some("/home/alice".to_string()),
                home_resolved: None,
                granted: false,
            },
        );
        assert!(!sc.leaves_out_protected());
        assert!(sc.excluded_points().is_empty());
        assert!(sc.allows("/home/alice/Documents/a", false));
    }
}
