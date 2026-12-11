//! Behavior of MemStore beyond the shared suite.

use futures::StreamExt;
use mola_fakes::MemStore;
use mola_parts::resource_store::{Query, ResourceStore, StoreError};
use mola_types::Revision;
use serde_json::json;

fn obj(name: &str, n: u32) -> serde_json::Value {
    json!({ "kind": "T", "metadata": { "name": name, "namespace": "ns" }, "spec": { "n": n } })
}

#[tokio::test]
async fn slow_watcher_ends_with_expired() {
    let s = MemStore::with_history(4);
    let q = Query {
        kind: "T".into(),
        namespace: None,
    };
    let mut w = s.watch(&q, Revision(0)).await.unwrap();
    s.create(obj("a", 0)).await.unwrap();
    for n in 1..20 {
        s.update(obj("a", n), None).await.unwrap();
    }
    // The watcher read nothing while 20 changes went by; the buffer holds 4.
    let mut last = None;
    while let Some(item) = w.next().await {
        last = Some(item);
    }
    assert!(
        matches!(last, Some(Err(StoreError::Expired { .. }))),
        "got {last:?}"
    );
}

#[tokio::test]
async fn clones_share_data() {
    let a = MemStore::new();
    let b = a.clone();
    a.create(obj("x", 0)).await.unwrap();
    assert!(
        b.get(&mola_parts::resource_store::ResKey::of(&obj("x", 0)).unwrap())
            .await
            .unwrap()
            .is_some()
    );
}
