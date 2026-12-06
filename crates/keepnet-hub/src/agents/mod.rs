//! Connected agents: the registry (request/response correlation over the
//! WebSocket), the transfer rendezvous for file bytes, and the connection
//! loop itself.

pub mod connection;
pub mod partials;
pub mod pull;
pub mod read;
pub mod registry;
pub mod transfers;

pub use pull::Pulls;
pub use registry::{AgentHandle, AgentRegistry, CancelGuard, ResponseStream};
pub use transfers::{Delivery, TransferWaiter, Transfers};
