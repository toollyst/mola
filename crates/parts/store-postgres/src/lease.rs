//! [`Lease`] on Postgres. Expiry uses the database clock, so holders' clocks do not matter.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use jiff::Timestamp;
use mola_parts::{
    ContractVersion, Part,
    lease::{self, Held, Lease, LeaseError},
};

use crate::{Inner, unavailable};

#[derive(Clone)]
pub struct PgLease {
    db: Arc<Inner>,
}

impl PgLease {
    pub(crate) fn new(db: Arc<Inner>) -> Self {
        Self { db }
    }

    fn table(&self) -> String {
        format!("\"{}\".leases", self.db.schema)
    }
}

fn db(e: tokio_postgres::Error) -> LeaseError {
    LeaseError::Unavailable(unavailable(e))
}

fn millis(ttl: Duration) -> f64 {
    ttl.as_secs_f64() * 1000.0
}

fn held(name: &str, holder: &str, token: i64, expires_at: Timestamp) -> Held {
    Held {
        name: name.into(),
        holder: holder.into(),
        token: u64::try_from(token).unwrap_or(0),
        expires_at,
    }
}

impl Part for PgLease {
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
impl Lease for PgLease {
    async fn acquire(&self, name: &str, holder: &str, ttl: Duration) -> Result<Option<Held>, LeaseError> {
        // Taken if free, expired or already ours. The token grows unless the current holder
        // is extending a lease it still holds.
        let sql = format!(
            "INSERT INTO {t} AS l (name, holder, token, expires_at) \
             VALUES ($1, $2, 1, now() + $3::float8 * interval '1 millisecond') \
             ON CONFLICT (name) DO UPDATE SET \
               token = CASE WHEN l.holder = EXCLUDED.holder AND l.expires_at > now() \
                            THEN l.token ELSE l.token + 1 END, \
               holder = EXCLUDED.holder, \
               expires_at = EXCLUDED.expires_at \
             WHERE l.holder IS NULL OR l.expires_at <= now() OR l.holder = EXCLUDED.holder \
             RETURNING token, expires_at",
            t = self.table()
        );
        let row = self
            .db
            .with_conn(LeaseError::Unavailable, async |client| {
                client
                    .query_opt(&sql, &[&name, &holder, &millis(ttl)])
                    .await
                    .map_err(db)
            })
            .await?;
        Ok(row.map(|r| held(name, holder, r.get(0), r.get(1))))
    }

    async fn renew(&self, h: &Held, ttl: Duration) -> Result<Held, LeaseError> {
        let sql = format!(
            "UPDATE {} SET expires_at = now() + $4::float8 * interval '1 millisecond' \
             WHERE name = $1 AND holder = $2 AND token = $3 AND expires_at > now() \
             RETURNING expires_at",
            self.table()
        );
        let token = i64::try_from(h.token).unwrap_or(i64::MAX);
        let row = self
            .db
            .with_conn(LeaseError::Unavailable, async |client| {
                client
                    .query_opt(&sql, &[&h.name, &h.holder, &token, &millis(ttl)])
                    .await
                    .map_err(db)
            })
            .await?
            .ok_or(LeaseError::Lost)?;
        Ok(held(&h.name, &h.holder, token, row.get(0)))
    }

    async fn release(&self, h: &Held) -> Result<(), LeaseError> {
        let sql = format!(
            "UPDATE {} SET holder = NULL WHERE name = $1 AND holder = $2 AND token = $3",
            self.table()
        );
        let token = i64::try_from(h.token).unwrap_or(i64::MAX);
        self.db
            .with_conn(LeaseError::Unavailable, async |client| {
                client
                    .execute(&sql, &[&h.name, &h.holder, &token])
                    .await
                    .map_err(db)
            })
            .await?;
        Ok(())
    }
}
