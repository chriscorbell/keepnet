//! The owner's preferences (`/api/v1/prefs`): view settings kept on the hub,
//! so they follow the user from device to device and survive signing out.
//! The web UI keeps a copy in `localStorage` only to paint the first frame.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Most remembered folder views; the hub drops the oldest beyond this.
pub const PREFS_MAX_FOLDER_VIEWS: usize = 500;
/// Most per-node start folders.
pub const PREFS_MAX_START_FOLDERS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PrefTheme {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PrefView {
    List,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PrefSortKey {
    Name,
    Size,
    Mtime,
    Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PrefSortDir {
    Asc,
    Desc,
}

/// The file list's sort order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PrefSort {
    pub key: PrefSortKey,
    pub dir: PrefSortDir,
}

/// The view the owner chose for one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PrefFolderView {
    /// The node's id (stable when the node is renamed).
    pub node_id: String,
    /// Wire path of the folder.
    pub path: String,
    pub view: PrefView,
}

/// Everything the owner has set. Every field has a default, so an empty
/// object (a user who never changed anything) is valid.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Prefs {
    /// Show dotfiles and system-hidden files in listings, grids and search.
    #[serde(default)]
    pub show_hidden: bool,
    /// `null`: the default (dark).
    #[serde(default)]
    pub theme: Option<PrefTheme>,
    /// `null`: by name, ascending.
    #[serde(default)]
    pub sort: Option<PrefSort>,
    /// The view of a folder with no remembered view of its own. `null`:
    /// list, or grid for a folder that is mostly images and videos.
    #[serde(default)]
    pub default_view: Option<PrefView>,
    /// Views chosen for single folders, the most recently chosen last (at
    /// most [`PREFS_MAX_FOLDER_VIEWS`]).
    #[serde(default)]
    pub folder_views: Vec<PrefFolderView>,
    /// The folder each node opens at, chosen with "Set as start folder":
    /// node id -> wire path. A node without an entry opens at its agent's
    /// `start_path`, else its home folder, else `/`.
    #[serde(default)]
    pub start_folders: BTreeMap<String, String>,
    /// The Details pane beside the folder view is open.
    #[serde(default)]
    pub details_open: bool,
}

/// `PATCH /api/v1/prefs`. Each field present replaces the stored value (a
/// list or map is replaced whole); absent fields are kept. `theme`, `sort`
/// and `default_view` go back to their defaults when sent as `null`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PrefsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub show_hidden: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(feature = "ts", ts(optional, type = "PrefTheme | null"))]
    pub theme: Option<Option<PrefTheme>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(feature = "ts", ts(optional, type = "PrefSort | null"))]
    pub sort: Option<Option<PrefSort>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(feature = "ts", ts(optional, type = "PrefView | null"))]
    pub default_view: Option<Option<PrefView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub folder_views: Option<Vec<PrefFolderView>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub start_folders: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub details_open: Option<bool>,
}

/// A field that is present (even as `null`) is `Some`; absent ones stay
/// `None` through `#[serde(default)]`.
fn present<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Answer to `GET` and `PATCH /api/v1/prefs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PrefsResponse {
    pub prefs: Prefs,
    /// When they last changed, Unix ms; 0 when never set.
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub updated_at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_object_is_the_default() {
        let p: Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(p, Prefs::default());
        let patch: PrefsPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(patch, PrefsPatch::default());
    }

    #[test]
    fn round_trip() {
        let mut p = Prefs {
            show_hidden: true,
            theme: Some(PrefTheme::Light),
            sort: Some(PrefSort {
                key: PrefSortKey::Mtime,
                dir: PrefSortDir::Desc,
            }),
            default_view: Some(PrefView::Grid),
            folder_views: vec![PrefFolderView {
                node_id: "n1".into(),
                path: "/a".into(),
                view: PrefView::List,
            }],
            ..Prefs::default()
        };
        p.start_folders.insert("n1".into(), "/home/u".into());
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Prefs>(&json).unwrap(), p);
        assert!(json.contains(r#""sort":{"key":"mtime","dir":"desc"}"#));
    }

    #[test]
    fn patch_null_clears_and_absent_keeps() {
        let patch: PrefsPatch =
            serde_json::from_str(r#"{"theme":null,"sort":{"key":"size","dir":"asc"}}"#).unwrap();
        assert_eq!(patch.theme, Some(None));
        assert_eq!(patch.default_view, None);
        assert_eq!(
            patch.sort,
            Some(Some(PrefSort {
                key: PrefSortKey::Size,
                dir: PrefSortDir::Asc
            }))
        );
    }
}
