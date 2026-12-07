//! The logic behind the `keepnet-hub node ...` commands: creating join
//! tokens and listing nodes straight from the hub's database, with or
//! without a hub running.

use crate::config::Config;
use crate::db::Db;
use crate::nodes::{self, JOIN_TOKEN_TTL_MS, NewJoinToken, NodeRow};
use crate::util::now_ms;
use anyhow::{Context, Result, anyhow, bail};
use keepnet_proto::ErrorCode;
use keepnet_proto::fs::Place;
use serde::{Deserialize, Serialize};

/// Audit actor for everything done from the command line.
pub const CLI_ACTOR: &str = "cli";

/// The shortest lifetime `--expires-in` accepts.
pub const MIN_EXPIRES_IN_MS: i64 = 60 * 1000;
/// The longest lifetime `--expires-in` accepts.
pub const MAX_EXPIRES_IN_MS: i64 = 7 * 24 * 3600 * 1000;

/// A node counts as online when it was seen this recently. The hub refreshes
/// `last_seen_at` every 60 s while an agent is connected.
pub const ONLINE_WINDOW_MS: i64 = 150 * 1000;

/// Parses a token lifetime like `90s`, `30m`, `2h` or `1d` (a bare number is
/// seconds) into milliseconds. Must be between 1 minute and 7 days.
pub fn parse_expires_in(text: &str) -> Result<i64> {
    let t = text.trim();
    let (digits, unit_ms) = match t.chars().last() {
        Some('s') => (&t[..t.len() - 1], 1000),
        Some('m') => (&t[..t.len() - 1], 60 * 1000),
        Some('h') => (&t[..t.len() - 1], 3600 * 1000),
        Some('d') => (&t[..t.len() - 1], 24 * 3600 * 1000),
        Some(c) if c.is_ascii_digit() => (t, 1000),
        _ => bail!("{text:?} is not a duration; use a number with s, m, h or d, like 30m or 2h"),
    };
    let n: i64 = digits.trim().parse().map_err(|_| {
        anyhow!("{text:?} is not a duration; use a number with s, m, h or d, like 30m or 2h")
    })?;
    let ms = n
        .checked_mul(unit_ms)
        .ok_or_else(|| anyhow!("{text:?} is too long"))?;
    if ms < MIN_EXPIRES_IN_MS {
        bail!("a join token must stay valid for at least 1 minute (got {text:?})");
    }
    if ms > MAX_EXPIRES_IN_MS {
        bail!("a join token can stay valid for at most 7 days (got {text:?})");
    }
    Ok(ms)
}

/// Opens the hub database from `config` (creating and migrating it when
/// needed), the same file `serve` uses.
fn open_db(config: &Config) -> Result<Db> {
    Db::open(&config.db_path())
        .with_context(|| format!("opening database {}", config.db_path().display()))
}

/// Creates a join token from the command line: the same checks and the same
/// single-use token as the web UI, with audit actor `cli`. `expires_in_ms`
/// defaults to the web UI's one hour.
pub async fn create_join_token(
    config: &Config,
    node_name: Option<&str>,
    reenroll_node_id: Option<&str>,
    expires_in_ms: Option<i64>,
) -> Result<NewJoinToken> {
    let db = open_db(config)?;
    nodes::create_join_token(
        &db,
        node_name,
        reenroll_node_id,
        expires_in_ms.unwrap_or(JOIN_TOKEN_TTL_MS),
        CLI_ACTOR,
    )
    .await
    .map_err(|e| match e.0.code {
        // The cause (for example `database is locked`) was logged to stderr
        // when the error was made; the message itself is only "internal error".
        ErrorCode::Internal => anyhow!(
            "couldn't write the join token to {}: the database is busy or unavailable (see the log line above)",
            config.db_path().display()
        ),
        _ => anyhow!("{}", e.0.message),
    })
}

/// One node as `node list` shows it (and `--json` prints it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub id: String,
    pub name: String,
    /// Inferred from the database: not revoked and seen in the last 150 s.
    pub online: bool,
    pub revoked: bool,
    /// Unix ms of the last time the hub saw the agent; null when never.
    pub last_seen_ms: Option<i64>,
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub agent_version: String,
    pub enrolled_at_ms: i64,
    /// Wire path of the agent user's home folder, as the agent last
    /// reported it; null when it has none (or never connected).
    pub home_path: Option<String>,
    /// Wire path the UI opens the node at (the agent config's `start_path`);
    /// null when not set.
    pub start_path: Option<String>,
    /// The sidebar shortcuts the agent last reported (home, the well-known
    /// user folders, the config's `places`).
    pub places: Vec<Place>,
}

impl NodeStatus {
    /// How `row` looks at `now_ms`.
    pub fn from_row(row: &NodeRow, now_ms: i64) -> NodeStatus {
        let revoked = row.revoked_at.is_some();
        let online = !revoked
            && row
                .last_seen_at
                .is_some_and(|seen| now_ms.saturating_sub(seen) <= ONLINE_WINDOW_MS);
        NodeStatus {
            id: row.id.clone(),
            name: row.name.clone(),
            online,
            revoked,
            last_seen_ms: row.last_seen_at,
            os: row.os.clone(),
            arch: row.arch.clone(),
            hostname: row.hostname.clone(),
            agent_version: row.agent_version.clone(),
            enrolled_at_ms: row.enrolled_at,
            home_path: row.home_path.clone(),
            start_path: row.start_path.clone(),
            places: serde_json::from_str(&row.places_json).unwrap_or_default(),
        }
    }
}

/// Every node, by name, as of now.
pub async fn list_nodes(config: &Config) -> Result<Vec<NodeStatus>> {
    let db = open_db(config)?;
    let now = now_ms();
    let rows = db.call(|c| nodes::all(c)).await?;
    Ok(rows.iter().map(|r| NodeStatus::from_row(r, now)).collect())
}

/// `nodes` as one JSON array.
pub fn render_json(nodes: &[NodeStatus]) -> Result<String> {
    Ok(serde_json::to_string_pretty(nodes)?)
}

/// `nodes` as an aligned table with a header row.
pub fn render_table(nodes: &[NodeStatus], now_ms: i64) -> String {
    let mut rows: Vec<[String; 5]> = vec![[
        "NAME".into(),
        "ID".into(),
        "STATUS".into(),
        "OS".into(),
        "AGENT".into(),
    ]];
    for n in nodes {
        let platform = match (n.os.is_empty(), n.arch.is_empty()) {
            (true, true) => "-".to_string(),
            (false, true) => n.os.clone(),
            (true, false) => n.arch.clone(),
            (false, false) => format!("{}/{}", n.os, n.arch),
        };
        rows.push([
            n.name.clone(),
            n.id.clone(),
            status_text(n, now_ms),
            platform,
            if n.agent_version.is_empty() {
                "-".into()
            } else {
                n.agent_version.clone()
            },
        ]);
    }
    let widths: Vec<usize> = (0..5)
        .map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for row in &rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(cell);
                line.push_str(&" ".repeat(widths[i] - cell.chars().count() + 2));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

fn status_text(n: &NodeStatus, now_ms: i64) -> String {
    if n.revoked {
        return "revoked".into();
    }
    if n.online {
        return "online".into();
    }
    match n.last_seen_ms {
        None => "never".into(),
        Some(seen) => format!(
            "last seen {} ({})",
            relative(now_ms.saturating_sub(seen)),
            utc_timestamp(seen)
        ),
    }
}

/// "5m ago", "3h ago", "2d ago" for an age in ms.
fn relative(age_ms: i64) -> String {
    let s = age_ms.max(0) / 1000;
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

/// `2026-12-06 14:03:09 UTC` for a Unix-ms timestamp.
pub fn utc_timestamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (y + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_expires_in("90s").unwrap(), 90_000);
        assert_eq!(parse_expires_in("30m").unwrap(), 1_800_000);
        assert_eq!(parse_expires_in("2h").unwrap(), 7_200_000);
        assert_eq!(parse_expires_in("1d").unwrap(), 86_400_000);
        assert_eq!(parse_expires_in("7d").unwrap(), MAX_EXPIRES_IN_MS);
        assert_eq!(parse_expires_in("600").unwrap(), 600_000, "bare seconds");
        assert_eq!(parse_expires_in(" 1m ").unwrap(), MIN_EXPIRES_IN_MS);
        for bad in [
            "",
            "m",
            "h",
            "abc",
            "1x",
            "-5m",
            "1.5h",
            "59s",
            "0",
            "0m",
            "8d",
            "169h",
            "10000000d",
            "99999999999999999999d",
        ] {
            assert!(parse_expires_in(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn timestamps() {
        assert_eq!(utc_timestamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_timestamp(1_000_000_000_000), "2001-09-09 01:46:40 UTC");
        assert_eq!(utc_timestamp(1_709_164_799_000), "2024-02-28 23:59:59 UTC");
        assert_eq!(utc_timestamp(1_709_164_800_000), "2024-02-29 00:00:00 UTC");
        assert_eq!(utc_timestamp(1_709_251_200_000), "2024-03-01 00:00:00 UTC");
        assert_eq!(relative(5_000), "5s ago");
        assert_eq!(relative(5 * 60_000), "5m ago");
        assert_eq!(relative(3 * 3_600_000), "3h ago");
        assert_eq!(relative(2 * 86_400_000), "2d ago");
    }

    fn row(name: &str, seen: Option<i64>, revoked: Option<i64>) -> NodeRow {
        NodeRow {
            id: format!("id-{name}"),
            name: name.into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            hostname: "host".into(),
            agent_version: "1.2.3".into(),
            enrolled_at: 5,
            last_seen_at: seen,
            revoked_at: revoked,
            volumes_json: "[]".into(),
            home_path: None,
            start_path: None,
            places_json: "[]".into(),
        }
    }

    #[test]
    fn status_rules() {
        let now = 10_000_000;
        let s = |seen, revoked| NodeStatus::from_row(&row("a", seen, revoked), now);
        assert!(s(Some(now - 10_000), None).online);
        assert!(s(Some(now - 150_000), None).online, "edge of the window");
        assert!(!s(Some(now - 151_000), None).online);
        assert!(!s(None, None).online);
        assert!(!s(Some(now), Some(1)).online, "revoked is never online");
        assert!(s(Some(now), Some(1)).revoked);
    }

    #[test]
    fn the_json_has_the_places() {
        let mut r = row("node-a", Some(1), None);
        r.home_path = Some("/home/alice".into());
        r.start_path = Some("/srv/data".into());
        r.places_json =
            r#"[{"name":"Home","path":"/home/alice","kind":"home"},{"name":"Media","path":"/srv/data/media","kind":"custom"}]"#
                .into();
        let s = NodeStatus::from_row(&r, 1);
        let raw: serde_json::Value = serde_json::from_str(&render_json(&[s]).unwrap()).unwrap();
        assert_eq!(raw[0]["home_path"], "/home/alice");
        assert_eq!(raw[0]["start_path"], "/srv/data");
        assert_eq!(
            raw[0]["places"],
            serde_json::json!([
                {"name": "Home", "path": "/home/alice", "kind": "home"},
                {"name": "Media", "path": "/srv/data/media", "kind": "custom"},
            ])
        );
        // A stored list that doesn't parse is shown as no places.
        r.places_json = "not json".into();
        assert!(NodeStatus::from_row(&r, 1).places.is_empty());
    }

    #[test]
    fn table_and_json() {
        let now = 1_800_000_000_000;
        let nodes = vec![
            NodeStatus::from_row(&row("node-a", Some(now - 5_000), None), now),
            NodeStatus::from_row(&row("laptop", Some(now - 3 * 3_600_000), None), now),
            NodeStatus::from_row(&row("fresh", None, None), now),
            NodeStatus::from_row(&row("old", Some(now), Some(1)), now),
        ];
        let table = render_table(&nodes, now);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines[0].starts_with("NAME") && lines[0].contains("AGENT"));
        let col = lines[0].find("ID").unwrap();
        for l in &lines[1..] {
            assert_eq!(l.find("id-"), Some(col), "aligned: {l:?}");
        }
        assert!(lines[1].contains("node-a") && lines[1].contains("online"));
        assert!(lines[2].contains("last seen 3h ago (") && lines[2].contains("UTC)"));
        assert!(lines[3].contains("never"));
        assert!(lines[4].contains("revoked"));
        assert!(lines[1].contains("linux/x86_64") && lines[1].ends_with("1.2.3"));

        let json: Vec<NodeStatus> = serde_json::from_str(&render_json(&nodes).unwrap()).unwrap();
        assert_eq!(json, nodes);
        let raw: serde_json::Value = serde_json::from_str(&render_json(&nodes).unwrap()).unwrap();
        assert!(raw[0]["home_path"].is_null() && raw[0]["start_path"].is_null());
        assert_eq!(raw[0]["places"], serde_json::json!([]));
        assert_eq!(render_json(&[]).unwrap(), "[]");
        assert_eq!(render_table(&[], now).lines().count(), 1, "header only");
    }
}
