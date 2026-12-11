//! Postgres-specific checks: ordering under concurrent writers, list snapshots, and that
//! watchers are woken by `NOTIFY` rather than by polling.

mod common;

use std::{collections::BTreeSet, time::Duration};

use futures::{StreamExt, future::join_all};
use mola_parts::resource_store::{ChangeKind, Query, ResourceStore};
use mola_store_postgres::Postgres;
use mola_types::Revision;
use serde_json::json;

const WRITERS: usize = 40;

fn obj(name: String) -> serde_json::Value {
    json!({ "kind": "T", "metadata": { "name": name, "namespace": "ns" }, "spec": {} })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_reach_watcher_in_order_without_gaps() {
    let Some(db) = common::pg(None).await else { return };
    db.run(concurrent_writes).await;
}

async fn concurrent_writes(pg: Postgres) {
    let store = pg.resource_store();
    let q = Query {
        kind: "T".into(),
        namespace: None,
    };
    let mut w = store.watch(&q, Revision(0)).await.unwrap();

    let writes = (0..WRITERS).map(|i| {
        let s = store.clone();
        tokio::spawn(async move { s.create(obj(format!("o{i}"))).await.unwrap() })
    });
    let created: BTreeSet<u64> = join_all(writes)
        .await
        .into_iter()
        .map(|r| {
            r.unwrap()["metadata"]["revision"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        })
        .collect();
    assert_eq!(
        created,
        (1..=WRITERS as u64).collect(),
        "revisions are 1..=n with no gaps"
    );

    let mut seen = Vec::new();
    while seen.len() < WRITERS {
        let ch = tokio::time::timeout(Duration::from_secs(5), w.next())
            .await
            .expect("watch stalled")
            .unwrap()
            .unwrap();
        assert_eq!(ch.kind, ChangeKind::Added);
        seen.push(ch.revision.0);
    }
    assert_eq!(
        seen,
        (1..=WRITERS as u64).collect::<Vec<_>>(),
        "every change, in revision order"
    );
}

#[tokio::test]
async fn list_revision_matches_items() {
    let Some(db) = common::pg(None).await else { return };
    db.run(list_revision).await;
}

async fn list_revision(pg: Postgres) {
    let store = pg.resource_store();
    for i in 0..3 {
        store.create(obj(format!("o{i}"))).await.unwrap();
    }
    let listed = store
        .list(&Query {
            kind: "T".into(),
            namespace: None,
        })
        .await
        .unwrap();
    assert_eq!(listed.items.len(), 3);
    assert_eq!(listed.revision, Revision(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_is_one_snapshot_under_concurrent_writes() {
    let Some(db) = common::pg(None).await else { return };
    db.run(list_snapshot).await;
}

/// Only creates happen, one revision each, so a consistent list has exactly `revision` items.
async fn list_snapshot(pg: Postgres) {
    let store = pg.resource_store();
    let writers: Vec<_> = (0..4)
        .map(|w| {
            let s = store.clone();
            tokio::spawn(async move {
                for i in 0..100 {
                    s.create(obj(format!("w{w}-{i}"))).await.unwrap();
                }
            })
        })
        .collect();
    let q = Query {
        kind: "T".into(),
        namespace: None,
    };
    let mut lists = 0;
    while !writers.iter().all(|w| w.is_finished()) {
        let listed = store.list(&q).await.unwrap();
        assert_eq!(
            listed.items.len() as u64,
            listed.revision.0,
            "items and revision come from one snapshot"
        );
        lists += 1;
    }
    for w in writers {
        w.await.unwrap();
    }
    assert!(lists > 10, "listed only {lists} times while writes ran");
}

#[tokio::test]
async fn notify_wakes_watchers_before_the_poll() {
    let Some(db) = common::pg_with(|cfg| cfg.poll_interval = Duration::from_secs(30)).await else {
        return;
    };
    db.run(notify_wakes).await;
}

async fn notify_wakes(pg: Postgres) {
    let store = pg.resource_store();
    let q = Query {
        kind: "T".into(),
        namespace: None,
    };
    let mut w = store.watch(&q, Revision(0)).await.unwrap();
    // Let the watcher finish its first read and wait.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), w.next())
            .await
            .is_err()
    );
    store.create(obj("a".into())).await.unwrap();
    let ch = tokio::time::timeout(Duration::from_secs(5), w.next())
        .await
        .expect("woken by NOTIFY, not by the 30s poll")
        .unwrap()
        .unwrap();
    assert_eq!(ch.revision, Revision(1));
}
