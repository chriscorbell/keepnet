//! `Volumes`: mounted filesystems, plus the change detector that decides when
//! to push an `AgentEvent::Volumes`.

use crate::paths::{self, Flavor};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use keepnet_proto::Volume;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// Filesystem types that aren't real storage. Matched case-insensitively.
pub(crate) const PSEUDO_FS: &[&str] = &[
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
    // Without Full Disk Access, asking macOS about a network or removable
    // volume's capacity can make it ask on screen: read the mount table only.
    #[cfg(target_os = "macos")]
    if crate::tcc::Policy::current().enforcing() {
        return filter_disks(Flavor::CURRENT, mount_table_disks(), |m| {
            std::path::Path::new(m).is_dir()
        });
    }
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

/// The mounted filesystems as the kernel's mount table lists them (macOS),
/// without touching any mount point. Names are the mount point's last
/// segment; whether a disk is removable isn't known from here.
#[cfg(target_os = "macos")]
pub(crate) fn mount_table() -> Vec<RawDisk> {
    let entries = mount_entries();
    let text = |raw: &[libc::c_char]| {
        let bytes: Vec<u8> = raw
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| *c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    entries
        .iter()
        .map(|e| {
            let mount_point = text(&e.f_mntonname);
            let block = u64::from(e.f_bsize);
            RawDisk {
                name: mount_point
                    .rsplit('/')
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_string(),
                fs_type: text(&e.f_fstypename),
                total: e.f_blocks.saturating_mul(block),
                available: e.f_bavail.saturating_mul(block),
                removable: false,
                read_only: e.f_flags & (libc::MNT_RDONLY as u32) != 0,
                mount_point,
            }
        })
        .collect()
}

/// The kernel's mount table, copied into a buffer of our own with
/// `getfsstat` (`getmntinfo` hands out a process-global buffer that another
/// thread's call can free under the reader). Without waiting on any mount.
#[cfg(target_os = "macos")]
fn mount_entries() -> Vec<libc::statfs> {
    let entry_size = std::mem::size_of::<libc::statfs>();
    // SAFETY: with a null buffer `getfsstat` only returns how many entries
    // the table holds; it writes nothing.
    let mut wanted = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let mut found = Vec::new();
    // A mount can appear between the two calls: ask again with more room
    // while the buffer came back full.
    for _ in 0..4 {
        let room = usize::try_from(wanted).unwrap_or(0) + 8;
        let Ok(bytes) = libc::c_int::try_from(room * entry_size) else {
            break;
        };
        if wanted <= 0 {
            break;
        }
        // SAFETY: `statfs` is a plain C struct of integers and byte arrays,
        // so all-zero is a valid value.
        let mut buf: Vec<libc::statfs> = (0..room).map(|_| unsafe { std::mem::zeroed() }).collect();
        // SAFETY: `buf` owns `room` initialized `statfs` entries, which is
        // exactly `bytes` bytes; `getfsstat` writes at most that many and
        // returns how many entries it filled in.
        let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        let Ok(got) = usize::try_from(got) else {
            break;
        };
        buf.truncate(got);
        found = buf;
        if got < room {
            break;
        }
        wanted = libc::c_int::try_from(got).unwrap_or(libc::c_int::MAX);
    }
    found
}

/// [`mount_table`] without the volumes in protected locations (under
/// `/Volumes`), for use while Full Disk Access isn't there.
#[cfg(target_os = "macos")]
fn mount_table_disks() -> Vec<RawDisk> {
    let policy = crate::tcc::Policy::current();
    mount_table()
        .into_iter()
        .filter(|d| policy.blocked(&d.mount_point).is_none())
        .collect()
}

/// Async wrapper around [`collect_blocking`]. At most one scan runs at a time
/// (see [`SingleFlight`]): `statvfs` on a hung network mount blocks forever,
/// and callers that time out and retry must not pile up blocked threads.
pub async fn collect() -> Vec<Volume> {
    SCANS.run(collect_blocking).await
}

/// True while a scan started by [`collect`] hasn't finished yet.
pub fn scan_in_progress() -> bool {
    SCANS.in_progress()
}

static SCANS: SingleFlight = SingleFlight::new();

type Scan = Shared<BoxFuture<'static, Vec<Volume>>>;

struct Running {
    done: Arc<AtomicBool>,
    result: Scan,
}

/// Runs one blocking volume scan at a time. A caller that arrives while a scan
/// is running waits for that scan's result instead of starting another. The
/// scan itself keeps running if every waiter gives up (a timed-out request),
/// and counts as running until the blocking call really returns.
pub struct SingleFlight {
    current: Mutex<Option<Running>>,
}

/// Marks a scan done when the blocking closure ends, even by panic.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl SingleFlight {
    pub const fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    pub fn in_progress(&self) -> bool {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|r| !r.done.load(Ordering::Acquire))
    }

    /// Joins the scan in progress, or starts `scan` on the blocking pool.
    pub async fn run<F>(&self, scan: F) -> Vec<Volume>
    where
        F: FnOnce() -> Vec<Volume> + Send + 'static,
    {
        let result = {
            let mut slot = self.current.lock().unwrap_or_else(PoisonError::into_inner);
            match slot.as_ref().filter(|r| !r.done.load(Ordering::Acquire)) {
                Some(running) => running.result.clone(),
                None => {
                    let done = Arc::new(AtomicBool::new(false));
                    let guard = SetOnDrop(done.clone());
                    let handle = tokio::task::spawn_blocking(move || {
                        let _guard = guard;
                        scan()
                    });
                    let result: Scan = async move { handle.await.unwrap_or_default() }
                        .boxed()
                        .shared();
                    *slot = Some(Running {
                        done,
                        result: result.clone(),
                    });
                    result
                }
            }
        };
        result.await
    }
}

impl Default for SingleFlight {
    fn default() -> Self {
        Self::new()
    }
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
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    fn one_volume() -> Vec<Volume> {
        filter_disks(
            Flavor::Unix,
            vec![RawDisk {
                mount_point: "/".into(),
                name: "dev".into(),
                fs_type: "ext4".into(),
                total: 1000,
                available: 500,
                removable: false,
                read_only: false,
            }],
            |_| true,
        )
    }

    #[tokio::test]
    async fn scans_never_stack_and_waiters_share_the_result() {
        let flight = Arc::new(SingleFlight::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let (f1, r1) = (flight.clone(), runs.clone());
        let first = tokio::spawn(async move {
            f1.run(move || {
                r1.fetch_add(1, Ordering::SeqCst);
                let _ = release_rx.recv(); // a hung mount
                one_volume()
            })
            .await
        });
        while !flight.in_progress() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // A second caller joins the running scan; its closure never runs.
        let (f2, r2) = (flight.clone(), runs.clone());
        let second = tokio::spawn(async move {
            f2.run(move || {
                r2.fetch_add(100, Ordering::SeqCst);
                Vec::new()
            })
            .await
        });
        // A caller that gives up (a timed-out request) leaves the scan running.
        let r3 = runs.clone();
        let abandoned = tokio::time::timeout(
            Duration::from_millis(30),
            flight.run(move || {
                r3.fetch_add(1000, Ordering::SeqCst);
                Vec::new()
            }),
        )
        .await;
        assert!(abandoned.is_err());
        assert!(flight.in_progress());

        release_tx.send(()).unwrap();
        assert_eq!(first.await.unwrap(), one_volume());
        assert_eq!(second.await.unwrap(), one_volume());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(!flight.in_progress());

        // Once finished, the next call scans again.
        let again = flight.run(one_volume).await;
        assert_eq!(again, one_volume());
    }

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

    /// Runs on a Mac (CI): without Full Disk Access the list comes from the
    /// kernel's mount table and holds nothing under `/Volumes`; with it, the
    /// list is the usual one. Either way the boot volume is there.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_mac_the_volume_list_keeps_away_from_protected_volumes() {
        let enforcing = crate::tcc::Policy::current().enforcing();
        let volumes = collect_blocking();
        assert!(volumes.iter().any(|v| v.mount_point == "/"), "{volumes:?}");
        if enforcing {
            assert!(
                volumes
                    .iter()
                    .all(|v| !v.mount_point.starts_with("/Volumes/")),
                "{volumes:?}"
            );
            let table = mount_table_disks();
            assert!(table.iter().any(|d| d.mount_point == "/" && d.total > 0));
            assert!(
                table
                    .iter()
                    .all(|d| !d.mount_point.starts_with("/Volumes/"))
            );
        }
    }
}
