//! Search benchmark: generates a synthetic index of realistic path shapes
//! straight into an `index.db`, then times a fixed suite of queries.
//!
//! ```text
//! cargo run --release -p keepnet-hub --example search_bench -- <entries> [db-path] [--rounds N] [--shape realistic|compact]
//! ```
//!
//! Two path shapes. `realistic` (the default) puts every unit of data under
//! one of a few "shelves": two to five extra folders with full-word names
//! below the area's base folder, the way real home folders, project trees,
//! photo libraries and backups nest (`Pictures/Family Trips/2019 Italy/
//! Rome/...`). Entries come out with a median depth around 9 and full paths
//! of about 120 characters; that is the shape to size disks with. `compact`
//! is the older, shallower layout (median depth 6, full paths of about 55
//! characters) that the search timings were first recorded with; it is kept
//! so those numbers can be reproduced, and its database is named
//! `index-<entries>-compact.db`.
//!
//! Prefer `scripts/bench-search.sh`, which also keeps SQLite's temporary
//! files next to the database. An existing `db-path` is reused (the run fails
//! when it is empty or from another schema version, so a stale file can't
//! pass for a benchmark); a new one is generated into `<db-path>.tmp` and
//! renamed when complete, so an interrupted run leaves no half-built file.
//!
//! The generator writes `entries` rows with triggers and secondary indexes
//! dropped (fast), then recreates them from the SQL the hub itself created
//! and rebuilds the trigram index in one pass. The result is checked to have
//! exactly the schema a fresh hub creates.

use keepnet_hub::index::IndexStore;
use keepnet_hub::index::search::{SearchNode, search};
use keepnet_hub::index::store::{SCHEMA_VERSION, category_code, ext_of, kind_code};
use keepnet_proto::api::{SearchQuery, SearchResponse};
use keepnet_proto::{EntryKind, FileCategory};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// --- Random numbers --------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }
    fn chance(&mut self, p: f64) -> bool {
        self.unit() < p
    }
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.unit().max(1e-12), self.unit());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
    fn lognormal(&mut self, median: f64, sigma: f64) -> i64 {
        (median * (sigma * self.normal()).exp()) as i64
    }
}

// --- Vocabulary -------------------------------------------------------------

/// Common words in file and folder names, most common first.
const WORDS: &str = "report notes photo main index config draft final backup project meeting summary \
invoice budget plan design test data old new copy scan image video music document letter resume \
contract receipt statement schedule proposal presentation screenshot download setup install readme \
license changelog todo ideas research paper article chapter lecture homework assignment class course \
project1 trip vacation holiday family birthday wedding christmas summer winter spring autumn weekend \
home work personal shared public private archive misc stuff temp tmp session recording interview \
podcast episode season album single demo mix master track song playlist book guide manual tutorial \
reference template sample example prototype mockup wireframe logo icon banner poster flyer brochure \
catalog inventory order shipment payment tax return refund claim policy insurance medical dental \
recipe menu shopping list calendar agenda minutes memo email draft2 thesis dissertation abstract \
server client router handler model view controller service auth session database query parser lexer \
compiler runtime kernel driver module package library component widget layout theme style script \
build deploy release debug trace profile metrics monitor alert incident postmortem roadmap sprint \
backlog ticket issue review feedback survey analysis forecast revenue expense profit margin quarterly \
annual monthly weekly daily overview details notes2 final2 v2 version latest current previous next \
alpha beta gamma delta sigma omega north south east west central pacific atlantic mountain river \
lake forest desert ocean island city village garden kitchen bedroom office studio garage basement \
roof window door floor wall ceiling paint furniture lamp table chair sofa bed shelf cabinet drawer \
camera lens tripod flash filter sensor battery charger cable adapter monitor keyboard mouse speaker \
headphone microphone router switch modem printer scanner tablet phone laptop desktop console \
controller game level boss quest inventory save slot profile settings options keymap shader texture \
sprite tileset sound effect voice dialog cutscene trailer";

fn words() -> Vec<&'static str> {
    WORDS.split_whitespace().collect()
}

/// Deterministic made-up word `i` (three consonant-vowel syllables).
fn pseudo(i: usize) -> String {
    const C: &[u8] = b"bcdfghklmnprstvz";
    const V: &[u8] = b"aeiou";
    let mut n = i % 512_000;
    let mut s = String::with_capacity(6);
    for _ in 0..3 {
        let syl = n % 80;
        n /= 80;
        s.push(C[syl / 5] as char);
        s.push(V[syl % 5] as char);
    }
    s
}

struct Vocab {
    words: Vec<&'static str>,
}

impl Vocab {
    /// A word: mostly common ones (heavy head), sometimes made up.
    fn word(&self, rng: &mut Rng) -> String {
        if rng.chance(0.12) {
            pseudo(rng.below(300_000))
        } else {
            let r = (self.words.len() as f64 * rng.unit().powf(2.4)) as usize;
            self.words[r.min(self.words.len() - 1)].to_string()
        }
    }
    fn cap(&self, rng: &mut Rng) -> String {
        let w = self.word(rng);
        capitalize(&w)
    }
    fn phrase(&self, rng: &mut Rng, n: usize) -> String {
        (0..n).map(|_| self.cap(rng)).collect::<Vec<_>>().join(" ")
    }
    fn phrase_r(&self, rng: &mut Rng, lo: usize, hi: usize) -> String {
        let n = rng.range(lo, hi);
        self.phrase(rng, n)
    }
    fn kebab_r(&self, rng: &mut Rng, lo: usize, hi: usize) -> String {
        let n = rng.range(lo, hi);
        self.kebab(rng, n)
    }
    fn snake_r(&self, rng: &mut Rng, lo: usize, hi: usize) -> String {
        let n = rng.range(lo, hi);
        self.snake(rng, n)
    }
    fn kebab(&self, rng: &mut Rng, n: usize) -> String {
        (0..n).map(|_| self.word(rng)).collect::<Vec<_>>().join("-")
    }
    fn snake(&self, rng: &mut Rng, n: usize) -> String {
        (0..n).map(|_| self.word(rng)).collect::<Vec<_>>().join("_")
    }
}

fn capitalize(w: &str) -> String {
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// --- Dates --------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const DAY_MS: i64 = 86_400_000;

// --- The emitter ----------------------------------------------------------------

struct Em<'a> {
    stmt: rusqlite::Statement<'a>,
    nkey: i64,
    dirs: HashSet<String>,
    left: u64,
    now: i64,
    rng: Rng,
    v: &'a Vocab,
    counter: u64,
}

impl Em<'_> {
    fn full(&self) -> bool {
        self.left == 0
    }

    fn row(&mut self, parent: &str, name: &str, kind: EntryKind, size: i64, mtime: i64) {
        if self.left == 0 {
            return;
        }
        self.left -= 1;
        let cat = FileCategory::from_name(name, kind);
        let (listed_mtime, listed) = if kind == EntryKind::Dir {
            (Some(mtime), 1)
        } else {
            (None, 0)
        };
        let flags = if name.starts_with('.') { 2 } else { 0 };
        self.stmt
            .execute(params![
                self.nkey,
                parent,
                name,
                ext_of(name),
                kind_code(kind),
                category_code(cat),
                if kind == EntryKind::Dir { 0 } else { size },
                mtime,
                flags,
                listed_mtime,
                listed
            ])
            .expect("insert");
    }

    fn file(&mut self, parent: &str, name: &str, size: i64, mtime: i64) {
        self.row(parent, name, EntryKind::File, size, mtime);
    }

    /// Adds a folder unless it exists (or the budget is spent).
    fn dir(&mut self, parent: &str, name: &str, mtime: i64) -> Option<String> {
        if self.left == 0 {
            return None;
        }
        let path = if parent == "/" {
            format!("/{name}")
        } else {
            format!("{parent}/{name}")
        };
        if !self.dirs.insert(path.clone()) {
            return None;
        }
        self.row(parent, name, EntryKind::Dir, 0, mtime);
        Some(path)
    }

    /// A folder that didn't exist before, trying `name`, then `name 2`...
    fn fresh_dir(&mut self, parent: &str, name: &str, mtime: i64) -> Option<String> {
        if let Some(p) = self.dir(parent, name, mtime) {
            return Some(p);
        }
        for i in 2..50 {
            if self.full() {
                return None;
            }
            if let Some(p) = self.dir(parent, &format!("{name} {i}"), mtime) {
                return Some(p);
            }
        }
        None
    }

    /// Creates every folder of `path` that doesn't exist yet.
    fn mk_path(&mut self, path: &str) {
        let mut cur = String::from("/");
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let m = self.now - self.rng.below(900) as i64 * DAY_MS;
            let parent = cur.clone();
            self.dir(&parent, part, m);
            cur = if parent == "/" {
                format!("/{part}")
            } else {
                format!("{parent}/{part}")
            };
        }
    }

    /// Mostly recent, long tail over six years.
    fn recent(&mut self) -> i64 {
        let age_days = 365.0 * 6.0 * self.rng.unit().powf(2.2);
        self.now - (age_days * DAY_MS as f64) as i64 - self.rng.below(DAY_MS as usize) as i64
    }

    fn size(&mut self, median: f64, sigma: f64) -> i64 {
        self.rng.lognormal(median, sigma).max(1)
    }
}

// --- Areas ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Area {
    Photos,
    Music,
    Media,
    Projects,
    Docs,
    Downloads,
    Deep,
    /// Names with accents and other scripts (decomposed on the macOS node).
    Intl,
}

fn photo_unit(em: &mut Em, base: &str) {
    let r = em.rng.unit();
    let year = 2026 - (19.0 * r.powf(1.6)) as i64;
    let month = em.rng.range(1, 12) as i64;
    let ys = year.to_string();
    let ydir = {
        let t = em.now - em.rng.below(400) as i64 * DAY_MS;
        em.dir(base, &ys, t)
            .unwrap_or_else(|| format!("{base}/{ys}"))
    };
    let first = days_from_civil(year, month, 1) * DAY_MS;
    let mname = if em.rng.chance(0.5) {
        format!("{month:02}")
    } else {
        format!("{month:02} - {}", em.v.phrase(&mut em.rng, 2))
    };
    let Some(mdir) = em.fresh_dir(&ydir, &mname, (first + 20 * DAY_MS).min(em.now)) else {
        return;
    };
    let upper = em.rng.chance(0.6);
    let n = em.rng.range(30, 500);
    let start = em.rng.range(1, 9000);
    let mut num = start;
    for i in 0..n {
        if em.full() {
            return;
        }
        num += em.rng.range(1, 2);
        let t = (first + em.rng.below(27 * DAY_MS as usize) as i64).min(em.now);
        let (name, size) = match em.rng.below(20) {
            0 => (format!("VID_{num:04}.MP4"), em.size(120e6, 1.0)),
            1 => (format!("DSC_{num:04}.NEF"), em.size(25e6, 0.3)),
            2 => (
                format!(
                    "PXL_{year}{month:02}{:02}_{num:09}.jpg",
                    em.rng.range(1, 28)
                ),
                em.size(3e6, 0.4),
            ),
            _ if upper => (format!("IMG_{num:04}.JPG"), em.size(4e6, 0.5)),
            _ => (format!("IMG_{num:04}.jpg"), em.size(4e6, 0.5)),
        };
        // Some numbers repeat across the kinds above; keep names unique.
        let name = if i % 7 == 0 {
            format!("{i}-{name}")
        } else {
            name
        };
        em.file(&mdir, &name, size, t);
    }
    if em.rng.chance(0.3) {
        let t = (first + 25 * DAY_MS).min(em.now);
        if let Some(ed) = em.dir(&mdir, "Edited", t) {
            for i in 0..em.rng.range(3, 40) {
                let name = format!("IMG_{:04}-edit.jpg", start + i);
                let size = em.size(5e6, 0.4);
                em.file(&ed, &name, size, t + i as i64 * 1000);
            }
        }
    }
    if em.rng.chance(0.08) {
        let t = em.recent();
        let name = format!(
            "Screenshot {year}-{month:02}-{:02} at 10.{:02}.{:02}.png",
            em.rng.range(1, 28),
            em.rng.below(60),
            em.rng.below(60)
        );
        let size = em.size(1e6, 0.8);
        em.file(&mdir, &name, size, t);
    }
}

fn music_unit(em: &mut Em, base: &str) {
    let artist = em.v.phrase(&mut em.rng, 2);
    let t = em.recent();
    let Some(adir) = em.fresh_dir(base, &artist, t) else {
        return;
    };
    for _ in 0..em.rng.range(1, 4) {
        if em.full() {
            return;
        }
        let year = em.rng.range(1975, 2025);
        let album = format!("{} ({year})", em.v.phrase_r(&mut em.rng, 1, 3));
        let t = em.recent();
        let Some(dir) = em.fresh_dir(&adir, &album, t) else {
            continue;
        };
        let ext = if em.rng.chance(0.35) {
            "flac"
        } else if em.rng.chance(0.2) {
            "m4a"
        } else {
            "mp3"
        };
        for n in 1..=em.rng.range(6, 18) {
            let title = em.v.phrase_r(&mut em.rng, 1, 4);
            let size = if ext == "flac" {
                em.size(30e6, 0.3)
            } else {
                em.size(8e6, 0.3)
            };
            em.file(&dir, &format!("{n:02} - {title}.{ext}"), size, t);
        }
        if em.rng.chance(0.7) {
            em.file(&dir, "cover.jpg", 400_000, t);
        }
    }
}

fn media_unit(em: &mut Em, base: &str) {
    let t = em.recent();
    if em.rng.chance(0.55) {
        let title = format!(
            "{} ({})",
            em.v.phrase_r(&mut em.rng, 1, 4),
            em.rng.range(1960, 2025)
        );
        let Some(dir) = em.fresh_dir(&format!("{base}/movies"), &title, t) else {
            em.mk_path(&format!("{base}/movies"));
            return;
        };
        let size = em.size(4e9, 0.7);
        em.file(&dir, &format!("{title}.mkv"), size, t);
        if em.rng.chance(0.6) {
            em.file(&dir, &format!("{title}.en.srt"), 80_000, t);
        }
        em.file(&dir, "poster.jpg", 300_000, t);
    } else {
        let show = em.v.phrase_r(&mut em.rng, 1, 3);
        let Some(sdir) = em.fresh_dir(&format!("{base}/tv"), &show, t) else {
            em.mk_path(&format!("{base}/tv"));
            return;
        };
        for s in 1..=em.rng.range(1, 5) {
            if em.full() {
                return;
            }
            let Some(sd) = em.dir(&sdir, &format!("Season {s:02}"), t) else {
                continue;
            };
            for e in 1..=em.rng.range(6, 22) {
                let title = em.v.phrase_r(&mut em.rng, 1, 4);
                let size = em.size(1.2e9, 0.4);
                em.file(
                    &sd,
                    &format!("{show} - S{s:02}E{e:02} - {title}.mkv"),
                    size,
                    t,
                );
            }
        }
    }
}

fn project_unit(em: &mut Em, base: &str) {
    let t = em.recent();
    let name = em.v.kebab_r(&mut em.rng, 1, 3);
    let Some(root) = em.fresh_dir(base, &name, t) else {
        return;
    };
    let rust = em.rng.chance(0.4);
    let (ext, manifest) = if rust {
        ("rs", "Cargo.toml")
    } else if em.rng.chance(0.7) {
        ("ts", "package.json")
    } else {
        ("py", "pyproject.toml")
    };
    for f in ["README.md", manifest, ".gitignore", "LICENSE"] {
        let size = em.size(3000.0, 1.0);
        em.file(&root, f, size, t);
    }
    let Some(src) = em.dir(&root, "src", t) else {
        return;
    };
    em.file(
        &src,
        if rust {
            "main.rs"
        } else if ext == "ts" {
            "index.ts"
        } else {
            "__init__.py"
        },
        4000,
        t,
    );
    let modules = em.rng.range(2, 8);
    for _ in 0..modules {
        if em.full() {
            return;
        }
        let m = em.v.snake(&mut em.rng, 1);
        let Some(mdir) = em.fresh_dir(&src, &m, t) else {
            continue;
        };
        let mut cur = mdir;
        for depth in 0..em.rng.range(1, 3) {
            for _ in 0..em.rng.range(2, 14) {
                let stem = em.v.snake_r(&mut em.rng, 1, 2);
                let ext = if ext == "ts" && em.rng.chance(0.3) {
                    "tsx"
                } else {
                    ext
                };
                let size = em.size(7000.0, 1.0);
                let t = em.recent();
                // Unique within the folder by suffixing the depth/ordinal.
                let name = format!("{stem}_{}.{ext}", em.counter);
                em.counter += 1;
                em.file(&cur, &name, size, t);
            }
            if depth == 0 && em.rng.chance(0.5) {
                let sub = em.v.snake(&mut em.rng, 1);
                match em.fresh_dir(&cur, &sub, t) {
                    Some(p) => cur = p,
                    None => break,
                }
            } else {
                break;
            }
        }
    }
    if let Some(docs) = em.dir(&root, "docs", t) {
        for _ in 0..em.rng.range(2, 20) {
            let name = format!("{}-{}.md", em.v.kebab_r(&mut em.rng, 1, 3), em.counter);
            em.counter += 1;
            let size = em.size(5000.0, 1.0);
            em.file(&docs, &name, size, t);
        }
    }
    if let Some(tests) = em.dir(&root, "tests", t) {
        for _ in 0..em.rng.range(1, 10) {
            let name = format!("test_{}_{}.{ext}", em.v.snake(&mut em.rng, 1), em.counter);
            em.counter += 1;
            let size = em.size(3000.0, 0.8);
            em.file(&tests, &name, size, t);
        }
    }
}

fn docs_unit(em: &mut Em, base: &str) {
    let t = em.recent();
    let topic = em.v.phrase_r(&mut em.rng, 1, 2);
    let Some(tdir) = em.fresh_dir(base, &topic, t) else {
        return;
    };
    let years = em.rng.range(1, 3);
    for y in 0..years {
        if em.full() {
            return;
        }
        let year = 2025 - y - em.rng.below(4);
        let dir = em
            .dir(&tdir, &year.to_string(), t)
            .unwrap_or_else(|| tdir.clone());
        for _ in 0..em.rng.range(4, 40) {
            let ext = ["pdf", "pdf", "docx", "xlsx", "txt", "md", "pptx", "csv"][em.rng.below(8)];
            let name = match em.rng.below(5) {
                0 => format!("Invoice {}.{ext}", 1000 + em.counter),
                1 => format!("{}-{year}-{}.{ext}", em.v.kebab(&mut em.rng, 2), em.counter),
                2 => format!("{} {}.{ext}", em.v.phrase(&mut em.rng, 2), em.counter),
                _ => format!(
                    "{}_{}_{}.{ext}",
                    em.v.snake(&mut em.rng, 2),
                    year,
                    em.counter
                ),
            };
            em.counter += 1;
            let size = em.size(250e3, 1.3);
            let mt = em.recent();
            em.file(&dir, &name, size, mt);
        }
    }
}

/// `s` with accented Latin letters written as a letter plus a combining
/// mark, the way macOS stores file names.
fn decompose(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        let (base, mark) = match c {
            'é' => ('e', '\u{301}'),
            'è' => ('e', '\u{300}'),
            'ê' => ('e', '\u{302}'),
            'ë' => ('e', '\u{308}'),
            'É' => ('E', '\u{301}'),
            'ü' => ('u', '\u{308}'),
            'û' => ('u', '\u{302}'),
            'ö' => ('o', '\u{308}'),
            'ô' => ('o', '\u{302}'),
            'ä' => ('a', '\u{308}'),
            'å' => ('a', '\u{30a}'),
            'Å' => ('A', '\u{30a}'),
            'ï' => ('i', '\u{308}'),
            'ñ' => ('n', '\u{303}'),
            'ç' => ('c', '\u{327}'),
            c => {
                out.push(c);
                continue;
            }
        };
        out.push(base);
        out.push(mark);
    }
    out
}

fn intl_unit(em: &mut Em, base: &str) {
    const TOPICS: &[&str] = &[
        "Crème brûlée",
        "Résumé",
        "Café notes",
        "Ångström",
        "Münchner Notizen",
        "Élan vital",
        "Señor",
        "naïve",
        "Zoë",
        "日本語のメモ",
        "Привет",
        "Éclair",
    ];
    let mac = em.nkey == 3;
    let spell = |s: &str| if mac { decompose(s) } else { s.to_string() };
    let t = em.recent();
    let topic = TOPICS[em.rng.below(TOPICS.len())];
    let Some(dir) = em.fresh_dir(base, &spell(topic), t) else {
        return;
    };
    for _ in 0..em.rng.range(3, 20) {
        if em.full() {
            return;
        }
        let ext = ["pdf", "docx", "txt", "jpg", "md"][em.rng.below(5)];
        let word = TOPICS[em.rng.below(TOPICS.len())];
        let name = format!("{} {}.{ext}", spell(word), em.counter);
        em.counter += 1;
        let size = em.size(200e3, 1.4);
        let mt = em.recent();
        em.file(&dir, &name, size, mt);
    }
}

fn downloads_unit(em: &mut Em, base: &str) {
    for _ in 0..em.rng.range(10, 60) {
        if em.full() {
            return;
        }
        let ext = [
            "zip", "pdf", "dmg", "exe", "deb", "iso", "tar.gz", "png", "msi", "AppImage",
        ][em.rng.below(10)];
        let name = format!(
            "{}-{}.{}.{}_{}.{ext}",
            em.v.word(&mut em.rng),
            em.rng.range(0, 9),
            em.rng.range(0, 30),
            em.rng.range(0, 9),
            em.counter
        );
        em.counter += 1;
        let size = em.size(40e6, 1.6);
        let t = em.recent();
        em.file(base, &name, size, t);
    }
}

fn deep_unit(em: &mut Em, base: &str) {
    let t = em.recent();
    let date = format!(
        "{}-{:02}-{:02}",
        em.rng.range(2018, 2026),
        em.rng.range(1, 12),
        em.rng.range(1, 28)
    );
    let Some(mut cur) = em.fresh_dir(base, &date, t) else {
        return;
    };
    for depth in 0..em.rng.range(6, 14) {
        if em.full() {
            return;
        }
        for _ in 0..em.rng.range(2, 25) {
            let ext = [
                "jpg", "pdf", "txt", "zip", "docx", "mp3", "json", "log", "bak",
            ][em.rng.below(9)];
            let name = format!("{}_{}.{ext}", em.v.snake_r(&mut em.rng, 1, 3), em.counter);
            em.counter += 1;
            let size = em.size(300e3, 1.8);
            let mt = em.recent();
            em.file(&cur, &name, size, mt);
        }
        let sub = if depth % 3 == 0 {
            em.v.cap(&mut em.rng)
        } else {
            em.v.word(&mut em.rng)
        };
        match em.fresh_dir(&cur, &sub, t) {
            Some(p) => cur = p,
            None => return,
        }
    }
}

/// How deep and long the generated paths are (see the module docs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    Realistic,
    Compact,
}

struct Profile {
    name: &'static str,
    share: f64,
    /// (area, base folder, weight)
    areas: &'static [(Area, &'static str, u32)],
}

const PROFILES: &[Profile] = &[
    Profile {
        name: "node-a",
        share: 0.28,
        areas: &[
            (Area::Photos, "/home/alex/Pictures", 25),
            (Area::Music, "/home/alex/Music", 8),
            (Area::Projects, "/home/alex/projects", 35),
            (Area::Docs, "/home/alex/Documents", 15),
            (Area::Downloads, "/home/alex/Downloads", 8),
            (Area::Deep, "/home/alex/archive", 9),
            (Area::Intl, "/home/alex/Documents/International", 3),
        ],
    },
    Profile {
        name: "node-b",
        share: 0.30,
        areas: &[
            (Area::Photos, "/srv/photos", 38),
            (Area::Music, "/srv/music", 18),
            (Area::Media, "/srv/media", 8),
            (Area::Docs, "/srv/docs", 12),
            (Area::Deep, "/srv/backup", 24),
            (Area::Intl, "/srv/docs/international", 3),
        ],
    },
    Profile {
        name: "node-c",
        share: 0.14,
        areas: &[
            (Area::Photos, "/Users/sam/Pictures", 30),
            (Area::Projects, "/Users/sam/Developer", 30),
            (Area::Docs, "/Users/sam/Documents", 20),
            (Area::Downloads, "/Users/sam/Downloads", 10),
            (Area::Music, "/Users/sam/Music", 10),
            (Area::Intl, "/Users/sam/Documents/International", 6),
        ],
    },
    Profile {
        name: "node-d",
        share: 0.08,
        areas: &[
            (Area::Projects, "/srv/git", 60),
            (Area::Docs, "/srv/docs", 15),
            (Area::Deep, "/var/backups", 25),
        ],
    },
    Profile {
        name: "node-e",
        share: 0.12,
        areas: &[
            (Area::Media, "/mnt/media", 55),
            (Area::Music, "/mnt/music", 25),
            (Area::Photos, "/mnt/photos", 20),
        ],
    },
    Profile {
        name: "node-f",
        share: 0.08,
        areas: &[
            (Area::Photos, "/C:/Users/pat/Pictures", 20),
            (Area::Docs, "/C:/Users/pat/Documents", 25),
            (Area::Downloads, "/C:/Users/pat/Downloads", 15),
            (Area::Music, "/C:/Users/pat/Music", 10),
            (Area::Projects, "/D:/projects", 20),
            (Area::Deep, "/D:/backup", 10),
            (Area::Intl, "/C:/Users/pat/Documents/International", 3),
        ],
    },
];

// --- Generation ---------------------------------------------------------------------

fn schema_objects(conn: &Connection) -> Vec<(String, String)> {
    let mut stmt = conn
        .prepare(
            "SELECT type || ' ' || name, COALESCE(sql, '') FROM sqlite_master \
             WHERE name NOT LIKE 'sqlite_%' ORDER BY 1",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

/// A folder below `base`, two to five levels down, named the way people
/// name folders (several words, years, sometimes kebab or snake case), made
/// with all its parents. Used as the place a unit of data lands.
fn make_shelf(em: &mut Em, area: Area, base: &str) -> String {
    let levels = em.rng.range(2, 5);
    let mut path = base.to_string();
    for _ in 0..levels {
        let name = match (area, em.rng.below(6)) {
            (Area::Projects, 0..=3) => em.v.kebab_r(&mut em.rng, 1, 3),
            (_, 0) => format!(
                "{} {}",
                em.v.phrase_r(&mut em.rng, 1, 3),
                em.rng.range(2008, 2025)
            ),
            (_, 1) => em.v.snake_r(&mut em.rng, 2, 3),
            (_, 2) => em.v.phrase_r(&mut em.rng, 2, 4),
            _ => em.v.phrase_r(&mut em.rng, 1, 3),
        };
        em.mk_path(&format!("{path}/{name}"));
        path = format!("{path}/{name}");
    }
    if area == Area::Media {
        em.mk_path(&format!("{path}/movies"));
        em.mk_path(&format!("{path}/tv"));
    }
    path
}

fn generate(path: &Path, total: u64, now: i64, shape: Shape) -> anyhow::Result<()> {
    // The schema exactly as a hub creates it.
    drop(IndexStore::open(path)?);
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "OFF")?;
    conn.pragma_update(None, "synchronous", "OFF")?;
    conn.pragma_update(None, "cache_size", -4_000_000)?;
    conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;

    // Take the secondary indexes and triggers off for the bulk load.
    let objects: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT name, sql FROM sqlite_master WHERE type IN ('index', 'trigger') AND sql IS NOT NULL",
        )?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<_, _>>()?
    };
    for (name, sql) in &objects {
        let kind = if sql.to_uppercase().contains("TRIGGER") {
            "TRIGGER"
        } else {
            "INDEX"
        };
        conn.execute(&format!("DROP {kind} {name}"), [])?;
    }

    let v = Vocab { words: words() };
    let started = Instant::now();
    let mut done = 0u64;
    conn.execute_batch("BEGIN")?;
    for (i, p) in PROFILES.iter().enumerate() {
        let nkey = i as i64 + 1;
        conn.execute(
            "INSERT INTO index_nodes(nkey, node_id, epoch, seq, last_update) VALUES (?1, ?2, 'bench', 1, ?3)",
            params![nkey, format!("bench-{}", p.name), now],
        )?;
        let budget = if i + 1 == PROFILES.len() {
            total - done
        } else {
            (total as f64 * p.share) as u64
        };
        let mut em = Em {
            stmt: conn.prepare(
                "INSERT INTO entries(nkey, parent, name, ext, kind, category, size, mtime, flags, listed_mtime, listed) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?,
            nkey,
            dirs: HashSet::new(),
            left: budget + 1,
            now,
            rng: Rng(0xC0FFEE ^ (nkey as u64) << 32),
            v: &v,
            counter: 0,
        };
        // The root row, then the base folders.
        em.row("", "", EntryKind::Dir, 0, now);
        let weights: u32 = p.areas.iter().map(|a| a.2).sum();
        for (area, base, _) in p.areas {
            em.mk_path(base);
            if *area == Area::Media {
                em.mk_path(&format!("{base}/movies"));
                em.mk_path(&format!("{base}/tv"));
            }
        }
        // Realistic shape: the shelves each area's units are placed under.
        let shelves: Vec<Vec<String>> = p
            .areas
            .iter()
            .map(|(area, base, weight)| {
                if shape == Shape::Compact {
                    return vec![base.to_string()];
                }
                // Wider for areas with many entries, never fewer than a few.
                let share = (budget as f64 * *weight as f64 / weights as f64) / 1500.0;
                let n = (share as usize).clamp(6, 400);
                (0..n).map(|_| make_shelf(&mut em, *area, base)).collect()
            })
            .collect();
        while !em.full() {
            let mut pick = em.rng.below(weights as usize) as u32;
            let ai = p
                .areas
                .iter()
                .position(|a| {
                    if pick < a.2 {
                        true
                    } else {
                        pick -= a.2;
                        false
                    }
                })
                .unwrap();
            let area = p.areas[ai].0;
            let pool = &shelves[ai];
            // A few shelves hold most of the units.
            let idx = ((pool.len() as f64) * em.rng.unit().powf(1.8)) as usize;
            let base = pool[idx.min(pool.len() - 1)].as_str();
            match area {
                Area::Photos => photo_unit(&mut em, base),
                Area::Music => music_unit(&mut em, base),
                Area::Media => media_unit(&mut em, base),
                Area::Projects => project_unit(&mut em, base),
                Area::Docs => docs_unit(&mut em, base),
                Area::Downloads => downloads_unit(&mut em, base),
                Area::Deep => deep_unit(&mut em, base),
                Area::Intl => intl_unit(&mut em, base),
            }
        }
        done += budget + 1 - em.left;
        let _ = em;
        eprintln!(
            "\r  {}: generated {} rows (total {done})        ",
            p.name, budget
        );
        conn.execute_batch("COMMIT; BEGIN")?;
    }
    conn.execute_batch("COMMIT")?;
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))?;
    eprintln!(
        "  inserted {n} rows in {:.1}s",
        started.elapsed().as_secs_f64()
    );

    // Indexes first (sorted builds), the trigram index in one pass, then
    // the triggers.
    let t = Instant::now();
    for (name, sql) in objects
        .iter()
        .filter(|(_, s)| !s.to_uppercase().contains("TRIGGER"))
    {
        let t = Instant::now();
        conn.execute(sql, [])?;
        eprintln!("  index {name}: {:.1}s", t.elapsed().as_secs_f64());
    }
    let tf = Instant::now();
    conn.execute("INSERT INTO entries_fts(entries_fts) VALUES('rebuild')", [])?;
    eprintln!(
        "  trigram index rebuilt: {:.1}s",
        tf.elapsed().as_secs_f64()
    );
    for (_, sql) in objects
        .iter()
        .filter(|(_, s)| s.to_uppercase().contains("TRIGGER"))
    {
        conn.execute(sql, [])?;
    }
    eprintln!("  indexes and triggers: {:.1}s", t.elapsed().as_secs_f64());
    conn.execute_batch("PRAGMA locking_mode = NORMAL")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    drop(conn);

    // The schema must be what a fresh hub creates.
    let fresh = tempfile::tempdir()?;
    drop(IndexStore::open(&fresh.path().join("index.db"))?);
    let want = schema_objects(&Connection::open(fresh.path().join("index.db"))?);
    let got = schema_objects(&Connection::open(path)?);
    anyhow::ensure!(want == got, "generated schema differs from the hub's");
    Ok(())
}

/// Refuses a database that isn't a usable benchmark input.
fn check_reusable(path: &Path) -> anyhow::Result<()> {
    let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| anyhow::anyhow!("{} can't be opened: {e}", path.display()))?;
    let version: i64 = c.pragma_query_value(None, "user_version", |r| r.get(0))?;
    anyhow::ensure!(
        version == SCHEMA_VERSION,
        "{} has schema version {version}, this hub uses {SCHEMA_VERSION}; delete it to regenerate",
        path.display()
    );
    let n: i64 = c
        .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
        .map_err(|e| anyhow::anyhow!("{} has no entries table: {e}", path.display()))?;
    anyhow::ensure!(
        n > 0,
        "{} has no entries (an interrupted run?); delete it to regenerate",
        path.display()
    );
    Ok(())
}

fn remove_db_files(path: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

fn remove_db_files_but_main(path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }
}

/// Prints what the file costs per entry, what the paths look like and where
/// the bytes are (per table and index, from SQLite's `dbstat`).
fn print_size_report(c: &Connection, file_bytes: u64, total: i64) -> anyhow::Result<()> {
    println!(
        "size: {:.0} bytes per entry ({} bytes / {total} entries, checkpointed, WAL not included)",
        file_bytes as f64 / total as f64,
        file_bytes
    );
    // Every 20th row: ids follow generation order, so this is a fair sample.
    let mut depths: Vec<i64> = Vec::new();
    let mut lens: Vec<i64> = Vec::new();
    let mut names: Vec<i64> = Vec::new();
    let mut stmt = c.prepare(
        "SELECT length(parent) - length(replace(parent, '/', '')) + 1, \
                length(parent) + length(name) + 1, length(name) \
         FROM entries WHERE id % 20 = 0 AND name <> ''",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    for r in rows {
        let (d, l, n): (i64, i64, i64) = r?;
        depths.push(d);
        lens.push(l);
        names.push(n);
    }
    for v in [&mut depths, &mut lens, &mut names] {
        v.sort_unstable();
    }
    let q = |v: &[i64], p: f64| v[((v.len() - 1) as f64 * p) as usize];
    let mean = |v: &[i64]| v.iter().sum::<i64>() as f64 / v.len().max(1) as f64;
    println!(
        "paths (sample of {}): depth p50 {} p90 {} max {}; full path chars mean {:.0} p50 {} p90 {}; name chars mean {:.0} p50 {} p90 {}",
        depths.len(),
        q(&depths, 0.5),
        q(&depths, 0.9),
        depths.last().copied().unwrap_or(0),
        mean(&lens),
        q(&lens, 0.5),
        q(&lens, 0.9),
        mean(&names),
        q(&names, 0.5),
        q(&names, 0.9)
    );
    let (dirs, files): (i64, i64) = c.query_row(
        "SELECT COALESCE(SUM(kind = 1), 0), COALESCE(SUM(kind <> 1), 0) FROM entries",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (folders_with_kids, widest): (i64, i64) = c.query_row(
        "SELECT COUNT(*), MAX(n) FROM (SELECT COUNT(*) n FROM entries GROUP BY nkey, parent)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    println!(
        "{dirs} folders, {files} other entries; {folders_with_kids} folders hold entries (widest {widest})"
    );
    println!("\n| table / index | MB | bytes per entry |\n|---|---:|---:|");
    let mut stmt = c.prepare(
        "SELECT name, SUM(pgsize) FROM dbstat GROUP BY name HAVING SUM(pgsize) > 1048576 ORDER BY 2 DESC",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    for r in rows {
        let (name, bytes) = r?;
        println!(
            "| {name} | {:.0} | {:.0} |",
            bytes as f64 / 1048576.0,
            bytes as f64 / total as f64
        );
    }
    println!();
    Ok(())
}

// --- Queries ----------------------------------------------------------------------------

struct Case {
    kind: &'static str,
    label: String,
    query: SearchQuery,
}

fn qs(kind: &'static str, q: &str) -> Case {
    Case {
        kind,
        label: if q.is_empty() {
            "(filters only)".into()
        } else {
            q.to_string()
        },
        query: SearchQuery {
            q: q.to_string(),
            ..Default::default()
        },
    }
}

fn with(mut c: Case, label: &str, f: impl FnOnce(&mut SearchQuery)) -> Case {
    f(&mut c.query);
    c.label = format!("{} [{label}]", c.label);
    c
}

/// Words that are rare in this index: tokens of random names whose trigram
/// match count is small.
fn rare_words(conn: &Connection, n: usize) -> Vec<String> {
    let max: i64 = conn
        .query_row("SELECT MAX(id) FROM entries", [], |r| r.get(0))
        .unwrap();
    let common: HashSet<&str> = WORDS.split_whitespace().collect();
    let mut rng = Rng(42);
    let mut out = Vec::new();
    for _ in 0..2000 {
        if out.len() >= n {
            break;
        }
        let id = 1 + rng.below(max as usize) as i64;
        let name: Option<String> = conn
            .query_row("SELECT name FROM entries WHERE id = ?1", [id], |r| r.get(0))
            .ok();
        let Some(name) = name else { continue };
        for tok in name.split(|c: char| !c.is_alphanumeric()) {
            let t = tok.to_lowercase();
            if t.len() >= 6
                && !common.contains(t.as_str())
                && t.chars().all(|c| c.is_ascii_lowercase())
            {
                let hits: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM (SELECT 1 FROM entries_fts WHERE entries_fts MATCH ?1 LIMIT 60)",
                        [format!("\"{t}\"")],
                        |r| r.get(0),
                    )
                    .unwrap();
                if (1..=40).contains(&hits) && !out.contains(&t) {
                    out.push(t);
                    break;
                }
            }
        }
    }
    out
}

fn suite(rare: &[String], now: i64) -> Vec<Case> {
    let year_ago = now - 365 * DAY_MS;
    let week_ago = now - 7 * DAY_MS;
    let mut v = Vec::new();
    for q in ["report", "main", "config", "notes", "invoice", "photo"] {
        v.push(qs("common word", q));
    }
    for r in rare.iter().take(4) {
        v.push(qs("rare word", r));
    }
    for q in ["i", "r", "im", "re", "do"] {
        v.push(qs("1-2 chars", q));
    }
    for q in ["img", "src", "doc", "pdf", "mp3"] {
        v.push(qs("3 chars", q));
    }
    for q in [
        "report 2023",
        "src main",
        "budget docs",
        "invoice pdf",
        "season episode",
    ] {
        v.push(qs("multi-term", q));
    }
    for q in [
        "photos 2021",
        "projects src",
        "downloads",
        "documents invoice",
        "music flac",
    ] {
        v.push(qs("path match", q));
    }
    for q in ["a report", "my notes", "ab config", "io draft"] {
        v.push(qs("short+long", q));
    }
    for q in [
        "README.md",
        "IMG_1234.JPG",
        "IMG_",
        "main.rs",
        "cover.jpg",
        "Cargo",
    ] {
        v.push(qs("exact/prefix", q));
    }
    for q in ["zzqxjw", "nonexistentterm xyzzy"] {
        v.push(qs("no match", q));
    }
    v.push(with(qs("filtered", "report"), "node-a", |q| {
        q.node = vec!["node-a".into()]
    }));
    v.push(with(qs("filtered", "photo"), "images", |q| {
        q.kind = vec![FileCategory::Image]
    }));
    v.push(with(qs("filtered", "budget"), ">1 MB", |q| {
        q.min_size = Some(1_000_000)
    }));
    v.push(with(qs("filtered", "notes"), "last year", |q| {
        q.modified_after = Some(year_ago)
    }));
    v.push(with(qs("filtered", "img"), "video", |q| {
        q.kind = vec![FileCategory::Video]
    }));
    v.push(with(qs("filtered", "season"), "node-e", |q| {
        q.node = vec!["node-e".into()]
    }));
    v.push(with(
        qs("filtered", "report"),
        "docs >10 MB, 2 nodes",
        |q| {
            q.kind = vec![FileCategory::Document];
            q.min_size = Some(10_000_000);
            q.node = vec!["node-a".into(), "node-b".into()];
        },
    ));
    v.push(with(qs("filtered", "a"), "folders", |q| {
        q.kind = vec![FileCategory::Folder]
    }));
    // A common term with a filter that leaves a sliver of its matches: the
    // newest-first walk can't find them, so the search has to read them all.
    v.push(with(qs("selective filter", "report"), "node-e", |q| {
        q.node = vec!["node-e".into()]
    }));
    v.push(with(qs("selective filter", "notes"), ">2 GB", |q| {
        q.min_size = Some(2_000_000_000)
    }));
    v.push(with(qs("selective filter", "config"), "before 2021", |q| {
        q.modified_before = Some(now - 5 * 365 * DAY_MS)
    }));
    v.push(with(qs("selective filter", "photo"), "archives", |q| {
        q.kind = vec![FileCategory::Archive]
    }));
    v.push(with(qs("selective filter", "re"), "node-e", |q| {
        q.node = vec!["node-e".into()]
    }));
    v.push(with(qs("selective filter", "invoice"), "tiny files", |q| {
        q.max_size = Some(1_000)
    }));
    // Accented names, precomposed and decomposed (macOS), and queries that
    // spell them either way.
    for q in [
        "creme",
        "Crème brûlée",
        "resume",
        "résumé",
        "eclair",
        "angstrom",
        "munchner notizen",
        "e",
        "é",
        "el",
        "日本語",
    ] {
        v.push(qs("non-ASCII", q));
    }
    v.push(with(
        qs("non-ASCII", "re\u{301}sume\u{301}"),
        "decomposed",
        |_| {},
    ));
    v.push(with(qs("non-ASCII", "cafe"), "node-c", |q| {
        q.node = vec!["node-c".into()]
    }));
    v.push(with(qs("filter only", ""), "video", |q| {
        q.kind = vec![FileCategory::Video]
    }));
    v.push(with(qs("filter only", ""), "node-c", |q| {
        q.node = vec!["node-c".into()]
    }));
    v.push(with(qs("filter only", ""), "last 7 days", |q| {
        q.modified_after = Some(week_ago)
    }));
    v.push(with(qs("filter only", ""), ">1 GB", |q| {
        q.min_size = Some(1_000_000_000)
    }));
    v.push(with(qs("filter only", ""), "folders", |q| {
        q.kind = vec![FileCategory::Folder]
    }));
    v.push(with(qs("filter only", ""), "archives >100 MB", |q| {
        q.kind = vec![FileCategory::Archive];
        q.min_size = Some(100_000_000);
    }));
    v.push(with(qs("filter only", ""), ">5 GB", |q| {
        q.min_size = Some(5_000_000_000)
    }));
    v
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i]
}

fn kb(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / 1e9)
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut entries: Option<u64> = None;
    let mut db: Option<PathBuf> = None;
    let mut rounds = 8usize;
    let mut shape = Shape::Realistic;
    let mut time_sql: Vec<String> = Vec::new();
    let mut one_off: Vec<String> = Vec::new();
    while let Some(a) = args.next() {
        if a == "--query" {
            // Development aid: run one query a few times and show the hits.
            one_off.extend(args.next());
        } else if a == "--time-sql" {
            // Development aid: time a statement (a SELECT) against the database.
            time_sql.extend(args.next());
        } else if a == "--shape" {
            shape = match args.next().as_deref() {
                Some("realistic") => Shape::Realistic,
                Some("compact") => Shape::Compact,
                other => anyhow::bail!("--shape takes realistic or compact, not {other:?}"),
            };
        } else if a == "--rounds" {
            rounds = args.next().and_then(|v| v.parse().ok()).unwrap_or(8);
        } else if entries.is_none() {
            entries = Some(a.replace('_', "").parse()?);
        } else {
            db = Some(PathBuf::from(a));
        }
    }
    let entries = entries.ok_or_else(|| {
        anyhow::anyhow!(
            "usage: search_bench <entries> [db-path] [--rounds N] [--shape realistic|compact]"
        )
    })?;
    let db = db.unwrap_or_else(|| {
        PathBuf::from(match shape {
            Shape::Realistic => format!("target/bench/index-{entries}.db"),
            Shape::Compact => format!("target/bench/index-{entries}-compact.db"),
        })
    });
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as i64;

    if !time_sql.is_empty() {
        let c = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.pragma_update(None, "cache_size", -65_536)?;
        for sql in &time_sql {
            for round in 0..3 {
                let t = Instant::now();
                let n: i64 =
                    c.query_row(&format!("SELECT COUNT(*) FROM ({sql})"), [], |r| r.get(0))?;
                println!(
                    "{:>8.2} ms  rows {n}  (round {round})  {sql}",
                    t.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
        return Ok(());
    }

    let mut gen_secs = None;
    if db.exists() {
        check_reusable(&db)?;
        eprintln!("reusing {}", db.display());
    } else {
        eprintln!("generating {entries} entries into {}", db.display());
        // Build next to the final name and rename when complete: a run that
        // is interrupted leaves no half-built database that a later run would
        // reuse.
        let mut tmp = db.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        remove_db_files(&tmp);
        let t = Instant::now();
        generate(&tmp, entries, now, shape)?;
        remove_db_files_but_main(&tmp);
        std::fs::rename(&tmp, &db)?;
        gen_secs = Some(t.elapsed().as_secs_f64());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let index = IndexStore::open(&db)?;
        let nodes: Vec<SearchNode> = PROFILES
            .iter()
            .enumerate()
            .map(|(i, p)| SearchNode {
                id: format!("bench-{}", p.name),
                name: p.name.to_string(),
                online: i < 4,
                roots: Vec::new(),
            })
            .collect();
        let total: i64 = index
            .read(|c| c.query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0)))
            .await?;
        let rare = {
            let db = db.clone();
            tokio::task::spawn_blocking(move || {
                let c =
                    Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .unwrap();
                rare_words(&c, 4)
            })
            .await?
        };
        if !one_off.is_empty() {
            for q in &one_off {
                let query = SearchQuery {
                    q: q.clone(),
                    ..Default::default()
                };
                for round in 0..3 {
                    let t = Instant::now();
                    let r = search(&index, &nodes, &query).await?;
                    println!(
                        "{:>8.2} ms  {} hits{}  (round {round}) {q:?} {}",
                        t.elapsed().as_secs_f64() * 1000.0,
                        r.hits.len(),
                        if r.truncated { "+" } else { "" },
                        r.note.as_deref().unwrap_or("")
                    );
                    if round == 2 {
                        for h in r.hits.iter().take(6) {
                            println!("    {:?} {}:{}", h.matched, h.node, h.entry.path);
                        }
                    }
                }
            }
            return anyhow::Ok(());
        }
        let cases = suite(&rare, now);

        // Warm the page cache and the connections, then measure.
        eprintln!("warming up...");
        for c in &cases {
            search(&index, &nodes, &c.query).await?;
        }
        let mut per_case: Vec<(usize, Vec<f64>, SearchResponse)> = Vec::new();
        for (i, c) in cases.iter().enumerate() {
            let mut times = Vec::new();
            let mut last = None;
            for _ in 0..rounds {
                let t = Instant::now();
                let r = search(&index, &nodes, &c.query).await?;
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                last = Some(r);
            }
            per_case.push((i, times, last.unwrap()));
        }

        // Four searches at once (the palette on several tabs, or a slow
        // client): two that read a lot and two that don't. Only two searches
        // read at a time, so the others wait for a place: times are per
        // search, as the client sees them.
        let mixed: Vec<Case> = vec![
            qs("4 concurrent", "pdf"),
            qs("4 concurrent", "report"),
            qs("4 concurrent", "projects src"),
            with(qs("4 concurrent", "config"), "node-a", |q| {
                q.node = vec!["node-a".into()]
            }),
        ];
        let mut concurrent: Vec<f64> = Vec::new();
        for _ in 0..rounds {
            let mut set = tokio::task::JoinSet::new();
            for c in &mixed {
                let (index, nodes, query) = (index.clone(), nodes.clone(), c.query.clone());
                set.spawn(async move {
                    let t = Instant::now();
                    search(&index, &nodes, &query).await.map(|_| t.elapsed())
                });
            }
            while let Some(r) = set.join_next().await {
                concurrent.push(r??.as_secs_f64() * 1000.0);
            }
        }

        println!("\n## search_bench: {total} entries, {rounds} timed rounds per query\n");
        let size = std::fs::metadata(&db)?.len();
        let wal = std::fs::metadata(format!("{}-wal", db.display()))
            .map(|m| m.len())
            .unwrap_or(0);
        println!("database: {} (+ {} WAL)", kb(size), kb(wal));
        {
            let c = Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            print_size_report(&c, size, total)?;
        }
        if let Some(s) = gen_secs {
            println!("generation: {s:.0}s");
        }
        println!("\n| query | hits | more | ms p50 | ms max |");
        println!("|---|---:|:-:|---:|---:|");
        let mut kinds: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
        let mut all = Vec::new();
        for (i, times, r) in &per_case {
            let c = &cases[*i];
            let mut s = times.clone();
            s.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "| {} · `{}` | {} | {} | {:.1} | {:.1} |",
                c.kind,
                c.label,
                r.hits.len(),
                if r.truncated { "yes" } else { "" },
                pct(&s, 0.5),
                s.last().unwrap()
            );
            kinds.entry(c.kind).or_default().extend(times);
            all.extend(times);
        }
        all.extend(&concurrent);
        kinds.entry("4 concurrent").or_default().extend(&concurrent);
        println!("\n| type | samples | p50 ms | p95 ms | max ms |");
        println!("|---|---:|---:|---:|---:|");
        let line = |name: &str, v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            println!(
                "| {name} | {} | {:.1} | {:.1} | {:.1} |",
                v.len(),
                pct(v, 0.5),
                pct(v, 0.95),
                v.last().copied().unwrap_or(0.0)
            );
        };
        for (k, v) in kinds.iter_mut() {
            line(k, v);
        }
        line("**all**", &mut all);
        anyhow::Ok(())
    })?;
    Ok(())
}
