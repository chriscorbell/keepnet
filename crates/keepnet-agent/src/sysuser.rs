//! The OS user the agent runs as. STUB: builder C replaces this file.

use std::path::PathBuf;

/// True when running as root (effective uid 0) on Unix, or with an elevated
/// Administrator token on Windows.
pub fn is_elevated() -> bool {
    false
}

/// The current user's login name.
pub fn user_name() -> Option<String> {
    None
}

/// The effective user ID.
#[cfg(unix)]
pub fn euid() -> u32 {
    0
}

/// The current user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}
