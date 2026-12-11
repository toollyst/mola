//! Test database access. Set `MOLA_TEST_POSTGRES_URL` to run against Postgres; without it the
//! tests are skipped, except in CI, where a missing URL fails them.
//!
//! Each test gets a schema of its own, named `t_<unix seconds, hex>_<pid>_<n>`, and drops it
//! when it ends, also when it fails. Schemas left behind by a test that was killed are dropped
//! by the next run once they are an hour old.

#![allow(dead_code, reason = "each test binary uses only part of this module")]

pub mod proxy;

use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use mola_conformance::Fixture;
use mola_store_postgres::{Config, Postgres};
use tokio_postgres::{Client, NoTls};

/// Test schemas older than this are left over from killed runs.
const STALE_SECS: u64 = 3600;

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn url() -> Option<String> {
    let url = std::env::var("MOLA_TEST_POSTGRES_URL").ok();
    assert!(
        url.is_some() || std::env::var_os("CI").is_none(),
        "CI must set MOLA_TEST_POSTGRES_URL"
    );
    url
}

async fn client(url: &str) -> Client {
    let (client, conn) = tokio_postgres::connect(url, NoTls)
        .await
        .expect("connect to MOLA_TEST_POSTGRES_URL");
    tokio::spawn(conn);
    client
}

/// The test schemas present now.
pub async fn test_schemas() -> Option<Vec<String>> {
    let rows = client(&url()?)
        .await
        .query(
            r"SELECT nspname FROM pg_namespace WHERE nspname ~ '^t_[0-9a-f]+_' ORDER BY 1",
            &[],
        )
        .await
        .unwrap();
    Some(rows.iter().map(|r| r.get(0)).collect())
}

/// The creation time in a test schema's name, if it has one.
fn created_secs(schema: &str) -> Option<u64> {
    let hex = schema.strip_prefix("t_")?.split('_').next()?;
    u64::from_str_radix(hex, 16).ok()
}

/// Drops test schemas that are an hour old, or whose name holds no sensible time.
async fn sweep(c: &Client) {
    let Ok(rows) = c
        .query(
            r"SELECT nspname FROM pg_namespace WHERE nspname ~ '^t_[0-9a-f]+_'",
            &[],
        )
        .await
    else {
        return;
    };
    let now = now_secs();
    for row in rows {
        let schema: String = row.get(0);
        let fresh =
            created_secs(&schema).is_some_and(|t| t <= now + 60 && now.saturating_sub(t) < STALE_SECS);
        if !fresh {
            // Another test process may be dropping it too; losing that race is fine.
            let _ = c
                .batch_execute(&format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))
                .await;
        }
    }
}

/// A connected database in a new schema, dropped when the test ends.
pub async fn pg(history: Option<usize>) -> Option<Fixture<Postgres>> {
    pg_with(|cfg| {
        if let Some(h) = history {
            cfg.history = h;
        }
    })
    .await
}

/// [`pg`] with settings changed by `f`. Polling is every 200ms unless `f` changes it.
pub async fn pg_with(f: impl FnOnce(&mut Config)) -> Option<Fixture<Postgres>> {
    let mut cfg = config().await?;
    let schema = cfg.schema.clone();
    f(&mut cfg);
    // The cleanup drops the schema the test used.
    cfg.schema = schema;
    Some(connect(cfg).await)
}

/// Settings for a new schema. The URL sets `application_name` to the schema name, so the
/// test's connections can be found in `pg_stat_activity` (the listener's as `<schema>-listen`).
pub async fn config() -> Option<Config> {
    let url = url()?;

    static SWEPT: AtomicBool = AtomicBool::new(false);
    if !SWEPT.swap(true, Ordering::Relaxed) {
        sweep(&client(&url).await).await;
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let schema = format!(
        "t_{:x}_{:x}_{}",
        now_secs(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let sep = if url.contains('?') { '&' } else { '?' };
    let mut cfg = Config::new(format!("{url}{sep}application_name={schema}"));
    cfg.schema = schema;
    cfg.poll_interval = std::time::Duration::from_millis(200);
    Some(cfg)
}

/// Connects with `cfg`, which must work, and drops its schema when the test ends.
pub async fn connect(cfg: Config) -> Fixture<Postgres> {
    let schema = cfg.schema.clone();
    let pg = Postgres::connect(cfg)
        .await
        .expect("connect to MOLA_TEST_POSTGRES_URL");
    Fixture::new(pg).cleanup(drop_schema(schema))
}

/// Connects with `cfg`, which must fail, and returns the error. If it connects anyway, its
/// schema is dropped before the test fails.
pub async fn connect_fails(cfg: Config, why: &str) -> String {
    match Postgres::connect(cfg).await {
        Err(e) => e.to_string(),
        Ok(pg) => {
            drop_schema(pg.schema().to_owned()).await;
            panic!("connected, but {why}");
        }
    }
}

async fn drop_schema(schema: String) {
    admin()
        .await
        .batch_execute(&format!(r#"DROP SCHEMA IF EXISTS "{schema}" CASCADE"#))
        .await
        .expect("drop test schema");
}

/// A plain connection as the URL's user, for looking at the server's side.
pub async fn admin() -> Client {
    client(&url().expect("MOLA_TEST_POSTGRES_URL")).await
}

/// The folder from `dev/test-postgres.sh certs`, for the TLS tests. Required in CI.
pub fn certs() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("MOLA_TEST_POSTGRES_CERTS");
    assert!(
        dir.is_some() || std::env::var_os("CI").is_none(),
        "CI must set MOLA_TEST_POSTGRES_CERTS"
    );
    dir.map(Into::into)
}
