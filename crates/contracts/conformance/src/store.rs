//! ResourceStore conformance cases. Run them all with [`crate::resource_store_tests!`].
//!
//! Each case uses its own kind and namespace, so the cases can share one store (for example
//! one database) and run in parallel.

use std::{sync::Arc, time::Duration};

use futures::{StreamExt, future::join_all};
use mola_parts::resource_store::{ChangeKind, ChangeStream, Query, ResKey, ResourceStore, StoreError};
use mola_types::Revision;
use serde_json::{Value, json};

use crate::unique;

type Store = Arc<dyn ResourceStore>;

const WAIT: Duration = Duration::from_secs(5);

struct Case {
    kind: String,
    ns: String,
}

impl Case {
    fn new(name: &str) -> Self {
        let id = unique();
        Case {
            kind: format!("Conf{id}"),
            ns: format!("{name}-{id}"),
        }
    }

    fn obj(&self, name: &str, spec: Value) -> Value {
        json!({
            "apiVersion": "core/v1",
            "kind": self.kind,
            "metadata": { "name": name, "namespace": self.ns },
            "spec": spec,
        })
    }

    fn key(&self, name: &str) -> ResKey {
        ResKey {
            kind: self.kind.clone(),
            namespace: Some(self.ns.clone()),
            name: name.into(),
        }
    }

    fn query(&self) -> Query {
        Query {
            kind: self.kind.clone(),
            namespace: Some(self.ns.clone()),
        }
    }
}

fn rev(obj: &Value) -> Revision {
    let s = obj
        .pointer("/metadata/revision")
        .and_then(Value::as_str)
        .expect("metadata.revision string");
    Revision(s.parse().expect("revision digits"))
}

fn generation(obj: &Value) -> u64 {
    obj.pointer("/metadata/generation")
        .and_then(Value::as_u64)
        .expect("metadata.generation")
}

fn name(obj: &Value) -> &str {
    obj.pointer("/metadata/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

async fn next(stream: &mut ChangeStream) -> mola_parts::resource_store::Change {
    tokio::time::timeout(WAIT, stream.next())
        .await
        .expect("watch delivered nothing in time")
        .expect("watch ended")
        .expect("watch error")
}

async fn nothing_more(stream: &mut ChangeStream) {
    let extra = tokio::time::timeout(Duration::from_millis(200), stream.next()).await;
    assert!(extra.is_err(), "unexpected extra change: {extra:?}");
}

pub async fn create_fills_metadata(s: Store) {
    let c = Case::new("create");
    let mut sent = c.obj("a", json!({ "x": 1 }));
    sent["metadata"]["uid"] = json!("client-chosen");
    sent["metadata"]["generation"] = json!(42);
    let got = s.create(sent).await.unwrap();
    let meta = &got["metadata"];
    assert_ne!(meta["uid"], json!("client-chosen"), "store must assign uid");
    assert!(meta["uid"].as_str().is_some_and(|u| !u.is_empty()));
    assert!(meta["createdAt"].as_str().is_some(), "store must set createdAt");
    assert_eq!(generation(&got), 1);
    assert!(rev(&got) > Revision(0));
    assert_eq!(got["spec"], json!({ "x": 1 }));
    assert_eq!(s.get(&c.key("a")).await.unwrap(), Some(got));
}

pub async fn create_existing_is_rejected(s: Store) {
    let c = Case::new("dup");
    s.create(c.obj("a", json!({}))).await.unwrap();
    let err = s.create(c.obj("a", json!({}))).await.unwrap_err();
    assert_eq!(err, StoreError::AlreadyExists(c.key("a")));
}

pub async fn get_missing_is_none(s: Store) {
    let c = Case::new("missing");
    assert_eq!(s.get(&c.key("nope")).await.unwrap(), None);
}

pub async fn invalid_object_is_rejected(s: Store) {
    let c = Case::new("invalid");
    let mut no_name = c.obj("a", json!({}));
    no_name["metadata"].as_object_mut().unwrap().remove("name");
    assert!(matches!(s.create(no_name).await, Err(StoreError::Invalid(_))));
    let mut no_kind = c.obj("a", json!({}));
    no_kind.as_object_mut().unwrap().remove("kind");
    assert!(matches!(s.create(no_kind).await, Err(StoreError::Invalid(_))));
}

pub async fn update_checks_revision(s: Store) {
    let c = Case::new("update");
    let created = s.create(c.obj("a", json!({ "x": 1 }))).await.unwrap();
    let r1 = rev(&created);

    let updated = s.update(c.obj("a", json!({ "x": 2 })), Some(r1)).await.unwrap();
    let r2 = rev(&updated);
    assert!(r2 > r1);
    assert_eq!(
        updated["metadata"]["uid"], created["metadata"]["uid"],
        "uid is kept"
    );
    assert_eq!(
        updated["metadata"]["createdAt"], created["metadata"]["createdAt"],
        "createdAt is kept"
    );

    let err = s
        .update(c.obj("a", json!({ "x": 3 })), Some(r1))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        StoreError::Conflict {
            key: c.key("a"),
            current: r2
        }
    );

    // Without `expect` the write always applies.
    let r3 = rev(&s.update(c.obj("a", json!({ "x": 4 })), None).await.unwrap());
    assert!(r3 > r2);

    let err = s.update(c.obj("nope", json!({})), None).await.unwrap_err();
    assert_eq!(err, StoreError::NotFound(c.key("nope")));
}

pub async fn concurrent_updates_one_wins(s: Store) {
    let c = Case::new("race");
    let r = rev(&s.create(c.obj("a", json!({ "n": 0 }))).await.unwrap());
    let writes = (1..=10).map(|n| s.update(c.obj("a", json!({ "n": n })), Some(r)));
    let results = join_all(writes).await;
    let won = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(
        won, 1,
        "exactly one writer with the same expected revision wins: {results:?}"
    );
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Ok(_) | Err(StoreError::Conflict { .. })))
    );
}

pub async fn generation_follows_spec(s: Store) {
    let c = Case::new("gen");
    let o = s.create(c.obj("a", json!({ "x": 1 }))).await.unwrap();

    let mut status_only = o.clone();
    status_only["status"] = json!({ "ready": true });
    let o = s.update(status_only, None).await.unwrap();
    assert_eq!(generation(&o), 1, "a status change keeps generation");

    let mut spec_change = o.clone();
    spec_change["spec"] = json!({ "x": 2 });
    let o = s.update(spec_change, None).await.unwrap();
    assert_eq!(generation(&o), 2, "a spec change bumps generation");
    assert_eq!(
        o["status"],
        json!({ "ready": true }),
        "update stores status as given"
    );
}

pub async fn delete_checks_revision(s: Store) {
    let c = Case::new("delete");
    let o = s.create(c.obj("a", json!({}))).await.unwrap();
    let r = rev(&o);
    let o = s.update(o, None).await.unwrap();

    let err = s.delete(&c.key("a"), Some(r)).await.unwrap_err();
    assert_eq!(
        err,
        StoreError::Conflict {
            key: c.key("a"),
            current: rev(&o)
        }
    );

    let gone = s.delete(&c.key("a"), Some(rev(&o))).await.unwrap();
    assert_eq!(gone, o, "delete returns the last state");
    assert_eq!(s.get(&c.key("a")).await.unwrap(), None);
    assert_eq!(
        s.delete(&c.key("a"), None).await.unwrap_err(),
        StoreError::NotFound(c.key("a"))
    );
    // The name is free again.
    s.create(c.obj("a", json!({}))).await.unwrap();
}

pub async fn list_filters_by_kind_and_namespace(s: Store) {
    let c = Case::new("list");
    let other_ns = Case {
        kind: c.kind.clone(),
        ns: format!("{}-b", c.ns),
    };
    let other_kind = Case {
        kind: format!("{}B", c.kind),
        ns: c.ns.clone(),
    };
    s.create(c.obj("b", json!({}))).await.unwrap();
    s.create(c.obj("a", json!({}))).await.unwrap();
    s.create(other_ns.obj("a", json!({}))).await.unwrap();
    let last = s.create(other_kind.obj("a", json!({}))).await.unwrap();
    let mut cluster = c.obj("a", json!({}));
    cluster["metadata"].as_object_mut().unwrap().remove("namespace");
    s.create(cluster).await.unwrap();

    let listed = s.list(&c.query()).await.unwrap();
    let names: Vec<_> = listed.items.iter().map(name).collect();
    assert_eq!(names, ["a", "b"], "one namespace, ordered by name");
    assert!(
        listed.revision >= rev(&last),
        "list revision covers earlier writes"
    );

    let all = s
        .list(&Query {
            kind: c.kind.clone(),
            namespace: None,
        })
        .await
        .unwrap();
    let mut seen: Vec<_> = all
        .items
        .iter()
        .map(|o| {
            (
                o.pointer("/metadata/namespace")
                    .and_then(Value::as_str)
                    .map(String::from),
                name(o).to_string(),
            )
        })
        .collect();
    seen.sort();
    let mut want = vec![
        (None, "a".to_string()),
        (Some(c.ns.clone()), "a".to_string()),
        (Some(c.ns.clone()), "b".to_string()),
        (Some(other_ns.ns.clone()), "a".to_string()),
    ];
    want.sort();
    assert_eq!(
        seen, want,
        "no namespace: every namespace and cluster-wide, one kind only"
    );
}

pub async fn watch_continues_from_list(s: Store) {
    let c = Case::new("watch");
    let other = Case {
        kind: c.kind.clone(),
        ns: format!("{}-b", c.ns),
    };
    let a = s.create(c.obj("a", json!({ "x": 1 }))).await.unwrap();
    let listed = s.list(&c.query()).await.unwrap();
    let mut w = s.watch(&c.query(), listed.revision).await.unwrap();

    let a2 = s
        .update(c.obj("a", json!({ "x": 2 })), Some(rev(&a)))
        .await
        .unwrap();
    s.create(other.obj("ignored", json!({}))).await.unwrap();
    let b = s.create(c.obj("b", json!({}))).await.unwrap();
    s.delete(&c.key("a"), None).await.unwrap();

    let ch = next(&mut w).await;
    assert_eq!((ch.kind, name(&ch.object)), (ChangeKind::Modified, "a"));
    assert_eq!(ch.object, a2);
    assert_eq!(ch.revision, rev(&a2));
    let ch = next(&mut w).await;
    assert_eq!((ch.kind, name(&ch.object)), (ChangeKind::Added, "b"));
    assert_eq!(ch.revision, rev(&b));
    let ch = next(&mut w).await;
    assert_eq!((ch.kind, name(&ch.object)), (ChangeKind::Deleted, "a"));
    assert!(ch.revision > rev(&b), "delete takes a new revision");
    nothing_more(&mut w).await;
}

pub async fn watch_replays_history(s: Store) {
    let c = Case::new("replay");
    let a = s.create(c.obj("a", json!({}))).await.unwrap();
    s.update(c.obj("a", json!({ "x": 1 })), None).await.unwrap();
    s.create(c.obj("b", json!({}))).await.unwrap();

    // From just before `a` was created: everything, in order.
    let mut w = s.watch(&c.query(), Revision(rev(&a).0 - 1)).await.unwrap();
    let got: Vec<_> = [next(&mut w).await, next(&mut w).await, next(&mut w).await]
        .into_iter()
        .map(|ch| (ch.kind, name(&ch.object).to_string()))
        .collect();
    assert_eq!(
        got,
        [
            (ChangeKind::Added, "a".to_string()),
            (ChangeKind::Modified, "a".to_string()),
            (ChangeKind::Added, "b".to_string()),
        ]
    );
    nothing_more(&mut w).await;

    // From `a`'s creation: only later changes.
    let mut w = s.watch(&c.query(), rev(&a)).await.unwrap();
    assert_eq!(next(&mut w).await.kind, ChangeKind::Modified);
}

/// For stores that keep the last `history` changes: watching from just before the oldest kept
/// change works, one revision earlier is `Expired`.
pub async fn watch_from_compacted_revision_is_expired(s: Store, history: usize) {
    let c = Case::new("expired");
    let first = s.create(c.obj("a", json!({ "n": 0 }))).await.unwrap();
    for n in 1..=history {
        s.update(c.obj("a", json!({ "n": n })), None).await.unwrap();
    }
    // history + 1 changes so far: `first` is gone, the `history` after it are kept.
    let err = s.watch(&c.query(), Revision(rev(&first).0 - 1)).await.err();
    assert!(matches!(err, Some(StoreError::Expired { .. })), "got {err:?}");

    let mut w = s.watch(&c.query(), rev(&first)).await.unwrap();
    for n in 1..=history {
        let ch = next(&mut w).await;
        assert_eq!(
            ch.object["spec"]["n"], n,
            "change {n} of the last {history} is kept"
        );
    }
    nothing_more(&mut w).await;
}
