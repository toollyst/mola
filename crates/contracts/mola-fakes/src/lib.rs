//! In-memory fake implementation per contract, for testing the core without real parts.
//!
//! Each fake passes its contract's suite in `mola-conformance`.

mod lease;
mod store;

pub use lease::MemLease;
pub use store::{DEFAULT_HISTORY, MemStore};
