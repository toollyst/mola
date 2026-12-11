//! Postgres-specific checks: concurrent writers never leave a gap a watcher could miss.

mod common;

use std::{collections::BTreeSet, time::Duration};

use futures::{StreamExt, future::join_all};
use mola_parts::resource_store::{ChangeKind, Query, ResourceStore};
use mola_types::Revision;
use serde_json::json;

const WRITERS: usize = 40;

fn obj(name: String) -> serde_json::Value {
    json!({ "kind": "T", "metadata": { "name": name, "namespace": "ns" }, "spec": {} })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_reach_watcher_in_order_without_gaps() {
    let Some(pg) = common::pg(None).await else { return };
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
    let Some(pg) = common::pg(None).await else { return };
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
