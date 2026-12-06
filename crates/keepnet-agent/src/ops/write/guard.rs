//! Read-only paths and path safety for writes (owner: A1).

use keepnet_proto::ErrorBody;
use std::path::{Path, PathBuf};

/// A path that passed every write check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// Canonical wire path, as the hub named it (normalized).
    pub wire: String,
    /// The native path to operate on: the parent folder with symlinks
    /// resolved, joined with the final name (which is never followed).
    pub native: PathBuf,
}

pub struct WriteGuard {}

impl WriteGuard {
    /// Uses this OS's case rules.
    pub fn new(read_only_paths: &[String]) -> Result<Self, String> {
        let _ = read_only_paths;
        todo!("A1")
    }

    /// Explicit case rules (tests).
    pub fn with_case(read_only_paths: &[String], case_insensitive: bool) -> Result<Self, String> {
        let _ = (read_only_paths, case_insensitive);
        todo!("A1")
    }

    /// A path Keepnet will create, change or remove (including the source of
    /// a move, rename or trash). Refuses invalid paths, the root, drive and
    /// share roots, the Windows virtual root, any segment with an internal
    /// name, and read-only paths (as given and with the parent's symlinks
    /// resolved).
    pub fn check(&self, wire: &str) -> Result<Checked, ErrorBody> {
        let _ = wire;
        todo!("A1")
    }

    /// Like [`Self::check`] but allows internal segments (`.keepnet-trash`,
    /// `.keepnet-partial-*`). Only for paths the agent built itself.
    pub fn check_internal(&self, wire: &str) -> Result<Checked, ErrorBody> {
        let _ = wire;
        todo!("A1")
    }

    /// Read-only check for a native path the agent computed (a trash folder,
    /// a partial file), resolving symlinks in its parents.
    pub fn is_read_only_native(&self, native: &Path) -> bool {
        let _ = native;
        todo!("A1")
    }
}
