//! Receipts for finished copies from other nodes (`ReceiveFinish`).
//!
//! A `ReceiveFinish` renames the stage into place, so a second one (the reply
//! was lost, or the hub crashed before it wrote the result down) finds no
//! stage. To answer it without guessing, `finish` writes a receipt when it
//! renames: which receive it was, where the item ended up and which file or
//! folder that is (device and inode on Unix). A replay is answered only while
//! the entry at that path still is that very entry.
//!
//! Receipts live in memory, for as long as the agent process runs (not just
//! one hub connection: the hub crashing is the case they are for). They are
//! bounded in number and age; an agent restart forgets them, and a replay
//! then answers `not_found`.

use std::collections::HashMap;
use std::fs::Metadata;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use keepnet_proto::EntryKind;

/// The most receipts kept; the oldest is dropped first.
pub const MAX_RECEIPTS: usize = 4096;

/// How long a receipt is kept.
pub const RECEIPT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// What identifies one file or folder on disk, apart from its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    kind: EntryKind,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    size: u64,
    #[cfg(not(unix))]
    mtime: Option<std::time::SystemTime>,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

impl Identity {
    /// The identity of an entry from its `symlink_metadata`. `None` for
    /// anything but a file or a folder (links, devices).
    pub fn of(meta: &Metadata) -> Option<Identity> {
        let kind = if meta.is_dir() {
            EntryKind::Dir
        } else if meta.is_file() {
            EntryKind::File
        } else {
            return None;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Identity {
                kind,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Some(Identity {
                kind,
                size: meta.len(),
                mtime: meta.modified().ok(),
                created: meta.created().ok(),
            })
        }
    }
}

/// One finished `ReceiveFinish`.
#[derive(Debug, Clone)]
pub struct Receipt {
    /// The target the request named (what a replay names again).
    pub requested: String,
    /// Where the item ended up (a numbered name for `keep_both`).
    pub wire: String,
    pub native: PathBuf,
    pub identity: Identity,
    at: Instant,
    /// Order of recording, to drop the oldest first.
    seq: u64,
}

impl Receipt {
    pub fn new(requested: String, wire: String, native: PathBuf, identity: Identity) -> Receipt {
        Receipt {
            requested,
            wire,
            native,
            identity,
            at: Instant::now(),
            seq: 0,
        }
    }

    /// True while the entry at the receipt's path is still the item the
    /// finish put there: not replaced, not a link.
    pub fn still_holds(&self) -> bool {
        std::fs::symlink_metadata(&self.native)
            .ok()
            .and_then(|m| Identity::of(&m))
            .is_some_and(|now| now == self.identity)
    }
}

/// The receipts of one agent process, by receive id.
#[derive(Default)]
pub struct Receipts {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    map: HashMap<String, Receipt>,
    next_seq: u64,
}

static PROCESS: LazyLock<Arc<Receipts>> = LazyLock::new(Arc::default);

impl Receipts {
    /// The store every connection of this process shares.
    pub fn process_wide() -> Arc<Receipts> {
        PROCESS.clone()
    }

    /// Remembers `receipt` for `receive_id`, dropping expired ones and, over
    /// the limit, the oldest.
    pub fn record(&self, receive_id: &str, mut receipt: Receipt) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.next_seq += 1;
        receipt.seq = inner.next_seq;
        let map = &mut inner.map;
        map.retain(|_, r| r.at.elapsed() < RECEIPT_TTL);
        map.remove(receive_id);
        while map.len() >= MAX_RECEIPTS {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, r)| r.seq)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
        }
        map.insert(receive_id.to_string(), receipt);
    }

    /// The receipt for `receive_id`, unless it has expired.
    pub fn get(&self, receive_id: &str) -> Option<Receipt> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let map = &mut inner.map;
        match map.get(receive_id) {
            Some(r) if r.at.elapsed() < RECEIPT_TTL => Some(r.clone()),
            Some(_) => {
                map.remove(receive_id);
                None
            }
            None => None,
        }
    }

    /// Drops the receipt of `receive_id` (a `ReceiveAbort`, a new stage).
    pub fn forget(&self, receive_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .remove(receive_id);
    }

    /// How many receipts are kept (tests).
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt_for(dir: &std::path::Path, name: &str) -> Receipt {
        let native = dir.join(name);
        std::fs::write(&native, b"x").unwrap();
        let identity = Identity::of(&std::fs::symlink_metadata(&native).unwrap()).unwrap();
        Receipt::new(format!("/{name}"), format!("/{name}"), native, identity)
    }

    #[test]
    fn the_oldest_receipt_goes_over_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let receipts = Receipts::default();
        let r = receipt_for(dir.path(), "f");
        for i in 0..MAX_RECEIPTS + 5 {
            receipts.record(&format!("id{i}"), r.clone());
        }
        assert_eq!(receipts.len(), MAX_RECEIPTS);
        assert!(receipts.get("id0").is_none());
        assert!(receipts.get(&format!("id{}", MAX_RECEIPTS + 4)).is_some());
    }

    #[test]
    fn a_replaced_entry_is_no_longer_held() {
        let dir = tempfile::tempdir().unwrap();
        let r = receipt_for(dir.path(), "f");
        assert!(r.still_holds());
        // Same name, but a new file (the old one still exists, so the
        // inode can't be reused).
        std::fs::rename(&r.native, dir.path().join("moved")).unwrap();
        // Windows tells entries apart by size and times (and file tunneling
        // keeps the times of a same-named replacement), so the new file differs
        // in size there.
        let body: &[u8] = if cfg!(windows) { b"xy" } else { b"x" };
        std::fs::write(&r.native, body).unwrap();
        assert!(!r.still_holds());
    }
}
