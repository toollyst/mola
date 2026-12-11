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
        router: App::new(Arc::new(MemStore::new()), tokens).router(),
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
