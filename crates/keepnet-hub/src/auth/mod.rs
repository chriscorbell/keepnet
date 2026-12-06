//! Authentication: passwords, sessions, login rate limiting, the API guard
//! (CSRF + session checks) and agent credentials.

pub mod agent;
pub mod guard;
pub mod password;
pub mod ratelimit;
pub mod session;

pub use guard::{AuthUser, ClientInfo, api_guard};
pub use session::Session;
