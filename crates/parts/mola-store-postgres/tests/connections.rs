//! Connection lifetimes: pool connections are replaced after `max_lifetime`, and the
//! notification connection comes back after the server or the network drops it.

mod common;

use std::{collections::BTreeSet, time::Duration};

use futures::StreamExt;
use mola_parts::resource_store::{ChangeStream, Query, ResKey, ResourceStore};
use mola_store_postgres::Postgres;
use mola_types::Revision;
use serde_json::json;

use common::proxy::Proxy;

/// Long enough that a test passing in time was not saved by polling.
const SLOW_POLL: Duration = Duration::from_secs(30);

fn obj(name: &str) -> serde_json::Value {
    json!({ "kind": "T", "metadata": { "name": name }, "spec": {} })
}

fn all() -> Query {
    Query {
        kind: "T".into(),
        namespace: None,
    }
}

/// Backend process ids of connections with this application name.
async fn backends(application_name: &str) -> BTreeSet<i32> {
    common::admin()
        .await
        .query(
            "SELECT pid FROM pg_stat_activity WHERE application_name = $1",
            &[&application_name],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// A watch whose first read is done and whose notification connection is listening, so it
/// now waits for a wake-up or the poll.
async fn idle_watch(pg: &Postgres) -> ChangeStream {
    let mut w = pg.resource_store().watch(&all(), Revision(0)).await.unwrap();
    let listener = format!("{}-listen", pg.schema());
    let admin = common::admin().await;
    for _ in 0..100 {
        // Idle after a first query: it has run `LISTEN`.
        let listening = admin
            .query_opt(
                "SELECT 1 FROM pg_stat_activity WHERE application_name = $1 AND state = 'idle' AND query <> ''",
                &[&listener],
            )
            .await
            .unwrap()
            .is_some();
        if listening {
            assert!(
                tokio::time::timeout(Duration::from_millis(100), w.next())
                    .await
                    .is_err()
            );
            return w;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{listener} is not listening");
}

async fn next_within(w: &mut ChangeStream, limit: Duration, what: &str) -> Revision {
    tokio::time::timeout(limit, w.next())
        .await
        .unwrap_or_else(|_| panic!("{what}"))
        .unwrap()
        .unwrap()
        .revision
}

#[tokio::test]
async fn pool_connections_are_replaced_after_max_lifetime() {
    let Some(db) = common::pg_with(|cfg| cfg.max_lifetime = Duration::from_millis(200)).await else {
        return;
    };
    db.run(async |pg| {
        let store = pg.resource_store();
        let key = ResKey {
            kind: "T".into(),
            namespace: None,
            name: "x".into(),
        };
        store.get(&key).await.unwrap();
        let before = backends(pg.schema()).await;
        assert!(!before.is_empty());

        tokio::time::sleep(Duration::from_millis(300)).await;
        store.get(&key).await.unwrap();
        // The old connection closes when it is dropped; give the server a moment.
        for _ in 0..50 {
            if backends(pg.schema()).await.is_disjoint(&before) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("connections {before:?} are still open past max_lifetime");
    })
    .await;
}

#[tokio::test]
async fn watchers_recover_when_the_server_ends_the_listener() {
    let Some(db) = common::pg_with(|cfg| cfg.poll_interval = SLOW_POLL).await else {
        return;
    };
    db.run(async |pg| {
        let mut w = idle_watch(&pg).await;
        let listener = format!("{}-listen", pg.schema());
        let killed: Vec<bool> = common::admin()
            .await
            .query(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE application_name = $1",
                &[&listener],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(killed, [true], "one listener connection");

        pg.resource_store().create(obj("a")).await.unwrap();
        let rev = next_within(&mut w, Duration::from_secs(5), "listener did not come back").await;
        assert_eq!(rev, Revision(1));
        assert_eq!(backends(&listener).await.len(), 1, "listening again");
    })
    .await;
}

#[tokio::test]
async fn watchers_recover_when_the_network_silently_drops_the_listener() {
    let Some(mut cfg) = common::config().await else {
        return;
    };
    let proxy = Proxy::start(&mut cfg, false).await;
    cfg.poll_interval = SLOW_POLL;
    cfg.listen_check = Duration::from_millis(300);
    // Pool connections opened before the freeze go silent too; replace them quickly.
    cfg.max_lifetime = Duration::from_millis(100);

    common::connect(cfg)
        .await
        .run(async |pg| {
            let mut w = idle_watch(&pg).await;
            proxy.freeze_current();
            tokio::time::sleep(Duration::from_millis(150)).await;

            tokio::time::timeout(Duration::from_secs(5), pg.resource_store().create(obj("a")))
                .await
                .expect("a write after the freeze opens a new connection")
                .unwrap();
            let rev = next_within(
                &mut w,
                Duration::from_secs(5),
                "the silent listener was not replaced",
            )
            .await;
            assert_eq!(rev, Revision(1));
        })
        .await;
}
