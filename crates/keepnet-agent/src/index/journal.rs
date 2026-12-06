//! The ordered change stream: sequence numbers, retained batches, the window
//! of unacknowledged batches, and the sync-mode decision.
//!
//! The journal keeps every batch the hub hasn't acknowledged. While a
//! connection is up it hands them out in order, at most [`INDEX_WINDOW`] ahead
//! of the hub's acknowledgement. After a disconnect they stay put, and the
//! next `Start` either resumes from the hub's cursor (journal mode) or throws
//! them away because a walk or a reconcile makes them pointless.

use keepnet_proto::agent::index::{
    INDEX_BATCH_MAX_CHANGES, INDEX_WINDOW, IndexBatch, IndexChange, IndexCursor, IndexSyncMode,
};
use std::collections::VecDeque;

/// Watcher changes kept (as batches) while the hub isn't keeping up.
pub const MAX_RETAINED_BATCHES: usize = 64;
/// ...or as individual changes.
pub const MAX_RETAINED_CHANGES: usize = 100_000;

/// Splits `changes` into batches of at most [`INDEX_BATCH_MAX_CHANGES`] weight.
pub fn split_batches(changes: Vec<IndexChange>) -> Vec<Vec<IndexChange>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut weight = 0;
    for c in changes {
        let w = c.weight();
        if !cur.is_empty() && weight + w > INDEX_BATCH_MAX_CHANGES {
            out.push(std::mem::take(&mut cur));
            weight = 0;
        }
        weight += w;
        cur.push(c);
        if weight >= INDEX_BATCH_MAX_CHANGES {
            out.push(std::mem::take(&mut cur));
            weight = 0;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn batch_weight(changes: &[IndexChange]) -> usize {
    changes.iter().map(IndexChange::weight).sum()
}

#[derive(Debug)]
pub struct Journal {
    epoch: String,
    last_seq: u64,
    acked: u64,
    /// Highest sequence number handed to the current connection.
    sent: u64,
    /// Batches `acked + 1 ..= last_seq`.
    batches: VecDeque<IndexBatch>,
    retained_weight: usize,
    /// The last batch ended in the middle of a multi-part listing.
    listing_open: bool,
    /// Watcher changes waiting for the open listing to close, so the parts of
    /// a listing stay contiguous.
    deferred: Vec<IndexChange>,
    deferred_weight: usize,
    /// Watcher changes were dropped (or a reconcile was promised and not yet
    /// carried out): only a walk or a reconcile can catch up.
    needs_reconcile: bool,
    /// Counts the times `needs_reconcile` was raised, so a reconcile that
    /// started before the latest drop doesn't settle it.
    reconcile_gen: u64,
    connected: bool,
    streaming: bool,
    conn_gen: u64,
}

impl Journal {
    pub fn new(epoch: String) -> Self {
        Self {
            epoch,
            last_seq: 0,
            acked: 0,
            sent: 0,
            batches: VecDeque::new(),
            retained_weight: 0,
            listing_open: false,
            deferred: Vec::new(),
            deferred_weight: 0,
            needs_reconcile: false,
            reconcile_gen: 0,
            connected: false,
            streaming: false,
            conn_gen: 0,
        }
    }

    pub fn epoch(&self) -> &str {
        &self.epoch
    }
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }
    pub fn acked(&self) -> u64 {
        self.acked
    }
    /// Batches produced and not yet acknowledged.
    pub fn retained(&self) -> usize {
        (self.last_seq - self.acked) as usize
    }
    pub fn needs_reconcile(&self) -> bool {
        self.needs_reconcile
    }
    pub fn set_needs_reconcile(&mut self, v: bool) {
        self.needs_reconcile = v;
        if v {
            self.reconcile_gen += 1;
        }
    }
    /// Identifies the current demand for a reconcile (see
    /// [`Self::settle_reconcile`]).
    pub fn reconcile_ticket(&self) -> u64 {
        self.reconcile_gen
    }
    /// A reconcile that began at `ticket` was carried out. Does nothing when
    /// the demand was raised again since.
    pub fn settle_reconcile(&mut self, ticket: u64) {
        if ticket == self.reconcile_gen {
            self.needs_reconcile = false;
        }
    }
    pub fn connected(&self) -> bool {
        self.connected
    }
    pub fn listing_open(&self) -> bool {
        self.listing_open
    }

    /// True when a walk may add another batch (the window isn't full).
    pub fn window_open(&self) -> bool {
        self.retained() < INDEX_WINDOW
    }

    /// Forgets every retained batch and starts a new epoch at sequence 1.
    pub fn reset(&mut self, epoch: String) {
        *self = Self {
            connected: self.connected,
            streaming: false,
            conn_gen: self.conn_gen,
            reconcile_gen: self.reconcile_gen,
            ..Self::new(epoch)
        };
    }

    fn append(&mut self, changes: Vec<IndexChange>) {
        self.last_seq += 1;
        self.retained_weight += batch_weight(&changes);
        self.batches.push_back(IndexBatch {
            epoch: self.epoch.clone(),
            seq: self.last_seq,
            changes,
        });
    }

    /// Adds a walk's batch. `Err` hands the changes back when the window is
    /// full: the walk waits (backpressure) instead of piling batches up.
    pub fn push_walk(&mut self, changes: Vec<IndexChange>) -> Result<u64, Vec<IndexChange>> {
        if !self.window_open() {
            return Err(changes);
        }
        self.listing_open = matches!(
            changes.last(),
            Some(IndexChange::Listing { last: false, .. })
        );
        self.append(changes);
        let seq = self.last_seq;
        self.release_deferred();
        Ok(seq)
    }

    /// The walk ended (or was cancelled): a half-sent listing no longer holds
    /// watcher changes back.
    pub fn close_listing(&mut self) {
        self.listing_open = false;
        self.release_deferred();
    }

    fn release_deferred(&mut self) {
        if self.listing_open || self.deferred.is_empty() {
            return;
        }
        let changes = std::mem::take(&mut self.deferred);
        self.deferred_weight = 0;
        for b in split_batches(changes) {
            self.append(b);
        }
    }

    /// Adds changes the watcher produced. Returns false (and remembers that a
    /// reconcile is needed) when too much is already waiting for the hub.
    pub fn push_watch(&mut self, changes: Vec<IndexChange>) -> bool {
        if changes.is_empty() {
            return true;
        }
        let w = batch_weight(&changes);
        let batches = split_batches(changes);
        if self.retained() + batches.len() > MAX_RETAINED_BATCHES
            || self.retained_weight + self.deferred_weight + w > MAX_RETAINED_CHANGES
        {
            self.set_needs_reconcile(true);
            return false;
        }
        if self.listing_open {
            self.deferred_weight += w;
            self.deferred.extend(batches.into_iter().flatten());
        } else {
            for b in batches {
                self.append(b);
            }
        }
        true
    }

    /// The hub applied everything up to `seq`.
    pub fn ack(&mut self, seq: u64) {
        let seq = seq.min(self.last_seq);
        if seq <= self.acked {
            return;
        }
        while let Some(front) = self.batches.front() {
            if front.seq > seq {
                break;
            }
            let b = self.batches.pop_front().expect("front exists");
            self.retained_weight -= batch_weight(&b.changes);
        }
        self.acked = seq;
        self.sent = self.sent.max(seq);
    }

    /// A new connection is up. Nothing is sent until [`Self::open_stream`].
    pub fn attach(&mut self) -> u64 {
        self.conn_gen += 1;
        self.connected = true;
        self.streaming = false;
        self.sent = self.acked;
        self.conn_gen
    }

    pub fn detach(&mut self, generation: u64) {
        if generation == self.conn_gen {
            self.connected = false;
            self.streaming = false;
        }
    }

    /// Starts handing batches to connection `generation`.
    pub fn open_stream(&mut self, generation: u64) {
        if generation == self.conn_gen && self.connected {
            self.streaming = true;
        }
    }

    pub fn streaming(&self) -> bool {
        self.streaming
    }

    pub fn is_current(&self, generation: u64) -> bool {
        generation == self.conn_gen && self.connected
    }

    /// The next batch connection `generation` should send: in order, within the
    /// window. `None` when there is nothing to send right now.
    pub fn next_to_send(&mut self, generation: u64) -> Option<IndexBatch> {
        if !self.streaming || generation != self.conn_gen {
            return None;
        }
        if self.sent >= self.last_seq || ((self.sent - self.acked) as usize) >= INDEX_WINDOW {
            return None;
        }
        let idx = (self.sent + 1 - (self.acked + 1)) as usize;
        let b = self.batches.get(idx)?.clone();
        self.sent += 1;
        Some(b)
    }

    /// True when the hub's `cursor` can be continued from this journal: same
    /// epoch, and every batch after it is still retained.
    pub fn covers(&self, cursor: &IndexCursor) -> bool {
        cursor.epoch == self.epoch && cursor.seq <= self.last_seq && cursor.seq >= self.acked
    }

    /// The hub already has everything up to `seq`: drop it and resend the
    /// rest. Only valid after [`Self::covers`].
    pub fn resume(&mut self, seq: u64) {
        self.ack(seq);
        self.sent = seq.max(self.acked);
    }
}

/// Everything the sync-mode decision looks at.
#[derive(Debug, Clone, Copy)]
pub struct ModeInputs<'a> {
    /// `[index] enabled`.
    pub enabled: bool,
    /// The hub's cursor, `None` when it has no rows for this node.
    pub cursor: Option<&'a IndexCursor>,
    /// The settings and roots now equal what the index was built with.
    pub built_with_matches: bool,
    /// The last complete walk is older than `full_scan_hours` (or never was).
    pub full_scan_due: bool,
    /// The journal dropped changes since the last walk.
    pub needs_reconcile: bool,
    /// The journal still holds everything after the cursor.
    pub journal_covers: bool,
    /// A full walk with the current settings is running, and the hub has
    /// applied nothing of the journal's epoch (its cursor is from an older
    /// one, or it has none): every batch it needs is still held, from 1 on.
    pub fresh_walk: bool,
}

/// The sync mode `Start` answers with.
pub fn decide_mode(i: &ModeInputs<'_>) -> IndexSyncMode {
    if !i.enabled {
        IndexSyncMode::Disabled
    } else if i.fresh_walk {
        // Restarting the walk (or reconciling, which cancels it) would throw
        // away work the hub hasn't even seen yet.
        IndexSyncMode::Journal
    } else if i.cursor.is_none() || !i.built_with_matches || i.full_scan_due {
        IndexSyncMode::Full
    } else if i.needs_reconcile {
        IndexSyncMode::Reconcile
    } else if i.journal_covers {
        IndexSyncMode::Journal
    } else {
        IndexSyncMode::Reconcile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::EntryKind;
    use keepnet_proto::agent::index::IndexEntry;
    use keepnet_proto::agent::index::LISTING_PART_ENTRIES;

    fn rm(n: usize) -> IndexChange {
        IndexChange::Remove {
            path: format!("/x/{n}"),
        }
    }

    fn entries(n: usize) -> Vec<IndexEntry> {
        (0..n)
            .map(|i| IndexEntry {
                name: format!("f{i}"),
                kind: EntryKind::File,
                size: 1,
                mtime_ms: None,
                symlink: false,
                hidden: false,
            })
            .collect()
    }

    fn part(n: usize, part: u32, last: bool) -> IndexChange {
        IndexChange::Listing {
            dir: "/d".into(),
            dir_mtime_ms: None,
            part,
            last,
            entries: entries(n),
        }
    }

    fn cursor(epoch: &str, seq: u64) -> IndexCursor {
        IndexCursor {
            epoch: epoch.into(),
            seq,
        }
    }

    #[test]
    fn batches_are_packed_by_weight() {
        let changes: Vec<_> = (0..4500).map(rm).collect();
        let sizes: Vec<_> = split_batches(changes)
            .iter()
            .map(|b| batch_weight(b))
            .collect();
        assert_eq!(sizes, [2000, 2000, 500]);

        // A full listing part fills a batch of its own.
        let b = split_batches(vec![rm(1), part(LISTING_PART_ENTRIES, 0, false), rm(2)]);
        assert_eq!(
            b.len(),
            3,
            "{:?}",
            b.iter().map(|b| b.len()).collect::<Vec<_>>()
        );
        assert!(split_batches(vec![]).is_empty());
    }

    #[test]
    fn sequence_window_and_ack() {
        let mut j = Journal::new("e1".into());
        let g = j.attach();
        assert!(j.next_to_send(g).is_none(), "not streaming yet");
        j.open_stream(g);
        for i in 0..INDEX_WINDOW {
            assert_eq!(j.push_walk(vec![rm(i)]).unwrap(), i as u64 + 1);
        }
        // The walk's window is full: it gets its changes back.
        assert!(!j.window_open());
        assert_eq!(j.push_walk(vec![rm(99)]).unwrap_err().len(), 1);
        // All eight go out, in order.
        let seqs: Vec<_> = std::iter::from_fn(|| j.next_to_send(g))
            .map(|b| b.seq)
            .collect();
        assert_eq!(seqs, (1..=8).collect::<Vec<_>>());
        assert!(j.next_to_send(g).is_none());
        // An ack opens the window for the walk and for sending.
        j.ack(3);
        assert!(j.window_open());
        assert_eq!(j.retained(), 5);
        assert_eq!(j.push_walk(vec![rm(9)]).unwrap(), 9);
        assert_eq!(j.next_to_send(g).unwrap().seq, 9);
        // Late, duplicate and absurd acks are harmless.
        j.ack(2);
        j.ack(1_000);
        assert_eq!(j.acked(), 9);
        assert_eq!(j.retained(), 0);
    }

    #[test]
    fn watcher_batches_beyond_the_window_wait_for_acks() {
        let mut j = Journal::new("e1".into());
        let g = j.attach();
        j.open_stream(g);
        for i in 0..20 {
            assert!(j.push_watch(vec![rm(i)]));
        }
        let first: Vec<_> = std::iter::from_fn(|| j.next_to_send(g)).collect();
        assert_eq!(first.len(), INDEX_WINDOW);
        j.ack(first.last().unwrap().seq);
        let more: Vec<_> = std::iter::from_fn(|| j.next_to_send(g)).collect();
        assert_eq!(more.len(), INDEX_WINDOW);
        assert_eq!(more[0].seq, 9);
    }

    #[test]
    fn a_new_connection_starts_from_the_acknowledged_point() {
        let mut j = Journal::new("e1".into());
        let g1 = j.attach();
        j.open_stream(g1);
        for i in 0..5 {
            j.push_watch(vec![rm(i)]);
        }
        while j.next_to_send(g1).is_some() {}
        j.ack(2);
        j.detach(g1);
        assert!(!j.connected());
        // Changes keep accumulating while disconnected.
        j.push_watch(vec![rm(50)]);
        let g2 = j.attach();
        assert!(j.next_to_send(g1).is_none(), "the old connection is dead");
        // The hub says it applied 4: resend 5 and 6 only.
        assert!(j.covers(&cursor("e1", 4)));
        j.resume(4);
        j.open_stream(g2);
        let seqs: Vec<_> = std::iter::from_fn(|| j.next_to_send(g2))
            .map(|b| b.seq)
            .collect();
        assert_eq!(seqs, [5, 6]);
    }

    #[test]
    fn covers_checks_epoch_and_retained_range() {
        let mut j = Journal::new("e1".into());
        j.attach();
        for i in 0..6 {
            j.push_watch(vec![rm(i)]);
        }
        j.ack(3);
        assert!(j.covers(&cursor("e1", 3)));
        assert!(j.covers(&cursor("e1", 6)), "nothing left to resend");
        assert!(!j.covers(&cursor("e1", 2)), "batch 3 was dropped");
        assert!(!j.covers(&cursor("e1", 7)), "ahead of the agent");
        assert!(!j.covers(&cursor("other", 4)));
    }

    #[test]
    fn too_much_offline_means_reconcile() {
        let mut j = Journal::new("e1".into());
        j.attach();
        let g = j.attach();
        j.detach(g);
        // Batch bound.
        let mut accepted = 0;
        for i in 0..200 {
            if j.push_watch(vec![rm(i)]) {
                accepted += 1;
            }
        }
        assert_eq!(accepted, MAX_RETAINED_BATCHES);
        assert!(j.needs_reconcile());
        assert_eq!(j.retained(), MAX_RETAINED_BATCHES);

        // Change bound: one more than the limit is refused whole.
        let mut j2 = Journal::new("e1".into());
        let big: Vec<_> = (0..MAX_RETAINED_CHANGES + 1).map(rm).collect();
        assert!(!j2.push_watch(big));
        assert!(j2.needs_reconcile());
        assert_eq!(j2.retained(), 0, "nothing half-added");
        j.reset("e2".into());
        assert_eq!(j.epoch(), "e2");
        assert_eq!((j.last_seq(), j.retained()), (0, 0));
        assert!(!j.needs_reconcile());
    }

    #[test]
    fn watcher_changes_wait_for_an_open_listing_to_close() {
        let mut j = Journal::new("e1".into());
        let g = j.attach();
        j.open_stream(g);
        // Part 0 of a big listing goes out; the walk hasn't sent the rest.
        j.push_walk(vec![part(LISTING_PART_ENTRIES, 0, false)])
            .unwrap();
        assert!(j.listing_open());
        j.push_watch(vec![rm(1)]);
        j.push_watch(vec![rm(2)]);
        assert_eq!(j.retained(), 1, "the watcher's changes are held back");
        j.push_walk(vec![part(5, 1, true)]).unwrap();
        assert!(!j.listing_open());
        let kinds: Vec<_> = std::iter::from_fn(|| j.next_to_send(g))
            .map(|b| (b.seq, b.changes.len()))
            .collect();
        // part 0, part 1, then both removes in one batch.
        assert_eq!(kinds, [(1, 1), (2, 1), (3, 2)]);

        // A cancelled walk releases them too.
        let mut j = Journal::new("e1".into());
        j.push_walk(vec![part(LISTING_PART_ENTRIES, 0, false)])
            .unwrap();
        j.push_watch(vec![rm(1)]);
        j.close_listing();
        assert_eq!(j.retained(), 2);
    }

    #[test]
    fn a_reconcile_is_settled_only_by_the_one_that_began_after_the_last_demand() {
        let mut j = Journal::new("e1".into());
        j.set_needs_reconcile(true);
        let first = j.reconcile_ticket();
        // Changes were dropped while that reconcile ran.
        for i in 0..200 {
            j.push_watch(vec![rm(i)]);
        }
        assert!(j.needs_reconcile());
        j.settle_reconcile(first);
        assert!(j.needs_reconcile(), "the later drop is still unanswered");
        let second = j.reconcile_ticket();
        j.settle_reconcile(second);
        assert!(!j.needs_reconcile());
        // A reset keeps the count: an old ticket can't settle a new demand.
        j.set_needs_reconcile(true);
        let old = j.reconcile_ticket();
        j.reset("e2".into());
        j.set_needs_reconcile(true);
        j.settle_reconcile(old);
        assert!(j.needs_reconcile());
    }

    #[test]
    fn mode_decision_table() {
        let c = cursor("e1", 5);
        let base = ModeInputs {
            enabled: true,
            cursor: Some(&c),
            built_with_matches: true,
            full_scan_due: false,
            needs_reconcile: false,
            journal_covers: true,
            fresh_walk: false,
        };
        use IndexSyncMode::*;
        assert_eq!(decide_mode(&base), Journal);
        assert_eq!(
            decide_mode(&ModeInputs {
                enabled: false,
                ..base
            }),
            Disabled
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                cursor: None,
                ..base
            }),
            Full
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                built_with_matches: false,
                ..base
            }),
            Full
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                full_scan_due: true,
                ..base
            }),
            Full
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                needs_reconcile: true,
                ..base
            }),
            Reconcile
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                journal_covers: false,
                ..base
            }),
            Reconcile
        );
        // Disabled beats everything; full beats reconcile.
        assert_eq!(
            decide_mode(&ModeInputs {
                enabled: false,
                cursor: None,
                ..base
            }),
            Disabled
        );
        assert_eq!(
            decide_mode(&ModeInputs {
                cursor: None,
                needs_reconcile: true,
                journal_covers: false,
                ..base
            }),
            Full
        );
        // A running walk the hub has seen nothing of yet goes on, whatever
        // the cursor says.
        for c in [None, Some(&c)] {
            assert_eq!(
                decide_mode(&ModeInputs {
                    cursor: c,
                    needs_reconcile: true,
                    journal_covers: false,
                    fresh_walk: true,
                    ..base
                }),
                Journal
            );
        }
        assert_eq!(
            decide_mode(&ModeInputs {
                enabled: false,
                fresh_walk: true,
                ..base
            }),
            Disabled
        );
    }
}
