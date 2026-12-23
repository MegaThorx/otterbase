//! Otterbase core: connections and query streaming, with no knowledge of any
//! user interface.
//!
//! All network work runs on a private thread pool. Callers talk to it through
//! channels that work with any async runtime, so an interface thread never has
//! to wait for the network.

mod batch;
mod endpoint;
mod session;

pub use batch::RowBatch;
pub use session::{ConnectError, Core, Query, QueryEvent, Session};
