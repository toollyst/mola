//! Helpers shared by the API server tests.
#![allow(dead_code, reason = "each test file uses a different subset")]

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use mola_apiserver::{Admins, App, Options, Tokens, WatchCache, ensure_defaults};
use mola_fakes::MemStore;
use mola_parts::resource_store::{ChangeStream, Listed, Query, ResKey, ResourceStore, StoreError};
use mola_types::Revision;
use serde_json::{Value, json};
use tower::ServiceExt;

pub const TOKEN: &str = "t0ken";
pub const PREFIX: &str = "/apis/core/v1";

/// `TOKEN`, for user `alice`.
pub fn tokens() -> Tokens {
    Tokens::fixed([(TOKEN, "alice")])
}

/// `alice` is an admin, so tests that are not about permissions are not stopped by them.
pub fn options() -> Options {
    Options {
        admins: Admins::new(["alice"]).unwrap(),
        ..Options::default()
    }
}

/// An app over an in-memory store with one token, `TOKEN`, for admin `alice`.
pub fn app() -> Api {
    app_with(Arc::new(MemStore::new()))
}

pub fn app_with(store: Arc<dyn ResourceStore>) -> Api {
    app_with_cache(store, &WatchCache::default())
}

pub fn app_with_cache(store: Arc<dyn ResourceStore>, cache: &WatchCache) -> Api {
    let options = Options {
        watch_cache: cache.clone(),
        ..options()
    };
    let app = App::new(store, tokens(), options);
    Api { router: app.router() }
}

/// An app whose watches go straight to the store.
pub fn app_without_cache(store: Arc<dyn ResourceStore>) -> Api {
    app_with_cache(
        store,
        &WatchCache {
            enabled: false,
            ..WatchCache::default()
        },
    )
}

/// Waits until `/readyz` says 200: the store answers and permissions are loaded.
pub async fn wait_ready(api: &Api) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let (status, _) = api.send(request(Method::GET, "/readyz", None, None)).await;
            if status == StatusCode::OK {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("not ready within 10s");
}

/// The collection of every kind, across namespaces.
pub const COLLECTIONS: [&str; 4] = ["/namespaces", "/providers", "/models", "/apikeys"];

/// Waits until the watch cache serves every kind: a watch then opens no store watch.
pub async fn wait_for_cache(api: &Api, store: &Flaky) {
    tokio::time::timeout(Duration::from_secs(10), async {
        for path in COLLECTIONS {
            loop {
                let before = store.watch_calls();
                drop(api.watch(&format!("{path}?watch=true")).await);
                if store.watch_calls() == before {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    })
    .await
    .expect("the watch cache was not ready within 10s");
}

/// Sends requests to a router without a socket.
#[derive(Clone)]
pub struct Api {
    pub router: Router,
}

impl Api {
    pub async fn send(&self, req: Request<Body>) -> (StatusCode, Value) {
        let res = self.router.clone().oneshot(req).await.expect("infallible");
        let status = res.status();
        let bytes = res.into_body().collect().await.expect("body").to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        (status, value)
    }

    /// A request with `token`, under `/apis/core/v1`.
    pub async fn call_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.send(request(method, &format!("{PREFIX}{path}"), Some(token), body))
            .await
    }

    /// The status of a request with `token`, without reading the body: also for watches.
    pub async fn status_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> StatusCode {
        let req = request(method, &format!("{PREFIX}{path}"), Some(token), body);
        self.router
            .clone()
            .oneshot(req)
            .await
            .expect("infallible")
            .status()
    }

    /// A request with the test token, under `/apis/core/v1`.
    pub async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(request(method, &format!("{PREFIX}{path}"), Some(TOKEN), body))
            .await
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, None).await
    }

    pub async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(body)).await
    }

    pub async fn put(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PUT, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> (StatusCode, Value) {
        self.call(Method::DELETE, path, None).await
    }

    /// Creates `obj` at `path` and returns what the server stored; panics unless 201.
    pub async fn create(&self, path: &str, obj: Value) -> Value {
        let (status, body) = self.post(path, obj).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }

    /// Opens a watch and returns a reader over its JSON lines.
    pub async fn watch(&self, path: &str) -> Lines {
        self.watch_as(TOKEN, path).await
    }

    /// Opens a watch with `token`.
    pub async fn watch_as(&self, token: &str, path: &str) -> Lines {
        let req = request(Method::GET, &format!("{PREFIX}{path}"), Some(token), None);
        let res = self.router.clone().oneshot(req).await.expect("infallible");
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()[header::CONTENT_TYPE], "application/x-ndjson");
        Lines {
            body: res.into_body(),
            buf: Vec::new(),
        }
    }
}

pub fn request(method: Method, uri: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let body = match body {
        Some(v) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    req.body(body).expect("request")
}

/// JSON lines from a streaming response.
pub struct Lines {
    body: Body,
    buf: Vec<u8>,
}

impl Lines {
    /// The next line, or `None` when the stream ended. Panics after 5 seconds.
    pub async fn next(&mut self) -> Option<Value> {
        tokio::time::timeout(Duration::from_secs(5), self.read())
            .await
            .expect("no watch event within 5s")
    }

    /// Asserts that no line arrives for a short while.
    pub async fn quiet(&mut self) {
        if let Ok(line) = tokio::time::timeout(Duration::from_millis(200), self.read()).await {
            panic!("unexpected watch line: {line:?}");
        }
    }

    async fn read(&mut self) -> Option<Value> {
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=i).collect();
                return Some(serde_json::from_slice(&line).expect("JSON line"));
            }
            match self.body.frame().await {
                Some(frame) => {
                    if let Ok(data) = frame.expect("body frame").into_data() {
                        self.buf.extend_from_slice(&data);
                    }
                }
                None => {
                    assert!(self.buf.is_empty(), "stream ended inside a line");
                    return None;
                }
            }
        }
    }
}

pub fn namespace(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "Namespace",
        "metadata": { "name": name },
        "spec": {},
    })
}

pub fn provider(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "Provider",
        "metadata": { "name": name },
        "spec": { "format": "openai", "baseUrl": "https://llm.example.com/v1" },
    })
}

pub fn model(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "Model",
        "metadata": { "name": name },
        "spec": {
            "task": "chat",
            "targets": [{ "provider": { "name": "upstream", "model": "small-1" } }],
        },
    })
}

pub fn api_key(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "ApiKey",
        "metadata": { "name": name },
        "spec": { "models": ["*"] },
    })
}

/// The `metadata.revision` of an object.
pub fn revision(obj: &Value) -> u64 {
    obj["metadata"]["revision"]
        .as_str()
        .and_then(|r| r.parse().ok())
        .unwrap_or_else(|| panic!("no revision in {obj}"))
}

/// The names of a list's items, in order.
pub fn names(list: &Value) -> Vec<String> {
    list["items"]
        .as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .map(|o| o["metadata"]["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// A MemStore that can slow down or fail on request, to test what the server does then.
#[derive(Default)]
pub struct Flaky {
    pub inner: MemStore,
    /// The next `get` of a resource with this name reads, then waits until `release` is
    /// notified before returning what it read.
    pub hold: std::sync::Mutex<Option<String>>,
    /// Notified when a held `get` starts.
    pub held: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    /// Every call fails with `Unavailable`.
    pub down: std::sync::atomic::AtomicBool,
    /// Watch streams end with this error after the store's own changes.
    pub watch_error: std::sync::Mutex<Option<StoreError>>,
    /// `watch` fails with `Unavailable`; the rest works.
    pub no_watch: std::sync::atomic::AtomicBool,
    /// `list` and `watch` of this kind fail with `Unavailable`.
    pub broken_kind: std::sync::Mutex<Option<String>>,
    /// `create` of this kind fails with `Unavailable`.
    pub broken_create: std::sync::Mutex<Option<String>>,
    /// Calls of `watch` and `list`, failed ones included.
    pub watches: std::sync::atomic::AtomicUsize,
    pub lists: std::sync::atomic::AtomicUsize,
}

impl Flaky {
    pub fn watch_calls(&self) -> usize {
        self.watches.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn list_calls(&self) -> usize {
        self.lists.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn check_kind(&self, q: &Query) -> Result<(), StoreError> {
        if self.broken_kind.lock().unwrap().as_deref() == Some(q.kind.as_str()) {
            return Err(StoreError::Unavailable(format!("{} is broken", q.kind)));
        }
        Ok(())
    }

    fn check(&self) -> Result<(), StoreError> {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Unavailable("connection refused".into()));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ResourceStore for Flaky {
    async fn create(&self, obj: Value) -> Result<Value, StoreError> {
        self.check()?;
        if let Some(kind) = self.broken_create.lock().unwrap().as_deref()
            && obj["kind"] == kind
        {
            return Err(StoreError::Unavailable(format!("cannot create {kind}")));
        }
        self.inner.create(obj).await
    }

    async fn get(&self, key: &ResKey) -> Result<Option<Value>, StoreError> {
        self.check()?;
        let held = {
            let mut hold = self.hold.lock().unwrap();
            let held = hold.as_deref() == Some(key.name.as_str());
            if held {
                *hold = None;
            }
            held
        };
        let got = self.inner.get(key).await;
        if held {
            self.held.notify_one();
            self.release.notified().await;
        }
        got
    }

    async fn list(&self, q: &Query) -> Result<Listed, StoreError> {
        self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.check()?;
        self.check_kind(q)?;
        self.inner.list(q).await
    }

    async fn update(&self, obj: Value, expect: Option<Revision>) -> Result<Value, StoreError> {
        self.check()?;
        self.inner.update(obj, expect).await
    }

    async fn delete(&self, key: &ResKey, expect: Option<Revision>) -> Result<Value, StoreError> {
        self.check()?;
        self.inner.delete(key, expect).await
    }

    async fn watch(&self, q: &Query, from: Revision) -> Result<ChangeStream, StoreError> {
        use futures::StreamExt;
        self.watches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.check()?;
        self.check_kind(q)?;
        if self.no_watch.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::Unavailable("watch refused".into()));
        }
        let changes = self.inner.watch(q, from).await?;
        match self.watch_error.lock().unwrap().clone() {
            // The error comes after one change.
            Some(e) => Ok(changes
                .take(1)
                .chain(futures::stream::once(async move { Err(e) }))
                .chain(futures::stream::pending())
                .boxed()),
            None => Ok(changes),
        }
    }
}

/// Users with a token each; the token is the user's name. `dana` is in group `dev`.
pub const USERS: &[&str] = &[
    "alice",
    "root",
    "admin-user",
    "edit-user",
    "view-user",
    "nobody",
    "binder",
    "escalator",
    "maker",
    "crb",
];

pub fn users() -> Tokens {
    Tokens::fixed_with_groups(USERS.iter().map(|u| (*u, *u, Vec::<String>::new())).chain([(
        "dana",
        "dana",
        vec!["dev".to_owned()],
    )]))
}

/// A server over a fresh store where `alice` is the configured admin, ready to answer.
pub struct Cluster {
    pub api: Api,
    pub store: Arc<MemStore>,
}

pub async fn cluster_with(cache: WatchCache) -> Cluster {
    let store = Arc::new(MemStore::new());
    ensure_defaults(store.as_ref()).await.unwrap();
    let options = Options {
        watch_cache: cache,
        admins: Admins::new(["alice"]).unwrap(),
    };
    let app = App::new(store.clone(), users(), options);
    let api = Api { router: app.router() };
    wait_ready(&api).await;
    Cluster { api, store }
}

pub async fn cluster() -> Cluster {
    cluster_with(WatchCache::default()).await
}

pub fn no_cache() -> WatchCache {
    WatchCache {
        enabled: false,
        ..WatchCache::default()
    }
}

impl Cluster {
    pub async fn call(
        &self,
        user: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.api.call_as(user, method, path, body).await
    }

    pub async fn status(&self, user: &str, method: Method, path: &str, body: Option<Value>) -> StatusCode {
        self.api.status_as(user, method, path, body).await
    }

    /// As `alice`; panics unless 201.
    pub async fn create(&self, path: &str, obj: Value) -> Value {
        let (status, body) = self.call("alice", Method::POST, path, Some(obj)).await;
        assert_eq!(status, StatusCode::CREATED, "POST {path}: {body}");
        body
    }

    /// As `alice`; panics unless 200.
    pub async fn remove(&self, path: &str) {
        let (status, body) = self.call("alice", Method::DELETE, path, None).await;
        assert_eq!(status, StatusCode::OK, "DELETE {path}: {body}");
    }

    pub async fn namespace(&self, name: &str) {
        self.create("/namespaces", namespace(name)).await;
    }

    /// Binds a ClusterRole or Role to one subject in `ns`, or everywhere when `ns` is `None`.
    pub async fn bind(&self, ns: Option<&str>, name: &str, role: (&str, &str), subject: Value) {
        let obj = binding(ns.is_none(), name, role, vec![subject]);
        match ns {
            Some(ns) => self.create(&format!("/namespaces/{ns}/rolebindings"), obj).await,
            None => self.create("/clusterrolebindings", obj).await,
        };
    }
}

pub fn user(name: &str) -> Value {
    json!({ "kind": "User", "name": name })
}

pub fn group(name: &str) -> Value {
    json!({ "kind": "Group", "name": name })
}

pub fn service_account(name: &str) -> Value {
    json!({ "kind": "ServiceAccount", "name": name })
}

pub fn binding(cluster: bool, name: &str, (kind, role): (&str, &str), subjects: Vec<Value>) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": if cluster { "ClusterRoleBinding" } else { "RoleBinding" },
        "metadata": { "name": name },
        "spec": { "roleRef": { "kind": kind, "name": role }, "subjects": subjects },
    })
}

pub fn role(cluster: bool, name: &str, rules: Value) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": if cluster { "ClusterRole" } else { "Role" },
        "metadata": { "name": name },
        "spec": { "rules": rules },
    })
}

pub fn account(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "ServiceAccount",
        "metadata": { "name": name },
        "spec": {},
    })
}
