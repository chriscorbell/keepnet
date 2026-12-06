//! `Volumes`: mounted filesystems, plus the change detector that decides when
//! to push an `AgentEvent::Volumes`.

use crate::paths::{self, Flavor};
use keepnet_proto::Volume;
use std::collections::HashSet;

/// Filesystem types that aren't real storage. Matched case-insensitively.
const PSEUDO_FS: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devfs",
    "tmpfs",
    "ramfs",
    "cgroup",
    "cgroup2",
    "overlay",
    "overlayfs",
    "squashfs",
    "autofs",
    "nsfs",
    "devpts",
    "debugfs",
    "tracefs",
    "securityfs",
    "pstore",
    "bpf",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "binfmt_misc",
    "efivarfs",
    "selinuxfs",
    "rpc_pipefs",
    "fuse.gvfsd-fuse",
    "fuse.portal",
    "fuse.lxcfs",
];

/// A disk as reported by the OS, before filtering.
#[derive(Debug, Clone)]
pub struct RawDisk {
    pub mount_point: String,
    pub name: String,
    pub fs_type: String,
    pub total: u64,
    pub available: u64,
    pub removable: bool,
    pub read_only: bool,
}

/// Mount points macOS uses for system volumes that are also visible under `/`.
fn is_system_noise(mount: &str) -> bool {
    mount.starts_with("/System/Volumes/") || mount.starts_with("/private/var/vm")
}

/// Drops pseudo filesystems and duplicate mount points, and converts mount
/// points to wire paths. `mount_exists` lets callers drop mounts that aren't
/// folders (single-file bind mounts in containers).
pub fn filter_disks(
    flavor: Flavor,
    raw: Vec<RawDisk>,
    mount_exists: impl Fn(&str) -> bool,
) -> Vec<Volume> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in raw {
        let fs = d.fs_type.to_ascii_lowercase();
        if PSEUDO_FS.contains(&fs.as_str()) || fs.starts_with("cgroup") {
            continue;
        }
        if d.total == 0 {
            continue;
        }
        let Some(mount) = paths::native_to_wire(flavor, &d.mount_point) else {
            continue;
        };
        if flavor == Flavor::Unix && (is_system_noise(&mount) || !mount_exists(&d.mount_point)) {
            continue;
        }
        if !seen.insert(mount.clone()) {
            continue;
        }
        // Volume labels only mean something on Windows and macOS; on Linux the
        // OS name is the device node.
        let label = if matches!(flavor, Flavor::Windows) || cfg!(target_os = "macos") {
            if d.name.trim().is_empty() {
                mount.clone()
            } else {
                d.name.clone()
            }
        } else {
            mount.clone()
        };
        let free = d.available.min(d.total);
        out.push(Volume {
            mount_point: mount,
            label,
            fs_type: d.fs_type,
            total_bytes: d.total,
            free_bytes: free,
            used_bytes: d.total - free,
            removable: d.removable,
            read_only: d.read_only,
        });
    }
    out.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    out
}

/// Reads the OS's mounted volumes. Blocking: call from `spawn_blocking`.
pub fn collect_blocking() -> Vec<Volume> {
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else {
        return Vec::new();
    };
    let raw = disks
        .iter()
        .map(|d| RawDisk {
            mount_point: d.mount_point().to_string_lossy().into_owned(),
            name: d.name().to_string_lossy().into_owned(),
            fs_type: d.file_system().to_string_lossy().into_owned(),
            total: d.total_space(),
            available: d.available_space(),
            removable: d.is_removable(),
            read_only: d.is_read_only(),
        })
        .collect();
    filter_disks(Flavor::CURRENT, raw, |m| std::path::Path::new(m).is_dir())
}

/// Async wrapper around [`collect_blocking`].
pub async fn collect() -> Vec<Volume> {
    tokio::task::spawn_blocking(collect_blocking)
        .await
        .unwrap_or_default()
}

/// True when the set of mounts differs, or any volume's free space moved by at
/// least 1 % of its total size.
pub fn volumes_changed(old: &[Volume], new: &[Volume]) -> bool {
    if old.len() != new.len() {
        return true;
    }
    for n in new {
        let Some(o) = old.iter().find(|o| o.mount_point == n.mount_point) else {
            return true;
        };
        if o.fs_type != n.fs_type || o.total_bytes != n.total_bytes || o.read_only != n.read_only {
            return true;
        }
        let moved = o.free_bytes.abs_diff(n.free_bytes);
        if moved.saturating_mul(100) >= n.total_bytes {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(mount: &str, fs: &str, total: u64) -> RawDisk {
        RawDisk {
            mount_point: mount.into(),
            name: "dev".into(),
            fs_type: fs.into(),
            total,
            available: total / 4,
            removable: false,
            read_only: false,
        }
    }

    #[test]
    fn filters_pseudo_and_duplicates() {
        let disks = vec![
            raw("/", "ext4", 1000),
            raw("/proc", "proc", 0),
            raw("/dev", "devtmpfs", 1000),
            raw("/run", "tmpfs", 1000),
            raw("/sys/fs/cgroup", "cgroup2", 1000),
            raw("/snap/base/1", "squashfs", 1000),
            raw("/var/lib/docker/overlay", "overlay", 1000),
            raw("/home", "xfs", 2000),
            raw("/home", "xfs", 2000),
            raw("/etc/hosts", "ext4", 1000),
            raw("/System/Volumes/VM", "apfs", 1000),
            raw("/mnt/storage", "nfs4", 5000),
            raw("/empty", "ext4", 0),
        ];
        let v = filter_disks(Flavor::Unix, disks, |m| m != "/etc/hosts");
        let mounts: Vec<_> = v.iter().map(|v| v.mount_point.as_str()).collect();
        assert_eq!(mounts, ["/", "/home", "/mnt/storage"]);
        let root = &v[0];
        assert_eq!(
            (root.total_bytes, root.free_bytes, root.used_bytes),
            (1000, 250, 750)
        );
        // On Linux the label falls back to the mount point.
        if cfg!(not(target_os = "macos")) {
            assert_eq!(root.label, "/");
        }
    }

    #[test]
    fn windows_mounts_become_drive_paths() {
        let mut c = raw(r"C:\", "NTFS", 1000);
        c.name = "System".into();
        let d = raw(r"D:\", "exFAT", 1000);
        let v = filter_disks(Flavor::Windows, vec![d, c], |_| true);
        assert_eq!(v[0].mount_point, "/C:");
        assert_eq!(v[0].label, "System");
        assert_eq!(v[1].mount_point, "/D:");
        assert_eq!(v[1].label, "dev");
    }

    #[test]
    fn change_detection() {
        let base = filter_disks(Flavor::Unix, vec![raw("/", "ext4", 10_000)], |_| true);
        assert!(!volumes_changed(&base, &base));

        // Free space moves by less than 1 %.
        let mut small = base.clone();
        small[0].free_bytes += 99;
        small[0].used_bytes -= 99;
        assert!(!volumes_changed(&base, &small));
        // ... and by 1 % or more, in either direction.
        let mut big = base.clone();
        big[0].free_bytes += 100;
        assert!(volumes_changed(&base, &big));
        let mut down = base.clone();
        down[0].free_bytes -= 100;
        assert!(volumes_changed(&base, &down));

        // Mount set changes.
        let two = filter_disks(
            Flavor::Unix,
            vec![raw("/", "ext4", 10_000), raw("/mnt/usb", "vfat", 500)],
            |_| true,
        );
        assert!(volumes_changed(&base, &two));
        assert!(volumes_changed(&two, &base));
        let moved = filter_disks(Flavor::Unix, vec![raw("/mnt/usb", "vfat", 10_000)], |_| {
            true
        });
        assert!(volumes_changed(&base, &moved));
    }

    #[tokio::test]
    async fn collects_something_sane() {
        let v = collect().await;
        for vol in &v {
            assert!(vol.mount_point.starts_with('/'));
            assert!(vol.used_bytes <= vol.total_bytes);
            assert_eq!(vol.used_bytes + vol.free_bytes, vol.total_bytes);
        }
    }
}
