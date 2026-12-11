//! Part contracts.
//!
//! The core (`crates/core`) and parts (`crates/parts`) depend only on this crate and `mola-types`.
//! The core never calls a part directly, and a part never calls another part directly
//! (checked by `cargo xtask deps`).
//! Changing a contract bumps its version; the core accepts contracts up to one version behind.

/// Contract version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContractVersion {
    pub major: u16,
    pub minor: u16,
}

impl ContractVersion {
    /// Whether a part implementing `self` is accepted by a core expecting `core`.
    /// Same major, and at most one minor behind.
    pub fn accepted_by(self, core: ContractVersion) -> bool {
        self.major == core.major && self.minor + 1 >= core.minor && self.minor <= core.minor
    }
}

/// What every part implementation reports to the core at startup.
pub trait Part {
    /// Name of the implemented contract, e.g. `counter::CONTRACT`.
    fn contract(&self) -> &'static str;
    /// Version of the implemented contract.
    fn contract_version(&self) -> ContractVersion;
    /// Supported optional capabilities. The core skips or substitutes missing ones.
    fn capabilities(&self) -> &[&'static str];
}

// ---------- Storage and state ----------

/// ResourceStore contract.
///
/// - Required: transactions, revision, watch
/// - Optional capabilities: —
pub mod resource_store {
    /// Contract name.
    pub const CONTRACT: &str = "resource_store";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Lease contract.
///
/// - Required: acquire and renew, fencing token
/// - Optional capabilities: —
pub mod lease {
    /// Contract name.
    pub const CONTRACT: &str = "lease";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Counter contract.
///
/// - Required: atomic reserve, adjust and TTL
/// - Optional capabilities: block flags, key-value store, vector search
pub mod counter {
    /// Contract name.
    pub const CONTRACT: &str = "counter";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Source contract.
///
/// - Required: receive, ack
/// - Optional capabilities: redelivery
pub mod source {
    /// Contract name.
    pub const CONTRACT: &str = "source";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Trace contract.
///
/// - Required: write
/// - Optional capabilities: query
pub mod trace {
    /// Contract name.
    pub const CONTRACT: &str = "trace";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Usage contract.
///
/// - Required: write, aggregate, query
/// - Optional capabilities: —
pub mod usage {
    /// Contract name.
    pub const CONTRACT: &str = "usage";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// BlobStore contract.
///
/// - Required: read, write, range read
/// - Optional capabilities: presigned URLs
pub mod blob_store {
    /// Contract name.
    pub const CONTRACT: &str = "blob_store";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Secrets contract.
///
/// - Required: read
/// - Optional capabilities: change notifications
pub mod secrets {
    /// Contract name.
    pub const CONTRACT: &str = "secrets";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Identity contract.
///
/// - Required: verify login
/// - Optional capabilities: group lookup
pub mod identity {
    /// Contract name.
    pub const CONTRACT: &str = "identity";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- Nodes ----------

/// Node contract.
///
/// - Required: register, report, run, stop, status, logs
/// - Optional capabilities: group run, prefetch, GPU partitioning
pub mod node {
    /// Contract name.
    pub const CONTRACT: &str = "node";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Cloud contract.
///
/// - Required: create, delete and list VMs
/// - Optional capabilities: LB registration, disks, zone list
pub mod cloud {
    /// Contract name.
    pub const CONTRACT: &str = "cloud";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Runtime contract.
///
/// - Required: CRI run, stop, logs
/// - Optional capabilities: image prefetch
pub mod runtime {
    /// Contract name.
    pub const CONTRACT: &str = "runtime";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Network contract.
///
/// - Required: CNI attach and detach
/// - Optional capabilities: network policy, RDMA
pub mod network {
    /// Contract name.
    pub const CONTRACT: &str = "network";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Volume contract.
///
/// - Required: CSI create and attach
/// - Optional capabilities: snapshots, shared volumes
pub mod volume {
    /// Contract name.
    pub const CONTRACT: &str = "volume";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Device contract.
///
/// - Required: list, allocate, health
/// - Optional capabilities: MIG and time-slicing, metrics
pub mod device {
    /// Contract name.
    pub const CONTRACT: &str = "device";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- Execution and external ----------

/// Engine contract.
///
/// - Required: generation stream, cancel, usage
/// - Optional capabilities: LoRA loading, KV and queue signals, tokenizer, multiple models, multi-node
pub mod engine {
    /// Contract name.
    pub const CONTRACT: &str = "engine";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Trainer contract.
///
/// - Required: run, report metrics
/// - Optional capabilities: checkpoint and resume
pub mod trainer {
    /// Contract name.
    pub const CONTRACT: &str = "trainer";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Provider contract.
///
/// - Required: request and response format conversion
/// - Optional capabilities: streaming, embeddings, usage, prompt cache, Batch, Realtime
pub mod provider {
    /// Contract name.
    pub const CONTRACT: &str = "provider";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

// ---------- Inside components (swapped at build time only) ----------

/// Scheduler part contract.
///
/// - Required: filter, score, reserve
/// - Optional capabilities: —
pub mod sched {
    /// Contract name.
    pub const CONTRACT: &str = "sched";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Controller part contract.
///
/// - Required: reconcile
/// - Optional capabilities: —
pub mod controller {
    /// Contract name.
    pub const CONTRACT: &str = "controller";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Admission part contract.
///
/// - Required: validate, default
/// - Optional capabilities: —
pub mod admission {
    /// Contract name.
    pub const CONTRACT: &str = "admission";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

/// Dispatcher part contract.
///
/// - Required: one stage (tokenizer, routing, guardrail, cache)
/// - Optional capabilities: —
pub mod dispatch {
    /// Contract name.
    pub const CONTRACT: &str = "dispatch";
    /// Current contract version.
    pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };
}

#[cfg(test)]
mod tests {
    use super::ContractVersion as V;

    #[test]
    fn accepts_one_minor_behind() {
        let core = V { major: 1, minor: 4 };
        assert!(V { major: 1, minor: 4 }.accepted_by(core));
        assert!(V { major: 1, minor: 3 }.accepted_by(core));
        assert!(!V { major: 1, minor: 2 }.accepted_by(core));
        assert!(!V { major: 1, minor: 5 }.accepted_by(core));
        assert!(!V { major: 2, minor: 4 }.accepted_by(core));
    }
}
