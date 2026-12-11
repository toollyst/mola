//! Test database access. Set `MOLA_TEST_POSTGRES_URL` to run against Postgres; without it the
//! tests are skipped, except in CI, where a missing URL fails them.

use std::sync::atomic::{AtomicU64, Ordering};

use mola_store_postgres::{Config, Postgres};

/// A fresh schema per call, so tests never see each other's rows or history.
pub async fn pg(history: Option<usize>) -> Option<Postgres> {
    let Ok(url) = std::env::var("MOLA_TEST_POSTGRES_URL") else {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must set MOLA_TEST_POSTGRES_URL"
        );
        return None;
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut cfg = Config::new(url);
    cfg.schema = format!(
        "t_{:x}_{}",
        nanos & 0xffff_ffff_ffff,
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    cfg.poll_interval = std::time::Duration::from_millis(200);
    if let Some(h) = history {
        cfg.history = h;
    }
    Some(
        Postgres::connect(cfg)
            .await
            .expect("connect to MOLA_TEST_POSTGRES_URL"),
    )
}
