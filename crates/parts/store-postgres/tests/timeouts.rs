//! A database that stops answering: operations fail within `op_timeout`, and the connection
//! that went silent is closed, not handed to the next caller.

mod common;

use std::time::{Duration, Instant};

use futures::StreamExt;
use mola_parts::{
    lease::{Lease, LeaseError},
    resource_store::{Query, ResKey, ResourceStore, StoreError},
};
use mola_store_postgres::Config;
use mola_types::Revision;
use serde_json::json;

use common::proxy::Proxy;

const OP_TIMEOUT: Duration = Duration::from_millis(500);
/// An operation that fails must fail within this: the timeout plus a margin.
const WITHIN: Duration = Duration::from_secs(3);

fn obj(name: &str) -> serde_json::Value {
    json!({ "kind": "T", "metadata": { "name": name }, "spec": {} })
}

fn key(name: &str) -> ResKey {
    ResKey {
        kind: "T".into(),
        namespace: None,
        name: name.into(),
    }
}

/// One pooled connection, so a silent one would be the one the next operation gets.
async fn setup() -> Option<(Config, Proxy)> {
    let mut cfg = common::config().await?;
    let proxy = Proxy::start(&mut cfg, false).await;
    cfg.max_connections = 1;
    cfg.op_timeout = OP_TIMEOUT;
    Some((cfg, proxy))
}

fn assert_timed_out(e: &str, started: Instant) {
    assert!(e.contains("no answer from the database within 500ms"), "{e}");
    let took = started.elapsed();
    assert!(took >= OP_TIMEOUT && took < WITHIN, "failed after {took:?}");
}

#[tokio::test]
async fn silent_connection_times_out_and_is_replaced() {
    let Some((cfg, proxy)) = setup().await else {
        return;
    };
    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            store.create(obj("a")).await.unwrap();
            proxy.freeze_all();

            let started = Instant::now();
            match store.get(&key("a")).await {
                Err(StoreError::Unavailable(e)) => assert_timed_out(&e, started),
                other => panic!("expected Unavailable, got {other:?}"),
            }
            // The silent connection is gone; the next operation gets a new one.
            let started = Instant::now();
            let got = store.get(&key("a")).await.expect("works on a new connection");
            assert!(got.is_some());
            assert!(started.elapsed() < OP_TIMEOUT);
            store.create(obj("b")).await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn writes_time_out_too() {
    let Some((cfg, proxy)) = setup().await else {
        return;
    };
    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            let a = store.create(obj("a")).await.unwrap();
            proxy.freeze_all();
            let started = Instant::now();
            match store.update(a.clone(), None).await {
                Err(StoreError::Unavailable(e)) => assert_timed_out(&e, started),
                other => panic!("expected Unavailable, got {other:?}"),
            }
            // The interrupted transaction did not commit.
            let now = store.get(&key("a")).await.unwrap().unwrap();
            assert_eq!(now["metadata"]["revision"], a["metadata"]["revision"]);
        })
        .await;
}

#[tokio::test]
async fn lease_operations_time_out_too() {
    let Some((cfg, proxy)) = setup().await else {
        return;
    };
    common::connect(cfg)
        .await
        .run(async |pg| {
            let lease = pg.lease();
            let name = format!("timeouts-{}", std::process::id());
            let held = lease
                .acquire(&name, "a", Duration::from_secs(30))
                .await
                .unwrap()
                .unwrap();
            proxy.freeze_all();
            let started = Instant::now();
            match lease.renew(&held, Duration::from_secs(30)).await {
                Err(LeaseError::Unavailable(e)) => assert_timed_out(&e, started),
                other => panic!("expected Unavailable, got {other:?}"),
            }
            lease
                .renew(&held, Duration::from_secs(30))
                .await
                .expect("works on a new connection");
        })
        .await;
}

#[tokio::test]
async fn watch_ends_with_an_error_when_its_reads_go_silent() {
    let Some((mut cfg, proxy)) = setup().await else {
        return;
    };
    cfg.poll_interval = Duration::from_millis(200);
    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            let q = Query {
                kind: "T".into(),
                namespace: None,
            };
            let mut changes = store.watch(&q, Revision(0)).await.unwrap();
            proxy.freeze_all();
            let started = Instant::now();
            let item = tokio::time::timeout(WITHIN, changes.next())
                .await
                .expect("the watch hung");
            match item {
                Some(Err(StoreError::Unavailable(e))) => {
                    assert!(e.contains("no answer from the database"), "{e}");
                    assert!(started.elapsed() < WITHIN);
                }
                other => panic!("expected Unavailable, got {other:?}"),
            }
            assert!(changes.next().await.is_none(), "the stream ends after the error");
        })
        .await;
}

/// Backend process ids of the pool's connections.
async fn pool_backends(schema: &str) -> Vec<i32> {
    common::admin()
        .await
        .query(
            "SELECT pid FROM pg_stat_activity WHERE application_name = $1 ORDER BY pid",
            &[&schema],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn finished_operations_keep_their_connection() {
    let Some((cfg, _proxy)) = setup().await else {
        return;
    };
    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            store.create(obj("a")).await.unwrap();
            let before = pool_backends(pg.schema()).await;
            assert_eq!(before.len(), 1, "{before:?}");
            for _ in 0..5 {
                store.get(&key("a")).await.unwrap();
            }
            // A failed operation that finished keeps its connection too.
            assert!(matches!(
                store.create(obj("a")).await,
                Err(StoreError::AlreadyExists(_))
            ));
            assert_eq!(
                pool_backends(pg.schema()).await,
                before,
                "connections were replaced"
            );
        })
        .await;
}
