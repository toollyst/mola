//! In-memory [`Lease`].

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use mola_parts::{
    ContractVersion, Part,
    lease::{self, Held, Lease, LeaseError},
};

/// Keeps leases in memory. Clones share the same leases.
#[derive(Clone, Default)]
pub struct MemLease {
    leases: Arc<Mutex<HashMap<String, Entry>>>,
}

struct Entry {
    holder: Option<String>,
    token: u64,
    deadline: Instant,
}

impl MemLease {
    pub fn new() -> Self {
        Self::default()
    }

    fn held(name: &str, holder: &str, token: u64, ttl: Duration) -> Held {
        let ttl = SignedDuration::try_from(ttl).unwrap_or(SignedDuration::MAX);
        Held {
            name: name.into(),
            holder: holder.into(),
            token,
            expires_at: Timestamp::now().saturating_add(ttl).unwrap_or(Timestamp::MAX),
        }
    }
}

impl Entry {
    fn held_by(&self, holder: &str, now: Instant) -> bool {
        self.holder.as_deref() == Some(holder) && now < self.deadline
    }
}

impl Part for MemLease {
    fn contract(&self) -> &'static str {
        lease::CONTRACT
    }
    fn contract_version(&self) -> ContractVersion {
        lease::VERSION
    }
    fn capabilities(&self) -> &[&'static str] {
        &[]
    }
}

#[async_trait]
impl Lease for MemLease {
    async fn acquire(&self, name: &str, holder: &str, ttl: Duration) -> Result<Option<Held>, LeaseError> {
        let now = Instant::now();
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        let e = leases.entry(name.to_string()).or_insert(Entry {
            holder: None,
            token: 0,
            deadline: now,
        });
        if e.held_by(holder, now) {
            e.deadline = now + ttl;
            return Ok(Some(Self::held(name, holder, e.token, ttl)));
        }
        if e.holder.is_some() && now < e.deadline {
            return Ok(None);
        }
        e.holder = Some(holder.to_string());
        e.token += 1;
        e.deadline = now + ttl;
        Ok(Some(Self::held(name, holder, e.token, ttl)))
    }

    async fn renew(&self, held: &Held, ttl: Duration) -> Result<Held, LeaseError> {
        let now = Instant::now();
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        match leases.get_mut(&held.name) {
            Some(e) if e.held_by(&held.holder, now) && e.token == held.token => {
                e.deadline = now + ttl;
                Ok(Self::held(&held.name, &held.holder, e.token, ttl))
            }
            _ => Err(LeaseError::Lost),
        }
    }

    async fn release(&self, held: &Held) -> Result<(), LeaseError> {
        let mut leases = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = leases.get_mut(&held.name)
            && e.holder.as_deref() == Some(held.holder.as_str())
            && e.token == held.token
        {
            e.holder = None;
        }
        Ok(())
    }
}
