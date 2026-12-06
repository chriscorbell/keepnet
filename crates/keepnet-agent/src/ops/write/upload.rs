//! Resumable uploads and whole-file writes (owner: A1).

/// Serializes requests that touch the same upload id.
#[derive(Default)]
pub struct UploadLocks {}
