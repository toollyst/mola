//! Who may do what: roles, bindings, service accounts and their tokens.

mod common;

use std::{sync::Arc, time::Duration};

use axum::http::{Method, StatusCode};
use common::*;
use mola_apiserver::{Admins, App, Options, Tokens, WatchCache, ensure_defaults};
use mola_fakes::MemStore;
use mola_parts::resource_store::{Query, ResKey, ResourceStore};
use serde_json::{Value, json};

/// Users with a token each; the token is the user's name. `dana` is in group `dev`.
const USERS: &[&str] = &[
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

fn users() -> Tokens {
    Tokens::fixed_with_groups(USERS.iter().map(|u| (*u, *u, Vec::<String>::new())).chain([(
        "dana",
        "dana",
        vec!["dev".to_owned()],
    )]))
}

/// A server over a fresh store where `alice` is the configured admin, ready to answer.
struct Cluster {
    api: Api,
    store: Arc<MemStore>,
}

async fn cluster_with(cache: WatchCache) -> Cluster {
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

async fn cluster() -> Cluster {
    cluster_with(WatchCache::default()).await
}

fn no_cache() -> WatchCache {
    WatchCache {
        enabled: false,
        ..WatchCache::default()
    }
}

impl Cluster {
    async fn call(&self, user: &str, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.api.call_as(user, method, path, body).await
    }

    async fn status(&self, user: &str, method: Method, path: &str, body: Option<Value>) -> StatusCode {
        self.api.status_as(user, method, path, body).await
    }

    /// As `alice`; panics unless 201.
    async fn create(&self, path: &str, obj: Value) -> Value {
        let (status, body) = self.call("alice", Method::POST, path, Some(obj)).await;
        assert_eq!(status, StatusCode::CREATED, "POST {path}: {body}");
        body
    }

    /// As `alice`; panics unless 200.
    async fn remove(&self, path: &str) {
        let (status, body) = self.call("alice", Method::DELETE, path, None).await;
        assert_eq!(status, StatusCode::OK, "DELETE {path}: {body}");
    }

    async fn namespace(&self, name: &str) {
        self.create("/namespaces", namespace(name)).await;
    }

    /// Binds a ClusterRole or Role to one subject in `ns`, or everywhere when `ns` is `None`.
    async fn bind(&self, ns: Option<&str>, name: &str, role: (&str, &str), subject: Value) {
        let obj = binding(ns.is_none(), name, role, vec![subject]);
        match ns {
            Some(ns) => self.create(&format!("/namespaces/{ns}/rolebindings"), obj).await,
            None => self.create("/clusterrolebindings", obj).await,
        };
    }
}

fn user(name: &str) -> Value {
    json!({ "kind": "User", "name": name })
}

fn group(name: &str) -> Value {
    json!({ "kind": "Group", "name": name })
}

fn service_account(name: &str) -> Value {
    json!({ "kind": "ServiceAccount", "name": name })
}

fn binding(cluster: bool, name: &str, (kind, role): (&str, &str), subjects: Vec<Value>) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": if cluster { "ClusterRoleBinding" } else { "RoleBinding" },
        "metadata": { "name": name },
        "spec": { "roleRef": { "kind": kind, "name": role }, "subjects": subjects },
    })
}

fn role(cluster: bool, name: &str, rules: Value) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": if cluster { "ClusterRole" } else { "Role" },
        "metadata": { "name": name },
        "spec": { "rules": rules },
    })
}

fn account(name: &str) -> Value {
    json!({
        "apiVersion": "core/v1",
        "kind": "ServiceAccount",
        "metadata": { "name": name },
        "spec": {},
    })
}

/// A valid object of a namespaced kind, by plural.
fn object(plural: &str, name: &str) -> Value {
    match plural {
        "models" => model(name),
        "apikeys" => api_key(name),
        "providers" => provider(name),
        "roles" => role(
            false,
            name,
            json!([{ "verbs": ["get"], "resources": ["models"] }]),
        ),
        "rolebindings" => binding(false, name, ("ClusterRole", "view"), vec![user("zed")]),
        "serviceaccounts" => account(name),
        _ => panic!("no object for {plural}"),
    }
}

const NAMESPACED: [&str; 6] = [
    "models",
    "apikeys",
    "providers",
    "roles",
    "rolebindings",
    "serviceaccounts",
];
const WITH_STATUS: [&str; 3] = ["models", "apikeys", "providers"];
const VERBS: [&str; 6] = ["get", "list", "watch", "create", "update", "delete"];

/// Namespaces `team` and `other` with one object of every kind named `seed`, a cluster-wide
/// provider `shared`, and the built-in roles bound in `team`: `admin-user` to admin,
/// `edit-user` to edit and `view-user` to view; `root` is bound to cluster-admin everywhere.
async fn seeded(cache: WatchCache) -> Cluster {
    let c = cluster_with(cache).await;
    for ns in ["team", "other"] {
        c.namespace(ns).await;
        for plural in NAMESPACED {
            c.create(&format!("/namespaces/{ns}/{plural}"), object(plural, "seed"))
                .await;
        }
    }
    c.create("/providers", provider("shared")).await;
    for r in ["admin", "edit", "view"] {
        let who = format!("{r}-user");
        c.bind(Some("team"), &who, ("ClusterRole", r), user(&who)).await;
    }
    c.bind(None, "root", ("ClusterRole", "cluster-admin"), user("root"))
        .await;
    c
}

/// What each user may do in `team`, by resource, as the built-in roles define it.
fn allowed(who: &str, resource: &str, verb: &str) -> bool {
    const READ: &[&str] = &["get", "list", "watch"];
    let (write, read): (&[&str], &[&str]) = match who {
        "root" => return true,
        "admin-user" => (
            &[
                "models",
                "apikeys",
                "providers",
                "roles",
                "rolebindings",
                "serviceaccounts",
            ],
            &["namespaces"],
        ),
        "edit-user" => (
            &["models", "apikeys"],
            &["providers", "serviceaccounts", "namespaces"],
        ),
        "view-user" => (
            &[],
            &["models", "apikeys", "providers", "serviceaccounts", "namespaces"],
        ),
        _ => return false,
    };
    if resource == "serviceaccounts/tokens" {
        return who == "admin-user" && ["create", "list", "delete"].contains(&verb);
    }
    if resource.ends_with("/status") {
        return verb == "get";
    }
    write.contains(&resource) || (read.contains(&resource) && READ.contains(&verb))
}

/// The answer to one request: success, or 403 when the user sees `team` and 404 otherwise.
fn expected(who: &str, resource: &str, verb: &str, success: StatusCode) -> StatusCode {
    if allowed(who, resource, verb) {
        success
    } else if who == "nobody" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::FORBIDDEN
    }
}

/// Reads an object as alice, ready to be sent back in a PUT.
async fn current(c: &Cluster, path: &str) -> Value {
    let (status, mut obj) = c.call("alice", Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{path}: {obj}");
    obj["metadata"].as_object_mut().unwrap().remove("revision");
    obj
}

async fn role_matrix(cache: WatchCache) {
    let c = seeded(cache).await;
    let who_all = ["root", "admin-user", "edit-user", "view-user", "nobody"];
    for who in who_all {
        for plural in NAMESPACED {
            let base = format!("/namespaces/team/{plural}");
            for verb in VERBS {
                let (method, path, body, success) = match verb {
                    "get" => (Method::GET, format!("{base}/seed"), None, StatusCode::OK),
                    "list" => (Method::GET, base.clone(), None, StatusCode::OK),
                    "watch" => (Method::GET, format!("{base}?watch=true"), None, StatusCode::OK),
                    "create" => (
                        Method::POST,
                        base.clone(),
                        Some(object(plural, &format!("{who}-new"))),
                        StatusCode::CREATED,
                    ),
                    "update" => {
                        let obj = current(&c, &format!("{base}/seed")).await;
                        (Method::PUT, format!("{base}/seed"), Some(obj), StatusCode::OK)
                    }
                    "delete" => {
                        let name = format!("{who}-del");
                        c.create(&base, object(plural, &name)).await;
                        (Method::DELETE, format!("{base}/{name}"), None, StatusCode::OK)
                    }
                    _ => unreachable!(),
                };
                let got = c.status(who, method, &path, body).await;
                assert_eq!(got, expected(who, plural, verb, success), "{who} {verb} {plural}");
            }
            // Nothing is visible in a namespace without bindings there.
            if who != "root" {
                let other = format!("/namespaces/other/{plural}");
                for (method, path) in [
                    (Method::GET, format!("{other}/seed")),
                    (Method::GET, other.clone()),
                ] {
                    let got = c.status(who, method, &path, None).await;
                    assert_eq!(got, StatusCode::NOT_FOUND, "{who} {path}");
                }
                let got = c
                    .status(who, Method::POST, &other, Some(object(plural, "sneaky")))
                    .await;
                assert_eq!(got, StatusCode::NOT_FOUND, "{who} create in other {plural}");
            }
        }
        for plural in WITH_STATUS {
            let path = format!("/namespaces/team/{plural}/seed/status");
            let got = c.status(who, Method::GET, &path, None).await;
            let resource = format!("{plural}/status");
            assert_eq!(
                got,
                expected(who, &resource, "get", StatusCode::OK),
                "{who} get {resource}"
            );
            let obj = current(&c, &path).await;
            let got = c.status(who, Method::PUT, &path, Some(obj)).await;
            assert_eq!(
                got,
                expected(who, &resource, "update", StatusCode::OK),
                "{who} update {resource}"
            );
        }
        // The namespace itself.
        let got = c.status(who, Method::GET, "/namespaces/team", None).await;
        assert_eq!(
            got,
            expected(who, "namespaces", "get", StatusCode::OK),
            "{who} get team"
        );
        let obj = current(&c, "/namespaces/team").await;
        let got = c.status(who, Method::PUT, "/namespaces/team", Some(obj)).await;
        assert_eq!(
            got,
            expected(who, "namespaces", "update", StatusCode::OK),
            "{who} update team"
        );
        if who != "root" {
            let got = c.status(who, Method::DELETE, "/namespaces/team", None).await;
            assert_eq!(
                got,
                expected(who, "namespaces", "delete", StatusCode::OK),
                "{who} delete team"
            );
            let got = c.status(who, Method::GET, "/namespaces/other", None).await;
            assert_eq!(got, StatusCode::NOT_FOUND, "{who} get other");
        }
        let got = c.status(who, Method::GET, "/namespaces/team/status", None).await;
        assert_eq!(
            got,
            expected(who, "namespaces/status", "get", StatusCode::OK),
            "{who} team status"
        );
        // Tokens of a service account.
        let tokens = "/namespaces/team/serviceaccounts/seed/tokens";
        let got = c.status(who, Method::POST, tokens, None).await;
        let r = "serviceaccounts/tokens";
        assert_eq!(
            got,
            expected(who, r, "create", StatusCode::CREATED),
            "{who} issue token"
        );
        let got = c.status(who, Method::GET, tokens, None).await;
        assert_eq!(got, expected(who, r, "list", StatusCode::OK), "{who} list tokens");
        let (_, issued) = c.call("alice", Method::POST, tokens, None).await;
        let id = issued["metadata"]["name"].as_str().unwrap();
        let got = c
            .status(who, Method::DELETE, &format!("{tokens}/{id}"), None)
            .await;
        assert_eq!(
            got,
            expected(who, r, "delete", StatusCode::OK),
            "{who} revoke token"
        );
    }
}

#[tokio::test]
async fn role_matrix_with_the_watch_cache() {
    role_matrix(WatchCache::default()).await;
}

#[tokio::test]
async fn role_matrix_without_the_watch_cache() {
    role_matrix(no_cache()).await;
}

async fn list_names(c: &Cluster, who: &str, path: &str) -> Vec<String> {
    let (status, body) = c.call(who, Method::GET, path, None).await;
    assert_eq!(status, StatusCode::OK, "{who} {path}: {body}");
    let mut n = names(&body);
    n.sort();
    n
}

#[tokio::test]
async fn lists_show_only_what_the_user_may_list() {
    let c = seeded(WatchCache::default()).await;
    // Across namespaces: only `team`.
    assert_eq!(list_names(&c, "view-user", "/models").await, ["seed"]);
    let (_, body) = c.call("view-user", Method::GET, "/models", None).await;
    assert_eq!(body["items"][0]["metadata"]["namespace"], "team");
    assert_eq!(list_names(&c, "root", "/models").await, ["seed", "seed"]);
    assert!(list_names(&c, "nobody", "/models").await.is_empty());
    // Namespaces: the ones the user may read.
    assert_eq!(list_names(&c, "view-user", "/namespaces").await, ["team"]);
    assert!(list_names(&c, "nobody", "/namespaces").await.is_empty());
    assert_eq!(
        list_names(&c, "root", "/namespaces").await,
        ["default", "other", "team"]
    );
    // Cluster-wide providers are for everyone; namespaced ones only where readable.
    assert_eq!(list_names(&c, "nobody", "/providers").await, ["shared"]);
    assert_eq!(
        list_names(&c, "view-user", "/providers").await,
        ["seed", "shared"]
    );
    // Cluster-wide kinds without a grant list empty.
    assert!(list_names(&c, "admin-user", "/clusterroles").await.is_empty());
    assert_eq!(
        list_names(&c, "root", "/clusterroles").await,
        ["admin", "cluster-admin", "edit", "view"]
    );
    // A namespace without bindings: hidden even when it exists, as when it does not.
    for path in ["/namespaces/other/models", "/namespaces/missing/models"] {
        let (status, body) = c.call("view-user", Method::GET, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body["message"].as_str().unwrap().contains("namespace"), "{body}");
    }
}

#[tokio::test]
async fn cluster_wide_objects_hide_or_refuse() {
    let c = seeded(WatchCache::default()).await;
    // Not readable: as if missing.
    for path in ["/clusterroles/view", "/clusterrolebindings/root"] {
        let (status, body) = c.call("view-user", Method::GET, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        let gone = c
            .call("view-user", Method::GET, &format!("{path}-missing"), None)
            .await;
        assert_eq!(gone.0, StatusCode::NOT_FOUND);
        assert_eq!(
            c.status("view-user", Method::DELETE, path, None).await,
            StatusCode::NOT_FOUND
        );
    }
    // Readable but not writable: refused.
    assert_eq!(
        c.status("nobody", Method::GET, "/providers/shared", None).await,
        StatusCode::OK
    );
    let (status, body) = c
        .call("admin-user", Method::DELETE, "/providers/shared", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["reason"], "Forbidden");
    let obj = current(&c, "/providers/shared").await;
    assert_eq!(
        c.status("edit-user", Method::PUT, "/providers/shared", Some(obj))
            .await,
        StatusCode::FORBIDDEN
    );
    // Creating names nothing yet: refused, not hidden.
    let got = c
        .status("admin-user", Method::POST, "/providers", Some(provider("p2")))
        .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
    let got = c
        .status("admin-user", Method::POST, "/namespaces", Some(namespace("n2")))
        .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
    // cluster-admin may.
    assert_eq!(
        c.status("root", Method::POST, "/namespaces", Some(namespace("n2")))
            .await,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn writes_apply_to_the_next_request() {
    let c = seeded(WatchCache::default()).await;
    c.namespace("fresh").await;
    for _ in 0..5 {
        c.bind(Some("fresh"), "dana", ("ClusterRole", "view"), user("dana"))
            .await;
        assert_eq!(
            c.status("dana", Method::GET, "/namespaces/fresh/models", None)
                .await,
            StatusCode::OK
        );
        c.remove("/namespaces/fresh/rolebindings/dana").await;
        assert_eq!(
            c.status("dana", Method::GET, "/namespaces/fresh/models", None)
                .await,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn groups_and_service_accounts_are_subjects() {
    let c = seeded(WatchCache::default()).await;
    c.bind(Some("other"), "devs", ("ClusterRole", "edit"), group("dev"))
        .await;
    assert_eq!(
        c.status("dana", Method::GET, "/namespaces/other/models", None)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        c.status("dana", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
    // Every signed-in user.
    c.bind(
        Some("team"),
        "everyone",
        ("ClusterRole", "view"),
        group("system:authenticated"),
    )
    .await;
    assert_eq!(
        c.status("nobody", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
    // A ServiceAccount subject without a namespace means the binding's own namespace.
    c.create("/namespaces/other/serviceaccounts", account("bot"))
        .await;
    let token = issue(&c, "other", "bot", None).await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/other/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
    c.bind(
        Some("other"),
        "bot",
        ("ClusterRole", "view"),
        service_account("bot"),
    )
    .await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/other/models", None)
            .await,
        StatusCode::OK
    );
    // Service accounts are in their groups.
    c.create("/namespaces/other/serviceaccounts", account("bot2"))
        .await;
    let token2 = issue(&c, "other", "bot2", None).await;
    let sas = group("system:serviceaccounts:other");
    c.bind(Some("other"), "sas", ("ClusterRole", "view"), sas).await;
    assert_eq!(
        c.status(&token2, Method::GET, "/namespaces/other/models", None)
            .await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn nobody_gives_more_than_they_hold() {
    let c = seeded(WatchCache::default()).await;
    let rbs = "/namespaces/team/rolebindings";
    let roles = "/namespaces/team/roles";
    // admin may bind roles it covers, but not cluster-admin.
    let got = c
        .status("admin-user", Method::POST, rbs, Some(object("rolebindings", "e")))
        .await;
    assert_eq!(got, StatusCode::CREATED);
    let to_root = binding(
        false,
        "up",
        ("ClusterRole", "cluster-admin"),
        vec![user("admin-user")],
    );
    let (status, body) = c
        .call("admin-user", Method::POST, rbs, Some(to_root.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["message"].as_str().unwrap().contains("bind"), "{body}");
    // An unknown role needs `bind`.
    let ghost = binding(false, "ghost", ("Role", "ghost"), vec![user("zed")]);
    assert_eq!(
        c.status("admin-user", Method::POST, rbs, Some(ghost.clone()))
            .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.status("alice", Method::POST, rbs, Some(ghost)).await,
        StatusCode::CREATED
    );
    // A role with status writes, which admin lacks.
    let status_writer = role(
        false,
        "sw",
        json!([{ "verbs": ["update"], "resources": ["models/status"] }]),
    );
    let (status, body) = c
        .call("admin-user", Method::POST, roles, Some(status_writer.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["message"].as_str().unwrap().contains("escalate"), "{body}");
    // Nor by changing a role it may write.
    let mut seed = current(&c, &format!("{roles}/seed")).await;
    seed["spec"] = status_writer["spec"].clone();
    assert_eq!(
        c.status("admin-user", Method::PUT, &format!("{roles}/seed"), Some(seed))
            .await,
        StatusCode::FORBIDDEN
    );

    // `bind` on a named role allows binding it.
    c.create(
        roles,
        role(
            false,
            "binder",
            json!([
                { "verbs": ["create"], "resources": ["rolebindings"] },
                { "verbs": ["bind"], "resources": ["clusterroles"], "resourceNames": ["cluster-admin"] },
            ]),
        ),
    )
    .await;
    c.bind(Some("team"), "binder", ("Role", "binder"), user("binder"))
        .await;
    assert_eq!(
        c.status("binder", Method::POST, rbs, Some(to_root)).await,
        StatusCode::CREATED
    );
    let to_admin = binding(false, "to-admin", ("ClusterRole", "admin"), vec![user("zed")]);
    assert_eq!(
        c.status("binder", Method::POST, rbs, Some(to_admin)).await,
        StatusCode::FORBIDDEN
    );

    // `escalate` allows writing any rules; without it, only covered ones.
    c.create(
        roles,
        role(
            false,
            "escalator",
            json!([{ "verbs": ["create", "escalate"], "resources": ["roles"] }]),
        ),
    )
    .await;
    c.bind(
        Some("team"),
        "escalator",
        ("Role", "escalator"),
        user("escalator"),
    )
    .await;
    let all = role(false, "all", json!([{ "verbs": ["*"], "resources": ["*"] }]));
    assert_eq!(
        c.status("escalator", Method::POST, roles, Some(all.clone()))
            .await,
        StatusCode::CREATED
    );
    c.create(
        roles,
        role(
            false,
            "maker",
            json!([{ "verbs": ["create"], "resources": ["roles"] }]),
        ),
    )
    .await;
    c.bind(Some("team"), "maker", ("Role", "maker"), user("maker"))
        .await;
    let mut all2 = all;
    all2["metadata"]["name"] = json!("all2");
    assert_eq!(
        c.status("maker", Method::POST, roles, Some(all2)).await,
        StatusCode::FORBIDDEN
    );
    let same = role(
        false,
        "same",
        json!([{ "verbs": ["create"], "resources": ["roles"] }]),
    );
    assert_eq!(
        c.status("maker", Method::POST, roles, Some(same)).await,
        StatusCode::CREATED
    );
    // Rules limited to names are covered name by name.
    let named = |name: &str, model: &str| {
        role(
            false,
            name,
            json!([{ "verbs": ["get"], "resources": ["models"], "resourceNames": [model] }]),
        )
    };
    c.create(roles, named("get-seed", "seed")).await;
    c.bind(Some("team"), "maker-get", ("Role", "get-seed"), user("maker"))
        .await;
    assert_eq!(
        c.status("maker", Method::POST, roles, Some(named("n1", "seed")))
            .await,
        StatusCode::CREATED
    );
    assert_eq!(
        c.status("maker", Method::POST, roles, Some(named("n2", "other")))
            .await,
        StatusCode::FORBIDDEN
    );

    // Rights in one namespace do not count everywhere.
    c.create(
        "/clusterroles",
        role(
            true,
            "crb-maker",
            json!([{ "verbs": ["create"], "resources": ["clusterrolebindings"] }]),
        ),
    )
    .await;
    c.bind(None, "crb", ("ClusterRole", "crb-maker"), user("crb"))
        .await;
    c.bind(Some("team"), "crb-admin", ("ClusterRole", "admin"), user("crb"))
        .await;
    let view_all = binding(true, "view-all", ("ClusterRole", "view"), vec![user("zed")]);
    assert_eq!(
        c.status("crb", Method::POST, "/clusterrolebindings", Some(view_all))
            .await,
        StatusCode::FORBIDDEN
    );
    let more = binding(true, "more", ("ClusterRole", "crb-maker"), vec![user("zed")]);
    assert_eq!(
        c.status("crb", Method::POST, "/clusterrolebindings", Some(more))
            .await,
        StatusCode::CREATED
    );
    // And a RoleBinding cannot reach other namespaces.
    let elsewhere = binding(false, "x", ("ClusterRole", "edit"), vec![user("admin-user")]);
    let got = c
        .status(
            "admin-user",
            Method::POST,
            "/namespaces/other/rolebindings",
            Some(elsewhere),
        )
        .await;
    assert_eq!(got, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rules_about_cluster_wide_kinds_do_not_open_a_namespace() {
    let c = seeded(WatchCache::default()).await;
    c.create(
        "/clusterroles",
        role(
            true,
            "role-reader",
            json!([{ "verbs": ["get", "list"], "resources": ["clusterroles", "accessreviews"] }]),
        ),
    )
    .await;
    c.bind(
        Some("team"),
        "maker",
        ("ClusterRole", "role-reader"),
        user("maker"),
    )
    .await;
    assert_eq!(
        c.status("maker", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        c.status("maker", Method::GET, "/namespaces/team", None).await,
        StatusCode::NOT_FOUND
    );
    // Any rule about what lives in namespaces does.
    c.create(
        "/namespaces/team/roles",
        role(
            false,
            "sa-reader",
            json!([{ "verbs": ["get"], "resources": ["serviceaccounts"] }]),
        ),
    )
    .await;
    c.bind(Some("team"), "maker2", ("Role", "sa-reader"), user("maker"))
        .await;
    assert_eq!(
        c.status("maker", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn a_binding_keeps_its_role() {
    let c = seeded(WatchCache::default()).await;
    let path = "/namespaces/team/rolebindings/view-user";
    let mut obj = current(&c, path).await;
    obj["spec"]["roleRef"]["name"] = json!("edit");
    let (status, body) = c.call("alice", Method::PUT, path, Some(obj)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["fields"][0]["field"], "spec.roleRef");
    // Subjects may change.
    let mut obj = current(&c, path).await;
    obj["spec"]["subjects"] = json!([user("dana")]);
    assert_eq!(
        c.status("alice", Method::PUT, path, Some(obj)).await,
        StatusCode::OK
    );
    assert_eq!(
        c.status("dana", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        c.status("view-user", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn built_in_roles_are_fixed() {
    let c = seeded(WatchCache::default()).await;
    for name in ["cluster-admin", "admin", "edit", "view"] {
        let path = format!("/clusterroles/{name}");
        let obj = current(&c, &path).await;
        let (status, body) = c.call("alice", Method::PUT, &path, Some(obj)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert!(body["message"].as_str().unwrap().contains("built in"), "{body}");
        assert_eq!(
            c.status("root", Method::DELETE, &path, None).await,
            StatusCode::FORBIDDEN
        );
    }
    // A changed copy in the store does not count, and the next start puts it back.
    let key = ResKey {
        kind: "ClusterRole".into(),
        namespace: None,
        name: "view".into(),
    };
    let mut stored = c.store.get(&key).await.unwrap().unwrap();
    let original = stored["spec"].clone();
    stored["spec"]["rules"] = json!([{ "verbs": ["*"], "resources": ["*"] }]);
    let stored = c.store.update(stored, None).await.unwrap();
    // The policy has seen the change once a later write is reflected.
    c.bind(Some("team"), "marker", ("ClusterRole", "view"), user("zed"))
        .await;
    let got = c
        .status(
            "view-user",
            Method::POST,
            "/namespaces/team/models",
            Some(model("m2")),
        )
        .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
    assert_ne!(stored["spec"], original);
    ensure_defaults(c.store.as_ref()).await.unwrap();
    assert_eq!(c.store.get(&key).await.unwrap().unwrap()["spec"], original);
}

/// Issues a token as alice, and returns it.
async fn issue(c: &Cluster, ns: &str, sa: &str, expires_at: Option<jiff::Timestamp>) -> String {
    let path = format!("/namespaces/{ns}/serviceaccounts/{sa}/tokens");
    let body = expires_at.map(|t| json!({ "expiresAt": t.to_string() }));
    let (status, out) = c.call("alice", Method::POST, &path, body).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    out["token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn service_account_tokens() {
    let c = seeded(WatchCache::default()).await;
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    let tokens = "/namespaces/team/serviceaccounts/bot/tokens";
    let (status, issued) = c.call("admin-user", Method::POST, tokens, None).await;
    assert_eq!(status, StatusCode::CREATED, "{issued}");
    let token = issued["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("mola_sa_"), "{token}");
    assert_eq!(token.len(), "mola_sa_".len() + 64);
    let id = issued["metadata"]["name"].as_str().unwrap().to_owned();
    assert!(!issued.to_string().contains("hash"), "{issued}");
    assert_eq!(issued["spec"]["serviceAccount"], "bot");

    // Signed in, with the permissions of its bindings.
    let (status, review) = c
        .call(
            &token,
            Method::POST,
            "/accessreviews",
            Some(json!({ "verb": "get", "resource": "models", "namespace": "team" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["spec"]["user"], "system:serviceaccount:team:bot");
    assert_eq!(review["status"]["allowed"], false);
    c.bind(
        Some("team"),
        "bot",
        ("ClusterRole", "view"),
        service_account("bot"),
    )
    .await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );

    // Listed without the secret or its hash.
    let (status, list) = c.call("admin-user", Method::GET, tokens, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&list), std::slice::from_ref(&id));
    assert!(!list.to_string().contains("hash"), "{list}");
    assert!(!list.to_string().contains(&token), "{list}");

    // Revoked: rejected at once.
    let (status, revoked) = c
        .call("admin-user", Method::DELETE, &format!("{tokens}/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    assert!(!revoked.to_string().contains("hash"), "{revoked}");
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        c.status("admin-user", Method::DELETE, &format!("{tokens}/{id}"), None)
            .await,
        StatusCode::NOT_FOUND
    );
    // A token of another account cannot be revoked through this one.
    let seed_token = "/namespaces/team/serviceaccounts/seed/tokens";
    let (_, other) = c.call("alice", Method::POST, seed_token, None).await;
    let other_id = other["metadata"]["name"].as_str().unwrap();
    let (_, list) = c.call("alice", Method::GET, tokens, None).await;
    assert!(names(&list).is_empty(), "only bot's own tokens: {list}");
    assert_eq!(
        c.status("alice", Method::DELETE, &format!("{tokens}/{other_id}"), None)
            .await,
        StatusCode::NOT_FOUND
    );

    // Bad requests.
    let past = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(1);
    let (status, body) = c
        .call(
            "alice",
            Method::POST,
            tokens,
            Some(json!({ "expiresAt": past.to_string() })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let got = c
        .status("alice", Method::POST, tokens, Some(json!({ "ttl": 5 })))
        .await;
    assert_eq!(got, StatusCode::BAD_REQUEST);
    let got = c
        .status(
            "alice",
            Method::POST,
            "/namespaces/team/serviceaccounts/missing/tokens",
            None,
        )
        .await;
    assert_eq!(got, StatusCode::NOT_FOUND);
    // Tokens are not served as a kind.
    assert_eq!(
        c.status("alice", Method::GET, "/serviceaccounttokens", None)
            .await,
        StatusCode::NOT_FOUND
    );
    // A made-up token in the right shape.
    let fake = format!("mola_sa_{}", "0".repeat(64));
    assert_eq!(
        c.status(&fake, Method::GET, "/namespaces", None).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn tokens_end_with_their_service_account() {
    let c = seeded(WatchCache::default()).await;
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    c.bind(
        Some("team"),
        "bot",
        ("ClusterRole", "view"),
        service_account("bot"),
    )
    .await;
    let token = issue(&c, "team", "bot", None).await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
    c.remove("/namespaces/team/serviceaccounts/bot").await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::UNAUTHORIZED
    );
    // Its tokens are deleted with it.
    let stored = c
        .store
        .list(&Query {
            kind: "ServiceAccountToken".into(),
            namespace: Some("team".into()),
        })
        .await
        .unwrap();
    assert!(
        stored.items.iter().all(|t| t["spec"]["serviceAccount"] != "bot"),
        "{:?}",
        stored.items
    );
    // An account made again with the same name is a different one.
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::UNAUTHORIZED
    );
    let (_, list) = c
        .call(
            "alice",
            Method::GET,
            "/namespaces/team/serviceaccounts/bot/tokens",
            None,
        )
        .await;
    assert!(names(&list).is_empty(), "{list}");

    // Even if a token outlives its account, as when a deletion stops half way, it does not
    // carry over to an account made again with the name.
    let token = issue(&c, "team", "bot", None).await;
    let key = ResKey {
        kind: "ServiceAccount".into(),
        namespace: Some("team".into()),
        name: "bot".into(),
    };
    c.store.delete(&key, None).await.unwrap();
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::UNAUTHORIZED
    );
    let (_, list) = c
        .call(
            "alice",
            Method::GET,
            "/namespaces/team/serviceaccounts/bot/tokens",
            None,
        )
        .await;
    assert!(names(&list).is_empty(), "{list}");
}

#[tokio::test]
async fn a_token_left_behind_goes_with_its_namespace() {
    let c = cluster().await;
    c.namespace("temp").await;
    c.create("/namespaces/temp/serviceaccounts", account("bot")).await;
    issue(&c, "temp", "bot", None).await;
    // The account goes without its tokens, as when a deletion stops half way.
    let key = ResKey {
        kind: "ServiceAccount".into(),
        namespace: Some("temp".into()),
        name: "bot".into(),
    };
    c.store.delete(&key, None).await.unwrap();
    c.remove("/namespaces/temp").await;
    let q = Query {
        kind: "ServiceAccountToken".into(),
        namespace: Some("temp".into()),
    };
    assert!(c.store.list(&q).await.unwrap().items.is_empty());
}

#[tokio::test]
async fn tokens_expire() {
    let c = seeded(WatchCache::default()).await;
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    c.bind(
        Some("team"),
        "bot",
        ("ClusterRole", "view"),
        service_account("bot"),
    )
    .await;
    let soon = jiff::Timestamp::now() + jiff::SignedDuration::from_millis(1500);
    let token = issue(&c, "team", "bot", Some(soon)).await;
    let (_, list) = c
        .call(
            "alice",
            Method::GET,
            "/namespaces/team/serviceaccounts/bot/tokens",
            None,
        )
        .await;
    assert_eq!(list["items"][0]["spec"]["expiresAt"], json!(soon.to_string()));
    let mut lines = c.api.watch_as(&token, "/namespaces/team/models?watch=true").await;
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    let last = lines.next().await.unwrap();
    assert_eq!(last["type"], "ERROR", "{last}");
    assert_eq!(last["object"]["code"], 401);
    assert_eq!(lines.next().await, None);
    assert_eq!(
        c.status(&token, Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn watches_send_only_what_the_user_may_watch() {
    let c = seeded(WatchCache::default()).await;
    let mut lines = c.api.watch_as("view-user", "/models?watch=true").await;
    let first = lines.next().await.unwrap();
    assert_eq!(first["object"]["metadata"]["namespace"], "team");
    lines.quiet().await;
    c.create("/namespaces/other/models", model("hidden")).await;
    c.create("/namespaces/team/models", model("shown")).await;
    let next = lines.next().await.unwrap();
    assert_eq!(next["object"]["metadata"]["name"], "shown");
    lines.quiet().await;
    // Namespaces too.
    let mut ns = c.api.watch_as("view-user", "/namespaces?watch=true").await;
    assert_eq!(ns.next().await.unwrap()["object"]["metadata"]["name"], "team");
    ns.quiet().await;
    // Not watchable at all.
    let got = c
        .status(
            "view-user",
            Method::GET,
            "/namespaces/team/roles?watch=true",
            None,
        )
        .await;
    assert_eq!(got, StatusCode::FORBIDDEN);
    let got = c
        .status(
            "view-user",
            Method::GET,
            "/namespaces/other/models?watch=true",
            None,
        )
        .await;
    assert_eq!(got, StatusCode::NOT_FOUND);
}

async fn watch_ends_when_access_goes(cache: WatchCache) {
    let c = seeded(cache).await;
    // All of it: 403.
    let mut lines = c
        .api
        .watch_as("view-user", "/namespaces/team/models?watch=true")
        .await;
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    c.remove("/namespaces/team/rolebindings/view-user").await;
    let last = lines.next().await.unwrap();
    assert_eq!(
        (last["type"].clone(), last["object"]["code"].clone()),
        (json!("ERROR"), json!(403)),
        "{last}"
    );
    assert_eq!(lines.next().await, None);

    // Part of it: 410, so the client lists again.
    c.bind(Some("team"), "devs", ("ClusterRole", "view"), group("dev"))
        .await;
    c.bind(Some("other"), "devs", ("ClusterRole", "view"), group("dev"))
        .await;
    let mut lines = c.api.watch_as("dana", "/models?watch=true").await;
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    // More access does not end it.
    c.namespace("third").await;
    c.bind(Some("third"), "devs", ("ClusterRole", "view"), group("dev"))
        .await;
    lines.quiet().await;
    c.remove("/namespaces/other/rolebindings/devs").await;
    let last = lines.next().await.unwrap();
    assert_eq!(
        (last["type"].clone(), last["object"]["code"].clone()),
        (json!("ERROR"), json!(410)),
        "{last}"
    );
    assert_eq!(lines.next().await, None);
    // Losing access everywhere while keeping one namespace also shrinks it, even where
    // cluster-wide objects stay readable to everyone.
    c.bind(None, "dana-all", ("ClusterRole", "view"), user("dana"))
        .await;
    let mut providers = c.api.watch_as("dana", "/providers?watch=true").await;
    for _ in 0..3 {
        assert_eq!(providers.next().await.unwrap()["type"], "ADDED");
    }
    c.remove("/clusterrolebindings/dana-all").await;
    let last = providers.next().await.unwrap();
    assert_eq!(last["object"]["code"], 410, "{last}");
    // A watch of one namespace still covered goes on.
    let mut lines = c.api.watch_as("dana", "/namespaces/team/models?watch=true").await;
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    c.remove("/namespaces/third/rolebindings/devs").await;
    lines.quiet().await;

    // A revoked token: 401.
    c.create("/namespaces/team/serviceaccounts", account("bot")).await;
    c.bind(
        Some("team"),
        "bot",
        ("ClusterRole", "view"),
        service_account("bot"),
    )
    .await;
    let path = "/namespaces/team/serviceaccounts/bot/tokens";
    let (_, issued) = c.call("alice", Method::POST, path, None).await;
    let token = issued["token"].as_str().unwrap();
    let id = issued["metadata"]["name"].as_str().unwrap();
    let mut lines = c.api.watch_as(token, "/namespaces/team/models?watch=true").await;
    assert_eq!(lines.next().await.unwrap()["type"], "ADDED");
    c.remove(&format!("{path}/{id}")).await;
    let last = lines.next().await.unwrap();
    assert_eq!(
        (last["type"].clone(), last["object"]["code"].clone()),
        (json!("ERROR"), json!(401)),
        "{last}"
    );
    assert_eq!(lines.next().await, None);
}

#[tokio::test]
async fn watches_end_when_access_goes() {
    watch_ends_when_access_goes(WatchCache::default()).await;
}

#[tokio::test]
async fn watches_end_when_access_goes_without_the_watch_cache() {
    watch_ends_when_access_goes(no_cache()).await;
}

#[tokio::test]
async fn access_reviews() {
    let c = seeded(WatchCache::default()).await;
    let review = |verb: &str, ns: &str| json!({ "verb": verb, "resource": "models", "namespace": ns });
    let ask = |who: &'static str, body: Value| {
        let c = &c;
        async move { c.call(who, Method::POST, "/accessreviews", Some(body)).await }
    };
    // About oneself: always allowed to ask.
    let (status, body) = ask("view-user", review("get", "team")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kind"], "AccessReview");
    assert_eq!(body["status"]["allowed"], true);
    assert_eq!(body["spec"]["user"], "view-user");
    assert_eq!(
        ask("view-user", review("create", "team")).await.1["status"]["allowed"],
        false
    );
    assert_eq!(
        ask("nobody", review("get", "team")).await.1["status"]["allowed"],
        false
    );
    assert_eq!(
        ask("alice", review("delete", "other")).await.1["status"]["allowed"],
        true
    );
    // About someone else: needs `create` on accessreviews.
    let mut about_dana = review("get", "team");
    about_dana["user"] = json!("dana");
    about_dana["groups"] = json!(["dev"]);
    assert_eq!(
        ask("view-user", about_dana.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask("admin-user", about_dana.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        ask("alice", about_dana.clone()).await.1["status"]["allowed"],
        false
    );
    c.bind(Some("team"), "devs", ("ClusterRole", "view"), group("dev"))
        .await;
    let (status, body) = ask("root", about_dana).await;
    assert_eq!(
        (status, body["status"]["allowed"].clone()),
        (StatusCode::OK, json!(true)),
        "{body}"
    );
    // Everyone asked about is signed in.
    c.bind(
        Some("other"),
        "all",
        ("ClusterRole", "view"),
        group("system:authenticated"),
    )
    .await;
    let mut about_yuki = review("list", "other");
    about_yuki["user"] = json!("yuki");
    assert_eq!(ask("root", about_yuki).await.1["status"]["allowed"], true);
    // Malformed.
    let mut groups_only = review("get", "team");
    groups_only["groups"] = json!(["dev"]);
    assert_eq!(ask("root", groups_only).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        ask("root", json!({ "verb": "get" })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        c.status("root", Method::GET, "/accessreviews", None).await,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn only_admins_are_served_before_permissions_load() {
    let store = Arc::new(Flaky::default());
    store.no_watch.store(true, std::sync::atomic::Ordering::SeqCst);
    let options = Options {
        admins: Admins::new(["alice"]).unwrap(),
        ..Options::default()
    };
    let api = Api {
        router: App::new(store, users(), options).router(),
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (status, body) = api.call_as("view-user", Method::GET, "/namespaces", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["message"].as_str().unwrap().contains("permissions"),
        "{body}"
    );
    // Service account tokens cannot be checked yet either.
    let token = format!("mola_sa_{}", "0".repeat(64));
    assert_eq!(
        api.status_as(&token, Method::GET, "/namespaces", None).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // Unknown tokens of another shape are still rejected.
    assert_eq!(
        api.status_as("who", Method::GET, "/namespaces", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        api.status_as("alice", Method::GET, "/namespaces", None).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn permissions_wait_for_every_kind_they_are_built_from() {
    let store = Arc::new(Flaky::default());
    store.inner.create(namespace("team")).await.unwrap();
    let binding = binding(
        false,
        "view-user",
        ("ClusterRole", "view"),
        vec![user("view-user")],
    );
    let mut binding = binding;
    binding["metadata"]["namespace"] = json!("team");
    store.inner.create(binding).await.unwrap();
    // Tokens cannot be read, so the policy would be incomplete.
    *store.broken_kind.lock().unwrap() = Some("ServiceAccountToken".into());
    let options = Options {
        admins: Admins::new(["alice"]).unwrap(),
        ..Options::default()
    };
    let api = Api {
        router: App::new(store.clone(), users(), options).router(),
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        api.status_as("view-user", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (status, _) = api.send(request(Method::GET, "/readyz", None, None)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Readable again: the policy loads, with the binding.
    *store.broken_kind.lock().unwrap() = None;
    wait_ready(&api).await;
    assert_eq!(
        api.status_as("view-user", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
}
