//! macOS privacy protection (TCC): which locations the agent must not touch
//! until Full Disk Access is granted.
//!
//! macOS asks the person at the screen the first time a program lists
//! `~/Desktop`, `~/Documents`, `~/Downloads`, iCloud Drive, a network or
//! removable volume, another app's container and a few more places, and it
//! denies other places (Mail, Messages, Safari, ...) outright. A background
//! agent has nobody to answer, so while Full Disk Access isn't detected the
//! agent keeps away from all of them: the index leaves them out, and a browse
//! request for one fails with `PermissionDenied` and says how to grant access.
//! Once the grant is there (the agent re-probes every [`REPROBE_INTERVAL`])
//! the same places are indexed and browsable, with no restart.
//!
//! Everything that decides is pure and takes the facts as inputs ([`Policy`]:
//! the OS, the home folder, whether the grant is there), so Linux CI covers the
//! rules. Only [`Policy::current`] reads process-wide state.

use keepnet_proto::{ErrorBody, ErrorCode};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

/// How often the running agent probes for Full Disk Access again, so a grant
/// given (or taken away) in System Settings takes effect without a restart.
pub const REPROBE_INTERVAL: Duration = Duration::from_secs(60);

/// Protected folders below a user's home folder. Compared by segment, ASCII
/// case-insensitive (the usual macOS volume ignores case).
///
/// * `Desktop`, `Documents`, `Downloads`, iCloud Drive (`Mobile Documents`),
///   file providers (`CloudStorage`): macOS asks on screen.
/// * `Containers`, `Group Containers`: other apps' data; recent macOS asks.
/// * the rest holds Mail, Messages, Safari, contacts, calendars, call
///   history, phone backups and similar data that only Full Disk Access (or
///   the app's own grant) can open.
pub const HOME_PROTECTED: &[&str] = &[
    "Desktop",
    "Documents",
    "Downloads",
    "Library/Mobile Documents",
    "Library/CloudStorage",
    "Library/Containers",
    "Library/Group Containers",
    "Library/Daemon Containers",
    "Library/Mail",
    "Library/Messages",
    "Library/Safari",
    "Library/Calendars",
    "Library/Reminders",
    "Library/HomeKit",
    "Library/Cookies",
    "Library/Suggestions",
    "Library/IdentityServices",
    "Library/Assistant",
    "Library/Biome",
    "Library/PersonalizationPortrait",
    "Library/Application Support/AddressBook",
    "Library/Application Support/CallHistoryDB",
    "Library/Application Support/CallHistoryTransactions",
    "Library/Application Support/com.apple.TCC",
    "Library/Application Support/MobileSync",
    "Library/Application Support/Knowledge",
    "Library/Application Support/FileProvider",
];

/// Protected folders outside any home folder (besides `/Volumes/*`).
pub const ABSOLUTE_PROTECTED: &[&str] = &["/Library/Application Support/com.apple.TCC"];

/// Where macOS shows the firmware-backed copy of the data volume; the same
/// files as under `/`, so the same rules.
const DATA_FIRMLINK: &str = "/System/Volumes/Data";

/// The facts the rules depend on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Running on macOS (TCC exists nowhere else).
    pub macos: bool,
    /// The agent user's home folder as a wire path.
    pub home: Option<String>,
    /// The same folder with its links resolved, when that spells it
    /// differently (`/var/...` is `/private/var/...` on macOS), so a path is
    /// recognized under either spelling.
    pub home_resolved: Option<String>,
    /// Full Disk Access was detected.
    pub granted: bool,
}

impl Policy {
    /// The policy for this process right now: this OS, this user's home and
    /// the grant as last probed.
    pub fn current() -> Policy {
        if OVERRIDE_ON.load(Ordering::Acquire)
            && let Some(p) = lock(&OVERRIDE).clone()
        {
            return p;
        }
        if !cfg!(target_os = "macos") {
            return Policy {
                macos: false,
                home: None,
                home_resolved: None,
                granted: false,
            };
        }
        let (home, home_resolved) = real_home();
        Policy {
            macos: true,
            home: home.clone(),
            home_resolved: home_resolved.clone(),
            granted: detected() == Some(true),
        }
    }

    /// The home folder's spellings (the plain one, then the link-resolved
    /// one when it differs).
    fn homes(&self) -> Vec<&str> {
        let mut homes: Vec<&str> = self.home.as_deref().into_iter().collect();
        if let Some(h) = self.home_resolved.as_deref()
            && !homes.contains(&h)
        {
            homes.push(h);
        }
        homes
    }

    /// True when protected locations are off limits: macOS, no grant.
    pub fn enforcing(&self) -> bool {
        self.macos && !self.granted
    }

    /// The protected location `wire` is, or is inside, while the policy
    /// enforces; `None` when it may be opened. The answer is the location as
    /// a wire path (`/Users/alice/Documents`, `/Volumes/Backup`).
    pub fn blocked(&self, wire: &str) -> Option<String> {
        if !self.enforcing() {
            return None;
        }
        protected_in(&self.homes(), wire)
    }

    /// A protected location *inside* the folder `wire`, while the policy
    /// enforces: deleting or walking `wire` would open it. Judged for the
    /// home folder's locations only.
    pub fn contains_protected(&self, wire: &str) -> Option<String> {
        if !self.enforcing() {
            return None;
        }
        let wire = wire.trim_end_matches('/').as_bytes();
        self.homes().into_iter().find_map(|home| {
            HOME_PROTECTED
                .iter()
                .map(|rel| format!("{home}/{rel}"))
                .find(|p| {
                    // Compared as bytes: a home folder with non-ASCII letters
                    // would put `wire.len()` inside a character of `p`.
                    let p = p.as_bytes();
                    p.get(..wire.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(wire))
                        && p.get(wire.len()) == Some(&b'/')
                })
        })
    }

    /// The concrete locations the index must leave out, given the mount
    /// points the agent can see: the protected folders of the home folder and
    /// every mount below `/Volumes`. Empty when the policy doesn't enforce.
    /// (Other spellings and `*.photoslibrary` packages are caught by
    /// [`Self::blocked`], which the walk asks for every folder.)
    pub fn index_points<'a>(&self, mounts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        if !self.enforcing() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for home in self.homes() {
            out.extend(HOME_PROTECTED.iter().map(|rel| format!("{home}/{rel}")));
        }
        out.extend(
            mounts
                .into_iter()
                .filter(|m| protected_location(None, m).is_some_and(|root| root == **m))
                .map(str::to_string),
        );
        out.sort();
        out.dedup();
        out
    }
}

/// Which protected location `path` (a normalized absolute wire path) is or is
/// inside, as a wire path, judged by spelling only; `None` when it isn't in
/// one. `home` is the agent user's home folder. Any `/Users/<name>` counts as
/// a home folder, and `/Volumes/<name>` as a volume (the boot volume's alias
/// is a symlink; [`blocked_through_links`] follows it before judging).
pub fn protected_location(home: Option<&str>, path: &str) -> Option<String> {
    protected_in(&home.into_iter().collect::<Vec<_>>(), path)
}

/// [`protected_location`] for a home folder spelled more than one way.
fn protected_in(homes_in: &[&str], path: &str) -> Option<String> {
    let mut segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // The data volume's firmlink: the same files as under `/`. Matched by
    // whole segments, ASCII case-insensitively.
    let firmlink: Vec<&str> = DATA_FIRMLINK.split('/').filter(|s| !s.is_empty()).collect();
    if seg_prefix(&segs, &firmlink) {
        segs.drain(..firmlink.len());
    }
    let first = segs.first()?;
    if first.eq_ignore_ascii_case("Volumes") && segs.len() >= 2 {
        return Some(format!("/Volumes/{}", segs[1]));
    }
    let mut homes: Vec<Vec<&str>> = homes_in
        .iter()
        .map(|h| h.split('/').filter(|s| !s.is_empty()).collect())
        .collect();
    if first.eq_ignore_ascii_case("Users") && segs.len() >= 2 {
        homes.push(segs[..2].to_vec());
    }
    for h in homes {
        if h.is_empty() || segs.len() <= h.len() || !seg_prefix(&segs, &h) {
            continue;
        }
        let rest = &segs[h.len()..];
        let home_path = format!("/{}", segs[..h.len()].join("/"));
        for rel in HOME_PROTECTED {
            let rel_segs: Vec<&str> = rel.split('/').collect();
            if seg_prefix(rest, &rel_segs) {
                return Some(format!("{home_path}/{}", rest[..rel_segs.len()].join("/")));
            }
        }
        // `Pictures/<anything>.photoslibrary`: the Photos library package.
        if rest.len() >= 2
            && rest[0].eq_ignore_ascii_case("Pictures")
            && rest[1].to_ascii_lowercase().ends_with(".photoslibrary")
        {
            return Some(format!("{home_path}/{}/{}", rest[0], rest[1]));
        }
    }
    for abs in ABSOLUTE_PROTECTED {
        let abs_segs: Vec<&str> = abs.split('/').filter(|s| !s.is_empty()).collect();
        if seg_prefix(&segs, &abs_segs) {
            return Some((*abs).to_string());
        }
    }
    None
}

/// True when `whole` starts with the segments of `prefix` (ASCII
/// case-insensitive).
fn seg_prefix(whole: &[&str], prefix: &[&str]) -> bool {
    whole.len() >= prefix.len()
        && whole
            .iter()
            .zip(prefix)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Like [`Policy::blocked`], but follows symlinks first, so a link in an
/// ordinary folder that leads into a protected place (or the boot volume's
/// alias under `/Volumes`) is judged by where it really goes. `link_of` answers
/// "what does this path point to" (`None` if it isn't a symlink or doesn't
/// exist); it is never asked about anything inside a protected location, so
/// resolving doesn't touch one either.
pub fn blocked_through_links(
    policy: &Policy,
    wire: &str,
    link_of: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if !policy.enforcing() {
        return None;
    }
    const MAX_LINKS: usize = 40;
    let mut pending: Vec<String> = wire
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    pending.reverse();
    let mut done = String::new();
    let mut links = 0;
    while let Some(seg) = pending.pop() {
        match seg.as_str() {
            "." => continue,
            ".." => {
                if let Some(i) = done.rfind('/') {
                    done.truncate(i);
                }
                continue;
            }
            _ => {}
        }
        let candidate = format!("{done}/{seg}");
        // Inside a protected place already: nothing below it may be asked.
        if let Some(root) = policy.blocked(&candidate)
            && !same_path(&root, &candidate)
        {
            return Some(root);
        }
        match link_of(&candidate) {
            Some(target) if links < MAX_LINKS => {
                links += 1;
                if target.starts_with('/') {
                    done.clear();
                }
                for s in target.split('/').filter(|s| !s.is_empty()).rev() {
                    pending.push(s.to_string());
                }
            }
            // Too many links: judge it as written.
            Some(_) => return policy.blocked(wire),
            None => done = candidate,
        }
    }
    policy.blocked(&done)
}

fn same_path(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

// ---- process-wide state ----

const UNPROBED: u8 = 0;
const GRANTED: u8 = 1;
const DENIED: u8 = 2;
const UNKNOWN: u8 = 3;

static DETECTED: AtomicU8 = AtomicU8::new(UNPROBED);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The agent user's home folder as a wire path, and the same folder with its
/// links resolved when that spells it differently. Worked out once.
fn real_home() -> &'static (Option<String>, Option<String>) {
    static HOME: OnceLock<(Option<String>, Option<String>)> = OnceLock::new();
    HOME.get_or_init(|| {
        let home = crate::sysuser::home_dir()
            .and_then(|h| crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, h.to_str()?));
        let resolved = home.as_deref().and_then(resolved_spelling);
        (home, resolved)
    })
}

/// `home` with its links resolved (`/var/x` is `/private/var/x` on macOS),
/// when that differs from how it is written. Only the home folder itself and
/// its parents are looked at, never anything protected inside it.
fn resolved_spelling(home: &str) -> Option<String> {
    let crate::paths::Target::Path { native, .. } = crate::paths::resolve_current(home).ok()?
    else {
        return None;
    };
    let real = std::fs::canonicalize(native).ok()?;
    let real = crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, real.to_str()?)?;
    (real != home).then_some(real)
}

/// What the last probe found: `Some(true)` Full Disk Access is granted,
/// `Some(false)` it isn't, `None` can't tell (or not macOS). The first call
/// probes; after that, the status writer keeps it current.
pub fn detected() -> Option<bool> {
    match load_state(&DETECTED) {
        Some(found) => found,
        None => refresh(),
    }
}

/// The answer kept in `state`: `None` when nothing was probed yet.
fn load_state(state: &AtomicU8) -> Option<Option<bool>> {
    match state.load(Ordering::Acquire) {
        UNPROBED => None,
        GRANTED => Some(Some(true)),
        DENIED => Some(Some(false)),
        _ => Some(None),
    }
}

/// Probes now and records the answer. Returns it.
pub fn refresh() -> Option<bool> {
    let found = crate::sysuser::home_dir().and_then(|h| crate::status::probe_full_disk_access(&h));
    set_detected(found);
    found
}

/// Records a probe result. True when it differs from the one before (the
/// first result always counts as a change only if it unblocks something: see
/// [`Policy::enforcing`]; callers compare policies, this compares answers).
pub fn set_detected(found: Option<bool>) -> bool {
    store_state(&DETECTED, found)
}

fn store_state(state: &AtomicU8, found: Option<bool>) -> bool {
    let code = match found {
        Some(true) => GRANTED,
        Some(false) => DENIED,
        None => UNKNOWN,
    };
    state.swap(code, Ordering::AcqRel) != code
}

// ---- checks for requests ----

/// The error for a request that names a protected location.
pub fn denied(wire: &str, location: &str) -> ErrorBody {
    let place = if same_path(wire, location) {
        wire.to_string()
    } else {
        format!("{wire} (inside {location})")
    };
    ErrorBody::new(
        ErrorCode::PermissionDenied,
        format!(
            "macOS Full Disk Access isn't granted to keepnet-agent, so it won't open {place} \
             (macOS would ask on screen). Grant it in System Settings > Privacy & Security > \
             Full Disk Access; the agent picks it up within a minute."
        ),
    )
}

/// Fails with `PermissionDenied` when `wire` is in a protected location and
/// Full Disk Access isn't detected (a no-op everywhere but macOS). Follows
/// symlinks on the way, without opening anything in a protected place.
pub fn check_wire(wire: &str) -> Result<(), ErrorBody> {
    match blocked_wire(wire) {
        Some(location) => Err(denied(wire, &location)),
        None => Ok(()),
    }
}

/// Like [`check_wire`] for a path a write will change, and for a folder a
/// recursive delete would empty: judged by its spelling (the caller resolved
/// the parent's links already, and the final name is never followed), and
/// refused when a protected location lies inside it.
pub fn check_change(wire: &str) -> Result<(), ErrorBody> {
    let policy = Policy::current();
    if let Some(location) = policy.blocked(wire) {
        return Err(denied(wire, &location));
    }
    match policy.contains_protected(wire) {
        Some(location) => Err(denied(wire, &location)),
        None => Ok(()),
    }
}

/// The protected location `wire` is in, while Full Disk Access isn't
/// detected; see [`check_wire`].
pub fn blocked_wire(wire: &str) -> Option<String> {
    let policy = Policy::current();
    if !policy.enforcing() {
        return None;
    }
    blocked_via_links(&policy, wire)
}

/// [`blocked_through_links`] against the real disk: it reads only symlinks
/// (`lstat` and `readlink`) and never anything inside a protected place, so
/// it can't make macOS ask. `None` without looking at the disk when `policy`
/// doesn't enforce.
pub fn blocked_via_links(policy: &Policy, wire: &str) -> Option<String> {
    blocked_through_links(policy, wire, &real_link_of)
}

/// True while the process-wide policy keeps protected locations off limits
/// (macOS without Full Disk Access). Cheap and allocation-free: what a long
/// walk asks before every folder, so a grant taken away mid-walk is seen at
/// once.
pub fn live_enforcing() -> bool {
    if OVERRIDE_ON.load(Ordering::Acquire)
        && let Some(p) = lock(&OVERRIDE).as_ref()
    {
        return p.enforcing();
    }
    cfg!(target_os = "macos") && detected() != Some(true)
}

/// The protected location `wire` is, or is inside, judged by spelling only
/// against the policy *as it is now* (not one a scope was built under).
/// Reads nothing from the disk, and allocates only when it enforces.
pub fn blocked_now(wire: &str) -> Option<String> {
    if !live_enforcing() {
        return None;
    }
    if OVERRIDE_ON.load(Ordering::Acquire)
        && let Some(p) = lock(&OVERRIDE).as_ref()
    {
        return p.blocked(wire);
    }
    // The real policy, without copying the home folder's names.
    let (home, resolved) = real_home();
    let mut homes: Vec<&str> = home.as_deref().into_iter().collect();
    homes.extend(resolved.as_deref());
    protected_in(&homes, wire)
}

/// [`blocked_wire`] for a native path. Paths that aren't valid UTF-8 can't be
/// named by the hub and are never in a protected location.
pub fn blocked_native(native: &Path) -> Option<String> {
    let policy = Policy::current();
    if !policy.enforcing() {
        return None;
    }
    let wire = crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, native.to_str()?)?;
    blocked_through_links(&policy, &wire, &real_link_of)
}

/// [`check_wire`] for a native path.
pub fn check_native(native: &Path) -> Result<(), ErrorBody> {
    match blocked_native(native) {
        Some(location) => Err(denied(&native.to_string_lossy(), &location)),
        None => Ok(()),
    }
}

/// Where the symlink at `path` points, as the link text says. Reads only the
/// link itself (`lstat` and `readlink`), which never prompts.
fn real_link_of(path: &str) -> Option<String> {
    let p = Path::new(path);
    if !std::fs::symlink_metadata(p).ok()?.file_type().is_symlink() {
        return None;
    }
    std::fs::read_link(p).ok()?.to_str().map(str::to_string)
}

// ---- test override ----

static OVERRIDE_ON: AtomicBool = AtomicBool::new(false);
static OVERRIDE: Mutex<Option<Policy>> = Mutex::new(None);
static OVERRIDE_SERIAL: Mutex<()> = Mutex::new(());

/// Holds the lock that keeps tests which change the process-wide Full Disk
/// Access state (a forced policy, [`set_detected`]) from overlapping. A test
/// that forces a policy already holds it (don't call both).
#[doc(hidden)]
pub fn serialize_for_tests() -> MutexGuard<'static, ()> {
    lock(&OVERRIDE_SERIAL)
}

/// Holds a forced [`Policy`] for this process until dropped. Only one test at
/// a time can hold it.
#[doc(hidden)]
pub struct PolicyGuard {
    _serial: MutexGuard<'static, ()>,
}

impl PolicyGuard {
    /// Changes whether the forced policy counts the grant as detected.
    pub fn set_granted(&self, granted: bool) {
        if let Some(p) = lock(&OVERRIDE).as_mut() {
            p.granted = granted;
        }
    }
}

impl Drop for PolicyGuard {
    fn drop(&mut self) {
        OVERRIDE_ON.store(false, Ordering::Release);
        *lock(&OVERRIDE) = None;
    }
}

/// Forces [`Policy::current`] to say "macOS, this home folder, Full Disk
/// Access granted or not", so tests on any OS can drive the rules end to end.
#[doc(hidden)]
pub fn force_policy_for_tests(home: &Path, granted: bool) -> PolicyGuard {
    let serial = lock(&OVERRIDE_SERIAL);
    // A native home folder becomes its wire path; a wire path stays as it is.
    let home_wire = home.to_str().map(|h| {
        crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, h).unwrap_or(h.to_string())
    });
    *lock(&OVERRIDE) = Some(Policy {
        macos: true,
        home_resolved: home_wire.as_deref().and_then(resolved_spelling),
        home: home_wire,
        granted,
    });
    OVERRIDE_ON.store(true, Ordering::Release);
    PolicyGuard { _serial: serial }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const HOME: &str = "/Users/alice";

    fn denied_policy() -> Policy {
        Policy {
            macos: true,
            home: Some(HOME.into()),
            home_resolved: None,
            granted: false,
        }
    }

    fn loc(path: &str) -> Option<String> {
        protected_location(Some(HOME), path)
    }

    #[test]
    fn the_prompting_folders_are_protected_with_everything_inside() {
        for dir in ["Desktop", "Documents", "Downloads"] {
            let root = format!("{HOME}/{dir}");
            assert_eq!(loc(&root).as_deref(), Some(root.as_str()), "{dir}");
            assert_eq!(
                loc(&format!("{root}/deep/er/file.txt")).as_deref(),
                Some(root.as_str()),
                "{dir}"
            );
        }
        for rel in [
            "Library/Mobile Documents/com~apple~CloudDocs/x",
            "Library/CloudStorage/Dropbox/x",
            "Library/Containers/com.example.app/Data",
            "Library/Group Containers/group.example",
            "Library/Mail/V10",
            "Library/Messages/chat.db",
            "Library/Safari/History.db",
            "Library/Calendars",
            "Library/Reminders",
            "Library/HomeKit",
            "Library/Cookies/Cookies.binarycookies",
            "Library/Application Support/AddressBook/Sources",
            "Library/Application Support/CallHistoryDB",
            "Library/Application Support/com.apple.TCC/TCC.db",
            "Pictures/Photos Library.photoslibrary/database",
            "Pictures/Other.PHOTOSLIBRARY",
        ] {
            assert!(loc(&format!("{HOME}/{rel}")).is_some(), "{rel}");
        }
        assert_eq!(
            loc("/Library/Application Support/com.apple.TCC/TCC.db").as_deref(),
            Some("/Library/Application Support/com.apple.TCC")
        );
    }

    #[test]
    fn ordinary_places_are_not_protected() {
        for path in [
            "/",
            "/Users",
            HOME,
            "/Users/alice/Pictures",
            "/Users/alice/Pictures/holiday.jpg",
            "/Users/alice/Music",
            "/Users/alice/Library",
            "/Users/alice/Library/Application Support/Code",
            "/Users/alice/Library/Preferences/x.plist",
            "/Users/alice/Documents2",
            "/Users/alice/projects/Documents",
            "/Volumes",
            "/srv/data",
            "/tmp/Documents",
            "/private/var/folders/ab/T/x",
            "/Library/Application Support/Code",
        ] {
            assert_eq!(loc(path), None, "{path}");
        }
    }

    #[test]
    fn matching_ignores_case_and_sees_other_users_and_the_data_volume() {
        assert_eq!(
            loc("/users/ALICE/documents/x").as_deref(),
            Some("/users/ALICE/documents")
        );
        // Another user's folders and any spelling of the data volume.
        assert_eq!(
            loc("/Users/bob/Desktop/x").as_deref(),
            Some("/Users/bob/Desktop")
        );
        assert_eq!(
            loc("/System/Volumes/Data/Users/alice/Downloads").as_deref(),
            Some("/Users/alice/Downloads")
        );
        assert_eq!(
            protected_location(None, "/Users/bob/Library/Mail").as_deref(),
            Some("/Users/bob/Library/Mail")
        );
    }

    #[test]
    fn volumes_are_protected_but_not_the_folder_that_holds_them() {
        assert_eq!(loc("/Volumes"), None);
        assert_eq!(loc("/Volumes/Backup").as_deref(), Some("/Volumes/Backup"));
        assert_eq!(
            loc("/Volumes/Backup/x/y").as_deref(),
            Some("/Volumes/Backup")
        );
        assert_eq!(
            loc("/volumes/.timemachine/abc").as_deref(),
            Some("/Volumes/.timemachine")
        );
    }

    #[test]
    fn nothing_is_blocked_unless_macos_without_the_grant() {
        let docs = "/Users/alice/Documents/x";
        let mut p = denied_policy();
        assert!(p.enforcing());
        assert!(p.blocked(docs).is_some());
        assert_eq!(p.blocked("/srv/data"), None);
        p.granted = true;
        assert!(!p.enforcing());
        assert_eq!(p.blocked(docs), None);
        p.granted = false;
        p.macos = false;
        assert_eq!(p.blocked(docs), None);
        assert!(p.index_points(["/Volumes/Backup"]).is_empty());
    }

    #[test]
    fn the_index_leaves_out_the_home_locations_and_volumes() {
        let p = denied_policy();
        let points = p.index_points(["/", "/Volumes/Backup", "/System/Volumes/Data", "/srv"]);
        assert!(points.contains(&"/Users/alice/Documents".to_string()));
        assert!(points.contains(&"/Users/alice/Library/Containers".to_string()));
        assert!(points.contains(&"/Volumes/Backup".to_string()));
        assert!(!points.iter().any(|p| p == "/" || p == "/srv"));
        assert!(!points.iter().any(|p| p.starts_with("/System")));
        assert_eq!(points.len(), HOME_PROTECTED.len() + 1);
    }

    fn fake_links(
        links: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<&str, &str> = links.iter().copied().collect();
        move |p: &str| map.get(p).map(|t| (*t).to_string())
    }

    #[test]
    fn symlinks_are_judged_by_where_they_go() {
        let p = denied_policy();
        let links = fake_links(&[
            ("/srv/shortcut", "/Users/alice/Documents"),
            ("/srv/relative", "../Users/alice/Desktop/x"),
            ("/Volumes/Macintosh HD", "/"),
            ("/srv/home", "/Users/alice"),
            ("/srv/loop-a", "/srv/loop-b"),
            ("/srv/loop-b", "/srv/loop-a"),
        ]);
        let judge = |w: &str| blocked_through_links(&p, w, &links);
        assert_eq!(
            judge("/srv/shortcut/a.txt").as_deref(),
            Some("/Users/alice/Documents")
        );
        assert_eq!(
            judge("/srv/relative").as_deref(),
            Some("/Users/alice/Desktop")
        );
        // The boot volume's alias is only a way to say `/`.
        assert_eq!(judge("/Volumes/Macintosh HD/srv/data"), None);
        assert_eq!(
            judge("/Volumes/Macintosh HD/Users/alice/Documents/x").as_deref(),
            Some("/Users/alice/Documents")
        );
        assert_eq!(
            judge("/srv/home/Downloads").as_deref(),
            Some("/Users/alice/Downloads")
        );
        assert_eq!(judge("/srv/home/projects"), None);
        // A protected folder that is itself a link to an ordinary place.
        let moved = fake_links(&[("/Users/alice/Documents", "/srv/elsewhere")]);
        assert_eq!(
            blocked_through_links(&p, "/Users/alice/Documents/x", &moved),
            None
        );
        // A loop doesn't hang.
        let _ = judge("/srv/loop-a/x");
        // An ordinary volume is blocked.
        assert_eq!(
            judge("/Volumes/Backup/x").as_deref(),
            Some("/Volumes/Backup")
        );
        // Not enforcing: never asks about a link.
        let off = Policy {
            granted: true,
            ..p.clone()
        };
        let boom = |_: &str| -> Option<String> { panic!("must not look at the disk") };
        assert_eq!(
            blocked_through_links(&off, "/Users/alice/Documents", &boom),
            None
        );
    }

    #[test]
    fn links_inside_protected_places_are_never_looked_up() {
        let p = denied_policy();
        let asked = Mutex::new(Vec::<String>::new());
        let spy = |path: &str| {
            asked.lock().unwrap().push(path.to_string());
            None
        };
        assert!(blocked_through_links(&p, "/Users/alice/Documents/a/b/c", &spy).is_some());
        let asked = asked.into_inner().unwrap();
        // Up to the protected folder itself, never inside it.
        assert_eq!(
            asked,
            ["/Users", "/Users/alice", "/Users/alice/Documents"].map(String::from)
        );
    }

    #[test]
    fn a_folder_that_holds_a_protected_location_is_flagged() {
        let p = denied_policy();
        assert!(p.contains_protected("/Users/alice").is_some());
        assert!(p.contains_protected("/Users/alice/Library").is_some());
        assert!(p.contains_protected("/Users/alice/Library/").is_some());
        assert_eq!(p.contains_protected("/Users/alice/projects"), None);
        assert_eq!(p.contains_protected("/Users/alice/Documents/x"), None);
        assert_eq!(p.contains_protected("/Users/ali"), None);
        let granted = Policy { granted: true, ..p };
        assert_eq!(granted.contains_protected("/Users/alice"), None);
    }

    #[test]
    fn a_non_ascii_home_never_panics_and_is_still_judged() {
        let p = Policy {
            home: Some("/Users/josé".into()),
            ..denied_policy()
        };
        // `/tmp/abcdef` is 11 bytes: a byte slice of `/Users/josé/Desktop`
        // at 11 would fall inside the `é`.
        assert_eq!(p.contains_protected("/tmp/abcdef"), None);
        assert_eq!(p.contains_protected("/Users/jos"), None);
        assert_eq!(
            p.contains_protected("/Users/josé").as_deref().map(str::len),
            Some("/Users/josé/Desktop".len())
        );
        assert_eq!(
            p.blocked("/Users/josé/Documents/ü.txt").as_deref(),
            Some("/Users/josé/Documents")
        );
        assert_eq!(p.blocked("/Users/josé/projects/ü"), None);
        assert!(p.contains_protected("/users/JOSé/").is_some());
        // The guard path (a write op) with that home.
        let guard = force_policy_for_tests(Path::new("/Users/josé"), false);
        assert!(check_change("/tmp/abcdef").is_ok());
        assert!(check_change("/Users/josé/Desktop/x").is_err());
        assert!(check_change("/Users/josé/Library").is_err());
        drop(guard);
    }

    #[test]
    fn the_data_volume_firmlink_is_matched_by_segment_and_ignoring_case() {
        for path in [
            "/System/Volumes/Data/Users/alice/Documents/x",
            "/system/volumes/data/users/alice/documents/x",
            "/SYSTEM/VOLUMES/DATA/Users/alice/Documents",
        ] {
            assert!(loc(path).is_some(), "{path}");
        }
        assert_eq!(
            loc("/system/volumes/data/users/alice/documents/x").as_deref(),
            Some("/users/alice/documents")
        );
        // Not the data volume: a longer name, a different volume, too short.
        for path in [
            "/System/Volumes/DataX/Users/alice/Documents",
            "/System/Volumes/Datax/Users/alice/Documents",
            "/System/Volumes/Preboot/Users/alice/Documents",
            "/System/Volumes/Data",
            "/System/Volumes",
            "/System/Users/alice/Documents",
        ] {
            assert_eq!(loc(path), None, "{path}");
        }
        // Volumes under the firmlink are still volumes.
        assert_eq!(
            loc("/System/Volumes/Data/Volumes/Backup/x").as_deref(),
            Some("/Volumes/Backup")
        );
    }

    #[test]
    fn the_home_is_recognized_under_both_of_its_spellings() {
        let p = Policy {
            home: Some("/var/folders/ab/home".into()),
            home_resolved: Some("/private/var/folders/ab/home".into()),
            ..denied_policy()
        };
        for path in [
            "/var/folders/ab/home/Documents/a",
            "/private/var/folders/ab/home/Documents/a",
        ] {
            assert!(p.blocked(path).is_some(), "{path}");
        }
        assert_eq!(p.blocked("/private/var/folders/ab/home/projects"), None);
        assert!(
            p.contains_protected("/private/var/folders/ab/home")
                .is_some()
        );
        assert!(p.contains_protected("/var/folders/ab/home").is_some());
        let points = p.index_points(["/"]);
        assert!(points.contains(&"/private/var/folders/ab/home/Desktop".to_string()));
        assert!(points.contains(&"/var/folders/ab/home/Desktop".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn a_home_reached_through_a_link_is_judged_by_either_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("real/home/Documents")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("alias")).unwrap();
        let _guard = force_policy_for_tests(&root.join("alias/home"), false);
        assert!(check_native(&root.join("alias/home/Documents/a")).is_err());
        assert!(check_native(&root.join("real/home/Documents/a")).is_err());
        assert!(check_native(&root.join("alias/home/projects")).is_ok());
        assert!(check_native(&root.join("real/home/projects")).is_ok());
    }

    #[test]
    fn the_error_names_the_path_and_the_fix() {
        let e = denied("/Users/alice/Documents/a.txt", "/Users/alice/Documents");
        assert_eq!(e.code, ErrorCode::PermissionDenied);
        assert!(e.message.contains("Full Disk Access"), "{}", e.message);
        assert!(e.message.contains("/Users/alice/Documents/a.txt"));
        assert!(e.message.contains("Privacy & Security"));
        assert!(e.message.contains("within a minute"));
        let e = denied("/Users/alice/Documents", "/Users/alice/Documents");
        assert!(!e.message.contains("inside"), "{}", e.message);
    }

    #[test]
    fn the_forced_policy_drives_the_global_checks() {
        let dir = tempfile::tempdir().unwrap();
        // The OS temp folder is a link on a Mac (`/var` is `/private/var`):
        // the rules hold for the path as written and as resolved.
        let wire = |p: &Path| {
            crate::paths::native_to_wire(crate::paths::Flavor::CURRENT, p.to_str().unwrap())
                .unwrap()
        };
        let home = wire(dir.path());
        let guard = force_policy_for_tests(Path::new(&home), false);
        let docs = format!("{home}/Documents/a.txt");
        assert_eq!(
            check_wire(&docs).unwrap_err().code,
            ErrorCode::PermissionDenied
        );
        assert!(check_wire(&format!("{home}/projects")).is_ok());
        assert!(check_native(&dir.path().join("Desktop")).is_err());
        assert!(blocked_native(&dir.path().join("src")).is_none());
        // The resolved spelling of the same place.
        let real = std::fs::canonicalize(dir.path()).unwrap();
        assert!(check_native(&real.join("Documents/a.txt")).is_err());
        assert!(check_native(&real.join("projects")).is_ok());
        guard.set_granted(true);
        assert!(check_wire(&docs).is_ok());
        drop(guard);
        // Without the override this is Linux (or a granted Mac): open.
        if !cfg!(target_os = "macos") {
            assert!(check_wire(&docs).is_ok());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_real_symlink_into_a_protected_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::create_dir_all(root.join("srv")).unwrap();
        std::os::unix::fs::symlink(home.join("Documents"), root.join("srv/link")).unwrap();
        let _guard = force_policy_for_tests(&home, false);
        let via_link = root.join("srv/link/a.txt");
        assert!(check_native(&via_link).is_err());
        assert!(check_native(&root.join("srv/other")).is_ok());
    }

    #[test]
    fn detected_state_round_trips() {
        // A private cell: the process-wide one is moved by any test that
        // starts a status reporter.
        let cell = AtomicU8::new(UNPROBED);
        assert_eq!(load_state(&cell), None);
        store_state(&cell, Some(false));
        assert_eq!(load_state(&cell), Some(Some(false)));
        assert!(store_state(&cell, Some(true)));
        assert_eq!(load_state(&cell), Some(Some(true)));
        assert!(!store_state(&cell, Some(true)));
        assert!(store_state(&cell, None));
        assert_eq!(load_state(&cell), Some(None));
    }

    /// Runs on a Mac (CI): whether or not that machine has Full Disk Access,
    /// the real policy must be consistent with the real probe, never prompt
    /// and leave ordinary temp folders alone.
    #[cfg(target_os = "macos")]
    #[test]
    fn on_a_mac_the_real_policy_follows_the_real_probe() {
        // Other tests move the process-wide state (a forced policy, a fake
        // probe): wait for them, then record the real probe's answer.
        let _serial = serialize_for_tests();
        let probe =
            crate::sysuser::home_dir().and_then(|h| crate::status::probe_full_disk_access(&h));
        set_detected(probe);
        let policy = Policy::current();
        assert!(policy.macos);
        assert_eq!(policy.granted, probe == Some(true));
        assert_eq!(policy.enforcing(), probe != Some(true));
        // The OS temp folder (/var/folders/...) is not protected.
        let tmp = tempfile::tempdir().unwrap();
        let tmp = std::fs::canonicalize(tmp.path()).unwrap();
        assert!(check_native(&tmp).is_ok(), "{tmp:?}");
        assert!(check_native(&tmp.join("a/b")).is_ok());
        // Volumes and the user's Documents follow the grant.
        let docs = crate::sysuser::home_dir().unwrap().join("Documents");
        assert_eq!(check_native(&docs).is_ok(), probe == Some(true));
        assert_eq!(check_wire("/Volumes/Anything").is_ok(), probe == Some(true));
        // The boot volume's alias under /Volumes is only a way to say `/`.
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for e in entries.flatten() {
                if std::fs::read_link(e.path()).is_ok_and(|t| t == Path::new("/")) {
                    let tmp_via_alias = Path::new("/Volumes").join(e.file_name()).join("tmp");
                    assert!(check_native(&tmp_via_alias).is_ok(), "{tmp_via_alias:?}");
                }
            }
        }
    }
}
