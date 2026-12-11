//! TLS against the server from `dev/test-postgres.sh`: its certificate names only
//! `localhost`, and the role `mola_mtls` may only log in with the client certificate.

mod common;

use std::{path::PathBuf, sync::Arc, time::Duration};

use futures::StreamExt;
use mola_parts::resource_store::{Query, ResKey, ResourceStore, StoreError};
use mola_store_postgres::{Config, Tls};
use mola_types::Revision;

/// Settings for a new schema with TLS trusting `ca` (a file in the certificate folder).
async fn tls_config(ca: &str) -> Option<(Config, PathBuf)> {
    let certs = common::certs()?;
    let mut cfg = common::config().await?;
    cfg.tls = Some(Tls {
        ca_file: Some(certs.join(ca)),
        ..Tls::default()
    });
    Some((cfg, certs))
}

/// Whether the server sees TLS on every connection with this application name; `None` if
/// there are none.
async fn server_sees_tls(application_name: &str) -> Option<bool> {
    let rows = common::admin()
        .await
        .query(
            "SELECT s.ssl FROM pg_stat_ssl s JOIN pg_stat_activity a USING (pid) \
             WHERE a.application_name = $1",
            &[&application_name],
        )
        .await
        .unwrap();
    (!rows.is_empty()).then(|| rows.iter().all(|r| r.get::<_, bool>(0)))
}

fn some_key() -> ResKey {
    ResKey {
        kind: "T".into(),
        namespace: None,
        name: "x".into(),
    }
}

#[tokio::test]
async fn connections_use_tls_with_a_trusted_ca() {
    let Some((cfg, _)) = tls_config("ca.crt").await else {
        return;
    };
    let schema = cfg.schema.clone();
    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            store.get(&some_key()).await.unwrap();
            // Also open the notification connection.
            let q = Query {
                kind: "T".into(),
                namespace: None,
            };
            let mut w = store.watch(&q, Revision(0)).await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(300), w.next())
                    .await
                    .is_err()
            );

            assert_eq!(server_sees_tls(&schema).await, Some(true), "pool connections");
            assert_eq!(
                server_sees_tls(&format!("{schema}-listen")).await,
                Some(true),
                "listener"
            );
        })
        .await;
}

#[tokio::test]
async fn without_tls_connections_are_plain() {
    let Some(db) = common::pg(None).await else { return };
    db.run(async |pg| {
        pg.resource_store().get(&some_key()).await.unwrap();
        assert_eq!(server_sees_tls(pg.schema()).await, Some(false));
    })
    .await;
}

#[tokio::test]
async fn untrusted_server_certificate_is_rejected() {
    let Some((cfg, _)) = tls_config("other-ca.crt").await else {
        return;
    };
    let err = common::connect_fails(cfg, "a CA that did not sign the server is refused").await;
    assert!(err.contains("certificate"), "{err}");
}

#[tokio::test]
async fn server_certificate_must_name_the_host() {
    let Some((mut cfg, _)) = tls_config("ca.crt").await else {
        return;
    };
    assert!(
        cfg.url.contains("@localhost:"),
        "test URL must use localhost: {}",
        cfg.url
    );
    cfg.url = cfg.url.replacen("@localhost:", "@127.0.0.1:", 1);
    let err = common::connect_fails(cfg, "the certificate names only localhost").await;
    assert!(err.contains("certificate"), "{err}");
}

#[tokio::test]
async fn client_certificate_logs_in_where_required() {
    let Some((mut cfg, certs)) = tls_config("ca.crt").await else {
        return;
    };
    assert!(
        cfg.url.contains("postgres:mola@"),
        "unexpected test URL: {}",
        cfg.url
    );
    cfg.url = cfg.url.replacen("postgres:mola@", "mola_mtls@", 1);

    let err = common::connect_fails(cfg.clone(), "mola_mtls needs a client certificate").await;
    assert!(err.contains("certificate"), "{err}");

    let tls = cfg.tls.as_mut().unwrap();
    tls.cert_file = Some(certs.join("client.crt"));
    tls.key_file = Some(certs.join("client.key"));
    common::connect(cfg)
        .await
        .run(async |pg| {
            pg.resource_store().get(&some_key()).await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn tls_is_required_even_when_the_server_declines_it() {
    let Some((mut cfg, _)) = tls_config("ca.crt").await else {
        return;
    };
    let _proxy = common::proxy::Proxy::start(&mut cfg, true).await;
    let err = common::connect_fails(cfg, "no fallback to plain text").await;
    assert!(err.contains("TLS"), "{err}");
}

/// Replaces `dst` the way certificate tools do: write a new file, then rename it over.
fn replace(dst: &std::path::Path, contents: &[u8]) {
    let tmp = dst.with_extension("new");
    std::fs::write(&tmp, contents).unwrap();
    std::fs::rename(&tmp, dst).unwrap();
}

#[tokio::test]
async fn changed_files_are_used_by_new_connections() {
    let Some((mut cfg, certs)) = tls_config("ca.crt").await else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("mola-{}", cfg.schema));
    std::fs::create_dir_all(&dir).unwrap();
    let ca = dir.join("ca.crt");
    let good = std::fs::read(certs.join("ca.crt")).unwrap();
    let other = std::fs::read(certs.join("other-ca.crt")).unwrap();
    std::fs::write(&ca, &good).unwrap();
    cfg.tls.as_mut().unwrap().ca_file = Some(ca.clone());
    // Every connection is replaced after this, so each step below opens a new one.
    cfg.max_lifetime = Duration::from_millis(100);
    let lifetime = Duration::from_millis(250);

    common::connect(cfg)
        .await
        .run(async |pg| {
            let store = pg.resource_store();
            store.get(&some_key()).await.expect("trusted CA");

            replace(&ca, b"half written");
            tokio::time::sleep(lifetime).await;
            store
                .get(&some_key())
                .await
                .expect("an unreadable file keeps the last good one in use");

            replace(&ca, &other);
            tokio::time::sleep(lifetime).await;
            let err = store.get(&some_key()).await.unwrap_err();
            assert!(
                matches!(err, StoreError::Unavailable(_)),
                "the new CA is used: {err:?}"
            );

            replace(&ca, &good);
            tokio::time::sleep(lifetime).await;
            store
                .get(&some_key())
                .await
                .expect("the trusted CA again, without a restart");
        })
        .await;
    let _ = std::fs::remove_dir_all(dir);
}

mod over_tls {
    use super::*;
    mola_conformance::resource_store_tests!(async || {
        let (cfg, _) = tls_config("ca.crt").await?;
        Some(common::connect(cfg).await.map(|p| Arc::new(p.resource_store())))
    });
}
