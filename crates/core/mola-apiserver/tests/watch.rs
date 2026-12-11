//! Watching collections over HTTP.

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use common::*;
use mola_fakes::MemStore;
use serde_json::json;

fn event(line: &serde_json::Value) -> (String, String) {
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

#[tokio::test]
async fn watch_sends_current_items_then_changes_in_order() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces/team/models", model("a")).await;
    api.create("/namespaces/team/models", model("b")).await;

    let mut lines = api.watch("/namespaces/team/models?watch=true").await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "a"));
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "b"));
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

#[tokio::test]
async fn watch_from_a_revision_replays_only_later_changes() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces/team/models", model("old")).await;
    let (_, list) = api.get("/namespaces/team/models").await;
    let from = list["metadata"]["revision"].as_str().unwrap().to_owned();
    api.create("/namespaces/team/models", model("new")).await;

    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=1&revision={from}"))
        .await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "new"));
    lines.quiet().await;
}

#[tokio::test]
async fn watch_sees_only_its_namespace_and_kind() {
    let api = app();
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

#[tokio::test]
async fn watch_from_a_forgotten_revision_is_gone() {
    let api = app_with(Arc::new(MemStore::with_history(2)));
    api.create("/namespaces", namespace("team")).await;
    for name in ["a", "b", "c", "d"] {
        api.create("/namespaces/team/models", model(name)).await;
    }
    let (status, body) = api.get("/namespaces/team/models?watch=true&revision=1").await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["reason"], "Expired");

    // Listing again and watching from there works.
    let (_, list) = api.get("/namespaces/team/models").await;
    let from = list["metadata"]["revision"].as_str().unwrap().to_owned();
    let mut lines = api
        .watch(&format!("/namespaces/team/models?watch=true&revision={from}"))
        .await;
    api.create("/namespaces/team/models", model("e")).await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "e"));
}

#[tokio::test]
async fn watch_needs_a_numeric_revision() {
    let api = app();
    let (status, _) = api.get("/namespaces?watch=true&revision=latest").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // `watch=false` is a plain list.
    let (status, body) = api.get("/namespaces?watch=false").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["kind"], "NamespaceList");
}

#[tokio::test]
async fn store_error_mid_stream_is_the_last_line() {
    let store = Arc::new(Flaky::default());
    *store.watch_error.lock().unwrap() = Some(mola_parts::resource_store::StoreError::Expired {
        requested: mola_types::Revision(1),
    });
    let api = app_with(store);
    let mut lines = api.watch("/namespaces?watch=true").await;
    api.create("/namespaces", namespace("team")).await;
    assert_eq!(event(&lines.next().await.unwrap()), ev("ADDED", "team"));
    let error = lines.next().await.unwrap();
    assert_eq!(error["type"], "ERROR");
    assert_eq!(error["object"]["code"], 410);
    assert_eq!(error["object"]["reason"], "Expired");
    assert_eq!(lines.next().await, None);
}
