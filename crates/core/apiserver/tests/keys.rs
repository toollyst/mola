//! The keys of ApiKeys: issued once, stored as a hash, checked by the dispatcher.

mod common;

use std::{sync::Arc, time::Duration};

use axum::http::{Method, StatusCode};
use common::*;
use mola_apiserver::{Admins, App, Options, WatchCache};
use mola_parts::resource_store::{Query, ResKey, ResourceStore};
use serde_json::{Value, json};

fn sha256(s: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, s.as_bytes())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `team` with `edit-user`, `view-user` and `admin-user` bound there, and a service account
/// `mola-system/dispatcher` bound to the built-in dispatcher role everywhere. Returns the
/// cluster and the dispatcher's token.
async fn setup(cache: WatchCache) -> (Cluster, String) {
    let c = cluster_with(cache).await;
    c.namespace("team").await;
    for r in ["admin", "edit", "view"] {
        let who = format!("{r}-user");
        c.bind(Some("team"), &who, ("ClusterRole", r), user(&who)).await;
    }
    c.namespace("mola-system").await;
    c.create("/namespaces/mola-system/serviceaccounts", account("dispatcher"))
        .await;
    let sa = json!({ "kind": "ServiceAccount", "name": "dispatcher", "namespace": "mola-system" });
    c.bind(None, "dispatcher", ("ClusterRole", "dispatcher"), sa)
        .await;
    let path = "/namespaces/mola-system/serviceaccounts/dispatcher/tokens";
    let (status, issued) = c.call("alice", Method::POST, path, None).await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    let token = issued["token"].as_str().unwrap().to_owned();
    (c, token)
}

/// Creates an ApiKey in `team` as `who`; returns the response and the key.
async fn new_key(c: &Cluster, who: &str, name: &str) -> (Value, String) {
    let (status, created) = c
        .call(who, Method::POST, "/namespaces/team/apikeys", Some(api_key(name)))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let key = created["key"].as_str().unwrap().to_owned();
    (created, key)
}

async fn review(c: &Cluster, who: &str, key: &str) -> Value {
    let (status, body) = c
        .call(who, Method::POST, "/apikeyreviews", Some(json!({ "key": key })))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "ApiKeyReview");
    body["status"].clone()
}

#[tokio::test]
async fn the_key_is_shown_once() {
    let (c, _) = setup(WatchCache::default()).await;
    let mut watch = c
        .api
        .watch_as("alice", "/namespaces/team/apikeys?watch=true")
        .await;
    let (created, key) = new_key(&c, "edit-user", "svc").await;
    assert!(key.starts_with("mola_ak_"), "{key}");
    assert_eq!(key.len(), 8 + 64);
    assert!(
        key[8..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    let masked = format!("{}...{}", &key[..12], &key[key.len() - 4..]);
    assert_eq!(created["status"]["maskedKey"], masked);
    let hash = sha256(&key);

    // Nowhere else: not in reads, lists, watches, updates or deletion.
    let path = "/namespaces/team/apikeys/svc";
    let mut seen = vec![watch.next().await.unwrap()];
    seen.push(c.call("view-user", Method::GET, path, None).await.1);
    seen.push(
        c.call("view-user", Method::GET, "/namespaces/team/apikeys", None)
            .await
            .1,
    );
    seen.push(
        c.call("alice", Method::GET, &format!("{path}/status"), None)
            .await
            .1,
    );
    let mut obj = created.clone();
    obj.as_object_mut().unwrap().remove("key");
    obj["metadata"].as_object_mut().unwrap().remove("revision");
    obj["spec"]["rpm"] = json!(10);
    // A status sent with the spec is ignored.
    obj["status"]["maskedKey"] = json!("mola_ak_0000...0000");
    let (status, updated) = c.call("edit-user", Method::PUT, path, Some(obj)).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["status"]["maskedKey"], masked);
    seen.push(updated);
    seen.push(watch.next().await.unwrap());
    let (status, deleted) = c.call("edit-user", Method::DELETE, path, None).await;
    assert_eq!(status, StatusCode::OK);
    seen.push(deleted);
    seen.push(watch.next().await.unwrap());
    for body in &seen {
        let text = body.to_string();
        assert!(!text.contains(&key[8..]) && !text.contains(&hash), "{text}");
        assert!(
            body.get("key").is_none() && body["object"].get("key").is_none(),
            "{text}"
        );
    }
    // The store has the hash, never the key.
    let (_, again) = new_key(&c, "edit-user", "svc2").await;
    let everything = c
        .store
        .list(&Query {
            kind: "ApiKey".into(),
            namespace: None,
        })
        .await
        .unwrap();
    let hashes = c
        .store
        .list(&Query {
            kind: "ApiKeyHash".into(),
            namespace: None,
        })
        .await
        .unwrap();
    let stored = format!("{:?}{:?}", everything.items, hashes.items);
    assert!(!stored.contains(&again[8..]), "{stored}");
    assert!(stored.contains(&sha256(&again)), "{stored}");
}

#[tokio::test]
async fn the_server_picks_the_key_and_its_status() {
    let (c, _) = setup(WatchCache::default()).await;
    let mut obj = api_key("chosen");
    let chosen = format!("mola_ak_{}", "1".repeat(64));
    obj["key"] = json!(chosen);
    obj["status"] = json!({ "maskedKey": "mola_ak_1111...1111" });
    let (status, created) = c
        .call("edit-user", Method::POST, "/namespaces/team/apikeys", Some(obj))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_ne!(created["key"], json!(chosen));
    assert_ne!(created["status"]["maskedKey"], "mola_ak_1111...1111");
    // Two keys are never the same.
    let (_, a) = new_key(&c, "edit-user", "a").await;
    let (_, b) = new_key(&c, "edit-user", "b").await;
    assert_ne!(a, b);
}

async fn reviews(cache: WatchCache) {
    let (c, dispatcher) = setup(cache).await;
    let (created, key) = new_key(&c, "edit-user", "svc").await;
    let ok = review(&c, &dispatcher, &key).await;
    assert_eq!(ok["authenticated"], true, "{ok}");
    assert_eq!(
        ok["apiKey"],
        json!({ "namespace": "team", "name": "svc", "uid": created["metadata"]["uid"] })
    );
    assert_eq!(ok["spec"], created["spec"]);
    assert!(ok.get("reason").is_none(), "{ok}");

    // Wrong keys.
    let unknown = review(&c, &dispatcher, &format!("mola_ak_{}", "0".repeat(64))).await;
    assert_eq!(
        (unknown["authenticated"].clone(), unknown["reason"].clone()),
        (json!(false), json!("unknown key"))
    );
    assert!(unknown.get("apiKey").is_none());
    for bad in [
        "",
        "mola_ak_123",
        &key[..key.len() - 1],
        &key.replace("mola_ak_", "mola_sa_"),
    ] {
        let r = review(&c, &dispatcher, bad).await;
        assert_eq!(r["authenticated"], false, "{bad}");
        assert!(
            r["reason"].as_str().unwrap().starts_with("not an ApiKey key"),
            "{r}"
        );
    }

    // Expired, and working again once the expiry moves.
    let path = "/namespaces/team/apikeys/svc";
    let mut obj = created.clone();
    obj.as_object_mut().unwrap().remove("key");
    obj["metadata"].as_object_mut().unwrap().remove("revision");
    obj["spec"]["expiresAt"] = json!("2020-01-01T00:00:00Z");
    assert_eq!(
        c.status("edit-user", Method::PUT, path, Some(obj.clone())).await,
        StatusCode::OK
    );
    let expired = review(&c, &dispatcher, &key).await;
    assert_eq!(expired["authenticated"], false);
    assert_eq!(expired["reason"], "the key expired at 2020-01-01T00:00:00Z");
    assert_eq!(expired["apiKey"]["name"], "svc");
    obj["spec"]["expiresAt"] = json!("2999-01-01T00:00:00Z");
    assert_eq!(
        c.status("edit-user", Method::PUT, path, Some(obj)).await,
        StatusCode::OK
    );
    assert_eq!(review(&c, &dispatcher, &key).await["authenticated"], true);

    // Deleted, and created again under the same name: the old key is gone for good.
    c.remove(path).await;
    let gone = review(&c, &dispatcher, &key).await;
    assert_eq!(gone["authenticated"], false);
    let (_, new) = new_key(&c, "edit-user", "svc").await;
    assert_eq!(review(&c, &dispatcher, &key).await["authenticated"], false);
    assert_eq!(review(&c, &dispatcher, &new).await["authenticated"], true);

    // Who may ask.
    for who in ["edit-user", "admin-user", "nobody"] {
        let got = c
            .status(who, Method::POST, "/apikeyreviews", Some(json!({ "key": new })))
            .await;
        assert_eq!(got, StatusCode::FORBIDDEN, "{who}");
    }
    assert_eq!(review(&c, "alice", &new).await["authenticated"], true);
    let got = c
        .status(
            &dispatcher,
            Method::POST,
            "/apikeyreviews",
            Some(json!({ "token": new })),
        )
        .await;
    assert_eq!(got, StatusCode::BAD_REQUEST);
    assert_eq!(
        c.status(&dispatcher, Method::POST, "/apikeyreviews", None).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        c.status(&dispatcher, Method::GET, "/apikeyreviews", None).await,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn reviews_with_the_watch_cache() {
    reviews(WatchCache::default()).await;
}

#[tokio::test]
async fn reviews_without_the_watch_cache() {
    reviews(no_cache()).await;
}

async fn hashes_for_the_dispatcher(cache: WatchCache) {
    let (c, dispatcher) = setup(cache).await;
    let (created, key) = new_key(&c, "edit-user", "svc").await;
    let mut watch = c.api.watch_as(&dispatcher, "/apikeyhashes?watch=true").await;
    let first = watch.next().await.unwrap();
    assert_eq!(first["type"], "ADDED");
    let hash = &first["object"];
    assert_eq!(hash["kind"], "ApiKeyHash");
    assert_eq!(
        (
            hash["metadata"]["namespace"].clone(),
            hash["metadata"]["name"].clone()
        ),
        (json!("team"), json!("svc"))
    );
    assert_eq!(hash["spec"]["sha256"], sha256(&key));
    assert_eq!(hash["spec"]["apiKeyUid"], created["metadata"]["uid"]);

    // New keys and deleted ones show up.
    let (_, other) = new_key(&c, "edit-user", "other").await;
    let added = watch.next().await.unwrap();
    assert_eq!(
        (added["type"].clone(), added["object"]["spec"]["sha256"].clone()),
        (json!("ADDED"), json!(sha256(&other)))
    );
    c.remove("/namespaces/team/apikeys/other").await;
    let deleted = watch.next().await.unwrap();
    assert_eq!(
        (
            deleted["type"].clone(),
            deleted["object"]["metadata"]["name"].clone()
        ),
        (json!("DELETED"), json!("other"))
    );

    // Lists and reads.
    let (status, list) = c
        .call(&dispatcher, Method::GET, "/namespaces/team/apikeyhashes", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&list), ["svc"]);
    assert_eq!(list["kind"], "ApiKeyHashList");
    let (status, one) = c
        .call(
            &dispatcher,
            Method::GET,
            "/namespaces/team/apikeyhashes/svc",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["spec"]["sha256"], sha256(&key));

    // Nobody writes them.
    let forged = json!({
        "apiVersion": "core/v1", "kind": "ApiKeyHash", "metadata": { "name": "x" },
        "spec": { "apiKeyUid": created["metadata"]["uid"], "sha256": "ab".repeat(32) },
    });
    let base = "/namespaces/team/apikeyhashes";
    for (method, path, body) in [
        (Method::POST, base.to_owned(), Some(forged.clone())),
        (Method::PUT, format!("{base}/svc"), Some(forged)),
        (Method::DELETE, format!("{base}/svc"), None),
    ] {
        let (status, body) = c.call("alice", method, &path, body).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{path}: {body}");
    }
    assert_eq!(
        c.status("alice", Method::GET, &format!("{base}/svc/status"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(review(&c, &dispatcher, &key).await["authenticated"], true);

    // Only the dispatcher role and cluster-admin read them.
    for who in ["view-user", "edit-user", "admin-user"] {
        assert_eq!(
            c.status(who, Method::GET, base, None).await,
            StatusCode::FORBIDDEN,
            "{who}"
        );
        assert_eq!(
            c.status(who, Method::GET, &format!("{base}/svc"), None).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            c.status(who, Method::GET, &format!("{base}?watch=true"), None)
                .await,
            StatusCode::FORBIDDEN
        );
        let (_, all) = c.call(who, Method::GET, "/apikeyhashes", None).await;
        assert!(names(&all).is_empty(), "{who}: {all}");
    }
    assert_eq!(
        c.status("nobody", Method::GET, base, None).await,
        StatusCode::NOT_FOUND
    );
    c.bind(None, "root", ("ClusterRole", "cluster-admin"), user("root"))
        .await;
    assert_eq!(
        names(&c.call("root", Method::GET, "/apikeyhashes", None).await.1),
        ["svc"]
    );
}

#[tokio::test]
async fn hashes_for_the_dispatcher_with_the_watch_cache() {
    hashes_for_the_dispatcher(WatchCache::default()).await;
}

#[tokio::test]
async fn hashes_for_the_dispatcher_without_the_watch_cache() {
    hashes_for_the_dispatcher(no_cache()).await;
}

#[tokio::test]
async fn the_dispatcher_role() {
    let (c, dispatcher) = setup(WatchCache::default()).await;
    let (created, _) = new_key(&c, "edit-user", "svc").await;
    c.create("/namespaces/team/models", model("m")).await;
    for path in [
        "/namespaces/team/apikeys",
        "/namespaces/team/models",
        "/namespaces/team/providers",
        "/namespaces",
        "/providers",
    ] {
        assert_eq!(
            c.status(&dispatcher, Method::GET, path, None).await,
            StatusCode::OK,
            "{path}"
        );
    }
    // It records when a key was used, and changes nothing else.
    let path = "/namespaces/team/apikeys/svc";
    let mut obj = created.clone();
    obj.as_object_mut().unwrap().remove("key");
    obj["metadata"].as_object_mut().unwrap().remove("revision");
    obj["status"]["lastUsedAt"] = json!("2026-12-11T06:00:00Z");
    let (status, body) = c
        .call(
            &dispatcher,
            Method::PUT,
            &format!("{path}/status"),
            Some(obj.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"]["maskedKey"], created["status"]["maskedKey"]);
    assert_eq!(
        c.status(&dispatcher, Method::PUT, path, Some(obj)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.status(
            &dispatcher,
            Method::POST,
            "/namespaces/team/apikeys",
            Some(api_key("x"))
        )
        .await,
        StatusCode::FORBIDDEN
    );
    let (_, m) = c
        .call("alice", Method::GET, "/namespaces/team/models/m", None)
        .await;
    assert_eq!(
        c.status(
            &dispatcher,
            Method::PUT,
            "/namespaces/team/models/m/status",
            Some(m)
        )
        .await,
        StatusCode::FORBIDDEN
    );
    // A namespace admin cannot hand the role out: it lacks what the role gives.
    let to_dispatcher = binding(
        false,
        "d",
        ("ClusterRole", "dispatcher"),
        vec![user("admin-user")],
    );
    let got = c
        .status(
            "admin-user",
            Method::POST,
            "/namespaces/team/rolebindings",
            Some(to_dispatcher),
        )
        .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn hashes_go_with_their_api_keys() {
    let (c, _) = setup(WatchCache::default()).await;
    let hashes = |ns: &'static str| {
        let store = c.store.clone();
        async move {
            store
                .list(&Query {
                    kind: "ApiKeyHash".into(),
                    namespace: Some(ns.into()),
                })
                .await
                .unwrap()
                .items
                .len()
        }
    };
    new_key(&c, "edit-user", "a").await;
    new_key(&c, "edit-user", "b").await;
    assert_eq!(hashes("team").await, 2);
    c.remove("/namespaces/team/apikeys/a").await;
    assert_eq!(hashes("team").await, 1);

    // One left behind, as when a deletion stops half way: it does not keep the namespace,
    // and goes with it.
    c.namespace("temp").await;
    c.create("/namespaces/temp/apikeys", api_key("k")).await;
    let key = ResKey {
        kind: "ApiKey".into(),
        namespace: Some("temp".into()),
        name: "k".into(),
    };
    c.store.delete(&key, None).await.unwrap();
    assert_eq!(hashes("temp").await, 1);
    c.remove("/namespaces/temp").await;
    assert_eq!(hashes("temp").await, 0);
}

#[tokio::test]
async fn a_hash_left_behind_is_replaced() {
    let (c, dispatcher) = setup(WatchCache::default()).await;
    let (_, old) = new_key(&c, "edit-user", "k").await;
    let key = ResKey {
        kind: "ApiKey".into(),
        namespace: Some("team".into()),
        name: "k".into(),
    };
    c.store.delete(&key, None).await.unwrap();
    // Between the two writes of a new ApiKey of the name, the old hash is still there; it
    // must not pass for the new ApiKey.
    let mut bare = api_key("k");
    bare["metadata"]["namespace"] = json!("team");
    c.store.create(bare).await.unwrap();
    assert_eq!(review(&c, &dispatcher, &old).await["authenticated"], false);
    c.store.delete(&key, None).await.unwrap();
    let (_, new) = new_key(&c, "edit-user", "k").await;
    assert_eq!(review(&c, &dispatcher, &new).await["authenticated"], true);
    assert_eq!(review(&c, &dispatcher, &old).await["authenticated"], false);
}

#[tokio::test]
async fn no_api_key_without_its_hash() {
    let store = Arc::new(Flaky::default());
    let options = Options {
        admins: Admins::new(["alice"]).unwrap(),
        ..Options::default()
    };
    let api = Api {
        router: App::new(store.clone(), users(), options).router(),
    };
    wait_ready(&api).await;
    let (status, _) = api
        .call_as("alice", Method::POST, "/namespaces", Some(namespace("team")))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    *store.broken_create.lock().unwrap() = Some("ApiKeyHash".into());
    let (status, body) = api
        .call_as(
            "alice",
            Method::POST,
            "/namespaces/team/apikeys",
            Some(api_key("k")),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(!body.to_string().contains("mola_ak_"), "{body}");
    let (status, _) = api
        .call_as("alice", Method::GET, "/namespaces/team/apikeys/k", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Once the store takes it, the same request works.
    *store.broken_create.lock().unwrap() = None;
    tokio::time::sleep(Duration::from_millis(10)).await;
    let (status, body) = api
        .call_as(
            "alice",
            Method::POST,
            "/namespaces/team/apikeys",
            Some(api_key("k")),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
}
