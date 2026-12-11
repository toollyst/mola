//! The resource API: create, get, list, update, delete and watch over a ResourceStore.

use std::{collections::HashMap, convert::Infallible, sync::Arc};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use futures::{StreamExt, stream};
use mola_parts::resource_store::{ChangeKind, Query as StoreQuery, ResKey, ResourceStore, StoreError};
use mola_types::{API_VERSION, Revision, Scope};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::{
    cache::Caches,
    error::ApiError,
    kinds::{self, Kind},
    paths::{self, Target},
};

/// How often `update` retries when the stored object changed under a write that did not ask
/// for a revision.
const UPDATE_RETRIES: usize = 5;

pub(crate) struct Api {
    pub store: Arc<dyn ResourceStore>,
    pub caches: Caches,
    /// Becomes `true` when the server shuts down; open watches end then.
    pub stop: watch::Receiver<bool>,
}

type Result<T> = std::result::Result<T, ApiError>;

/// Entry point for every path under `/apis/core/v1/`.
pub(crate) async fn resources(
    State(api): State<Arc<Api>>,
    method: Method,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let rest = uri.path().strip_prefix(paths::PREFIX).unwrap_or_default();
    match route(&api, &method, rest, &params, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn route(
    api: &Api,
    method: &Method,
    rest: &str,
    params: &HashMap<String, String>,
    body: &[u8],
) -> Result<Response> {
    let (kind, target) = paths::parse(rest)?;
    match (target, method.clone()) {
        (Target::Collection { namespace }, Method::GET) => {
            if params.get("watch").is_some_and(|w| w == "true" || w == "1") {
                watch(api, kind, namespace, revision_param(params)?).await
            } else {
                list(api, kind, namespace).await
            }
        }
        (Target::Collection { namespace }, Method::POST) => create(api, kind, namespace, body).await,
        (Target::Item { namespace, name } | Target::Status { namespace, name }, Method::GET) => {
            let obj = get(api, &key(kind, namespace, name)).await?;
            Ok(Json(obj).into_response())
        }
        (Target::Item { namespace, name }, Method::PUT) => {
            update(api, kind, namespace, name, body, Part::Spec).await
        }
        (Target::Status { namespace, name }, Method::PUT) => {
            update(api, kind, namespace, name, body, Part::Status).await
        }
        (Target::Item { namespace, name }, Method::DELETE) => {
            delete(api, kind, namespace, name, revision_param(params)?).await
        }
        (Target::Collection { .. }, _) => {
            Err(ApiError::method_not_allowed("use GET or POST on a collection"))
        }
        (Target::Item { .. }, _) => Err(ApiError::method_not_allowed(
            "use GET, PUT or DELETE on a resource",
        )),
        (Target::Status { .. }, _) => Err(ApiError::method_not_allowed("use GET or PUT on status")),
    }
}

fn key(kind: &Kind, namespace: Option<String>, name: String) -> ResKey {
    ResKey {
        kind: kind.kind.into(),
        namespace,
        name,
    }
}

fn revision_param(params: &HashMap<String, String>) -> Result<Option<Revision>> {
    params
        .get("revision")
        .map(|r| {
            r.parse()
                .map(Revision)
                .map_err(|_| ApiError::bad_request("revision must be a number"))
        })
        .transpose()
}

/// The `metadata.revision` an object carries, if any.
fn revision_of(obj: &Value) -> Option<Revision> {
    obj["metadata"]["revision"].as_str()?.parse().ok().map(Revision)
}

async fn get(api: &Api, key: &ResKey) -> Result<Value> {
    api.store
        .get(key)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("{key} not found")))
}

/// Reads a JSON object from the request body.
fn read_body(body: &[u8]) -> Result<Map<String, Value>> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(obj)) => Ok(obj),
        Ok(_) => Err(ApiError::bad_request("the body must be a JSON object")),
        Err(e) => Err(ApiError::bad_request(format!("the body is not valid JSON: {e}"))),
    }
}

/// Fills `metadata.namespace` and `metadata.name` from the path, or checks they match it.
fn place(obj: &mut Map<String, Value>, namespace: Option<&str>, name: Option<&str>) -> Result<()> {
    let meta = obj
        .entry("metadata")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| ApiError::bad_request("metadata must be an object"))?;
    let mut fit = |field: &str, from_path: Option<&str>| -> Result<()> {
        let given = meta.get(field).and_then(Value::as_str).filter(|s| !s.is_empty());
        match (given, from_path) {
            (None, Some(p)) => {
                meta.insert(field.into(), json!(p));
                Ok(())
            }
            (Some(_), None) if field == "namespace" => Err(ApiError::bad_request(
                "metadata.namespace is set but the path has no namespace",
            )),
            (Some(g), Some(p)) if g != p => Err(ApiError::bad_request(format!(
                "metadata.{field} is {g:?} but the path says {p:?}"
            ))),
            _ => Ok(()),
        }
    };
    fit("namespace", namespace)?;
    fit("name", name)
}

async fn require_namespace(api: &Api, namespace: &str) -> Result<()> {
    let key = ResKey {
        kind: "Namespace".into(),
        namespace: None,
        name: namespace.into(),
    };
    match api.store.get(&key).await? {
        Some(_) => Ok(()),
        None => Err(ApiError::not_found(format!("namespace {namespace:?} not found"))),
    }
}

async fn create(api: &Api, kind: &Kind, namespace: Option<String>, body: &[u8]) -> Result<Response> {
    if kind.scope == Scope::Namespaced && namespace.is_none() {
        return Err(ApiError::method_not_allowed(format!(
            "{} lives in a namespace: POST to {}namespaces/{{namespace}}/{}",
            kind.kind,
            paths::PREFIX,
            kind.plural
        )));
    }
    let mut obj = read_body(body)?;
    place(&mut obj, namespace.as_deref(), None)?;
    // Status is written by the system, not on create.
    obj.remove("status");
    let obj = (kind.check)(Value::Object(obj))?;
    if let Some(ns) = &namespace {
        require_namespace(api, ns).await?;
    }
    let created = api.store.create(obj).await?;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

async fn list(api: &Api, kind: &Kind, namespace: Option<String>) -> Result<Response> {
    let listed = api
        .store
        .list(&StoreQuery {
            kind: kind.kind.into(),
            namespace,
        })
        .await?;
    Ok(Json(json!({
        "apiVersion": API_VERSION,
        "kind": format!("{}List", kind.kind),
        "metadata": { "revision": listed.revision.0.to_string() },
        "items": listed.items,
    }))
    .into_response())
}

/// Which part of a resource a PUT changes; the other part is kept as stored.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Everything but `status`.
    Spec,
    /// Only `status`.
    Status,
}

/// Replaces one part of a resource. With `metadata.revision` in the body the write applies
/// only to that revision (409 otherwise); without it, it applies to the current one.
async fn update(
    api: &Api,
    kind: &Kind,
    namespace: Option<String>,
    name: String,
    body: &[u8],
    part: Part,
) -> Result<Response> {
    let mut obj = read_body(body)?;
    place(&mut obj, namespace.as_deref(), Some(&name))?;
    let asked = revision_of(&Value::Object(obj.clone()));
    let key = key(kind, namespace, name);
    for _ in 0..UPDATE_RETRIES {
        let current = get(api, &key).await?;
        let merged = match part {
            Part::Spec => {
                let mut merged = obj.clone();
                match current.get("status") {
                    Some(status) => merged.insert("status".into(), status.clone()),
                    None => merged.remove("status"),
                };
                merged
            }
            Part::Status => {
                let mut merged = current.as_object().cloned().unwrap_or_default();
                match obj.get("status") {
                    Some(status) => merged.insert("status".into(), status.clone()),
                    None => merged.remove("status"),
                };
                merged
            }
        };
        let merged = (kind.check)(Value::Object(merged))?;
        let expect = asked.or_else(|| revision_of(&current));
        match api.store.update(merged, expect).await {
            Ok(updated) => return Ok(Json(updated).into_response()),
            // Changed between our read and write; read again unless the client pinned a revision.
            Err(StoreError::Conflict { .. }) if asked.is_none() => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "Conflict",
        format!("{key} kept changing; try again"),
    ))
}

async fn delete(
    api: &Api,
    kind: &Kind,
    namespace: Option<String>,
    name: String,
    expect: Option<Revision>,
) -> Result<Response> {
    if kind.kind == "Namespace" {
        for k in kinds::in_namespaces() {
            let listed = api
                .store
                .list(&StoreQuery {
                    kind: k.kind.into(),
                    namespace: Some(name.clone()),
                })
                .await?;
            if !listed.items.is_empty() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "NamespaceNotEmpty",
                    format!(
                        "namespace {name:?} still has {} resources; delete them first",
                        k.kind
                    ),
                ));
            }
        }
    }
    let deleted = api.store.delete(&key(kind, namespace, name), expect).await?;
    Ok(Json(deleted).into_response())
}

pub(crate) fn event(kind: &str, object: Value) -> Bytes {
    let mut line = serde_json::to_vec(&json!({ "type": kind, "object": object })).expect("JSON");
    line.push(b'\n');
    Bytes::from(line)
}

/// Streams changes as JSON lines: `{"type": "ADDED"|"MODIFIED"|"DELETED", "object": {...}}`.
/// Without `revision`, it first sends every current resource as `ADDED`. From a revision
/// whose history is gone it answers 410; if that happens mid-stream, the last line is an
/// `ERROR` event with the 410 body, and the client lists again. The watch cache serves it
/// when it can (see the `cache` module); otherwise it watches the store.
async fn watch(
    api: &Api,
    kind: &Kind,
    namespace: Option<String>,
    from: Option<Revision>,
) -> Result<Response> {
    let lines = match api.caches.subscribe(kind.kind, namespace.clone(), from) {
        Some(lines) => lines.boxed(),
        None => watch_store(api, kind, namespace, from).await?,
    };
    let body = lines
        .take_until(Box::pin(crate::stopping(api.stop.clone())))
        .map(Ok::<_, Infallible>);
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(body),
    )
        .into_response())
}

/// `/readyz`: 200 when the store answers and the server is not shutting down.
pub(crate) async fn ready(State(api): State<Arc<Api>>) -> Response {
    let probe = ResKey {
        kind: "Namespace".into(),
        namespace: None,
        name: "default".into(),
    };
    let probed = api.store.get(&probe).await;
    // Checked after the probe, so the answer holds when it is sent.
    if *api.stop.borrow() {
        return (StatusCode::SERVICE_UNAVAILABLE, "shutting down\n").into_response();
    }
    match probed {
        Ok(_) => (StatusCode::OK, "ok\n").into_response(),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, format!("{e}\n")).into_response(),
    }
}

/// A watch on the store itself, for when the cache cannot serve it.
async fn watch_store(
    api: &Api,
    kind: &Kind,
    namespace: Option<String>,
    from: Option<Revision>,
) -> Result<futures::stream::BoxStream<'static, Bytes>> {
    let q = StoreQuery {
        kind: kind.kind.into(),
        namespace,
    };
    let (initial, from) = match from {
        Some(rev) => (Vec::new(), rev),
        None => {
            let listed = api.store.list(&q).await?;
            (listed.items, listed.revision)
        }
    };
    let changes = api.store.watch(&q, from).await?;
    let initial = stream::iter(initial.into_iter().map(|obj| event("ADDED", obj)));
    // Ends right after an error, without waiting for the store's stream to end.
    let changes = stream::unfold(Some(changes), |changes| async move {
        let mut changes = changes?;
        match changes.next().await? {
            Ok(change) => {
                let kind = match change.kind {
                    ChangeKind::Added => "ADDED",
                    ChangeKind::Modified => "MODIFIED",
                    ChangeKind::Deleted => "DELETED",
                };
                Some((event(kind, change.object), Some(changes)))
            }
            Err(e) => Some((event("ERROR", ApiError::from(e).body()), None)),
        }
    });
    Ok(initial.chain(changes).boxed())
}
