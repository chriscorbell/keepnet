//! Owner-only files and folders. STUB: builder C replaces this file.

use std::path::Path;

/// One way a file or folder is not private, and how to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyProblem {
    pub message: String,
    pub fix: String,
}

/// Creates `dir` (and parents) owner-only. Leaves an existing folder alone.
pub fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// Creates a new owner-only file (fails if it exists).
pub fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Tightens an existing file or folder to owner-only.
pub fn restrict_to_owner(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// What makes `path` readable by anyone but its owner. Empty: private.
pub fn check_private(_path: &Path) -> std::io::Result<Vec<PrivacyProblem>> {
    Ok(Vec::new())
}
