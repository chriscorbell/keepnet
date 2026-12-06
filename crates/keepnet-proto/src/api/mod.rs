//! The hub's JSON HTTP API (see [`crate::routes`] for the endpoints).
//!
//! Errors are returned with the matching HTTP status and an [`ApiError`]
//! body. Field names are snake_case on the wire and in the generated
//! TypeScript types.

mod admin;
mod auth;
mod enroll;
mod files;
mod files_write;
mod index;
mod nodes;
mod prefs;
mod preview;
mod search;
mod storage;
mod transfers;

pub use admin::*;
pub use auth::*;
pub use enroll::*;
pub use files::*;
pub use files_write::*;
pub use index::*;
pub use nodes::*;
pub use prefs::*;
pub use preview::*;
pub use search::*;
pub use storage::*;
pub use transfers::*;

use crate::error::ErrorBody;
use serde::{Deserialize, Serialize};

/// Body of every non-2xx API response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ApiError {
    pub error: ErrorBody,
}

impl From<ErrorBody> for ApiError {
    fn from(error: ErrorBody) -> Self {
        Self { error }
    }
}
