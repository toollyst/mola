//! The resource API over HTTP, without a socket.

mod common;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use common::*;
use serde_json::{Value, json};

#[tokio::test]
async fn health_needs_no_token() {
    let api = app();
    let (status, body) = api.send(request(Method::GET, "/healthz", None, None)).await;
    assert_eq!((status, body), (StatusCode::OK, json!("ok\n")));
    wait_ready(&api).await;
}

#[tokio::test]
async fn not_ready_until_permissions_load() {
    let store = std::sync::Arc::new(Flaky::default());
    // The cache never follows the store, so permissions never load; the store itself works.
    store.no_watch.store(true, std::sync::atomic::Ordering::SeqCst);
    let api = app_with(store.clone());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (status, body) = api.send(request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(
        (status, body),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!("permissions are still loading\n")
        )
    );
    // Admins from the configuration do not need them.
    let (status, _) = api.get("/namespaces").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn resources_need_a_known_token() {
    let api = app();
    for token in [None, Some("wrong"), Some("")] {
        let (status, body) = api
            .send(request(Method::GET, &format!("{PREFIX}/namespaces"), token, None))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "token {token:?}");
        assert_eq!(body["reason"], "Unauthorized");
    }
    // The scheme must be Bearer.
    let req = Request::get(format!("{PREFIX}/namespaces"))
        .header(header::AUTHORIZATION, format!("Basic {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(api.send(req).await.0, StatusCode::UNAUTHORIZED);
    // Writes are refused too, and nothing is stored.
    let req = request(
        Method::POST,
        &format!("{PREFIX}/namespaces"),
        None,
        Some(namespace("x")),
    );
    assert_eq!(api.send(req).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(api.get("/namespaces/x").await.0, StatusCode::NOT_FOUND);

    let (status, body) = api.get("/namespaces").await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn create_get_and_list() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces", namespace("other")).await;

    let created = api.create("/namespaces/team/models", model("chat")).await;
    let meta = &created["metadata"];
    assert_eq!(meta["namespace"], "team", "namespace comes from the path");
    assert_eq!(meta["generation"], 1);
    assert!(
        meta["uid"].is_string() && meta["createdAt"].is_string(),
        "{created}"
    );
    revision(&created);

    let (status, got) = api.get("/namespaces/team/models/chat").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, created);

    api.create("/namespaces/other/models", model("chat")).await;
    api.create("/namespaces/team/models", model("embed")).await;

    let (status, list) = api.get("/namespaces/team/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["kind"], "ModelList");
    assert_eq!(list["apiVersion"], "core/v1");
    assert_eq!(names(&list), ["chat", "embed"]);

    // Without a namespace, every namespace.
    let (_, all) = api.get("/models").await;
    assert_eq!(all["items"].as_array().unwrap().len(), 3);
    // The list revision is the store's, at least that of every item.
    let list_rev: u64 = all["metadata"]["revision"].as_str().unwrap().parse().unwrap();
    assert!(
        all["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| revision(o) <= list_rev)
    );

    let (_, namespaces) = api.get("/namespaces").await;
    assert_eq!(names(&namespaces), ["other", "team"]);
    assert_eq!(namespaces["kind"], "NamespaceList");
}

#[tokio::test]
async fn every_kind_round_trips() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    for (path, obj) in [
        ("/providers", provider("shared")),
        ("/namespaces/team/providers", provider("own")),
        ("/namespaces/team/models", model("m")),
        ("/namespaces/team/apikeys", api_key("k")),
    ] {
        let mut created = api.create(path, obj.clone()).await;
        assert_eq!(created["spec"], obj["spec"], "{path}");
        // An ApiKey's key is in the create response only.
        if let Some(created) = created.as_object_mut() {
            created.remove("key");
        }
        let name = obj["metadata"]["name"].as_str().unwrap();
        assert_eq!(api.get(&format!("{path}/{name}")).await.1, created);
    }
}

#[tokio::test]
async fn second_create_conflicts() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    let (status, body) = api.post("/namespaces", namespace("team")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "AlreadyExists");
    assert_eq!(body["code"], 409);
}

#[tokio::test]
async fn invalid_objects_get_422_with_fields() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;

    let mut bad = model("chat");
    bad["spec"]["targets"] = json!([]);
    let (status, body) = api.post("/namespaces/team/models", bad).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["reason"], "Invalid");
    assert_eq!(body["fields"][0]["field"], "spec.targets");

    let mut bad = model("Bad_Name");
    bad["spec"]["timeouts"] = json!({ "totalMs": 0 });
    let (status, body) = api.post("/namespaces/team/models", bad).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let fields: Vec<&str> = body["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["field"].as_str().unwrap())
        .collect();
    assert!(
        fields.contains(&"metadata.name") && fields.contains(&"spec.timeouts.totalMs"),
        "{body}"
    );

    // A body that is not the kind's shape.
    let mut bad = model("chat");
    bad["spec"]["task"] = json!("painting");
    let (status, body) = api.post("/namespaces/team/models", bad).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["fields"][0]["field"], "body");

    // The kind must match the path.
    let mut wrong = provider("p");
    wrong["kind"] = json!("Provider");
    let (status, body) = api.post("/namespaces/team/models", wrong).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    let mut wrong = model("m");
    wrong["kind"] = json!("ApiKey");
    let (status, body) = api.post("/namespaces/team/models", wrong).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["field"] == "kind"),
        "{body}"
    );

    // Nothing was stored.
    assert_eq!(api.get("/namespaces/team/models").await.1["items"], json!([]));
}

#[tokio::test]
async fn bodies_must_be_json_objects() {
    let api = app();
    for body in ["not json", "[1, 2]", "\"text\"", ""] {
        let req = Request::post(format!("{PREFIX}/namespaces"))
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(Body::from(body))
            .unwrap();
        let (status, reply) = api.send(req).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}: {reply}");
        assert_eq!(reply["reason"], "BadRequest");
    }
    let mut bad = namespace("x");
    bad["metadata"] = json!("x");
    assert_eq!(api.post("/namespaces", bad).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn names_and_namespaces_must_match_the_path() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces", namespace("other")).await;

    let mut m = model("chat");
    m["metadata"]["namespace"] = json!("other");
    let (status, body) = api.post("/namespaces/team/models", m).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // A matching namespace is fine.
    let mut m = model("chat");
    m["metadata"]["namespace"] = json!("team");
    api.create("/namespaces/team/models", m).await;

    let (status, _) = api.put("/namespaces/team/models/other-name", model("chat")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A shared Provider cannot claim a namespace.
    let mut p = provider("p");
    p["metadata"]["namespace"] = json!("team");
    assert_eq!(api.post("/providers", p).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api.get("/namespaces/team/providers").await.1["items"], json!([]));

    // A name left out is filled from the path on PUT.
    let mut m = model("x");
    m["metadata"] = json!({});
    m["spec"]["targets"][0]["provider"]["model"] = json!("big-2");
    let (status, body) = api.put("/namespaces/team/models/chat", m).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metadata"]["name"], "chat");
}

#[tokio::test]
async fn scope_decides_the_paths() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;

    // Namespaced kinds need a namespace to be created or read.
    let (status, body) = api.post("/models", model("m")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{body}");
    assert_eq!(api.get("/models/m").await.0, StatusCode::NOT_FOUND);
    // Cluster-wide kinds have no namespaced paths.
    assert_eq!(
        api.get("/namespaces/team/namespaces").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.post("/namespaces/team/namespaces", namespace("x")).await.0,
        StatusCode::NOT_FOUND
    );
    // Unknown kinds and paths.
    assert_eq!(api.get("/widgets").await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        api.get("/namespaces/team/models/m/extra").await.0,
        StatusCode::NOT_FOUND
    );
    let (status, _) = api
        .send(request(
            Method::GET,
            "/apis/core/v2/namespaces",
            Some(TOKEN),
            None,
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Providers live in both places, and the two do not collide.
    api.create("/providers", provider("p")).await;
    api.create("/namespaces/team/providers", provider("p")).await;
    let (_, shared) = api.get("/providers/p").await;
    assert!(shared["metadata"].get("namespace").is_none(), "{shared}");
    let (_, own) = api.get("/namespaces/team/providers/p").await;
    assert_eq!(own["metadata"]["namespace"], "team");
    assert_eq!(
        api.get("/providers").await.1["items"].as_array().unwrap().len(),
        2
    );
    assert_eq!(names(&api.get("/namespaces/team/providers").await.1), ["p"]);
}

#[tokio::test]
async fn namespace_must_exist() {
    let api = app();
    let (status, body) = api.post("/namespaces/nowhere/models", model("m")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body["message"].as_str().unwrap().contains("nowhere"), "{body}");
    assert_eq!(api.get("/models").await.1["items"], json!([]));
}

#[tokio::test]
async fn wrong_methods_get_405() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    for (method, path) in [
        (Method::DELETE, "/namespaces"),
        (Method::PUT, "/namespaces"),
        (Method::POST, "/namespaces/team"),
        (Method::PATCH, "/namespaces/team"),
        (Method::DELETE, "/namespaces/team/status"),
        (Method::POST, "/namespaces/team/status"),
    ] {
        let (status, body) = api.call(method.clone(), path, Some(json!({}))).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}: {body}");
    }
    assert_eq!(api.get("/namespaces/team").await.0, StatusCode::OK);
}

#[tokio::test]
async fn update_checks_the_revision() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    let created = api.create("/namespaces/team/models", model("m")).await;

    // With the current revision.
    let mut next = created.clone();
    next["spec"]["targets"][0]["provider"]["model"] = json!("small-2");
    let (status, updated) = api.put("/namespaces/team/models/m", next.clone()).await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert!(revision(&updated) > revision(&created));
    assert_eq!(updated["metadata"]["generation"], 2);
    assert_eq!(updated["metadata"]["uid"], created["metadata"]["uid"]);

    // With a stale revision: 409, and nothing changes.
    next["spec"]["targets"][0]["provider"]["model"] = json!("small-3");
    let (status, body) = api.put("/namespaces/team/models/m", next.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "Conflict");
    assert_eq!(api.get("/namespaces/team/models/m").await.1, updated);

    // Without a revision it applies to whatever is stored.
    next["metadata"].as_object_mut().unwrap().remove("revision");
    let (status, body) = api.put("/namespaces/team/models/m", next).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["spec"]["targets"][0]["provider"]["model"], "small-3");
    assert_eq!(body["metadata"]["generation"], 3);

    // An invalid update is refused and changes nothing.
    let mut bad = body.clone();
    bad["spec"]["targets"] = json!([]);
    assert_eq!(
        api.put("/namespaces/team/models/m", bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(api.get("/namespaces/team/models/m").await.1, body);

    // Updating something missing.
    let (status, _) = api.put("/namespaces/team/models/ghost", model("ghost")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn status_is_written_apart_from_spec() {
    let api = app();
    // Status sent on create is dropped.
    let mut ns = namespace("team");
    ns["status"] = json!({ "phase": "Terminating" });
    let created = api.create("/namespaces", ns).await;
    assert!(created.get("status").is_none(), "{created}");

    // The status path changes only status, and not the generation.
    let mut write = namespace("team");
    write["status"] = json!({ "phase": "Active" });
    write["metadata"]["labels"] = json!({ "ignored": "yes" });
    let (status, body) = api.put("/namespaces/team/status", write).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!({ "phase": "Active" }));
    assert!(body["metadata"].get("labels").is_none(), "{body}");
    assert_eq!(body["metadata"]["generation"], 1);
    assert_eq!(api.get("/namespaces/team/status").await.1, body);

    // A spec write keeps the stored status, whatever the body says.
    let mut write = body.clone();
    write["status"] = json!({ "phase": "Terminating" });
    write["metadata"]["labels"] = json!({ "tier": "gold" });
    let (status, body) = api.put("/namespaces/team", write).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!({ "phase": "Active" }));
    assert_eq!(body["metadata"]["labels"], json!({ "tier": "gold" }));

    // A status write checks the revision too.
    let mut stale = created.clone();
    stale["status"] = json!({ "phase": "Terminating" });
    let (status, _) = api.put("/namespaces/team/status", stale).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // An invalid status is refused.
    let mut bad = body.clone();
    bad["status"] = json!({ "phase": "Melting" });
    assert_eq!(
        api.put("/namespaces/team/status", bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test]
async fn delete_checks_the_revision() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    let created = api.create("/namespaces/team/models", model("m")).await;
    let (_, updated) = api.put("/namespaces/team/models/m", model("m")).await;

    let stale = revision(&created);
    let (status, body) = api
        .delete(&format!("/namespaces/team/models/m?revision={stale}"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(api.get("/namespaces/team/models/m").await.0, StatusCode::OK);

    let (status, _) = api.delete("/namespaces/team/models/m?revision=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let current = revision(&updated);
    let (status, deleted) = api
        .delete(&format!("/namespaces/team/models/m?revision={current}"))
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["metadata"]["name"], "m");
    assert_eq!(
        api.get("/namespaces/team/models/m").await.0,
        StatusCode::NOT_FOUND
    );

    let (status, body) = api.delete("/namespaces/team/models/m").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["reason"], "NotFound");

    // Without a revision, delete whatever is there.
    api.create("/namespaces/team/models", model("m")).await;
    assert_eq!(api.delete("/namespaces/team/models/m").await.0, StatusCode::OK);
}

#[tokio::test]
async fn namespace_delete_waits_for_its_contents() {
    let api = app();
    api.create("/namespaces", namespace("team")).await;
    api.create("/namespaces/team/apikeys", api_key("k")).await;
    // A shared Provider is not inside any namespace.
    api.create("/providers", provider("p")).await;

    let (status, body) = api.delete("/namespaces/team").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["reason"], "NamespaceNotEmpty");
    assert!(body["message"].as_str().unwrap().contains("ApiKey"), "{body}");

    api.delete("/namespaces/team/apikeys/k").await;
    let (status, body) = api.delete("/namespaces/team").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(api.get("/namespaces").await.1["items"], json!([]));
}

#[tokio::test]
async fn errors_are_json() {
    let api = app();
    let (status, body) = api.get("/namespaces/missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["code", "message", "reason"], "{body}");
    assert_eq!(body["code"], 404);
    assert!(matches!(body["message"], Value::String(_)));
}

#[tokio::test]
async fn store_outage_is_503() {
    let store = std::sync::Arc::new(Flaky::default());
    let api = app_with(store.clone());
    store.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, body) = api.send(request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    // Liveness does not depend on the store.
    let (status, _) = api.send(request(Method::GET, "/healthz", None, None)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = api.get("/namespaces").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["reason"], "Unavailable");

    store.down.store(false, std::sync::atomic::Ordering::SeqCst);
    wait_ready(&api).await;
}

#[tokio::test]
async fn unconditional_put_does_not_undo_a_concurrent_write() {
    let store = std::sync::Arc::new(Flaky::default());
    let api = app_with(store.clone());
    api.create("/namespaces", namespace("team")).await;

    // A spec write without a revision reads the namespace, then stalls...
    *store.hold.lock().unwrap() = Some("team".into());
    let mut spec = namespace("team");
    spec["metadata"]["labels"] = json!({ "tier": "gold" });
    let writer = {
        let api = api.clone();
        tokio::spawn(async move { api.put("/namespaces/team", spec).await })
    };
    store.held.notified().await;
    // ...while the status changes.
    let mut status = namespace("team");
    status["status"] = json!({ "phase": "Active" });
    assert_eq!(api.put("/namespaces/team/status", status).await.0, StatusCode::OK);
    store.release.notify_one();

    let (code, body) = writer.await.unwrap();
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_eq!(body["metadata"]["labels"], json!({ "tier": "gold" }));
    assert_eq!(
        body["status"],
        json!({ "phase": "Active" }),
        "the status write was lost"
    );
}
