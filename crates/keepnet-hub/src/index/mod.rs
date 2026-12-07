//! The file index (M2): change batches from agents, reconciliation, offline
//! browsing and search.
//!
//! - [`store`]: the `index.db` database (schema, writer and reader
//!   connections, row helpers).
//! - [`ingest`]: applying change batches, the change cursor.
//! - [`sync`]: per-connection indexer control (start, reconcile, settings push).
//! - [`settings`]: the ignore list and network-mount opt-ins (main database).
//! - [`browse`]: cached folder listings for offline nodes.
//! - [`search`]: the search engine behind `GET /api/v1/search`.
//! - [`largest`]: the largest files, behind `GET /api/v1/storage/largest`.

pub mod browse;
pub mod ingest;
pub mod largest;
pub mod search;
pub mod settings;
pub mod store;
pub mod sync;

pub use store::IndexStore;
