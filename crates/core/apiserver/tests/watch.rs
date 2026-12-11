//! Watching collections over HTTP, served by the watch cache and straight from the store.

mod common;

use std::{sync::Arc, time::Duration};

use axum::http::StatusCode;
use common::*;
use mola_apiserver::WatchCache;
use mola_fakes::MemStore;
use mola_parts::resource_store::StoreError;
use serde_json::{Value, json};

fn event(line: &Value) -> (String, String) {
    (
        line["type"].as_str().unwrap().to_owned(),
        line["object"]["metadata"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    )
}

fn ev(kind: &str, name: &str) -> (String, String) {
    (kind.into(), name.into())
}

/// The revision a list was taken at.
fn list_revision(list: &Value) -> u64 {
    list["metadata"]["revision"].as_str().unwrap().parse().unwrap()
}

/// Waits until a watch of `path` (through the cache, if it serves one) sees the change at `rev`.
async fn applied(api: &Api, path: &str, rev: u64) {
    let mut probe = api
        .watch(&format!("{path}?watch=true&revision={}", rev - 1))
        .await;
    assert_eq!(revision(&probe.next().await.unwrap()["object"]), rev);
}

/// An app whose watch cache is ready, over a store that counts its calls.
async fn cached_with(store: Flaky, cache: &WatchCache) -> (Api, Arc<Flaky>) {
    let store = Arc::new(store);
    let api = app_with_cache(store.clone(), cache);
    wait_for_cache(&api, &store).await;
    (api, store)
}

async fn cached() -> Api {
    cached_with(Flaky::default(), &WatchCache::default()).await.0
}

fn direct() -> Api {
    app_without_cache(Arc::new(MemStore::new()))
}

fn history(n: usize) -> WatchCache {
    WatchCache {
        enabled: true,
        history: n,
    }
}

/// Runs each case twice: through a ready watch cache, and straight from the store.
macro_rules! both {
    ($($case:ident),* $(,)?) => {
        mod cached {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(super::cached().await).await;
                }
            )*
        }
        mod direct {
            $(
                #[tokio::test]
                async fn $case() {
                    super::$case(super::direct()).await;
                }
            )*
        }
    };
}

both!(
    sends_current_items_then_changes_in_order,
    replays_only_later_changes_from_a_revision,
    sees_only_its_namespace_and_kind,
    waits_for_a_revision_ahead_of_the_store,
    needs_a_numeric_revision,
);

async fn sends_current_items_then_changes_in_order(api: Api) {
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces", namespace("other")).await;
    api.create("/namespaces/team/models", model("a")).await;
    api.create("/namespaces/team/models", model("b")).await;
    api.create("/namespaces/team/models", model("gone")).await;
    let mut changed = model("b");
    changed["spec"]["task"] = json!("embedding");
    api.put("/namespaces/team/models/b", changed).await;
    api.delete("/namespaces/team/models/gone").await;
    let last = revision(&api.create("/namespaces/other/models", model("theirs")).await);
    // Current items come from where the watch is served: the cache has all of the above.
    applied(&api, "/models", last).await;

    let mut lines = api.watch("/namespaces/team/models?watch=true").await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "a"));
    let b = lines.next().await.unwrap();
    assert_eq!(event(&b), ev("ADDED", "b"));
    assert_eq!(b["object"]["spec"]["task"], "embedding");
    lines.quiet().await;

    api.create("/namespaces/team/models", model("c")).await;
    let mut changed = model("a");
    changed["spec"]["task"] = json!("embedding");
    api.put("/namespaces/team/models/a", changed).await;
    api.delete("/namespaces/team/models/b").await;

    let added = lines.next().await.unwrap();
    assert_eq!(event(&added), ev("ADDED", "c"));
    let modified = lines.next().await.unwrap();
    assert_eq!(event(&modified), ev("MODIFIED", "a"));
    assert_eq!(modified["object"]["spec"]["task"], "embedding");
    assert_eq!(event(&lines.next().await.unwrap()), ev("DELETED", "b"));
    assert!(revision(&added["object"]) < revision(&modified["object"]));
}

async fn replays_only_later_changes_from_a_revision(api: Api) {
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces/team/models", model("old")).await;
    let (_, list) = api.get("/namespaces/team/models").await;
    let from = list_revision(&list);
    api.create("/namespaces/team/models", model("new")).await;

    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=1&revision={from}"))
        .await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "new"));
    lines.quiet().await;
}

async fn sees_only_its_namespace_and_kind(api: Api) {
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces", namespace("other")).await;

    let mut team = api.watch("/namespaces/team/models?watch=true").await;
    let mut all = api.watch("/models?watch=true").await;
    let mut shared = api.watch("/providers?watch=true").await;

    api.create("/namespaces/other/models", model("theirs")).await;
    api.create("/namespaces/team/apikeys", api_key("key")).await;
    api.create("/namespaces/team/models", model("ours")).await;
    api.create("/providers", provider("p")).await;

    assert_eq!(event(&team.next().await.unwrap()), ev("ADDED", "ours"));
    team.quiet().await;
    assert_eq!(event(&all.next().await.unwrap()), ev("ADDED", "theirs"));
    assert_eq!(event(&all.next().await.unwrap()), ev("ADDED", "ours"));
    all.quiet().await;
    assert_eq!(event(&shared.next().await.unwrap()), ev("ADDED", "p"));
}

async fn waits_for_a_revision_ahead_of_the_store(api: Api) {
    api.create("/namespaces", namespace("team")).await;
    let (_, list) = api.get("/namespaces/team/models").await;
    let ahead = list_revision(&list) + 1;

    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=true&revision={ahead}"))
        .await;
    lines.quiet().await;
    // This one is at `ahead`, so it is not after it.
    api.create("/namespaces/team/models", model("at")).await;
    api.create("/namespaces/team/models", model("after")).await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "after"));
    lines.quiet().await;
}

async fn needs_a_numeric_revision(api: Api) {
    let (status, _) = api.get("/namespaces?watch=true&revision=latest").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // `watch=false` is a plain list.
    let (status, body) = api.get("/namespaces?watch=false").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["kind"], "NamespaceList");
}

#[tokio::test]
async fn watches_share_one_store_watch_per_kind() {
    let (api, store) = cached_with(Flaky::default(), &WatchCache::default()).await;
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces", namespace("other")).await;
    let (watches, lists) = (store.watch_calls(), store.list_calls());

    let paths = [
        "/namespaces/team/models",
        "/models",
        "/namespaces/other/models",
        "/providers",
    ];
    let mut open = Vec::new();
    for i in 0..20 {
        let path = paths[i % paths.len()];
        open.push((path, api.watch(&format!("{path}?watch=true")).await));
    }
    assert_eq!(store.watch_calls(), watches, "a watch went to the store");
    assert_eq!(store.list_calls(), lists, "a watch listed the store");

    api.create("/namespaces/team/models", model("ours")).await;
    api.create("/providers", provider("p")).await;
    api.create("/namespaces/other/models", model("theirs")).await;
    for (path, lines) in &mut open {
        let expected: &[&str] = match *path {
            "/namespaces/team/models" => &["ours"],
            "/models" => &["ours", "theirs"],
            "/namespaces/other/models" => &["theirs"],
            _ => &["p"],
        };
        for name in expected {
            assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", name), "{path}");
        }
    }
    for (_, lines) in &mut open[..4] {
        lines.quiet().await;
    }
}

#[tokio::test]
async fn cache_serves_revisions_the_store_has_forgotten() {
    let store = Flaky {
        inner: MemStore::with_history(2),
        ..Flaky::default()
    };
    let (api, store) = cached_with(store, &WatchCache::default()).await;
    api.create("/namespaces", namespace("team")).await;
    let a = revision(&api.create("/namespaces/team/models", model("a")).await);
    // The store's live feed holds two changes too, so the cache reads each before the next.
    applied(&api, "/models", a).await;
    for name in ["b", "c", "d"] {
        let rev = revision(&api.create("/namespaces/team/models", model(name)).await);
        applied(&api, "/models", rev).await;
    }
    let (watches, lists) = (store.watch_calls(), store.list_calls());

    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=true&revision={a}"))
        .await;
    for name in ["b", "c", "d"] {
        assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", name));
    }
    lines.quiet().await;
    assert_eq!((store.watch_calls(), store.list_calls()), (watches, lists));
}

#[tokio::test]
async fn watch_from_before_the_cache_buffer_goes_to_the_store() {
    let (api, store) = cached_with(Flaky::default(), &history(2)).await;
    api.create("/namespaces", namespace("team")).await;
    let a = revision(&api.create("/namespaces/team/models", model("a")).await);
    let b = revision(&api.create("/namespaces/team/models", model("b")).await);
    let mut d = 0;
    for name in ["c", "d"] {
        d = revision(&api.create("/namespaces/team/models", model(name)).await);
    }
    applied(&api, "/models", d).await;
    // The cache keeps the last two changes, c and d; the store keeps them all.
    let watches = store.watch_calls();
    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=true&revision={a}"))
        .await;
    for name in ["b", "c", "d"] {
        assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", name));
    }
    lines.quiet().await;
    assert_eq!(store.watch_calls(), watches + 1);

    // Everything after b is still in the cache.
    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=true&revision={b}"))
        .await;
    for name in ["c", "d"] {
        assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", name));
    }
    assert_eq!(store.watch_calls(), watches + 1);
}

#[tokio::test]
async fn watch_from_a_forgotten_revision_is_gone() {
    for api in [
        app_without_cache(Arc::new(MemStore::with_history(2))),
        cached_with(
            Flaky {
                inner: MemStore::with_history(2),
                ..Flaky::default()
            },
            &history(2),
        )
        .await
        .0,
    ] {
        api.create("/namespaces", namespace("team")).await;
        for name in ["a", "b", "c", "d"] {
            let rev = revision(&api.create("/namespaces/team/models", model(name)).await);
            applied(&api, "/models", rev).await;
        }
        let (status, body) = api.get("/namespaces/team/models?watch=true&revision=1").await;
        assert_eq!(status, StatusCode::GONE, "{body}");
        assert_eq!(body["reason"], "Expired");

        // Listing again and watching from there works.
        let (_, list) = api.get("/namespaces/team/models").await;
        let from = list_revision(&list);
        let mut lines = api
            .watch(&format!("/namespaces/team/models?watch=true&revision={from}"))
            .await;
        api.create("/namespaces/team/models", model("e")).await;
        assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "e"));
    }
}

#[tokio::test]
async fn a_watch_may_fall_behind_by_history_but_no_further() {
    let (api, _) = cached_with(Flaky::default(), &history(3)).await;

    let mut lines = api.watch("/namespaces?watch=true").await;
    let mut last = 0;
    for name in ["a", "b", "c"] {
        last = revision(&api.create("/namespaces", namespace(name)).await);
    }
    applied(&api, "/namespaces", last).await;
    for name in ["a", "b", "c"] {
        assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", name));
    }

    for name in ["d", "e", "f", "g"] {
        last = revision(&api.create("/namespaces", namespace(name)).await);
    }
    applied(&api, "/namespaces", last).await;
    let error = lines.next().await.unwrap();
    assert_eq!(error["type"], "ERROR");
    assert_eq!(error["object"]["code"], 410);
    assert_eq!(error["object"]["reason"], "Expired");
    let message = error["object"]["message"].as_str().unwrap();
    assert!(message.contains("too far behind"), "{message}");
    assert_eq!(lines.next().await, None);
}

#[tokio::test]
async fn store_error_in_the_cache_ends_its_watches_until_it_lists_again() {
    let store = Flaky::default();
    *store.watch_error.lock().unwrap() = Some(StoreError::Unavailable("connection reset".into()));
    let (api, store) = cached_with(store, &WatchCache::default()).await;

    let watches = store.watch_calls();
    let mut served = api.watch("/namespaces?watch=true").await;
    assert_eq!(store.watch_calls(), watches, "not served by the cache");
    // The cache's store watch fails after this change, which the watch may or may not have
    // sent by then.
    let team = revision(&api.create("/namespaces", namespace("team")).await);
    let mut error = served.next().await.unwrap();
    if error["type"] == "ADDED" {
        assert_eq!(event(&error), ev("ADDED", "team"));
        error = served.next().await.unwrap();
    }
    assert_eq!(error["type"], "ERROR");
    assert_eq!(error["object"]["code"], 410);
    let message = error["object"]["message"].as_str().unwrap();
    assert!(message.contains("restarted"), "{message}");
    assert_eq!(served.next().await, None);
    *store.watch_error.lock().unwrap() = None;

    // Until the cache lists again, watches go to the store.
    let watches = store.watch_calls();
    let mut fallback = api.watch("/namespaces?watch=true").await;
    assert_eq!(store.watch_calls(), watches + 1);
    assert_eq!(event(&fallback.next().await.unwrap()), ev("ADDED", "team"));

    // Then the cache serves them again, from what it listed.
    wait_for_cache(&api, &store).await;
    let watches = store.watch_calls();
    let mut again = api.watch("/namespaces?watch=true").await;
    assert_eq!(store.watch_calls(), watches);
    assert_eq!(event(&again.next().await.unwrap()), ev("ADDED", "team"));
    // Changes from before it listed again are not in the cache: the store serves those.
    let mut replay = api
        .watch(&format!("/namespaces?watch=true&revision={}", team - 1))
        .await;
    assert_eq!(store.watch_calls(), watches + 1);
    assert_eq!(event(&replay.next().await.unwrap()), ev("ADDED", "team"));
    api.create("/namespaces", namespace("next")).await;
    assert_eq!(event(&again.next().await.unwrap()), ev("ADDED", "next"));
    assert_eq!(event(&fallback.next().await.unwrap()), ev("ADDED", "next"));
}

#[tokio::test]
async fn store_error_mid_stream_is_the_last_line() {
    let store = Arc::new(Flaky::default());
    *store.watch_error.lock().unwrap() = Some(StoreError::Expired {
        requested: mola_types::Revision(1),
    });
    let api = app_without_cache(store);
    let mut lines = api.watch("/namespaces?watch=true").await;
    api.create("/namespaces", namespace("team")).await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "team"));
    let error = lines.next().await.unwrap();
    assert_eq!(error["type"], "ERROR");
    assert_eq!(error["object"]["code"], 410);
    assert_eq!(error["object"]["reason"], "Expired");
    assert_eq!(lines.next().await, None);
}

#[tokio::test]
async fn with_the_cache_off_every_watch_opens_a_store_watch() {
    let store = Arc::new(Flaky::default());
    let api = app_without_cache(store.clone());
    // Permissions still follow the store; nothing else does.
    wait_ready(&api).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (watches, lists) = (store.watch_calls(), store.list_calls());
    assert_eq!((watches, lists), (6, 6), "one watch per kind RBAC is built from");
    let _a = api.watch("/namespaces?watch=true").await;
    let _b = api.watch("/namespaces?watch=true").await;
    let _c = api.watch("/models?watch=true&revision=0").await;
    // Without a revision a watch lists first.
    assert_eq!(
        (store.watch_calls(), store.list_calls()),
        (watches + 3, lists + 2)
    );
}

#[tokio::test]
async fn dropping_the_routes_stops_the_cache() {
    let (api, store) = cached_with(Flaky::default(), &WatchCache::default()).await;
    assert!(Arc::strong_count(&store) > 2, "the feeders hold the store");
    drop(api);
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&store) > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the feeders still run");
}
