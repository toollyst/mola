//! Postgres implementation of the ResourceStore and Lease parts.
//!
//! ```ignore
//! let pg = Postgres::connect(Config::new("postgres://mola@db/mola")).await?;
//! let store: Arc<dyn ResourceStore> = Arc::new(pg.resource_store());
//! let lease: Arc<dyn Lease> = Arc::new(pg.lease());
//! ```
//!
//! Tables live in one schema (`mola` by default) and are created on connect:
//!
//! | Table | Holds |
//! |---|---|
//! | `revision` | One row: the store-wide revision counter |
//! | `resources` | One row per resource, keyed by kind, namespace (`''` if cluster-wide) and name |
//! | `changes` | The last `history` changes, one row per revision, for `watch` |
//! | `leases` | One row per lease name |
//!
//! Every write locks the counter row and takes the next revision in the same transaction,
//! so revisions follow commit order with no gaps and `watch` cannot skip a change. The write
//! then sends `NOTIFY`; watchers `LISTEN` and read new rows from `changes`, and also poll in
//! case a notification is lost.
//!
//! TLS is not supported yet; connect over a trusted network.

mod lease;
mod listen;
mod store;

use std::{str::FromStr, sync::Arc, time::Duration};

use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use tokio_postgres::NoTls;

pub use lease::PgLease;
pub use store::PgStore;

/// Connection settings.
#[derive(Debug, Clone)]
pub struct Config {
    /// libpq-style URL or key-value string, such as `postgres://user:pass@host/db`.
    pub url: String,
    /// Schema for the tables: lowercase letters, digits and `_`, at most 40 characters.
    pub schema: String,
    /// Changes kept for `watch` replay. Watching from an older revision is `Expired`.
    pub history: usize,
    /// Pool size.
    pub max_connections: usize,
    /// How often a watcher checks for changes when no notification arrives.
    pub poll_interval: Duration,
}

impl Config {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            schema: "mola".into(),
            history: 10_000,
            max_connections: 16,
            poll_interval: Duration::from_secs(1),
        }
    }
}

/// A connected database. Hands out the parts; they share its pool.
#[derive(Clone)]
pub struct Postgres {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) pool: Pool,
    pub(crate) schema: String,
    pub(crate) history: i64,
    pub(crate) poll_interval: Duration,
    pub(crate) listener: listen::Listener,
}

/// Why `connect` failed.
#[derive(Debug)]
pub struct ConnectError(String);

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "postgres: {}", self.0)
    }
}

impl std::error::Error for ConnectError {}

fn valid_schema(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl Postgres {
    /// Connects and creates the schema and tables if they do not exist.
    pub async fn connect(cfg: Config) -> Result<Self, ConnectError> {
        if !valid_schema(&cfg.schema) {
            return Err(ConnectError(format!("invalid schema name {:?}", cfg.schema)));
        }
        let pg = tokio_postgres::Config::from_str(&cfg.url).map_err(|e| ConnectError(e.to_string()))?;
        let mgr = Manager::from_config(
            pg.clone(),
            NoTls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        let pool = Pool::builder(mgr)
            .max_size(cfg.max_connections.max(1))
            .build()
            .map_err(|e| ConnectError(e.to_string()))?;

        let client = pool.get().await.map_err(|e| ConnectError(e.to_string()))?;
        client
            .batch_execute(&migration(&cfg.schema))
            .await
            .map_err(|e| ConnectError(format!("creating tables: {e}")))?;

        let channel = channel(&cfg.schema);
        Ok(Self {
            inner: Arc::new(Inner {
                pool,
                history: i64::try_from(cfg.history.max(1)).unwrap_or(i64::MAX),
                poll_interval: cfg.poll_interval,
                listener: listen::Listener::new(pg, channel),
                schema: cfg.schema,
            }),
        })
    }

    pub fn resource_store(&self) -> PgStore {
        PgStore::new(self.inner.clone())
    }

    pub fn lease(&self) -> PgLease {
        PgLease::new(self.inner.clone())
    }

    /// The schema holding the tables.
    pub fn schema(&self) -> &str {
        &self.inner.schema
    }
}

/// `NOTIFY` channel for one schema's changes.
pub(crate) fn channel(schema: &str) -> String {
    format!("mola_changes_{schema}")
}

/// Idempotent DDL. The advisory lock keeps replicas that start together from racing.
fn migration(s: &str) -> String {
    format!(
        r#"
BEGIN;
SELECT pg_advisory_xact_lock(hashtext('mola-migrate:{s}'));
CREATE SCHEMA IF NOT EXISTS "{s}";
CREATE TABLE IF NOT EXISTS "{s}".revision (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    value bigint NOT NULL
);
INSERT INTO "{s}".revision (id, value) VALUES (true, 0) ON CONFLICT DO NOTHING;
CREATE TABLE IF NOT EXISTS "{s}".resources (
    kind text NOT NULL,
    namespace text NOT NULL,
    name text NOT NULL,
    revision bigint NOT NULL,
    object jsonb NOT NULL,
    PRIMARY KEY (kind, namespace, name)
);
CREATE TABLE IF NOT EXISTS "{s}".changes (
    revision bigint PRIMARY KEY,
    kind text NOT NULL,
    namespace text NOT NULL,
    name text NOT NULL,
    change smallint NOT NULL,
    object jsonb NOT NULL
);
CREATE TABLE IF NOT EXISTS "{s}".leases (
    name text PRIMARY KEY,
    holder text,
    token bigint NOT NULL,
    expires_at timestamptz NOT NULL
);
COMMIT;
"#
    )
}

pub(crate) fn unavailable(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[cfg(test)]
mod tests {
    use super::valid_schema;

    #[test]
    fn schema_names() {
        assert!(valid_schema("mola"));
        assert!(valid_schema("t_1a"));
        for bad in ["", "1a", "Mola", "a-b", "a\"b", &"a".repeat(41)] {
            assert!(!valid_schema(bad), "{bad:?}");
        }
    }
}
