//! The resource API: create, get, list, update, delete and watch over a ResourceStore, each
//! checked against RBAC first.
//!
//! What a denied request gets back depends on what the user may see:
//!
//! | Request | Denied with |
//! |---|---|
//! | inside a namespace the user may do nothing in | 404, as if it did not exist |
//! | inside a namespace the user may do something in | 403 |
//! | a cluster-wide resource the user may not read | 404 |
//! | anything else cluster-wide | 403 |
//! | a list or watch across namespaces, or of a cluster-wide kind | never: it holds only what the user may list |

use std::{collections::HashMap, convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{Query, State},
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use futures::{StreamExt, stream, stream::BoxStream};
use mola_parts::resource_store::{ChangeKind, Query as StoreQuery, ResKey, ResourceStore, StoreError};
use mola_types::{API_VERSION, FieldError, PolicyRule, Revision, Scope};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::{
    auth::{Access, Authn, Credential, Identity, TOKEN_GONE, User},
    cache::{Caches, Filter},
    error::ApiError,
    keys,
    kinds::{self, Kind},
    paths::{self, Target},
    rbac::{AUTHENTICATED, Ask, BUILTIN_ROLES, Grant, POLICY_KINDS, Policy},
    tokens::{self, TOKEN_KIND},
};

/// How often `update` retries when the stored object changed under a write that did not ask
/// for a revision.
const UPDATE_RETRIES: usize = 5;
/// How long a write to a role, binding, service account or token waits for the policy to
/// reflect it, so the change applies to the next request.
const POLICY_WAIT: Duration = Duration::from_secs(5);

pub(crate) struct Api {
    pub store: Arc<dyn ResourceStore>,
    pub caches: Caches,
    pub access: Access,
    /// Becomes `true` when the server shuts down; open watches end then.
    pub stop: watch::Receiver<bool>,
}

type Result<T> = std::result::Result<T, ApiError>;

/// The signed-in user of a request and the token they used.
#[derive(Clone)]
struct Who {
    identity: Identity,
    credential: String,
}

impl Who {
    fn user(&self) -> &User {
        &self.identity.user
    }
}

/// Entry point for every path under `/apis/core/v1/`.
pub(crate) async fn resources(
    State(api): State<Arc<Api>>,
    Extension(identity): Extension<Identity>,
    Extension(Credential(credential)): Extension<Credential>,
    method: Method,
    uri: Uri,
    Query(params): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let rest = uri.path().strip_prefix(paths::PREFIX).unwrap_or_default();
    let who = Who { identity, credential };
    match route(&api, &who, &method, rest, &params, &body).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn route(
    api: &Api,
    who: &Who,
    method: &Method,
    rest: &str,
    params: &HashMap<String, String>,
    body: &[u8],
) -> Result<Response> {
    if rest == "accessreviews" {
        return match *method {
            Method::POST => access_review(api, who.user(), body),
            _ => Err(ApiError::method_not_allowed("use POST on accessreviews")),
        };
    }
    let user = who.user();
    if rest == "apikeyreviews" {
        if *method != Method::POST {
            return Err(ApiError::method_not_allowed("use POST on apikeyreviews"));
        }
        let ask = Ask {
            verb: "create",
            resource: "apikeyreviews",
            namespace: None,
            name: None,
        };
        authorize(api, user, &ask, || ApiError::not_found("apikeyreviews"))?;
        return api_key_review(api, body).await;
    }
    let (kind, target) = paths::parse(rest)?;
    if kind.read_only && *method != Method::GET {
        return Err(ApiError::method_not_allowed(format!(
            "{} are written by the API server and can only be read",
            kind.plural
        )));
    }
    match (target, method.clone()) {
        (Target::Collection { namespace }, Method::GET) => {
            let watching = params.get("watch").is_some_and(|w| w == "true" || w == "1");
            let verb = if watching { "watch" } else { "list" };
            if let Some(ns) = namespace.as_deref() {
                let ask = Ask {
                    verb,
                    resource: kind.plural,
                    namespace: Some(ns),
                    name: None,
                };
                authorize(api, user, &ask, || missing_namespace(ns))?;
            }
            let grant = api.access.grant(user, verb, kind.plural)?;
            if watching {
                watch(api, who, kind, namespace, grant, revision_param(params)?).await
            } else {
                list(api, kind, namespace, &grant).await
            }
        }
        (Target::Collection { namespace }, Method::POST) => {
            let ask = Ask {
                verb: "create",
                resource: kind.plural,
                namespace: namespace.as_deref(),
                name: None,
            };
            authorize(api, user, &ask, || {
                missing_namespace(namespace.as_deref().unwrap_or_default())
            })?;
            create(api, user, kind, namespace, body).await
        }
        (Target::Item { namespace, name }, Method::GET) => {
            let key = key(kind, namespace, name);
            authorize(api, user, &item_ask(kind, "get", kind.plural, &key), || {
                not_found(&key)
            })?;
            Ok(Json(get(api, &key).await?).into_response())
        }
        (Target::Status { namespace, name }, Method::GET) => {
            let key = key(kind, namespace, name);
            let resource = format!("{}/status", kind.plural);
            authorize(api, user, &item_ask(kind, "get", &resource, &key), || {
                not_found(&key)
            })?;
            Ok(Json(get(api, &key).await?).into_response())
        }
        (Target::Item { namespace, name }, Method::PUT) => {
            let key = key(kind, namespace, name);
            authorize(api, user, &item_ask(kind, "update", kind.plural, &key), || {
                not_found(&key)
            })?;
            update(api, user, kind, key, body, Part::Spec).await
        }
        (Target::Status { namespace, name }, Method::PUT) => {
            let key = key(kind, namespace, name);
            let resource = format!("{}/status", kind.plural);
            authorize(api, user, &item_ask(kind, "update", &resource, &key), || {
                not_found(&key)
            })?;
            update(api, user, kind, key, body, Part::Status).await
        }
        (Target::Item { namespace, name }, Method::DELETE) => {
            let key = key(kind, namespace, name);
            authorize(api, user, &item_ask(kind, "delete", kind.plural, &key), || {
                not_found(&key)
            })?;
            delete(api, kind, key, revision_param(params)?).await
        }
        (Target::Tokens { namespace, name }, Method::POST) => {
            let key = key(kind, Some(namespace), name);
            let ask = item_ask(kind, "create", "serviceaccounts/tokens", &key);
            authorize(api, user, &ask, || not_found(&key))?;
            issue_token(api, &key, body).await
        }
        (Target::Tokens { namespace, name }, Method::GET) => {
            let key = key(kind, Some(namespace), name);
            let ask = item_ask(kind, "list", "serviceaccounts/tokens", &key);
            authorize(api, user, &ask, || not_found(&key))?;
            list_tokens(api, &key).await
        }
        (Target::Token { namespace, name, id }, Method::DELETE) => {
            let key = key(kind, Some(namespace), name);
            let ask = item_ask(kind, "delete", "serviceaccounts/tokens", &key);
            authorize(api, user, &ask, || not_found(&key))?;
            revoke_token(api, &key, &id).await
        }
        (Target::Collection { .. }, _) => {
            Err(ApiError::method_not_allowed("use GET or POST on a collection"))
        }
        (Target::Item { .. }, _) => Err(ApiError::method_not_allowed(
            "use GET, PUT or DELETE on a resource",
        )),
        (Target::Status { .. }, _) => Err(ApiError::method_not_allowed("use GET or PUT on status")),
        (Target::Tokens { .. }, _) => Err(ApiError::method_not_allowed("use GET or POST on tokens")),
        (Target::Token { .. }, _) => Err(ApiError::method_not_allowed("use DELETE on a token")),
    }
}

fn key(kind: &Kind, namespace: Option<String>, name: String) -> ResKey {
    ResKey {
        kind: kind.kind.into(),
        namespace,
        name,
    }
}

fn not_found(key: &ResKey) -> ApiError {
    ApiError::not_found(format!("{key} not found"))
}

fn missing_namespace(namespace: &str) -> ApiError {
    ApiError::not_found(format!("namespace {namespace:?} not found"))
}

/// Where RBAC places an object: a Namespace is in its own namespace.
fn rbac_namespace<'a>(kind: &Kind, namespace: Option<&'a str>, name: &'a str) -> Option<&'a str> {
    if kind.kind == "Namespace" {
        Some(name)
    } else {
        namespace
    }
}

fn item_ask<'a>(kind: &Kind, verb: &'a str, resource: &'a str, key: &'a ResKey) -> Ask<'a> {
    Ask {
        verb,
        resource,
        namespace: rbac_namespace(kind, key.namespace.as_deref(), &key.name),
        name: Some(&key.name),
    }
}

/// Allows `ask` or fails with 404 (`hidden` gives the error) or 403, as in the module docs.
fn authorize(api: &Api, user: &User, ask: &Ask, hidden: impl FnOnce() -> ApiError) -> Result<()> {
    if api.access.allowed(user, ask)? {
        return Ok(());
    }
    let is_hidden = match (ask.namespace, ask.name) {
        (Some(ns), _) => !api.access.sees(user, ns)?,
        (None, Some(name)) if ask.verb != "create" => {
            let read = Ask {
                verb: "get",
                resource: ask.resource.split('/').next().unwrap_or(ask.resource),
                namespace: None,
                name: Some(name),
            };
            !api.access.allowed(user, &read)?
        }
        (None, _) => false,
    };
    if is_hidden {
        return Err(hidden());
    }
    let what = match ask.name {
        Some(name) => format!("{} {name:?}", ask.resource),
        None => ask.resource.to_owned(),
    };
    let place = match ask.namespace {
        Some(ns) => format!(" in namespace {ns:?}"),
        None => String::new(),
    };
    Err(ApiError::forbidden(format!(
        "user {:?} may not {} {what}{place}",
        user.name, ask.verb
    )))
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
    api.store.get(key).await?.ok_or_else(|| not_found(key))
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
        None => Err(missing_namespace(namespace)),
    }
}

fn rules_in(obj: &Value) -> Vec<PolicyRule> {
    serde_json::from_value(obj["spec"]["rules"].clone()).unwrap_or_default()
}

/// Writing a role or binding must not give more than the writer holds, unless the writer
/// may `escalate` (roles) or `bind` (the bound role), as in Kubernetes.
fn check_escalation(api: &Api, user: &User, kind: &Kind, obj: &Value) -> Result<()> {
    let namespace = obj["metadata"]["namespace"].as_str();
    let name = obj["metadata"]["name"].as_str().unwrap_or_default();
    let ok = match kind.kind {
        "Role" | "ClusterRole" => {
            let escalate = Ask {
                verb: "escalate",
                resource: kind.plural,
                namespace,
                name: Some(name),
            };
            api.access.allowed(user, &escalate)? || api.access.covers(user, &rules_in(obj), namespace)?
        }
        "RoleBinding" | "ClusterRoleBinding" => {
            let role_kind = obj["spec"]["roleRef"]["kind"].as_str().unwrap_or_default();
            let role_name = obj["spec"]["roleRef"]["name"].as_str().unwrap_or_default();
            let bind = Ask {
                verb: "bind",
                resource: if role_kind == "Role" {
                    "roles"
                } else {
                    "clusterroles"
                },
                namespace,
                name: Some(role_name),
            };
            api.access.allowed(user, &bind)?
                || match api.access.policy().rules_of(role_kind, role_name, namespace) {
                    Some(rules) => api.access.covers(user, rules, namespace)?,
                    // An unknown role can only be bound with `bind`.
                    None => false,
                }
        }
        _ => true,
    };
    if ok {
        return Ok(());
    }
    let (needs, verb) = if kind.kind.ends_with("Binding") {
        ("the bound role's permissions", "bind")
    } else {
        ("its permissions", "escalate")
    };
    Err(ApiError::forbidden(format!(
        "user {:?} may not give permissions they do not hold: {} {name:?} needs {needs}, or `{verb}` on it",
        user.name, kind.kind
    )))
}

fn check_builtin(kind: &Kind, name: &str) -> Result<()> {
    if kind.kind == "ClusterRole" && BUILTIN_ROLES.contains(&name) {
        return Err(ApiError::forbidden(format!(
            "ClusterRole {name:?} is built in and cannot be changed or deleted"
        )));
    }
    Ok(())
}

/// Waits until the policy reflects a write: the object at `revision`, or gone when `None`.
async fn reflected(api: &Api, kind: &str, namespace: Option<&str>, name: &str, revision: Option<Revision>) {
    if !POLICY_KINDS.contains(&kind) {
        return;
    }
    let mut policy = api.access.policy_changes();
    let done = |p: &Arc<Policy>| match (revision, p.revision(kind, namespace, name)) {
        (Some(want), Some(have)) => have >= want,
        (None, None) => true,
        _ => false,
    };
    if tokio::time::timeout(POLICY_WAIT, policy.wait_for(done))
        .await
        .is_err()
    {
        tracing::warn!(
            kind,
            ?namespace,
            name,
            "the policy did not catch up with a write in time"
        );
    }
}

async fn create(
    api: &Api,
    user: &User,
    kind: &Kind,
    namespace: Option<String>,
    body: &[u8],
) -> Result<Response> {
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
    check_escalation(api, user, kind, &obj)?;
    if let Some(ns) = &namespace {
        require_namespace(api, ns).await?;
    }
    if kind.kind == "ApiKey" {
        return create_api_key(api, obj).await;
    }
    let created = api.store.create(obj).await?;
    let name = created["metadata"]["name"].as_str().unwrap_or_default();
    let ns = created["metadata"]["namespace"].as_str();
    reflected(api, kind.kind, ns, name, revision_of(&created)).await;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

/// Creates an ApiKey with a new key, stores the key's hash, and returns the ApiKey with the
/// key as `key`: the only time it is shown. If the hash cannot be stored, the ApiKey is
/// deleted again, so no ApiKey is left whose key cannot work.
async fn create_api_key(api: &Api, mut obj: Value) -> Result<Response> {
    let key = keys::new_key();
    obj["status"] = json!({ "maskedKey": keys::mask(&key) });
    let mut created = api.store.create(obj).await?;
    let namespace = created["metadata"]["namespace"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let name = created["metadata"]["name"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let uid = created["metadata"]["uid"].as_str().unwrap_or_default();
    let stored = keys::hash_object(&namespace, &name, uid, &key);
    let saved = match api.store.create(stored.clone()).await {
        // Left behind by an ApiKey of the same name whose deletion stopped half way.
        Err(StoreError::AlreadyExists(_)) => api.store.update(stored, None).await,
        other => other,
    };
    if let Err(e) = saved {
        let key = ResKey {
            kind: "ApiKey".into(),
            namespace: Some(namespace),
            name,
        };
        if let Err(undo) = api.store.delete(&key, revision_of(&created)).await {
            tracing::warn!(%key, error = %undo, "could not delete an ApiKey whose key hash was not stored");
        }
        return Err(e.into());
    }
    created["key"] = json!(key);
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

/// `POST apikeyreviews`: whether a key works, and whose it is.
///
/// ```json
/// {"key": "mola_ak_..."}
/// ```
///
/// The answer's `status` has `authenticated`; with the ApiKey found, `apiKey` (its
/// namespace, name and uid) and its `spec`; when not authenticated, `reason`. It reads the
/// store, so the dispatcher checks keys against the watched `apikeyhashes` instead.
async fn api_key_review(api: &Api, body: &[u8]) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Review {
        key: String,
    }
    let review: Review = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request(format!("expected {{\"key\": \"mola_ak_...\"}}: {e}")))?;
    let status = key_status(api, &review.key).await?;
    Ok(Json(json!({
        "apiVersion": API_VERSION,
        "kind": "ApiKeyReview",
        "status": status,
    }))
    .into_response())
}

async fn key_status(api: &Api, key: &str) -> Result<Value> {
    let denied = |reason: &str| json!({ "authenticated": false, "reason": reason });
    if !keys::well_formed(key) {
        return Ok(denied("not an ApiKey key: expected mola_ak_ and 64 hex digits"));
    }
    let sha256 = tokens::hash(key);
    let hashes = api
        .store
        .list(&StoreQuery {
            kind: keys::HASH_KIND.into(),
            namespace: None,
        })
        .await?;
    let Some(found) = hashes
        .items
        .iter()
        .find(|h| h["spec"]["sha256"] == sha256.as_str())
    else {
        return Ok(denied("unknown key"));
    };
    let api_key = ResKey {
        kind: "ApiKey".into(),
        namespace: found["metadata"]["namespace"].as_str().map(Into::into),
        name: found["metadata"]["name"].as_str().unwrap_or_default().into(),
    };
    let current = api.store.get(&api_key).await?;
    let Some(current) = current.filter(|k| k["metadata"]["uid"] == found["spec"]["apiKeyUid"]) else {
        return Ok(denied("unknown key: its ApiKey was deleted"));
    };
    let mut status = json!({
        "authenticated": true,
        "apiKey": {
            "namespace": api_key.namespace,
            "name": api_key.name,
            "uid": current["metadata"]["uid"],
        },
        "spec": current["spec"],
    });
    let expires = current["spec"]["expiresAt"]
        .as_str()
        .and_then(|t| t.parse::<jiff::Timestamp>().ok());
    if let Some(t) = expires.filter(|t| *t <= jiff::Timestamp::now()) {
        status["authenticated"] = json!(false);
        status["reason"] = json!(format!("the key expired at {t}"));
    }
    Ok(status)
}

/// The namespace RBAC sees an object in, from the object.
fn object_namespace<'a>(kind: &Kind, obj: &'a Value) -> Option<&'a str> {
    rbac_namespace(
        kind,
        obj["metadata"]["namespace"].as_str(),
        obj["metadata"]["name"].as_str().unwrap_or_default(),
    )
}

async fn list(api: &Api, kind: &Kind, namespace: Option<String>, grant: &Grant) -> Result<Response> {
    let mut listed = api
        .store
        .list(&StoreQuery {
            kind: kind.kind.into(),
            namespace,
        })
        .await?;
    listed.items.retain(|o| grant.covers(object_namespace(kind, o)));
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
    user: &User,
    kind: &Kind,
    key: ResKey,
    body: &[u8],
    part: Part,
) -> Result<Response> {
    check_builtin(kind, &key.name)?;
    let mut obj = read_body(body)?;
    place(&mut obj, key.namespace.as_deref(), Some(&key.name))?;
    let asked = revision_of(&Value::Object(obj.clone()));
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
        if kind.kind.ends_with("Binding") && merged["spec"]["roleRef"] != current["spec"]["roleRef"] {
            return Err(ApiError::invalid(
                "spec.roleRef cannot change",
                vec![FieldError {
                    field: "spec.roleRef".into(),
                    message: "cannot change; delete the binding and create it again".into(),
                }],
            ));
        }
        check_escalation(api, user, kind, &merged)?;
        let expect = asked.or_else(|| revision_of(&current));
        match api.store.update(merged, expect).await {
            Ok(updated) => {
                let ns = key.namespace.as_deref();
                reflected(api, kind.kind, ns, &key.name, revision_of(&updated)).await;
                return Ok(Json(updated).into_response());
            }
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

async fn delete(api: &Api, kind: &Kind, key: ResKey, expect: Option<Revision>) -> Result<Response> {
    check_builtin(kind, &key.name)?;
    if kind.kind == "Namespace" {
        for k in kinds::in_namespaces() {
            let listed = api
                .store
                .list(&StoreQuery {
                    kind: k.kind.into(),
                    namespace: Some(key.name.clone()),
                })
                .await?;
            if !listed.items.is_empty() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "NamespaceNotEmpty",
                    format!(
                        "namespace {:?} still has {} resources; delete them first",
                        key.name, k.kind
                    ),
                ));
            }
        }
    }
    let deleted = api.store.delete(&key, expect).await?;
    match kind.kind {
        "ServiceAccount" => {
            let ns = key.namespace.as_deref().unwrap_or_default();
            delete_tokens(api, ns, Some(&key.name)).await?;
        }
        "ApiKey" => {
            let hash = ResKey {
                kind: keys::HASH_KIND.into(),
                ..key.clone()
            };
            match api.store.delete(&hash, None).await {
                Ok(_) | Err(StoreError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        // Tokens and key hashes left behind by deletions that stopped half way.
        "Namespace" => {
            delete_tokens(api, &key.name, None).await?;
            delete_all(api, keys::HASH_KIND, &key.name).await?;
        }
        _ => {}
    }
    reflected(api, kind.kind, key.namespace.as_deref(), &key.name, None).await;
    Ok(Json(deleted).into_response())
}

/// Deletes every object of `kind` in `namespace`.
async fn delete_all(api: &Api, kind: &str, namespace: &str) -> Result<()> {
    let listed = api
        .store
        .list(&StoreQuery {
            kind: kind.into(),
            namespace: Some(namespace.into()),
        })
        .await?;
    for obj in listed.items {
        let key = ResKey {
            kind: kind.into(),
            namespace: Some(namespace.into()),
            name: obj["metadata"]["name"].as_str().unwrap_or_default().into(),
        };
        match api.store.delete(&key, None).await {
            Ok(_) | Err(StoreError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Deletes the tokens of one service account, or of every one in a namespace.
async fn delete_tokens(api: &Api, namespace: &str, service_account: Option<&str>) -> Result<()> {
    let listed = api
        .store
        .list(&StoreQuery {
            kind: TOKEN_KIND.into(),
            namespace: Some(namespace.into()),
        })
        .await?;
    for t in listed.items {
        if service_account.is_some_and(|sa| !tokens::belongs_to(&t, sa)) {
            continue;
        }
        let key = ResKey {
            kind: TOKEN_KIND.into(),
            namespace: Some(namespace.into()),
            name: t["metadata"]["name"].as_str().unwrap_or_default().into(),
        };
        match api.store.delete(&key, None).await {
            Ok(_) | Err(StoreError::NotFound(_)) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

async fn issue_token(api: &Api, account: &ResKey, body: &[u8]) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Asked {
        expires_at: Option<jiff::Timestamp>,
    }
    let sa = get(api, account).await?;
    let expires_at = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        let asked: Asked = serde_json::from_slice(body).map_err(|e| {
            ApiError::bad_request(format!("expected {{\"expiresAt\": \"<time>\"}} or no body: {e}"))
        })?;
        if asked.expires_at.is_some_and(|t| t <= jiff::Timestamp::now()) {
            return Err(ApiError::invalid(
                "expiresAt is not in the future",
                vec![FieldError {
                    field: "expiresAt".into(),
                    message: "must be in the future".into(),
                }],
            ));
        }
        asked.expires_at
    };
    let namespace = account.namespace.as_deref().unwrap_or_default();
    let uid = sa["metadata"]["uid"].as_str().unwrap_or_default();
    let (stored, token) = tokens::issue(namespace, &account.name, uid, expires_at);
    let created = api.store.create(stored).await?;
    let id = created["metadata"]["name"].as_str().unwrap_or_default();
    reflected(api, TOKEN_KIND, Some(namespace), id, revision_of(&created)).await;
    let mut out = tokens::public(&created);
    out["token"] = json!(token);
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

async fn list_tokens(api: &Api, account: &ResKey) -> Result<Response> {
    let sa = get(api, account).await?;
    let listed = api
        .store
        .list(&StoreQuery {
            kind: TOKEN_KIND.into(),
            namespace: account.namespace.clone(),
        })
        .await?;
    let items: Vec<Value> = listed
        .items
        .iter()
        // The uid tells the account apart from an earlier one of the same name.
        .filter(|t| t["spec"]["serviceAccountUid"] == sa["metadata"]["uid"])
        .map(tokens::public)
        .collect();
    Ok(Json(json!({
        "apiVersion": API_VERSION,
        "kind": "ServiceAccountTokenList",
        "metadata": { "revision": listed.revision.0.to_string() },
        "items": items,
    }))
    .into_response())
}

async fn revoke_token(api: &Api, account: &ResKey, id: &str) -> Result<Response> {
    let key = ResKey {
        kind: TOKEN_KIND.into(),
        namespace: account.namespace.clone(),
        name: id.into(),
    };
    let stored = api
        .store
        .get(&key)
        .await?
        .filter(|t| tokens::belongs_to(t, &account.name))
        .ok_or_else(|| not_found(&key))?;
    api.store.delete(&key, None).await?;
    reflected(api, TOKEN_KIND, key.namespace.as_deref(), id, None).await;
    Ok(Json(tokens::public(&stored)).into_response())
}

/// `POST accessreviews`: whether the caller, or with `user` someone else, may do something.
///
/// ```json
/// {"verb": "create", "resource": "models", "namespace": "team", "name": "m", "user": "bob", "groups": ["dev"]}
/// ```
///
/// Only `verb` and `resource` are required. Asking about someone else needs `create` on
/// `accessreviews`.
fn access_review(api: &Api, caller: &User, body: &[u8]) -> Result<Response> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Review {
        verb: String,
        resource: String,
        #[serde(default)]
        namespace: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        groups: Vec<String>,
    }
    let review: Review = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request(format!("not an access review: {e}")))?;
    let subject = match &review.user {
        Some(name) => {
            let ask = Ask {
                verb: "create",
                resource: "accessreviews",
                namespace: None,
                name: None,
            };
            if !api.access.allowed(caller, &ask)? {
                return Err(ApiError::forbidden(format!(
                    "user {:?} may not ask about other users' permissions",
                    caller.name
                )));
            }
            let mut groups = review.groups.clone();
            groups.push(AUTHENTICATED.to_owned());
            User {
                name: name.clone(),
                groups,
            }
        }
        None if !review.groups.is_empty() => {
            return Err(ApiError::bad_request("groups need a user"));
        }
        None => caller.clone(),
    };
    let ask = Ask {
        verb: &review.verb,
        resource: &review.resource,
        namespace: review.namespace.as_deref(),
        name: review.name.as_deref(),
    };
    let allowed = api.access.allowed(&subject, &ask)?;
    let mut spec = json!({ "verb": review.verb, "resource": review.resource, "user": subject.name });
    if let Some(ns) = &review.namespace {
        spec["namespace"] = json!(ns);
    }
    if let Some(name) = &review.name {
        spec["name"] = json!(name);
    }
    Ok(Json(json!({
        "apiVersion": API_VERSION,
        "kind": "AccessReview",
        "spec": spec,
        "status": { "allowed": allowed },
    }))
    .into_response())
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
///
/// It sends only what the user could list when it started, and ends with an `ERROR` line
/// as soon as that changes: 401 when the token stops working, 403 when the user may no
/// longer watch what it covers, and 410 when they may watch less of it than before.
async fn watch(
    api: &Api,
    who: &Who,
    kind: &'static Kind,
    namespace: Option<String>,
    grant: Grant,
    from: Option<Revision>,
) -> Result<Response> {
    let filter: Filter = {
        let grant = grant.clone();
        let only = namespace.clone();
        Arc::new(move |ns: Option<&str>, name: &str| {
            (only.is_none() || ns == only.as_deref()) && grant.covers(rbac_namespace(kind, ns, name))
        })
    };
    let lines = match api.caches.subscribe(kind.kind, filter.clone(), from) {
        Some(lines) => lines.boxed(),
        None => watch_store(api, kind, namespace.clone(), filter, from).await?,
    };
    let lines = guard(
        lines,
        api.access.clone(),
        who.clone(),
        kind.plural,
        namespace,
        grant,
    );
    let body = lines
        .take_until(Box::pin(crate::stopping(api.stop.clone())))
        .map(Ok::<_, Infallible>);
    Ok((
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(body),
    )
        .into_response())
}

fn error_line(status: StatusCode, reason: &'static str, message: &str) -> Bytes {
    event("ERROR", ApiError::new(status, reason, message).body())
}

/// An open watch that checks its user again whenever access may have changed.
struct Guard {
    lines: BoxStream<'static, Bytes>,
    access: Access,
    who: Who,
    resource: &'static str,
    /// The one namespace the watch covers, if it covers one.
    scope: Option<String>,
    /// Where the user could watch when it started.
    grant: Grant,
    policy: crate::rbac::Shared,
    files: watch::Receiver<u64>,
    /// Whether `policy` and `files` can still change.
    policy_open: bool,
    files_open: bool,
    done: bool,
}

impl Guard {
    /// The last line to send, if access changed so that the watch must end.
    fn recheck(&self) -> Option<Bytes> {
        let user = match self.access.authenticate(&self.who.credential) {
            Authn::Known(id) => id.user,
            Authn::Unknown => {
                return Some(error_line(StatusCode::UNAUTHORIZED, "Unauthorized", TOKEN_GONE));
            }
            Authn::NotReady => return None,
        };
        let now = self.access.grant(&user, "watch", self.resource).ok()?;
        let lost = match &self.scope {
            Some(ns) => !now.covers(Some(ns)),
            None => now.is_empty(),
        };
        if lost {
            return Some(error_line(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "the permission to watch this was removed",
            ));
        }
        if self.scope.is_none() && !now.includes(&self.grant) {
            return Some(error_line(
                StatusCode::GONE,
                "Expired",
                "permissions changed and this watch may cover less now; list again",
            ));
        }
        None
    }

    async fn next(&mut self) -> Option<Bytes> {
        if self.done {
            return None;
        }
        let expires = self.who.identity.expires_at;
        loop {
            let expiry = async {
                match expires {
                    Some(t) => {
                        let left = Duration::try_from(t.duration_since(jiff::Timestamp::now()))
                            .unwrap_or(Duration::ZERO);
                        tokio::time::sleep(left).await;
                    }
                    None => std::future::pending().await,
                }
            };
            let changed = tokio::select! {
                line = self.lines.next() => return line,
                r = self.policy.changed(), if self.policy_open => {
                    self.policy_open = r.is_ok();
                    r.is_ok()
                }
                r = self.files.changed(), if self.files_open => {
                    self.files_open = r.is_ok();
                    r.is_ok()
                }
                () = expiry => {
                    self.done = true;
                    return Some(error_line(StatusCode::UNAUTHORIZED, "Unauthorized", "the token expired"));
                }
            };
            if changed && let Some(last) = self.recheck() {
                self.done = true;
                return Some(last);
            }
        }
    }
}

fn guard(
    lines: BoxStream<'static, Bytes>,
    access: Access,
    who: Who,
    resource: &'static str,
    scope: Option<String>,
    grant: Grant,
) -> BoxStream<'static, Bytes> {
    let mut policy = access.policy_changes();
    policy.borrow_and_update();
    let mut files = access.file_changes();
    files.borrow_and_update();
    let g = Guard {
        lines,
        access,
        who,
        resource,
        scope,
        grant,
        policy,
        files,
        policy_open: true,
        files_open: true,
        done: false,
    };
    stream::unfold(g, |mut g| async move {
        let line = g.next().await?;
        Some((line, g))
    })
    .boxed()
}

/// `/readyz`: 200 when the store answers, permissions are loaded, and the server is not
/// shutting down.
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
    if let Err(e) = probed {
        return (StatusCode::SERVICE_UNAVAILABLE, format!("{e}\n")).into_response();
    }
    if !api.access.policy().ready {
        return (StatusCode::SERVICE_UNAVAILABLE, "permissions are still loading\n").into_response();
    }
    (StatusCode::OK, "ok\n").into_response()
}

/// A watch on the store itself, for when the cache cannot serve it.
async fn watch_store(
    api: &Api,
    kind: &Kind,
    namespace: Option<String>,
    filter: Filter,
    from: Option<Revision>,
) -> Result<BoxStream<'static, Bytes>> {
    let q = StoreQuery {
        kind: kind.kind.into(),
        namespace,
    };
    let keep = move |obj: &Value| {
        filter(
            obj["metadata"]["namespace"].as_str(),
            obj["metadata"]["name"].as_str().unwrap_or_default(),
        )
    };
    let (initial, from) = match from {
        Some(rev) => (Vec::new(), rev),
        None => {
            let listed = api.store.list(&q).await?;
            (listed.items, listed.revision)
        }
    };
    let changes = api.store.watch(&q, from).await?;
    let initial: Vec<Bytes> = initial
        .into_iter()
        .filter(|o| keep(o))
        .map(|obj| event("ADDED", obj))
        .collect();
    // Ends right after an error, without waiting for the store's stream to end.
    let changes = stream::unfold(Some(changes), move |changes| {
        let keep = keep.clone();
        async move {
            let mut changes = changes?;
            loop {
                match changes.next().await? {
                    Ok(change) if !keep(&change.object) => continue,
                    Ok(change) => {
                        let kind = match change.kind {
                            ChangeKind::Added => "ADDED",
                            ChangeKind::Modified => "MODIFIED",
                            ChangeKind::Deleted => "DELETED",
                        };
                        return Some((event(kind, change.object), Some(changes)));
                    }
                    Err(e) => return Some((event("ERROR", ApiError::from(e).body()), None)),
                }
            }
        }
    });
    Ok(stream::iter(initial).chain(changes).boxed())
}
