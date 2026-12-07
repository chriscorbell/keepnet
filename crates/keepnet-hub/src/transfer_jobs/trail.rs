//! Audit rows: one per item, written when it ends.

use super::errors::code_str;
use super::model::{ItemData, JobData};
use crate::fileops::location;
use keepnet_proto::api::{ConflictMode, TransferItemStatus, TransferKind};

/// The parts of a job an audit row needs.
#[derive(Debug, Clone)]
pub struct JobFacts {
    pub kind: TransferKind,
    pub source_node: String,
    pub dest_node: String,
    pub dest_dir: String,
}

impl JobFacts {
    pub fn of(d: &JobData) -> Self {
        JobFacts {
            kind: d.kind,
            source_node: d.source_node.clone(),
            dest_node: d.dest_node.clone(),
            dest_dir: d.dest_dir.clone(),
        }
    }

    pub fn action(&self) -> &'static str {
        match self.kind {
            TransferKind::Copy => "transfer.copy",
            TransferKind::Move => "transfer.move",
        }
    }

    /// `node-a:/srv/data/a -> node-b:/srv/data`
    pub fn target(&self, item: &ItemData) -> String {
        format!(
            "{} -> {}",
            location(&self.source_node, &item.source),
            location(&self.dest_node, &self.dest_dir)
        )
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// What the row says about an item that ended.
pub fn detail(job: &JobFacts, item: &ItemData) -> String {
    let mut parts = vec![format!(
        "{}, {}",
        plural(item.bytes_total, "byte", "bytes"),
        plural(item.files_total, "file", "files")
    )];
    match item.status {
        TransferItemStatus::Done => {
            parts.push("verified (BLAKE3)".into());
            if let Some(dest) = &item.dest {
                let wanted = format!("{}/{}", job.dest_dir.trim_end_matches('/'), item.name);
                if dest.as_str() != wanted {
                    parts.push(format!("saved as {}", keepnet_proto::path::file_name(dest)));
                }
            }
            if item.conflict == ConflictMode::Replace {
                parts.push("replace; any existing item went to the trash".into());
            }
            if job.kind == TransferKind::Move {
                match &item.source_kept {
                    None => parts.push("source moved to the trash".into()),
                    Some(why) => parts.push(format!("source kept: {}", why.message)),
                }
            }
            if item.left_out > 0 {
                parts.push(format!(
                    "{} left out",
                    plural(
                        item.left_out,
                        "link or special file",
                        "links or special files"
                    )
                ));
            }
        }
        TransferItemStatus::Failed if item.files_failed > 0 => {
            parts.push(format!(
                "{} failed",
                plural(item.files_failed, "file", "files")
            ));
        }
        _ => {}
    }
    parts.join(", ")
}

/// One audit row: how an item ended (done, failed, skipped or cancelled).
/// It is written by `store::save`, in the transaction that saves the item as
/// ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRow {
    pub action: &'static str,
    pub target: String,
    pub result: String,
    pub detail: String,
    /// Where a done item ended up (`node-b:/srv/data/a (2)`), so the
    /// destination's audit filter finds the transfer. None for every item
    /// that didn't finish.
    pub dest: Option<String>,
}

impl AuditRow {
    pub fn of(job: &JobFacts, item: &ItemData) -> AuditRow {
        let detail = detail(job, item);
        let (result, detail) = match item.status {
            TransferItemStatus::Done => ("ok".to_string(), detail),
            TransferItemStatus::Skipped => ("skipped".to_string(), detail),
            TransferItemStatus::Cancelled => ("cancelled".to_string(), detail),
            _ => match &item.error {
                Some(e) => (code_str(e.code), format!("{detail}; {}", e.message)),
                None => ("io".to_string(), detail),
            },
        };
        let dest = match (item.status, &item.dest) {
            (TransferItemStatus::Done, Some(path)) => Some(location(&job.dest_node, path)),
            _ => None,
        };
        AuditRow {
            action: job.action(),
            target: job.target(item),
            result,
            detail,
            dest,
        }
    }

    pub fn insert(&self, conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        crate::audit::insert_with_dest(
            conn,
            "owner",
            self.action,
            &self.target,
            &self.result,
            &self.detail,
            self.dest.as_deref(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepnet_proto::{ErrorBody, ErrorCode};

    fn facts(kind: TransferKind) -> JobFacts {
        JobFacts {
            kind,
            source_node: "node-a".into(),
            dest_node: "node-b".into(),
            dest_dir: "/srv/data".into(),
        }
    }

    fn item() -> ItemData {
        let mut i = ItemData::new(0, "/srv/data/a".into(), ConflictMode::Ask, "r".repeat(18));
        i.bytes_total = 12;
        i.files_total = 3;
        i.status = TransferItemStatus::Done;
        i.dest = Some("/srv/data/a".into());
        i
    }

    #[test]
    fn target_and_action() {
        let f = facts(TransferKind::Move);
        assert_eq!(f.action(), "transfer.move");
        assert_eq!(facts(TransferKind::Copy).action(), "transfer.copy");
        assert_eq!(f.target(&item()), "node-a:/srv/data/a -> node-b:/srv/data");
    }

    #[test]
    fn a_copy_says_what_was_verified() {
        let d = detail(&facts(TransferKind::Copy), &item());
        assert_eq!(d, "12 bytes, 3 files, verified (BLAKE3)");
        let mut one = item();
        one.bytes_total = 1;
        one.files_total = 1;
        assert!(detail(&facts(TransferKind::Copy), &one).starts_with("1 byte, 1 file,"));
    }

    #[test]
    fn names_replaces_and_left_out_are_mentioned() {
        let mut i = item();
        i.dest = Some("/srv/data/a (2)".into());
        i.left_out = 2;
        let d = detail(&facts(TransferKind::Copy), &i);
        assert!(d.contains("saved as a (2)"), "{d}");
        assert!(d.contains("2 links or special files left out"), "{d}");
        let mut r = item();
        r.conflict = ConflictMode::Replace;
        assert!(
            detail(&facts(TransferKind::Copy), &r)
                .contains("replace; any existing item went to the trash")
        );
    }

    #[test]
    fn moves_say_what_happened_to_the_source() {
        let moved = detail(&facts(TransferKind::Move), &item());
        assert!(moved.ends_with("source moved to the trash"), "{moved}");
        let mut kept = item();
        kept.source_kept = Some(ErrorBody::new(
            ErrorCode::ReadOnlyPath,
            "node-a keeps /srv/data read-only.",
        ));
        let d = detail(&facts(TransferKind::Move), &kept);
        assert!(
            d.contains("source kept: node-a keeps /srv/data read-only."),
            "{d}"
        );
    }

    #[test]
    fn failures_count_their_files() {
        let mut i = item();
        i.status = TransferItemStatus::Failed;
        i.files_failed = 2;
        let d = detail(&facts(TransferKind::Copy), &i);
        assert_eq!(d, "12 bytes, 3 files, 2 files failed");
    }

    #[test]
    fn a_done_item_records_where_it_ended_up() {
        let f = facts(TransferKind::Copy);
        let mut i = item();
        i.dest = Some("/srv/data/a (2)".into());
        let row = AuditRow::of(&f, &i);
        assert_eq!(row.dest.as_deref(), Some("node-b:/srv/data/a (2)"));
        assert_eq!(row.target, "node-a:/srv/data/a -> node-b:/srv/data");
        // Failed, skipped and cancelled items put nothing anywhere.
        for status in [
            TransferItemStatus::Failed,
            TransferItemStatus::Skipped,
            TransferItemStatus::Cancelled,
        ] {
            i.status = status;
            assert_eq!(AuditRow::of(&f, &i).dest, None, "{status:?}");
        }
        let mut no_dest = item();
        no_dest.dest = None;
        assert_eq!(AuditRow::of(&f, &no_dest).dest, None);
    }
}
