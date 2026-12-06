//! The hub's JSON HTTP API (see [`crate::routes`] for the endpoints).
//!
//! Errors are returned with the matching HTTP status and an [`ApiError`]
//! body. Field names are snake_case on the wire and in the generated
//! TypeScript types.

mod admin;
mod auth;
mod dev;
mod enroll;
mod files;
mod nodes;
mod preview;

pub use admin::*;
pub use auth::*;
pub use dev::*;
pub use enroll::*;
pub use files::*;
pub use nodes::*;
pub use preview::*;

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
