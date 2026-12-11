//! Lease contract: one holder at a time per name, for leader election.
//!
//! - Required: acquire, renew and release with a TTL; fencing token
//! - Optional capabilities: —
//!
//! A lease expires when its holder stops renewing within the TTL; then anyone can take it.
//! Every new holder of a name gets a larger fencing token than all earlier holders, so a
//! write tagged with a stale token can be rejected even if the old holder has not noticed
//! that it lost the lease.

use std::{fmt, time::Duration};

use async_trait::async_trait;
use jiff::Timestamp;

/// Contract name.
pub const CONTRACT: &str = "lease";
/// Current contract version.
pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };

/// A lease currently held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub name: String,
    pub holder: String,
    /// Grows each time the lease changes hands. Renewing keeps it.
    pub token: u64,
    /// When the lease lapses unless renewed. Informational: the store's clock decides.
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseError {
    /// The lease expired or someone else holds it now.
    Lost,
    /// The backend failed. Retrying may help.
    Unavailable(String),
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeaseError::Lost => f.write_str("lease lost"),
            LeaseError::Unavailable(m) => write!(f, "lease store unavailable: {m}"),
        }
    }
}

impl std::error::Error for LeaseError {}

#[async_trait]
pub trait Lease: Send + Sync {
    /// Takes `name` for `holder` for `ttl`. `None` if someone else holds it.
    /// If `holder` already holds it, extends it and keeps the token.
    async fn acquire(&self, name: &str, holder: &str, ttl: Duration) -> Result<Option<Held>, LeaseError>;

    /// Extends a held lease by `ttl` from now. `Lost` if it lapsed or changed hands.
    async fn renew(&self, held: &Held, ttl: Duration) -> Result<Held, LeaseError>;

    /// Gives the lease up so another holder can take it at once. Releasing a lease that is
    /// already lost is not an error.
    async fn release(&self, held: &Held) -> Result<(), LeaseError>;
}
