//! Search over the hub's index (M2).

use crate::fs::{FileCategory, FileEntry};
use serde::{Deserialize, Serialize};

/// Most results one search returns.
pub const SEARCH_MAX_LIMIT: u32 = 200;
/// Results returned when `limit` is omitted.
pub const SEARCH_DEFAULT_LIMIT: u32 = 50;
/// Longest accepted query, in characters.
pub const SEARCH_MAX_QUERY_CHARS: usize = 256;

/// `GET /api/v1/search` query string. Repeated keys (`node=a&node=b`,
/// `kind=image&kind=video`) mean "any of".
///
/// The query is split on whitespace into terms; every term must appear in the
/// entry's path (its name or a folder above it), case-insensitively. A term
/// of one or two characters can't use the substring index: it only matches
/// at the start of a name. An empty query is allowed when at least one filter
/// is set; results are then the most recently modified matches.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    /// Node names.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<String>>", optional))]
    pub node: Vec<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<FileCategory>>", optional))]
    pub kind: Vec<FileCategory>,
    /// Bytes, inclusive. Folders have size 0.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub min_size: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub max_size: Option<u64>,
    /// Unix ms, inclusive.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub modified_after: Option<i64>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub modified_before: Option<i64>,
    /// 1..=[`SEARCH_MAX_LIMIT`], default [`SEARCH_DEFAULT_LIMIT`].
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional, type = "number"))]
    pub limit: Option<u32>,
    /// Leave out hidden entries: dotfiles, system-hidden files, and
    /// anything inside a folder whose name starts with a dot (below the
    /// node's index root). The UI sets
    /// this while "Show hidden files" is off, unless the query itself names
    /// a dotfile.
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub exclude_hidden: Option<bool>,
}

/// How a result matched, in ranking order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    /// The name equals the query (ignoring case).
    Exact,
    /// The name starts with the query.
    Prefix,
    /// The name contains every term.
    Substring,
    /// Some terms match only folders above the entry.
    Path,
    /// No query, only filters.
    Filter,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SearchHit {
    /// Node name (for URLs).
    pub node: String,
    /// Whether the node is online right now. Results from offline nodes come
    /// from the index and can't be downloaded until the node is back.
    pub online: bool,
    pub entry: FileEntry,
    pub matched: MatchKind,
}

/// `GET /api/v1/search` response. Ranked: exact name, then name prefix, then
/// substring, then path match; more recently modified first within each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SearchResponse {
    /// The query as the hub understood it (trimmed).
    pub q: String,
    pub hits: Vec<SearchHit>,
    /// More results exist beyond `limit`.
    pub truncated: bool,
    /// Server-side time spent, in ms.
    pub took_ms: u32,
    /// A hint for the user, e.g. that short terms only match name starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<String>,
}
