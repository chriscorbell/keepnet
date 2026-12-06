//! A model of the hub's index, applying change batches by the contract in
//! `keepnet_proto::agent::index`: enough to check what an agent sends.
#![allow(dead_code)]

use keepnet_proto::EntryKind;
use keepnet_proto::agent::index::{IndexBatch, IndexChange, IndexEntry};
use keepnet_proto::path;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

#[derive(Default)]
pub struct Mirror {
    /// Full path -> entry.
    pub entries: BTreeMap<String, IndexEntry>,
    /// Folders with a completed listing -> the mtime it recorded.
    pub listed: HashMap<String, Option<i64>>,
    open: Option<(String, BTreeSet<String>)>,
    /// `(epoch, seq)` of the last batch applied.
    pub cursor: Option<(String, u64)>,
    /// Batches whose seq didn't follow the previous one.
    pub gaps: Vec<(u64, u64)>,
    pub batches: u64,
}

impl Mirror {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, batch: &IndexBatch) {
        self.batches += 1;
        if let Some((epoch, seq)) = &self.cursor
            && *epoch == batch.epoch
            && batch.seq != seq + 1
        {
            self.gaps.push((*seq, batch.seq));
        }
        self.cursor = Some((batch.epoch.clone(), batch.seq));
        for c in &batch.changes {
            self.apply_change(c);
        }
    }

    fn remove_below(&mut self, dir: &str) {
        let prefix = if dir == "/" {
            "/".to_string()
        } else {
            format!("{dir}/")
        };
        let doomed: Vec<String> = self
            .entries
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .map(|(k, _)| k.clone())
            .collect();
        for k in doomed {
            self.entries.remove(&k);
            self.listed.remove(&k);
        }
    }

    fn apply_change(&mut self, c: &IndexChange) {
        match c {
            IndexChange::Listing {
                dir,
                dir_mtime_ms,
                part,
                last,
                entries,
            } => {
                for e in entries {
                    self.entries.insert(path::join(dir, &e.name), e.clone());
                }
                if *part == 0 {
                    self.open = Some((dir.clone(), BTreeSet::new()));
                }
                if let Some((open_dir, names)) = &mut self.open
                    && open_dir == dir
                {
                    names.extend(entries.iter().map(|e| e.name.clone()));
                }
                if *last
                    && let Some((open_dir, names)) = self.open.take()
                    && open_dir == *dir
                {
                    let children: Vec<String> = self
                        .entries
                        .keys()
                        .filter(|k| {
                            path::parent(k) == Some(dir.as_str())
                                && !names.contains(path::file_name(k))
                        })
                        .cloned()
                        .collect();
                    for k in children {
                        self.entries.remove(&k);
                        self.remove_below(&k);
                    }
                    self.listed.insert(dir.clone(), *dir_mtime_ms);
                }
            }
            IndexChange::Upsert { parent, entry } => {
                self.entries
                    .insert(path::join(parent, &entry.name), entry.clone());
            }
            IndexChange::Remove { path } => {
                self.entries.remove(path);
                self.listed.remove(path);
                self.remove_below(path);
            }
            IndexChange::Clear { dir } => {
                self.remove_below(dir);
                self.listed.remove(dir);
            }
        }
    }

    /// Entries below `root` as `relative path -> (kind, size)`.
    pub fn under(&self, root: &Path) -> BTreeMap<String, (EntryKind, u64)> {
        // Index paths are wire paths (`/C:/Users/...` on Windows).
        let wire = keepnet_agent::paths::native_to_wire(
            keepnet_agent::paths::Flavor::CURRENT,
            root.to_str().unwrap(),
        )
        .unwrap();
        let prefix = format!("{wire}/");
        self.entries
            .iter()
            .filter_map(|(k, e)| {
                k.strip_prefix(&prefix)
                    .map(|rel| (rel.to_string(), (e.kind, e.size)))
            })
            .collect()
    }
}

/// The real tree below `root` as `relative path -> (kind, size)`, leaving out
/// entries named in `ignore` and never descending into symlinks.
pub fn disk_tree(root: &Path, ignore: &[&str]) -> BTreeMap<String, (EntryKind, u64)> {
    fn walk(dir: &Path, rel: &str, ignore: &[&str], out: &mut BTreeMap<String, (EntryKind, u64)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if ignore.contains(&name.as_str()) {
                continue;
            }
            let Ok(lmeta) = item.metadata() else { continue };
            let is_link = lmeta.file_type().is_symlink();
            let meta = if is_link {
                std::fs::metadata(item.path()).ok()
            } else {
                Some(lmeta)
            };
            let relp = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            match meta {
                Some(m) if m.is_dir() => {
                    out.insert(relp.clone(), (EntryKind::Dir, 0));
                    if !is_link {
                        walk(&item.path(), &relp, ignore, out);
                    }
                }
                Some(m) if m.is_file() => {
                    out.insert(relp, (EntryKind::File, m.len()));
                }
                _ => {
                    out.insert(relp, (EntryKind::Other, 0));
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, "", ignore, &mut out);
    out
}
