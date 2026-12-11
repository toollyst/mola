//! Tokens read from a file, and read again when it changes.

mod common;

use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::http::{Method, StatusCode};
use common::*;
use mola_apiserver::{App, Tokens};
use mola_fakes::MemStore;

/// A fresh directory for one test's files.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mola-apiserver-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `text` so that the change is visible even on file systems with coarse mtimes.
fn rewrite(path: &PathBuf, text: &str) {
    let stamp = || {
        std::fs::metadata(path)
            .ok()
            .map(|m| (m.modified().unwrap(), m.len()))
    };
    let before = stamp();
    loop {
        std::fs::write(path, text).unwrap();
        if stamp() != before {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

async fn status_with(api: &Api, token: &str) -> StatusCode {
    api.send(request(
        Method::GET,
        &format!("{PREFIX}/namespaces"),
        Some(token),
        None,
    ))
    .await
    .0
}

#[tokio::test]
async fn token_file_changes_apply_without_restart() {
    let dir = scratch("tokens");
    let file = dir.join("tokens");
    rewrite(&file, "# admins\nfirst,alice\n");
    let tokens = Tokens::from_file(&file).unwrap();
    let api = Api {
        router: App::new(Arc::new(MemStore::new()), tokens, everyone_admin()).router(),
    };
    assert_eq!(status_with(&api, "first").await, StatusCode::OK);
    assert_eq!(status_with(&api, "second").await, StatusCode::UNAUTHORIZED);

    // Revoke one token and add another.
    rewrite(&file, "second-token,bob\n");
    assert_eq!(status_with(&api, "first").await, StatusCode::UNAUTHORIZED);
    assert_eq!(status_with(&api, "second-token").await, StatusCode::OK);

    // A broken or missing file keeps the last good tokens.
    rewrite(&file, "garbage without a comma\n");
    assert_eq!(status_with(&api, "second-token").await, StatusCode::OK);
    assert_eq!(status_with(&api, "second-token").await, StatusCode::OK);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(status_with(&api, "second-token").await, StatusCode::OK);

    // And a fixed file is picked up again.
    rewrite(&file, "third,carol\n");
    assert_eq!(status_with(&api, "third").await, StatusCode::OK);
    assert_eq!(status_with(&api, "second-token").await, StatusCode::UNAUTHORIZED);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn token_file_must_load_at_start() {
    let dir = scratch("tokens-start");
    let missing = Tokens::from_file(dir.join("missing")).err().unwrap();
    assert!(missing.contains("missing"), "{missing}");
    let empty = dir.join("empty");
    std::fs::write(&empty, "# nobody\n").unwrap();
    assert_eq!(Tokens::from_file(&empty).err().unwrap(), "no tokens");
    let _ = std::fs::remove_dir_all(dir);
}

/// Every signed-in user is an admin: these tests are about who is signed in.
fn everyone_admin() -> mola_apiserver::Options {
    mola_apiserver::Options {
        admins: mola_apiserver::Admins::new(["group:system:authenticated"]).unwrap(),
        ..mola_apiserver::Options::default()
    }
}

#[tokio::test]
async fn token_file_groups_count_for_admins_and_bindings() {
    let dir = scratch("tokens-groups");
    let file = dir.join("tokens");
    rewrite(&file, "a,alice,ops\nb,bob,dev; qa\nc,carol\n");
    let options = mola_apiserver::Options {
        admins: mola_apiserver::Admins::new(["group:ops"]).unwrap(),
        ..mola_apiserver::Options::default()
    };
    let api = Api {
        router: App::new(
            Arc::new(MemStore::new()),
            Tokens::from_file(&file).unwrap(),
            options,
        )
        .router(),
    };
    wait_ready(&api).await;
    // alice is an admin through her group.
    let (status, body) = api
        .call_as("a", Method::POST, "/namespaces", Some(namespace("team")))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let binding = serde_json::json!({
        "apiVersion": "core/v1",
        "kind": "RoleBinding",
        "metadata": { "name": "qa" },
        "spec": {
            "roleRef": { "kind": "ClusterRole", "name": "view" },
            "subjects": [{ "kind": "Group", "name": "qa" }],
        },
    });
    let (status, body) = api
        .call_as("a", Method::POST, "/namespaces/team/rolebindings", Some(binding))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    // bob through his second group; carol has none.
    assert_eq!(
        api.status_as("b", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        api.status_as("c", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
    // Groups change with the file.
    rewrite(&file, "a,alice,ops\nb,bob\nc,carol,qa\n");
    assert_eq!(
        api.status_as("b", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.status_as("c", Method::GET, "/namespaces/team/models", None)
            .await,
        StatusCode::OK
    );
    // An empty group is a mistake.
    rewrite(&file, "a,alice,ops;\n");
    assert!(Tokens::from_file(&file).err().unwrap().contains("group1;group2"));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn watches_end_when_the_token_leaves_the_file() {
    let dir = scratch("tokens-watch");
    let file = dir.join("tokens");
    rewrite(&file, "a,alice\nb,bob\n");
    let api = Api {
        router: App::new(
            Arc::new(MemStore::new()),
            Tokens::from_file(&file).unwrap(),
            everyone_admin(),
        )
        .router(),
    };
    // Loaded first, so only the file change can end the watch.
    wait_ready(&api).await;
    let mut kept = api.watch_as("a", "/namespaces?watch=true").await;
    let mut dropped = api.watch_as("b", "/namespaces?watch=true").await;
    rewrite(&file, "a,alice\n");
    let last = dropped.next().await.unwrap();
    assert_eq!(last["type"], "ERROR", "{last}");
    assert_eq!(last["object"]["code"], 401);
    assert_eq!(dropped.next().await, None);
    kept.quiet().await;
    let _ = std::fs::remove_dir_all(dir);
}
