//! What the agent reports about where things are: its user's home folder, the
//! sidebar shortcuts ("places") and the folder the UI opens the machine at.
//! The hello carries them; the hub keeps them while the agent is offline.
//!
//! Volumes and network shares are not places: the UI derives those from the
//! volumes the agent already reports.
//!
//! # macOS privacy prompts (TCC)
//!
//! Reading the contents of Desktop, Documents, Downloads (and other protected
//! folders) makes macOS ask the owner for permission, and the agent starts
//! long before anyone asked it to list one. So nothing here ever lists,
//! opens or canonicalizes a folder: whether a place exists comes from one
//! `stat` of the folder's own path ([`std::fs::metadata`]), which never
//! prompts. The same check runs on every OS.
//!
//! On top of that, while macOS hasn't granted Full Disk Access the places
//! [`crate::tcc`] protects (Desktop, Documents, Downloads, anything under
//! `/Volumes`, ...) are left out without even that `stat`: the agent refuses
//! to open them until the grant is there, so a shortcut would only lead to an
//! error. A `start_path` inside one is dropped too (the UI then opens the home
//! folder). The report goes out in the hello, and again as an
//! `AgentEvent::Places` while connected whenever it would come out different:
//! see [`Sent`] and the connection's volume watcher, which looks at Full Disk
//! Access and at the mounted volumes.

use crate::config::AgentConfig;
use crate::paths::{Flavor, native_to_wire};
use anyhow::{Result, bail};
use keepnet_proto::fs::{Place, PlaceKind};
use std::path::{Path, PathBuf};

/// Most `[[places]]` entries a config may hold. With Home and the six
/// well-known folders this stays within the 64 places the hub keeps.
pub const MAX_CONFIG_PLACES: usize = 56;
/// Longest `[[places]]` name, in characters.
pub const MAX_PLACE_NAME_CHARS: usize = 64;

/// The three hello fields this module fills.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlacesReport {
    pub home_path: Option<String>,
    pub start_path: Option<String>,
    pub places: Vec<Place>,
}

impl PlacesReport {
    /// The report as the event that replaces the hub's copy of it.
    pub fn into_event(self) -> keepnet_proto::agent::AgentEvent {
        keepnet_proto::agent::AgentEvent::Places {
            home_path: self.home_path,
            start_path: self.start_path,
            places: self.places,
        }
    }
}

/// What this connection last told the hub about the places, and what could
/// have changed them since: the decision of when to send a new report, kept
/// apart from the I/O so it can be tested.
///
/// The report depends on whether macOS Full Disk Access is granted (the
/// protected folders are left out until it is) and on what is mounted (a home
/// or folder on a volume that arrives later). The hello counts as the first
/// report; after that a fresh one is worth building when the grant differs from
/// what the last report assumed, or when the volumes changed, and worth
/// sending only when it differs from the last one sent.
#[derive(Debug)]
pub struct Sent {
    report: PlacesReport,
    /// Whether Full Disk Access counted as granted when `report` was built.
    granted: bool,
    /// The volumes changed (or the report was incomplete) and no complete
    /// report has been built since.
    stale: bool,
}

impl Sent {
    /// `report` is what the hello carried, built while `granted` held;
    /// `complete` is false when the hello had to go without the folder checks
    /// (they timed out), so the first chance should build it again.
    pub fn new(report: PlacesReport, granted: bool, complete: bool) -> Self {
        Self {
            report,
            granted,
            stale: !complete,
        }
    }

    /// Whether to build a report now: the grant is `granted` and the volumes
    /// did (`volumes_changed`) or didn't change since the last check. A change
    /// is remembered until a report has been built, so a build that was
    /// skipped or timed out is tried again on the next check.
    pub fn due(&mut self, granted: bool, volumes_changed: bool) -> bool {
        self.stale |= volumes_changed;
        self.stale || granted != self.granted
    }

    /// Records a freshly built report (built while `granted` held). Returns
    /// it when it differs from the one last sent, which is the one to send.
    pub fn record(&mut self, fresh: PlacesReport, granted: bool) -> Option<PlacesReport> {
        self.granted = granted;
        self.stale = false;
        if fresh == self.report {
            return None;
        }
        self.report = fresh.clone();
        Some(fresh)
    }
}

/// The OS user's home and well-known folders, as the OS says they are (not
/// yet checked for existence).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserFolders {
    pub home: Option<PathBuf>,
    pub desktop: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub music: Option<PathBuf>,
    pub videos: Option<PathBuf>,
}

impl UserFolders {
    /// Asks the OS. `dirs` reads `user-dirs.dirs` (XDG) on Linux, uses the
    /// known-folder API on Windows and `~/Desktop` and friends on macOS.
    pub fn detect() -> Self {
        let folders = Self {
            home: dirs::home_dir(),
            desktop: dirs::desktop_dir(),
            documents: dirs::document_dir(),
            downloads: dirs::download_dir(),
            pictures: dirs::picture_dir(),
            music: dirs::audio_dir(),
            videos: dirs::video_dir(),
        };
        // On Linux a folder `dirs` leaves out is either one the user turned
        // off in `user-dirs.dirs` (set to `$HOME/`), which must stay off, or
        // one never configured because there is no such file. Only the second
        // gets a guess. macOS and Windows always answer.
        let user_dirs = dirs::config_dir().map(|c| c.join("user-dirs.dirs"));
        if cfg!(target_os = "linux") && !user_dirs.is_some_and(|f| f.exists()) {
            folders.with_fallbacks()
        } else {
            folders
        }
    }

    /// Fills a missing well-known folder with `~/<English name>`: Linux
    /// machines without a `user-dirs.dirs` file still often have the folders.
    /// A folder that doesn't exist is dropped later, so a guess costs nothing.
    /// No guesses without a real home (none, or `/`).
    fn with_fallbacks(mut self) -> Self {
        let Some(home) = self.home.clone().filter(|h| h.parent().is_some()) else {
            return self;
        };
        for (slot, name) in [
            (&mut self.desktop, "Desktop"),
            (&mut self.documents, "Documents"),
            (&mut self.downloads, "Downloads"),
            (&mut self.pictures, "Pictures"),
            (&mut self.music, "Music"),
            (&mut self.videos, "Videos"),
        ] {
            if slot.is_none() {
                *slot = Some(home.join(name));
            }
        }
        self
    }
}

/// What this machine reports in its hello, given its config.
pub fn report(config: &AgentConfig) -> PlacesReport {
    let policy = crate::tcc::Policy::current();
    build_with(
        Flavor::CURRENT,
        &UserFolders::detect(),
        config,
        is_dir,
        |wire| policy.blocked(wire).is_some(),
    )
}

/// The report without touching the disk: only the configured `start_path`
/// and `[[places]]`. For when the folder checks take too long (a home on a
/// network share that doesn't answer).
///
/// It doesn't probe for Full Disk Access either (the probe touches the disk):
/// on macOS it assumes there is none, which judges paths by spelling alone.
pub fn report_from_config(config: &AgentConfig) -> PlacesReport {
    let policy = crate::tcc::Policy {
        macos: cfg!(target_os = "macos"),
        home: None,
        home_resolved: None,
        granted: false,
    };
    build_with(
        Flavor::CURRENT,
        &UserFolders::default(),
        config,
        |_| false,
        |wire| policy.blocked(wire).is_some(),
    )
}

/// Whether two wire paths name the same folder: case-insensitively where the
/// filesystem usually is (Windows, macOS).
fn same_path(flavor: Flavor, a: &str, b: &str) -> bool {
    if flavor == Flavor::Windows || cfg!(target_os = "macos") {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// True when `path` is a folder (or a link to one). One `stat`, no listing:
/// see the module's note on macOS.
fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// [`build_with`] where nothing is protected.
#[cfg(test)]
fn build(
    flavor: Flavor,
    folders: &UserFolders,
    config: &AgentConfig,
    is_dir: impl Fn(&Path) -> bool,
) -> PlacesReport {
    build_with(flavor, folders, config, is_dir, |_| false)
}

/// [`report`] with the OS facts, the existence check and the privacy rule
/// (`blocked`: a wire path the agent must keep away from) supplied.
fn build_with(
    flavor: Flavor,
    folders: &UserFolders,
    config: &AgentConfig,
    is_dir: impl Fn(&Path) -> bool,
    blocked: impl Fn(&str) -> bool,
) -> PlacesReport {
    let wire_of = |p: &Path| p.to_str().and_then(|t| native_to_wire(flavor, t));

    // A home of `/` is what a service account or a container with HOME=/
    // reports; it says nothing about where the user's files are.
    let home_path = folders
        .home
        .as_deref()
        .filter(|h| is_dir(h))
        .and_then(wire_of)
        .filter(|w| w != "/");
    let mut out = PlacesReport {
        home_path,
        ..PlacesReport::default()
    };

    let push = |places: &mut Vec<Place>, name: &str, wire: String, kind: PlaceKind| {
        if places.iter().all(|p| !same_path(flavor, &p.path, &wire)) {
            places.push(Place {
                name: name.to_string(),
                path: wire,
                kind,
            });
        }
    };

    // Without a real home there are no user folders either (a container
    // with HOME=/ would otherwise report its `/Music` mount as Music).
    if config.default_places && out.home_path.is_some() {
        if let Some(home) = &out.home_path {
            push(&mut out.places, "Home", home.clone(), PlaceKind::Home);
        }
        let known = [
            ("Desktop", &folders.desktop, PlaceKind::Desktop),
            ("Documents", &folders.documents, PlaceKind::Documents),
            ("Downloads", &folders.downloads, PlaceKind::Downloads),
            ("Pictures", &folders.pictures, PlaceKind::Pictures),
            ("Music", &folders.music, PlaceKind::Music),
            ("Videos", &folders.videos, PlaceKind::Videos),
        ];
        for (name, folder, kind) in known {
            let Some(folder) = folder.as_deref() else {
                continue;
            };
            let Some(wire) = wire_of(folder) else {
                continue;
            };
            // Judged by its path before anything touches it.
            if blocked(&wire) || !is_dir(folder) {
                continue;
            }
            // An XDG folder set to the home folder itself is not a place.
            if out.home_path.as_deref() == Some(wire.as_str()) {
                continue;
            }
            push(&mut out.places, name, wire, kind);
        }
    }

    // The owner listed these by hand, so they are reported even when the
    // folder is missing at this moment (a share that isn't mounted yet, a
    // drive that is unplugged). The hello is built once per connection, and a
    // check now would go stale.
    for place in &config.places {
        if let Some(wire) = native_to_wire(flavor, &place.path)
            && !blocked(&wire)
        {
            push(&mut out.places, place.name.trim(), wire, PlaceKind::Custom);
        }
    }

    out.start_path = config
        .start_path
        .as_deref()
        .and_then(|p| native_to_wire(flavor, p))
        .filter(|w| !blocked(w));
    out
}

/// Checks the `start_path` and `[[places]]` keys of a config.
pub(crate) fn validate(config: &AgentConfig) -> Result<()> {
    validate_with(Flavor::CURRENT, config)
}

fn validate_with(flavor: Flavor, config: &AgentConfig) -> Result<()> {
    if let Some(start) = &config.start_path
        && native_to_wire(flavor, start).is_none()
    {
        bail!("start_path {start:?} is not an absolute path (no `.` or `..` segments)");
    }
    if config.places.len() > MAX_CONFIG_PLACES {
        bail!(
            "places lists {} entries; the most is {MAX_CONFIG_PLACES}",
            config.places.len()
        );
    }
    for (i, place) in config.places.iter().enumerate() {
        let n = i + 1;
        let name = place.name.trim();
        if name.is_empty() {
            bail!("places entry {n}: name is empty");
        }
        if name.chars().count() > MAX_PLACE_NAME_CHARS {
            bail!("places entry {n}: name is longer than {MAX_PLACE_NAME_CHARS} characters");
        }
        if name.chars().any(char::is_control) {
            bail!("places entry {n}: name has a control character");
        }
        if native_to_wire(flavor, &place.path).is_none() {
            bail!(
                "places entry {n} ({name:?}): path {:?} is not an absolute path (no `.` or `..` segments)",
                place.path
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PlaceConfig;

    fn config() -> AgentConfig {
        toml::from_str(
            r#"
            hub_url = "https://hub.example.lan"
            node_id = "id"
            node_name = "node-a"
            credential = "kac_id.s"
            "#,
        )
        .unwrap()
    }

    fn wire(p: &Path) -> String {
        native_to_wire(Flavor::CURRENT, p.to_str().unwrap()).unwrap()
    }

    /// A fake home with Documents, Pictures and Downloads (a link), a file
    /// named Music, and no Desktop or Videos.
    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        folders: UserFolders,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("Documents")).unwrap();
        std::fs::create_dir_all(home.join("Pictures")).unwrap();
        std::fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), home.join("Downloads")).unwrap();
        #[cfg(not(unix))]
        std::fs::create_dir_all(home.join("Downloads")).unwrap();
        std::fs::write(home.join("Music"), b"not a folder").unwrap();
        let folders = UserFolders {
            home: Some(home.clone()),
            ..UserFolders::default()
        }
        .with_fallbacks();
        Fixture {
            _dir: dir,
            home,
            folders,
        }
    }

    fn names(r: &PlacesReport) -> Vec<&str> {
        r.places.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn home_first_then_only_the_folders_that_exist() {
        let f = fixture();
        let r = build(Flavor::CURRENT, &f.folders, &config(), is_dir);
        assert_eq!(r.home_path, Some(wire(&f.home)));
        // Desktop and Videos are missing; Music is a file.
        assert_eq!(names(&r), ["Home", "Documents", "Downloads", "Pictures"]);
        assert_eq!(r.places[0].kind, PlaceKind::Home);
        assert_eq!(r.places[0].path, wire(&f.home));
        assert_eq!(r.places[1].kind, PlaceKind::Documents);
        assert_eq!(r.places[1].path, wire(&f.home.join("Documents")));
        assert_eq!(r.places[2].kind, PlaceKind::Downloads);
        assert_eq!(r.places[3].kind, PlaceKind::Pictures);
        assert_eq!(r.start_path, None);
    }

    #[test]
    fn a_well_known_folder_that_is_the_home_folder_is_skipped() {
        let f = fixture();
        let mut folders = f.folders.clone();
        // XDG: XDG_DESKTOP_DIR="$HOME" is how people turn the folder off.
        folders.desktop = Some(f.home.clone());
        let r = build(Flavor::CURRENT, &folders, &config(), is_dir);
        assert!(!names(&r).contains(&"Desktop"), "{r:?}");
        assert_eq!(names(&r)[0], "Home");
    }

    #[test]
    fn two_folders_at_one_path_make_one_place() {
        let f = fixture();
        let mut folders = f.folders.clone();
        folders.pictures = Some(f.home.join("Documents"));
        let r = build(Flavor::CURRENT, &folders, &config(), is_dir);
        assert_eq!(names(&r), ["Home", "Documents", "Downloads"]);
    }

    #[test]
    fn no_home_means_no_home_path_and_no_guesses() {
        let r = build(
            Flavor::CURRENT,
            &UserFolders::default().with_fallbacks(),
            &config(),
            is_dir,
        );
        assert_eq!(r, PlacesReport::default());
    }

    #[test]
    fn a_root_home_gets_no_guessed_or_reported_user_folders() {
        // HOME=/ in a container with media mounted at /Music: not a place.
        let root = UserFolders {
            home: Some(PathBuf::from("/")),
            ..UserFolders::default()
        }
        .with_fallbacks();
        assert!(root.music.is_none(), "{root:?}");
        let with_music = UserFolders {
            home: Some(PathBuf::from("/")),
            music: Some(PathBuf::from("/")),
            ..UserFolders::default()
        };
        let r = build(Flavor::Unix, &with_music, &config(), |_| true);
        assert!(r.home_path.is_none() && r.places.is_empty(), "{r:?}");
    }

    #[test]
    fn windows_paths_dedupe_ignoring_case() {
        let folders = UserFolders {
            home: Some(PathBuf::from(r"C:\Users\alice")),
            documents: Some(PathBuf::from(r"C:\Users\alice\Documents")),
            ..UserFolders::default()
        };
        let mut cfg = config();
        cfg.places.push(crate::config::PlaceConfig {
            name: "Docs".into(),
            path: r"c:\users\alice\documents".into(),
        });
        let r = build(Flavor::Windows, &folders, &cfg, |_| true);
        assert_eq!(names(&r), vec!["Home", "Documents"], "{r:?}");
    }

    #[test]
    fn the_config_only_report_touches_nothing() {
        let mut cfg = config();
        cfg.start_path = Some(if cfg!(windows) {
            r"C:\data".into()
        } else {
            "/data".into()
        });
        let r = report_from_config(&cfg);
        assert!(r.home_path.is_none());
        assert!(r.start_path.is_some());
    }

    #[test]
    fn a_home_that_is_missing_or_the_root_is_no_home() {
        let f = fixture();
        let missing = UserFolders {
            home: Some(f.home.join("gone")),
            ..UserFolders::default()
        };
        assert_eq!(
            build(Flavor::CURRENT, &missing, &config(), is_dir).home_path,
            None
        );
        // `/` stands in for any home that is the filesystem root.
        let root = UserFolders {
            home: Some(PathBuf::from("/")),
            ..UserFolders::default()
        };
        assert_eq!(
            build(Flavor::Unix, &root, &config(), |_| true).home_path,
            None
        );
        // A home that is a file is no home either.
        let file = UserFolders {
            home: Some(f.home.join("Music")),
            ..UserFolders::default()
        };
        assert_eq!(
            build(Flavor::CURRENT, &file, &config(), is_dir).home_path,
            None
        );
    }

    #[test]
    fn existence_is_asked_of_the_folder_path_only() {
        // The check is given exactly the paths from the OS: it never has a
        // reason to list or open a protected folder.
        let f = fixture();
        let seen = std::cell::RefCell::new(Vec::<PathBuf>::new());
        build(Flavor::CURRENT, &f.folders, &config(), |p| {
            seen.borrow_mut().push(p.to_path_buf());
            is_dir(p)
        });
        let seen = seen.into_inner();
        assert!(seen.contains(&f.home.join("Documents")));
        assert!(
            seen.iter().all(|p| p.starts_with(&f.home)),
            "stat only inside home: {seen:?}"
        );
    }

    #[test]
    fn protected_places_are_left_out_without_a_stat() {
        let f = fixture();
        let mut c = config();
        let docs = f.home.join("Documents");
        c.places.push(crate::config::PlaceConfig {
            name: "Inbox".into(),
            path: docs.join("inbox").to_string_lossy().into_owned(),
        });
        c.start_path = Some(docs.to_string_lossy().into_owned());
        let protected = wire(&docs);
        let seen = std::cell::RefCell::new(Vec::<PathBuf>::new());
        let r = build_with(
            Flavor::CURRENT,
            &f.folders,
            &c,
            |p| {
                seen.borrow_mut().push(p.to_path_buf());
                is_dir(p)
            },
            |w| w == protected || w.starts_with(&format!("{protected}/")),
        );
        assert!(!names(&r).contains(&"Documents"), "{:?}", names(&r));
        assert!(!names(&r).contains(&"Inbox"), "{:?}", names(&r));
        assert!(names(&r).contains(&"Home"));
        assert_eq!(r.start_path, None);
        assert!(
            !seen.into_inner().contains(&docs),
            "a protected folder is never stat'ed"
        );
    }

    #[test]
    fn the_real_policy_lets_everything_through_off_macos() {
        if cfg!(target_os = "macos") {
            return;
        }
        let f = fixture();
        let policy = crate::tcc::Policy::current();
        let r = build_with(Flavor::CURRENT, &f.folders, &config(), is_dir, |w| {
            policy.blocked(w).is_some()
        });
        assert!(names(&r).contains(&"Documents"));
    }

    /// The config holds native paths; the report gives wire paths.
    fn native(p: &Path) -> String {
        p.to_str().unwrap().to_string()
    }

    #[test]
    fn config_places_follow_the_defaults_and_need_not_exist() {
        let f = fixture();
        let mut c = config();
        c.places = vec![
            PlaceConfig {
                name: "  Media ".into(),
                path: native(&f.home.join("Pictures")),
            },
            PlaceConfig {
                name: "Archive".into(),
                path: native(&f.home.join("not-mounted-yet")),
            },
        ];
        let r = build(Flavor::CURRENT, &f.folders, &c, is_dir);
        // The first entry points at Pictures, which is already listed.
        assert_eq!(
            names(&r),
            ["Home", "Documents", "Downloads", "Pictures", "Archive"]
        );
        let last = r.places.last().unwrap();
        assert_eq!(last.kind, PlaceKind::Custom);
        assert_eq!(last.path, wire(&f.home.join("not-mounted-yet")));
    }

    #[test]
    fn default_places_off_leaves_only_the_configured_ones() {
        let f = fixture();
        let mut c = config();
        c.default_places = false;
        c.start_path = Some(native(&f.home));
        c.places = vec![PlaceConfig {
            name: "Media".into(),
            path: native(&f.home.join("Pictures")),
        }];
        let r = build(Flavor::CURRENT, &f.folders, &c, is_dir);
        assert_eq!(names(&r), ["Media"]);
        assert_eq!(r.places[0].kind, PlaceKind::Custom);
        // Home is still reported as the home folder; it just isn't a place.
        assert_eq!(r.home_path, Some(wire(&f.home)));
        assert_eq!(r.start_path, Some(wire(&f.home)));
    }

    #[test]
    fn start_path_becomes_a_wire_path() {
        let mut c = config();
        c.start_path = Some(if cfg!(windows) {
            r"D:\Data\".into()
        } else {
            "/srv//data/".into()
        });
        let flavor = Flavor::CURRENT;
        let r = build(flavor, &UserFolders::default(), &c, is_dir);
        assert_eq!(
            r.start_path.as_deref(),
            Some(if cfg!(windows) {
                "/D:/Data"
            } else {
                "/srv/data"
            })
        );
    }

    #[test]
    fn fallbacks_fill_only_what_the_os_left_out() {
        let home = PathBuf::from("/home/alice");
        let f = UserFolders {
            home: Some(home.clone()),
            documents: Some(PathBuf::from("/data/docs")),
            ..UserFolders::default()
        }
        .with_fallbacks();
        assert_eq!(f.documents, Some(PathBuf::from("/data/docs")));
        assert_eq!(f.desktop, Some(home.join("Desktop")));
        assert_eq!(f.videos, Some(home.join("Videos")));
    }

    #[test]
    fn windows_paths_map_to_wire_paths() {
        let mut c = config();
        c.default_places = false;
        c.start_path = Some(r"D:\Data".into());
        c.places = vec![PlaceConfig {
            name: "Media".into(),
            path: r"E:\Media\Photos".into(),
        }];
        let folders = UserFolders {
            home: Some(PathBuf::from(r"C:\Users\alice")),
            ..UserFolders::default()
        };
        let r = build(Flavor::Windows, &folders, &c, |_| true);
        assert_eq!(r.home_path.as_deref(), Some("/C:/Users/alice"));
        assert_eq!(r.start_path.as_deref(), Some("/D:/Data"));
        assert_eq!(r.places[0].path, "/E:/Media/Photos");
    }

    #[test]
    fn validation_accepts_good_values() {
        let mut c = config();
        c.start_path = Some("/srv/data".into());
        c.places = vec![
            PlaceConfig {
                name: "Media".into(),
                path: "/srv/data/media".into(),
            },
            PlaceConfig {
                name: "x".repeat(MAX_PLACE_NAME_CHARS),
                path: "/srv/data/other".into(),
            },
        ];
        validate_with(Flavor::Unix, &c).unwrap();
        c.places = (0..MAX_CONFIG_PLACES)
            .map(|i| PlaceConfig {
                name: format!("Place {i}"),
                path: format!("/srv/data/{i}"),
            })
            .collect();
        validate_with(Flavor::Unix, &c).unwrap();
    }

    #[test]
    fn validation_names_the_key_in_each_error() {
        let ok = PlaceConfig {
            name: "Media".into(),
            path: "/srv/data/media".into(),
        };
        let err = |c: AgentConfig| format!("{:#}", validate_with(Flavor::Unix, &c).unwrap_err());

        let mut c = config();
        c.start_path = Some("data".into());
        assert!(err(c).contains("start_path"));

        let mut c = config();
        c.start_path = Some("/srv/../etc".into());
        assert!(err(c).contains("start_path"));

        let mut c = config();
        c.places = vec![PlaceConfig {
            path: "relative/dir".into(),
            ..ok.clone()
        }];
        let e = err(c);
        assert!(
            e.contains("places entry 1") && e.contains("relative/dir"),
            "{e}"
        );

        let mut c = config();
        c.places = vec![
            ok.clone(),
            PlaceConfig {
                name: "  ".into(),
                ..ok.clone()
            },
        ];
        let e = err(c);
        assert!(
            e.contains("places entry 2") && e.contains("name is empty"),
            "{e}"
        );

        let mut c = config();
        c.places = vec![PlaceConfig {
            name: "x".repeat(MAX_PLACE_NAME_CHARS + 1),
            ..ok.clone()
        }];
        assert!(err(c).contains("longer than 64"));

        let mut c = config();
        c.places = vec![PlaceConfig {
            name: "a\nb".into(),
            ..ok.clone()
        }];
        assert!(err(c).contains("control"));

        let mut c = config();
        c.places = vec![ok; MAX_CONFIG_PLACES + 1];
        assert!(err(c).contains("most is 56"));
    }

    #[test]
    fn config_validate_runs_these_checks() {
        let mut c = config();
        c.start_path = Some("relative".into());
        assert!(c.validate().is_err());
    }

    fn report_with(home: Option<&str>, names: &[&str]) -> PlacesReport {
        PlacesReport {
            home_path: home.map(str::to_string),
            start_path: None,
            places: names
                .iter()
                .map(|n| Place {
                    name: (*n).into(),
                    path: format!("/home/alice/{n}"),
                    kind: PlaceKind::Custom,
                })
                .collect(),
        }
    }

    #[test]
    fn sent_is_due_when_the_grant_or_the_volumes_change() {
        let mut sent = Sent::new(report_with(Some("/home/alice"), &["Media"]), false, true);
        assert!(!sent.due(false, false), "nothing moved");
        assert!(sent.due(true, false), "the grant appeared");
        assert!(
            sent.due(true, false),
            "still due until a report is recorded"
        );
        let fresh = report_with(Some("/home/alice"), &["Documents", "Media"]);
        assert_eq!(sent.record(fresh.clone(), true), Some(fresh));
        assert!(!sent.due(true, false), "the report now assumes the grant");
        assert!(sent.due(false, false), "the grant went away");
        assert!(sent.due(true, true), "a volume change counts");
    }

    #[test]
    fn sent_sends_only_a_report_that_differs() {
        let first = report_with(Some("/home/alice"), &["Media"]);
        let mut sent = Sent::new(first.clone(), true, true);
        assert!(sent.due(true, true));
        assert_eq!(sent.record(first.clone(), true), None, "same report");
        assert!(!sent.due(true, false), "the volume change was dealt with");
        let changed = report_with(None, &["Media"]);
        assert_eq!(sent.record(changed.clone(), true), Some(changed.clone()));
        assert_eq!(sent.record(changed, true), None, "not sent twice");
        // Back to the first one: that is a change from the last one sent.
        assert_eq!(sent.record(first.clone(), true), Some(first));
    }

    #[test]
    fn sent_remembers_a_volume_change_until_a_report_is_built() {
        let mut sent = Sent::new(report_with(None, &[]), false, true);
        assert!(sent.due(false, true));
        // The build timed out or was skipped: nothing recorded.
        assert!(sent.due(false, false), "tried again on the next check");
        sent.record(report_with(None, &[]), false);
        assert!(!sent.due(false, false));
    }

    #[test]
    fn an_incomplete_hello_report_is_built_again_at_once() {
        let mut sent = Sent::new(report_with(None, &[]), false, false);
        assert!(sent.due(false, false));
        let fresh = report_with(Some("/home/alice"), &[]);
        assert_eq!(sent.record(fresh.clone(), false), Some(fresh));
        assert!(!sent.due(false, false));
    }

    #[test]
    fn the_report_becomes_the_places_event() {
        let r = report_with(Some("/home/alice"), &["Media"]);
        let keepnet_proto::agent::AgentEvent::Places {
            home_path,
            start_path,
            places,
        } = r.clone().into_event()
        else {
            panic!("not a places event");
        };
        assert_eq!(home_path, r.home_path);
        assert_eq!(start_path, r.start_path);
        assert_eq!(places, r.places);
    }
}
