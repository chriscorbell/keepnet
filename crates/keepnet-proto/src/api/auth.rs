use serde::{Deserialize, Serialize};

/// `GET /api/v1/session`. Works signed out, so the UI can decide between the
/// setup screen, the login screen and the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SessionInfo {
    /// No owner account exists yet; show the first-run screen.
    pub setup_required: bool,
    /// The signed-in user, if any.
    #[serde(default)]
    pub user: Option<UserInfo>,
    /// Hub version (semver).
    pub version: String,
    /// The hub runs with `dev_mode = true` (dev-only tools are available).
    #[serde(default)]
    pub dev_mode: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UserInfo {
    pub username: String,
}

/// `POST /api/v1/setup`: create the owner account and sign in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SetupRequest {
    pub username: String,
    /// At least [`MIN_PASSWORD_LEN`] characters.
    pub password: String,
}

/// `POST /api/v1/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// Minimum owner password length.
pub const MIN_PASSWORD_LEN: usize = 10;
