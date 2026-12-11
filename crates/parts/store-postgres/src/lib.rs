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
//! ## TLS
//!
//! Set [`Config::tls`] to connect with TLS; leave it `None` to connect without. With TLS the
//! server certificate must chain to a trusted CA and name the host in the URL. The files are
//! read again when they change, without a restart: new connections use the new files, and
//! [`Config::max_lifetime`] bounds how long older connections keep the old ones.
//!
//! ## Network failures
//!
//! Every operation, waiting for a pooled connection included, is limited to
//! [`Config::op_timeout`]; past it the caller gets `Unavailable`, and the connection it was
//! using is closed rather than reused, since a path that went silent stays silent. TCP
//! keepalive and, on Linux, `tcp_user_timeout` find dead connections that sit idle in the
//! pool. Values given in the URL (`connect_timeout`, `keepalives*`, `tcp_user_timeout`) win.
//!
//! `sslmode` in the URL may be left out. If it is there, `require` needs `tls` set and
//! `disable` needs it unset; other `ssl*` options from libpq are not read.

mod lease;
mod listen;
mod store;
mod tls;

use std::{str::FromStr, sync::Arc, time::Duration};

use deadpool_postgres::{Hook, HookError, Manager, ManagerConfig, Object, Pool, RecyclingMethod};
use tokio_postgres::config::SslMode;

pub use lease::PgLease;
pub use store::PgStore;
pub use tls::Tls;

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
    /// TLS settings; `None` connects without TLS.
    pub tls: Option<Tls>,
    /// Connections older than this are closed instead of reused, so new certificates and
    /// server changes reach every connection within this time.
    pub max_lifetime: Duration,
    /// How often the connection that receives change notifications is checked. One that
    /// does not answer within this time is replaced, so a connection a network device
    /// dropped without notice does not leave watchers waiting for the poll.
    pub listen_check: Duration,
    /// Limit for one operation, waiting for a pooled connection included. Past it the
    /// operation fails with `Unavailable` and its connection is closed.
    pub op_timeout: Duration,
}

impl Config {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            schema: "mola".into(),
            history: 10_000,
            max_connections: 16,
            poll_interval: Duration::from_secs(1),
            tls: None,
            max_lifetime: Duration::from_secs(30 * 60),
            listen_check: Duration::from_secs(5),
            op_timeout: Duration::from_secs(10),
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
    pub(crate) op_timeout: Duration,
}

impl Inner {
    /// Runs `f` with a pooled connection, within `op_timeout`. A connection whose operation
    /// did not finish is closed instead of going back to the pool.
    pub(crate) async fn with_conn<T, E>(
        &self,
        unavailable: impl FnOnce(String) -> E,
        f: impl AsyncFnOnce(&mut Object) -> Result<T, E>,
    ) -> Result<T, E> {
        let op = async {
            let obj = match self.pool.get().await {
                Ok(obj) => obj,
                Err(e) => return Err(Err(crate::unavailable(e))),
            };
            let mut conn = Unfinished(Some(obj));
            let result = f(conn.0.as_mut().expect("set above")).await;
            // Finished, successfully or not: the connection is in a known state.
            drop(conn.0.take());
            result.map_err(Ok)
        };
        match tokio::time::timeout(self.op_timeout, op).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(Ok(e))) => Err(e),
            Ok(Err(Err(message))) => Err(unavailable(message)),
            Err(_) => Err(unavailable(format!(
                "no answer from the database within {:?}",
                self.op_timeout
            ))),
        }
    }
}

/// A pooled connection whose operation has not finished. Dropped like this, it is closed.
struct Unfinished(Option<Object>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(obj) = self.0.take() {
            drop(Object::take(obj));
        }
    }
}

/// The driver settings: the URL, with sslmode decided by `tls`, an application name, and the
/// TCP settings from [`tune`].
fn pg_config(cfg: &Config) -> Result<tokio_postgres::Config, ConnectError> {
    let mut pg = tokio_postgres::Config::from_str(&cfg.url)
        .map_err(|e| ConnectError::config(format!("url: {}", unavailable(e))))?;
    // tokio-postgres reads a missing sslmode as `prefer`, which falls back to plain text.
    // Only `tls` decides; an explicit sslmode in the URL must agree with it.
    match (pg.get_ssl_mode(), cfg.tls.is_some()) {
        (SslMode::Require, false) => {
            return Err(ConnectError::config(
                "the URL has sslmode=require but Config::tls is not set",
            ));
        }
        (SslMode::Disable, true) => {
            return Err(ConnectError::config(
                "the URL has sslmode=disable but Config::tls is set",
            ));
        }
        _ => {}
    }
    pg.ssl_mode(if cfg.tls.is_some() {
        SslMode::Require
    } else {
        SslMode::Disable
    });
    if pg.get_application_name().is_none() {
        pg.application_name("mola");
    }
    tune(&mut pg);
    Ok(pg)
}

/// TCP settings for finding dead connections, unless the URL sets them.
fn tune(pg: &mut tokio_postgres::Config) {
    if pg.get_connect_timeout().is_none() {
        pg.connect_timeout(Duration::from_secs(10));
    }
    // tokio-postgres starts probing after 2 hours of quiet by default.
    if pg.get_keepalives_idle() == Duration::from_secs(2 * 60 * 60) {
        pg.keepalives_idle(Duration::from_secs(30));
    }
    if pg.get_keepalives_interval().is_none() {
        pg.keepalives_interval(Duration::from_secs(10));
    }
    if pg.get_keepalives_retries().is_none() {
        pg.keepalives_retries(3);
    }
    // Linux only: drop a connection whose sent data goes unacknowledged this long.
    if pg.get_tcp_user_timeout().is_none() {
        pg.tcp_user_timeout(Duration::from_secs(30));
    }
}

/// Why `connect` failed.
#[derive(Debug)]
pub struct ConnectError {
    message: String,
    retryable: bool,
}

impl ConnectError {
    /// A setting that will not work until it is changed.
    fn config(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    /// The database could not be reached or used; it may work later.
    fn unreachable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }

    /// Whether trying again later may succeed: true for connection and database errors,
    /// false for settings that are wrong in themselves.
    pub fn is_retryable(&self) -> bool {
        self.retryable
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "postgres: {}", self.message)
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
            return Err(ConnectError::config(format!(
                "invalid schema name {:?}",
                cfg.schema
            )));
        }
        let pg = pg_config(&cfg)?;
        let connector =
            tls::Connector::new(cfg.tls.clone()).map_err(|e| ConnectError::config(format!("tls: {e}")))?;

        let mgr = Manager::from_config(
            pg.clone(),
            connector.clone(),
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        let max_lifetime = cfg.max_lifetime;
        let pool = Pool::builder(mgr)
            .max_size(cfg.max_connections.max(1))
            .pre_recycle(Hook::sync_fn(move |_, metrics| {
                if metrics.age() >= max_lifetime {
                    Err(HookError::message("connection reached max_lifetime"))
                } else {
                    Ok(())
                }
            }))
            .build()
            .map_err(|e| ConnectError::config(e.to_string()))?;

        let client = pool
            .get()
            .await
            .map_err(|e| ConnectError::unreachable(unavailable(e)))?;
        client
            .batch_execute(&migration(&cfg.schema))
            .await
            .map_err(|e| ConnectError::unreachable(format!("creating tables: {}", unavailable(e))))?;

        let channel = channel(&cfg.schema);
        Ok(Self {
            inner: Arc::new(Inner {
                pool,
                history: i64::try_from(cfg.history.max(1)).unwrap_or(i64::MAX),
                poll_interval: cfg.poll_interval,
                listener: listen::Listener::new(pg, connector, channel, cfg.listen_check),
                schema: cfg.schema,
                op_timeout: cfg.op_timeout,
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

/// The error and its causes, such as `error performing TLS handshake: invalid peer
/// certificate: UnknownIssuer`.
pub(crate) fn unavailable(e: impl std::error::Error) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.ends_with(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{Config, Postgres, Tls, valid_schema};

    /// Nothing listens here; these settings must fail before connecting.
    const NOWHERE: &str = "postgres://u:p@127.0.0.1:1/db";

    async fn connect_err(url: &str, tls: Option<Tls>) -> String {
        let mut cfg = Config::new(url);
        cfg.tls = tls;
        Postgres::connect(cfg).await.err().expect("must fail").to_string()
    }

    #[test]
    fn connections_use_the_tcp_settings() {
        let pg = super::pg_config(&Config::new(NOWHERE)).unwrap();
        assert_eq!(pg.get_keepalives_idle(), std::time::Duration::from_secs(30));
        assert_eq!(
            pg.get_tcp_user_timeout(),
            Some(&std::time::Duration::from_secs(30))
        );
        assert_eq!(pg.get_application_name(), Some("mola"));
    }

    #[test]
    fn tcp_settings_find_dead_connections_unless_the_url_says_otherwise() {
        use std::time::Duration;
        let secs = Duration::from_secs;
        let mut pg: tokio_postgres::Config = "postgres://u@h/db".parse().unwrap();
        super::tune(&mut pg);
        assert_eq!(pg.get_connect_timeout(), Some(&secs(10)));
        assert!(pg.get_keepalives());
        assert_eq!(pg.get_keepalives_idle(), secs(30));
        assert_eq!(pg.get_keepalives_interval(), Some(secs(10)));
        assert_eq!(pg.get_keepalives_retries(), Some(3));
        assert_eq!(pg.get_tcp_user_timeout(), Some(&secs(30)));

        let mut pg: tokio_postgres::Config = "postgres://u@h/db?connect_timeout=3&keepalives_idle=7\
             &keepalives_interval=2&keepalives_retries=9&tcp_user_timeout=4000"
            .parse()
            .unwrap();
        super::tune(&mut pg);
        assert_eq!(pg.get_connect_timeout(), Some(&secs(3)));
        assert_eq!(pg.get_keepalives_idle(), secs(7));
        assert_eq!(pg.get_keepalives_interval(), Some(secs(2)));
        assert_eq!(pg.get_keepalives_retries(), Some(9));
        assert_eq!(pg.get_tcp_user_timeout(), Some(&secs(4)));
    }

    #[tokio::test]
    async fn only_connection_errors_are_retryable() {
        let retryable = |cfg: Config| async move {
            Postgres::connect(cfg)
                .await
                .err()
                .expect("must fail")
                .is_retryable()
        };
        // Wrong settings: retrying cannot help.
        let mut bad_schema = Config::new(NOWHERE);
        bad_schema.schema = "Bad-Name".into();
        assert!(!retryable(bad_schema).await);
        assert!(!retryable(Config::new("not a url ://")).await);
        let err = connect_err(&format!("{NOWHERE}?sslmode=bogus"), None).await;
        assert!(
            err.contains("url: invalid connection string") && err.contains("sslmode"),
            "{err}"
        );
        assert!(!retryable(Config::new(format!("{NOWHERE}?sslmode=require"))).await);
        let mut bad_tls = Config::new(NOWHERE);
        bad_tls.tls = Some(Tls {
            ca_file: Some(PathBuf::from("/nonexistent/ca.crt")),
            ..Tls::default()
        });
        assert!(!retryable(bad_tls).await);
        // Nothing listening: the database may come up later.
        assert!(retryable(Config::new(NOWHERE)).await);
    }

    #[tokio::test]
    async fn sslmode_in_the_url_must_agree_with_tls() {
        let err = connect_err(&format!("{NOWHERE}?sslmode=require"), None).await;
        assert!(err.contains("sslmode=require"), "{err}");
        let err = connect_err(&format!("{NOWHERE}?sslmode=disable"), Some(Tls::default())).await;
        assert!(err.contains("sslmode=disable"), "{err}");
    }

    #[tokio::test]
    async fn bad_tls_files_fail_at_startup() {
        let missing = PathBuf::from("/nonexistent/ca.crt");
        let not_pem = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        for (tls, expect) in [
            (
                Tls {
                    ca_file: Some(missing.clone()),
                    ..Tls::default()
                },
                "/nonexistent/ca.crt",
            ),
            (
                Tls {
                    ca_file: Some(not_pem.clone()),
                    ..Tls::default()
                },
                "no certificates",
            ),
            (
                Tls {
                    cert_file: Some(missing.clone()),
                    ..Tls::default()
                },
                "together",
            ),
        ] {
            let err = connect_err(NOWHERE, Some(tls)).await;
            assert!(err.starts_with("postgres: tls:") && err.contains(expect), "{err}");
        }
    }

    #[test]
    fn without_a_ca_file_the_system_certificates_are_used() {
        assert!(super::tls::Connector::new(Some(Tls::default())).is_ok());
    }

    #[test]
    fn schema_names() {
        assert!(valid_schema("mola"));
        assert!(valid_schema("t_1a"));
        for bad in ["", "1a", "Mola", "a-b", "a\"b", &"a".repeat(41)] {
            assert!(!valid_schema(bad), "{bad:?}");
        }
    }
}
