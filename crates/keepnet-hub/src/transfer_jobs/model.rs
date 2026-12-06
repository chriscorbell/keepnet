//! A job as the runner keeps it: the API shape plus what only the runner
//! needs. Everything here is plain data; the database code is in `store`.

use keepnet_proto::api::{
    ConflictMode, TransferFileError, TransferItem, TransferItemStatus, TransferJob, TransferKind,
    TransferPhase, TransferState,
};
use keepnet_proto::{EntryKind, ErrorBody, FileEntry, path};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The snake_case spelling serde uses for a plain enum.
pub fn enum_str<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

pub fn enum_from<T: DeserializeOwned>(s: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(s.to_string())).ok()
}

pub fn json<T: Serialize>(v: &Option<T>) -> Option<String> {
    v.as_ref().and_then(|v| serde_json::to_string(v).ok())
}

pub fn from_json<T: DeserializeOwned>(s: Option<String>) -> Option<T> {
    s.and_then(|s| serde_json::from_str(&s).ok())
}

pub use keepnet_proto::api::TransferState as State;

/// What the runner needs to know about a job's state.
#[allow(clippy::wrong_self_convention)]
pub trait StateExt {
    /// True for states a job never leaves on its own.
    fn is_finished(self) -> bool;
    /// True for states in which a job has a task running (or about to).
    fn is_active(self) -> bool;
}

#[allow(clippy::wrong_self_convention)]
impl StateExt for TransferState {
    fn is_finished(self) -> bool {
        matches!(self, State::Done | State::Failed | State::Cancelled)
    }

    fn is_active(self) -> bool {
        matches!(self, State::Queued | State::Running | State::WaitingNode)
    }
}

/// One source path of a job.
#[derive(Debug, Clone)]
pub struct ItemData {
    pub idx: usize,
    pub source: String,
    pub name: String,
    pub kind: EntryKind,
    pub status: TransferItemStatus,
    pub conflict: ConflictMode,
    /// Names the stage on the destination.
    pub receive_id: String,
    /// The stage may exist on the destination.
    pub stage_open: bool,
    /// `ReceiveFinish` was (or is about to be) sent and its answer isn't
    /// saved yet: the stage may already have been moved into place.
    pub finishing: bool,
    /// The stage's folders were created.
    pub dirs_made: bool,
    pub scanned: bool,
    /// The item's own size and times, from the scan (updated if the source
    /// changed while copying).
    pub size: u64,
    pub mtime_ms: Option<i64>,
    pub mode: Option<u32>,
    pub dest: Option<String>,
    pub existing: Option<FileEntry>,
    pub bytes_total: u64,
    /// Bytes of files that are complete (verified).
    pub bytes_done: u64,
    /// How far the file that was in flight got when the job last stopped
    /// or was saved; while the job runs, the live counter is used instead.
    pub partial: u64,
    pub files_total: u64,
    pub files_done: u64,
    pub files_failed: u64,
    pub left_out: u64,
    pub source_kept: Option<ErrorBody>,
    pub error: Option<ErrorBody>,
    pub failures: Vec<TransferFileError>,
    pub dirty: bool,
    /// The item has ended and its audit row isn't written yet. Not stored
    /// in a column: the row is written in the same database transaction
    /// that saves the item as ended (see `store::save`), so the row exists
    /// exactly when the saved item has ended, and a replay after a crash
    /// can neither lose nor repeat it.
    pub audit_due: bool,
}

impl ItemData {
    pub fn new(idx: usize, source: String, conflict: ConflictMode, receive_id: String) -> Self {
        let name = path::file_name(&source).to_string();
        ItemData {
            idx,
            source,
            name,
            kind: EntryKind::File,
            status: TransferItemStatus::Pending,
            conflict,
            receive_id,
            stage_open: false,
            finishing: false,
            dirs_made: false,
            scanned: false,
            size: 0,
            mtime_ms: None,
            mode: None,
            dest: None,
            existing: None,
            bytes_total: 0,
            bytes_done: 0,
            partial: 0,
            files_total: 0,
            files_done: 0,
            files_failed: 0,
            left_out: 0,
            source_kept: None,
            error: None,
            failures: Vec::new(),
            dirty: true,
            audit_due: false,
        }
    }

    /// The final path of the item on the destination (before conflicts).
    pub fn target(&self, dest_dir: &str) -> String {
        path::join(dest_dir, &self.name)
    }

    /// True while the runner still has work to do on it.
    pub fn is_open(&self) -> bool {
        matches!(
            self.status,
            TransferItemStatus::Pending | TransferItemStatus::Running
        )
    }

    #[cfg(test)]
    pub fn record_failure(&mut self, rel: &str, error: ErrorBody) {
        if self.failures.len() < keepnet_proto::api::MAX_ITEM_FAILURES {
            self.failures.push(TransferFileError {
                rel: rel.to_string(),
                error,
            });
        }
    }

    /// `live` is the in-flight file's progress, when this is the item being
    /// worked on.
    pub fn to_api(&self, live: Option<u64>) -> TransferItem {
        let inflight = live.unwrap_or(self.partial);
        let bytes_done = (self.bytes_done + inflight).min(self.bytes_total.max(self.bytes_done));
        TransferItem {
            source: self.source.clone(),
            name: self.name.clone(),
            kind: if self.kind == EntryKind::Dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            },
            status: self.status,
            conflict: self.conflict,
            dest: self.dest.clone(),
            existing: self.existing.clone(),
            bytes_total: self.bytes_total,
            bytes_done,
            files_total: self.files_total,
            files_done: self.files_done,
            files_failed: self.files_failed,
            left_out: self.left_out,
            source_kept: self.source_kept.clone(),
            error: self.error.clone(),
            failures: self.failures.clone(),
        }
    }
}

/// A job.
#[derive(Debug, Clone)]
pub struct JobData {
    pub id: String,
    pub kind: TransferKind,
    pub source_node_id: String,
    pub source_node: String,
    pub source_os: String,
    pub dest_node_id: String,
    pub dest_node: String,
    pub dest_os: String,
    pub dest_dir: String,
    pub state: TransferState,
    pub phase: Option<TransferPhase>,
    /// The item being worked on.
    pub current_item: Option<usize>,
    pub waiting_for: Option<String>,
    pub error: Option<ErrorBody>,
    pub items: Vec<ItemData>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    /// The task reached its final decision (done, failed, needs an answer);
    /// a task that is still unwinding must not be counted on to pick up new
    /// work.
    pub finalized: bool,
    pub dirty: bool,
}

impl JobData {
    pub fn to_api(&self, live: u64) -> TransferJob {
        let items: Vec<TransferItem> = self
            .items
            .iter()
            .map(|i| i.to_api((self.current_item == Some(i.idx)).then_some(live)))
            .collect();
        TransferJob {
            id: self.id.clone(),
            kind: self.kind,
            source_node: self.source_node.clone(),
            dest_node: self.dest_node.clone(),
            dest_dir: self.dest_dir.clone(),
            state: self.state,
            phase: if self.state == TransferState::Running {
                self.phase
            } else {
                None
            },
            current: if self.state == TransferState::Running {
                self.current_item
                    .and_then(|i| self.items.get(i))
                    .map(|i| i.source.clone())
            } else {
                None
            },
            waiting_for: if self.state == TransferState::WaitingNode {
                self.waiting_for.clone()
            } else {
                None
            },
            bytes_total: items.iter().map(|i| i.bytes_total).sum(),
            bytes_done: items.iter().map(|i| i.bytes_done).sum(),
            files_total: items.iter().map(|i| i.files_total).sum(),
            files_done: items.iter().map(|i| i.files_done).sum(),
            items,
            error: self.error.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            finished_at_ms: self.finished_at_ms,
        }
    }

    /// Work the runner can still do: items waiting or in progress.
    pub fn next_open_item(&self) -> Option<usize> {
        self.items.iter().find(|i| i.is_open()).map(|i| i.idx)
    }

    pub fn has_conflicts(&self) -> bool {
        self.items
            .iter()
            .any(|i| i.status == TransferItemStatus::Conflict)
    }

    /// The state a job ends in when nothing is left to do.
    pub fn final_state(&self) -> TransferState {
        if self.has_conflicts() {
            TransferState::NeedsAnswer
        } else if self
            .items
            .iter()
            .any(|i| i.status == TransferItemStatus::Failed)
        {
            TransferState::Failed
        } else {
            TransferState::Done
        }
    }

    /// The summary shown on a failed job.
    pub fn failure_summary(&self) -> Option<ErrorBody> {
        let failed: Vec<&ItemData> = self
            .items
            .iter()
            .filter(|i| i.status == TransferItemStatus::Failed)
            .collect();
        let first = failed.first()?;
        let code = first
            .error
            .as_ref()
            .map(|e| e.code)
            .unwrap_or(keepnet_proto::ErrorCode::Io);
        let total = self.items.len();
        let message = if total == 1 {
            first
                .error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_else(|| format!("“{}” couldn't be copied.", first.name))
        } else {
            format!("{} of {} items couldn't be copied.", failed.len(), total)
        };
        Some(ErrorBody::new(code, message))
    }
}

/// One line of an item's manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRow {
    pub seq: i64,
    pub rel: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime_ms: Option<i64>,
    pub mode: Option<u32>,
    pub state: FileState,
    pub attempts: u32,
    pub error: Option<ErrorBody>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Pending,
    Done,
    Failed,
}

impl FileState {
    pub fn as_str(self) -> &'static str {
        match self {
            FileState::Pending => "pending",
            FileState::Done => "done",
            FileState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> FileState {
        match s {
            "done" => FileState::Done,
            "failed" => FileState::Failed,
            _ => FileState::Pending,
        }
    }
}

/// The wire path of `rel` below the item at `base`.
pub fn join_rel(base: &str, rel: &str) -> String {
    if rel.is_empty() {
        base.to_string()
    } else {
        rel.split('/')
            .fold(base.to_string(), |p, seg| path::join(&p, seg))
    }
}

/// The last segment of `rel`, or the item's name for the item itself.
pub fn rel_name<'a>(item_name: &'a str, rel: &'a str) -> &'a str {
    if rel.is_empty() {
        item_name
    } else {
        rel.rsplit('/').next().unwrap_or(rel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::ErrorCode;

    fn job(items: Vec<ItemData>) -> JobData {
        JobData {
            id: "j1".into(),
            kind: TransferKind::Copy,
            source_node_id: "n1".into(),
            source_node: "node-a".into(),
            source_os: "linux".into(),
            dest_node_id: "n2".into(),
            dest_node: "node-b".into(),
            dest_os: "linux".into(),
            dest_dir: "/srv/data".into(),
            state: TransferState::Running,
            phase: Some(TransferPhase::Copying),
            current_item: Some(0),
            waiting_for: None,
            error: None,
            items,
            created_at_ms: 1,
            updated_at_ms: 2,
            finished_at_ms: None,
            finalized: false,
            dirty: false,
        }
    }

    fn item(idx: usize, source: &str) -> ItemData {
        ItemData::new(
            idx,
            source.into(),
            ConflictMode::Ask,
            format!("rid{idx:0>16}"),
        )
    }

    #[test]
    fn enums_use_the_wire_spelling() {
        assert_eq!(enum_str(&TransferState::WaitingNode), "waiting_node");
        assert_eq!(enum_str(&ConflictMode::KeepBoth), "keep_both");
        assert_eq!(enum_str(&EntryKind::Dir), "dir");
        assert_eq!(
            enum_from::<TransferItemStatus>("conflict"),
            Some(TransferItemStatus::Conflict)
        );
        assert_eq!(enum_from::<TransferState>("nope"), None);
    }

    #[test]
    fn a_job_maps_to_the_api_shape() {
        let mut a = item(0, "/srv/data/a.bin");
        a.bytes_total = 1000;
        a.bytes_done = 400;
        a.files_total = 1;
        let mut b = item(1, "/srv/data/photos");
        b.kind = EntryKind::Dir;
        b.bytes_total = 500;
        b.bytes_done = 500;
        b.files_total = 3;
        b.files_done = 3;
        b.status = TransferItemStatus::Done;
        b.dest = Some("/srv/data/photos (2)".into());
        let mut j = job(vec![a, b]);
        let api = j.to_api(250);
        assert_eq!(api.id, "j1");
        assert_eq!(api.state, TransferState::Running);
        assert_eq!(api.phase, Some(TransferPhase::Copying));
        assert_eq!(api.current.as_deref(), Some("/srv/data/a.bin"));
        // Live bytes belong to the current item only.
        assert_eq!(api.items[0].bytes_done, 650);
        assert_eq!(api.items[1].bytes_done, 500);
        assert_eq!(api.bytes_total, 1500);
        assert_eq!(api.bytes_done, 1150);
        assert_eq!(api.files_total, 4);
        assert_eq!(api.files_done, 3);
        assert_eq!(api.items[0].name, "a.bin");
        assert_eq!(api.items[1].kind, EntryKind::Dir);
        assert_eq!(api.items[1].dest.as_deref(), Some("/srv/data/photos (2)"));
        // An item that isn't being worked on shows what it had when it stopped.
        j.items[0].partial = 100;
        j.current_item = None;
        assert_eq!(j.to_api(250).items[0].bytes_done, 500);
        j.current_item = Some(0);
        // Live bytes can't run past the total.
        assert_eq!(j.to_api(5000).items[0].bytes_done, 1000);

        // phase / current only while running, waiting_for only while waiting.
        j.state = TransferState::WaitingNode;
        j.waiting_for = Some("node-b".into());
        let api = j.to_api(0);
        assert_eq!((api.phase, api.current), (None, None));
        assert_eq!(api.waiting_for.as_deref(), Some("node-b"));
        j.state = TransferState::Paused;
        assert_eq!(j.to_api(0).waiting_for, None);
    }

    #[test]
    fn the_final_state_follows_the_items() {
        let mut j = job(vec![item(0, "/a"), item(1, "/b")]);
        j.items[0].status = TransferItemStatus::Done;
        j.items[1].status = TransferItemStatus::Skipped;
        assert_eq!(j.final_state(), TransferState::Done);
        j.items[1].status = TransferItemStatus::Failed;
        assert_eq!(j.final_state(), TransferState::Failed);
        // An unanswered conflict wins over a failure: the user can still act.
        j.items[0].status = TransferItemStatus::Conflict;
        assert_eq!(j.final_state(), TransferState::NeedsAnswer);
        assert_eq!(j.next_open_item(), None);
        j.items[0].status = TransferItemStatus::Pending;
        assert_eq!(j.next_open_item(), Some(0));
    }

    #[test]
    fn failed_jobs_get_a_plain_summary() {
        let mut j = job(vec![item(0, "/srv/data/a.bin")]);
        j.items[0].status = TransferItemStatus::Failed;
        j.items[0].error = Some(ErrorBody::new(ErrorCode::NoSpace, "node-b is full."));
        let s = j.failure_summary().unwrap();
        assert_eq!(s.code, ErrorCode::NoSpace);
        assert_eq!(s.message, "node-b is full.");
        let mut j = job(vec![item(0, "/a"), item(1, "/b"), item(2, "/c")]);
        j.items[1].status = TransferItemStatus::Failed;
        j.items[1].error = Some(ErrorBody::new(ErrorCode::HashMismatch, "x"));
        let s = j.failure_summary().unwrap();
        assert_eq!(s.code, ErrorCode::HashMismatch);
        assert_eq!(s.message, "1 of 3 items couldn't be copied.");
        j.items[1].status = TransferItemStatus::Done;
        assert!(j.failure_summary().is_none());
    }

    #[test]
    fn failures_are_capped() {
        let mut i = item(0, "/d");
        for n in 0..(keepnet_proto::api::MAX_ITEM_FAILURES + 5) {
            i.record_failure(
                &format!("f{n}"),
                ErrorBody::new(ErrorCode::NotFound, "gone"),
            );
        }
        assert_eq!(i.failures.len(), keepnet_proto::api::MAX_ITEM_FAILURES);
        assert_eq!(
            i.to_api(None).failures.len(),
            keepnet_proto::api::MAX_ITEM_FAILURES
        );
    }

    #[test]
    fn paths_below_an_item() {
        assert_eq!(join_rel("/srv/data/a", ""), "/srv/data/a");
        assert_eq!(join_rel("/srv/data/a", "b/c.txt"), "/srv/data/a/b/c.txt");
        assert_eq!(join_rel("/", "x"), "/x");
        assert_eq!(rel_name("a", ""), "a");
        assert_eq!(rel_name("a", "b/c.txt"), "c.txt");
        assert_eq!(item(0, "/srv/data/a").target("/dst"), "/dst/a");
        assert_eq!(item(0, "/srv/data/a").target("/"), "/a");
    }

    #[test]
    fn states_know_what_they_are() {
        assert!(State::Done.is_finished() && State::Failed.is_finished());
        assert!(!State::Paused.is_finished() && !State::NeedsAnswer.is_finished());
        assert!(State::Queued.is_active() && State::WaitingNode.is_active());
        assert!(!State::Paused.is_active() && !State::NeedsAnswer.is_active());
        assert_eq!(
            FileState::parse(FileState::Failed.as_str()),
            FileState::Failed
        );
        assert_eq!(FileState::parse("zzz"), FileState::Pending);
    }
}
