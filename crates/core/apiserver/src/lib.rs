//! Resource storage, watch, admission order and RBAC.
//!
//! The API server serves resources over HTTP under `/apis/core/v1/`, keeps them in a
//! [`ResourceStore`], and is the only component that touches the store.
//!
//! | Request | Does |
//! |---|---|
//! | `POST {collection}` | create; 201, or 409 `AlreadyExists` |
//! | `GET {collection}` | list, with the store revision in `metadata.revision` |
//! | `GET {collection}?watch=true[&revision=N]` | stream changes as JSON lines; 410 if `N` is too old |
//! | `GET {resource}` | get; 404 if missing |
//! | `PUT {resource}` | replace everything but `status`; 409 `Conflict` if `metadata.revision` is stale |
//! | `PUT {resource}/status` | replace only `status` |
//! | `DELETE {resource}[?revision=N]` | delete; returns the last state |
//!
//! Watches are served from a cache that follows the store with one watch per kind (see
//! [`WatchCache`]). Paths are listed in the `paths` module. Invalid objects get 422 with the rejected fields.
//! Every request under `/apis/` needs a bearer token (see [`Tokens`]); `/healthz` and
//! `/readyz` do not.
//!
//! Access is controlled as in Kubernetes RBAC: Roles and ClusterRoles hold rules, and
//! RoleBindings and ClusterRoleBindings give them to users, groups and ServiceAccounts.
//! The ClusterRoles `cluster-admin`, `admin`, `edit` and `view` are built in. Users and
//! groups in [`Options::admins`] may do everything, so the first bindings can be made.
//! `POST /apis/core/v1/accessreviews` tells whether someone may do something.
//!
//! Creating an ApiKey issues its key, shown once in the create response as `key`; the
//! store keeps only its hash, which the dispatcher reads as `apikeyhashes`.
//! `POST /apis/core/v1/apikeyreviews` checks one key.

mod auth;
mod cache;
mod error;
mod files;
mod handlers;
mod keys;
mod kinds;
mod paths;
mod rbac;
mod tls;
mod tokens;

use std::{future::Future, sync::Arc, time::Duration};

use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
    response::Response,
    routing::{any, get},
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::{conn::auto, graceful::GracefulShutdown},
    service::TowerToHyperService,
};
use mola_parts::resource_store::{ResourceStore, StoreError};
use serde_json::json;
use tokio::{net::TcpListener, sync::watch};

pub use auth::{Admins, Tokens, User};
pub use cache::WatchCache;
pub use tls::ServerTls;

/// Limit for a TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Limit for reading a request's headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long shutdown waits for requests in flight.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
/// How often the token file is checked for changes, so open watches of revoked tokens end.
const TOKEN_FILE_CHECK: Duration = Duration::from_secs(1);

/// Settings of an [`App`].
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub watch_cache: WatchCache,
    /// Allowed everything without a binding.
    pub admins: Admins,
}

/// The API server: routes and the state behind them.
pub struct App {
    router: Router,
    stop: watch::Sender<bool>,
}

impl App {
    /// Needs a Tokio runtime: the watch cache starts here. Run [`ensure_defaults`] on the
    /// store too.
    pub fn new(store: Arc<dyn ResourceStore>, tokens: Tokens, options: Options) -> Self {
        let (stop, stop_rx) = watch::channel(false);
        let caches = cache::Caches::start(store.clone(), &options.watch_cache, stop_rx.clone());
        let files = watch_token_file(tokens.clone(), stop_rx.clone());
        let access = auth::Access::new(tokens, options.admins, caches.policy(), files);
        let api = Arc::new(handlers::Api {
            store,
            caches,
            access: access.clone(),
            stop: stop_rx,
        });
        let resources = Router::new()
            .route("/apis/core/v1/{*rest}", any(handlers::resources))
            .with_state(api.clone())
            .layer(middleware::from_fn_with_state(access, auth::require));
        let router = Router::new()
            .route("/healthz", get(|| async { "ok\n" }))
            .route("/readyz", get(handlers::ready))
            .with_state(api)
            .merge(resources)
            .layer(middleware::from_fn(log_request));
        Self { router, stop }
    }

    /// The routes, for serving in tests without a socket.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// Serves connections from `listener` until `signal` completes, then stops accepting,
    /// ends open watches, and waits up to 30 seconds for requests in flight.
    pub async fn serve(
        self,
        listener: TcpListener,
        tls: Option<&ServerTls>,
        signal: impl Future<Output = ()>,
    ) -> Result<(), String> {
        let acceptor = tls.map(ServerTls::acceptor).transpose()?;
        let mut builder = auto::Builder::new(TokioExecutor::new());
        builder
            .http1()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_TIMEOUT);
        let graceful = GracefulShutdown::new();
        tokio::pin!(signal);
        loop {
            let (tcp, peer) = tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok(conn) => conn,
                    Err(e) => {
                        // Usually out of file descriptors; pause instead of spinning.
                        tracing::warn!(error = %e, "accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
                () = &mut signal => break,
            };
            let service = TowerToHyperService::new(self.router.clone());
            let builder = builder.clone();
            let acceptor = acceptor.clone();
            let watcher = graceful.watcher();
            tokio::spawn(async move {
                let result = match acceptor {
                    Some(acceptor) => match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp))
                        .await
                    {
                        Ok(Ok(stream)) => {
                            let conn = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
                            watcher.watch(conn.into_owned()).await
                        }
                        Ok(Err(e)) => {
                            tracing::debug!(%peer, error = %e, "TLS handshake failed");
                            return;
                        }
                        Err(_) => {
                            tracing::debug!(%peer, "TLS handshake timed out");
                            return;
                        }
                    },
                    None => {
                        let conn = builder.serve_connection_with_upgrades(TokioIo::new(tcp), service);
                        watcher.watch(conn.into_owned()).await
                    }
                };
                if let Err(e) = result {
                    tracing::debug!(%peer, error = %e, "connection ended with an error");
                }
            });
        }
        drop(listener);
        tracing::info!("shutting down");
        let _ = self.stop.send(true);
        if tokio::time::timeout(SHUTDOWN_GRACE, graceful.shutdown())
            .await
            .is_err()
        {
            tracing::warn!("requests still running after {SHUTDOWN_GRACE:?}; stopping anyway");
        }
        Ok(())
    }
}

/// Completes when the server starts shutting down. If the [`App`] is gone without shutting
/// down (its routes used on their own), nothing will ever stop the server, so it never does.
async fn stopping(mut stop: watch::Receiver<bool>) {
    if stop.wait_for(|s| *s).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Bumps a counter whenever the token file is reloaded, until shutdown or until nobody
/// listens.
fn watch_token_file(tokens: Tokens, stop: watch::Receiver<bool>) -> watch::Receiver<u64> {
    let (tx, rx) = watch::channel(tokens.version());
    tokio::spawn(async move {
        let check = async {
            loop {
                tokio::time::sleep(TOKEN_FILE_CHECK).await;
                let version = tokens.version();
                tx.send_if_modified(|v| std::mem::replace(v, version) != version);
            }
        };
        tokio::select! {
            () = check => {}
            () = stopping(stop) => {}
            () = tx.closed() => {}
        }
    });
    rx
}

/// Creates the `default` namespace if it does not exist, and stores the built-in
/// ClusterRoles as this version defines them, so they can be listed and read.
pub async fn ensure_defaults(store: &dyn ResourceStore) -> Result<(), StoreError> {
    let ns = json!({
        "apiVersion": mola_types::API_VERSION,
        "kind": "Namespace",
        "metadata": { "name": "default" },
        "spec": {},
    });
    match store.create(ns).await {
        Ok(_) | Err(StoreError::AlreadyExists(_)) => {}
        Err(e) => return Err(e),
    }
    for (name, rules) in rbac::builtin_roles() {
        let role = serde_json::to_value(mola_types::ClusterRole::new(
            mola_types::ObjectMeta::named(name),
            mola_types::RoleSpec { rules },
        ))
        .expect("a role serializes");
        let key = mola_parts::resource_store::ResKey {
            kind: "ClusterRole".into(),
            namespace: None,
            name: name.into(),
        };
        match store.get(&key).await? {
            None => match store.create(role).await {
                Ok(_) | Err(StoreError::AlreadyExists(_)) => {}
                Err(e) => return Err(e),
            },
            Some(stored) if stored["spec"] != role["spec"] => match store.update(role, None).await {
                Ok(_) | Err(StoreError::NotFound(_)) => {}
                Err(e) => return Err(e),
            },
            Some(_) => {}
        }
    }
    Ok(())
}

/// Logs each request: failures at `warn`, the rest at `debug`.
async fn log_request(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let started = std::time::Instant::now();
    let res = next.run(req).await;
    let status = res.status().as_u16();
    let ms = started.elapsed().as_millis() as u64;
    let user = res.extensions().get::<User>().map(|u| u.name.clone());
    if res.status().is_server_error() {
        tracing::warn!(%method, %path, status, ms, user, "request failed");
    } else {
        tracing::debug!(%method, %path, status, ms, user, "request");
    }
    res
}
