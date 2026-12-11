//! Serving over TCP: TLS, certificate reload and shutdown.

mod common;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use axum::body::Bytes;
use common::*;
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, StatusCode,
    body::Incoming,
    client::conn::{http1, http2},
    header,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use mola_apiserver::{App, ServerTls, Tokens};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, ServerName},
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
};
use tokio_rustls::{TlsConnector, client::TlsStream};

/// A server on a free local port; dropping `stop` (or sending on it) shuts it down.
struct Running {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    done: JoinHandle<Result<(), String>>,
}

async fn start(app: App, tls: Option<ServerTls>) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let done = tokio::spawn(async move {
        app.serve(listener, tls.as_ref(), async {
            let _ = stopped.await;
        })
        .await
    });
    Running { addr, stop, done }
}

fn get(path: &str) -> Request<Full<Bytes>> {
    Request::get(path)
        .header(header::HOST, "localhost")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Full::default())
        .unwrap()
}

fn post(path: &str, body: serde_json::Value) -> Request<Full<Bytes>> {
    Request::post(path)
        .header(header::HOST, "localhost")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

async fn plain(addr: SocketAddr) -> http1::SendRequest<Full<Bytes>> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (send, conn) = http1::handshake(TokioIo::new(tcp)).await.unwrap();
    tokio::spawn(conn);
    send
}

async fn text(res: hyper::Response<Incoming>) -> (StatusCode, String) {
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// Reads one line from a streaming body, or `None` at its end.
async fn line(body: &mut Incoming, buf: &mut Vec<u8>) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(i) = buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                return Some(String::from_utf8(line).unwrap());
            }
            match body.frame().await {
                Some(frame) => {
                    if let Ok(data) = frame.unwrap().into_data() {
                        buf.extend_from_slice(&data);
                    }
                }
                None => return None,
            }
        }
    })
    .await
    .expect("nothing within 5s")
}

#[tokio::test]
async fn shutdown_ends_watches_and_finishes_requests_in_flight() {
    let store = Arc::new(Flaky::default());
    let app = App::new(store.clone(), Tokens::fixed([(TOKEN, "alice")]));
    let server = start(app, None).await;

    let mut watcher = plain(server.addr).await;
    let res = watcher
        .send_request(get(&format!("{PREFIX}/namespaces?watch=true")))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let mut watch = res.into_body();
    let mut buf = Vec::new();
    // The watch is live.
    let (status, _) = text(
        plain(server.addr)
            .await
            .send_request(post(&format!("{PREFIX}/namespaces"), namespace("team")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(line(&mut watch, &mut buf).await.unwrap().contains("\"ADDED\""));

    // A readiness check that is still running when shutdown starts.
    *store.hold.lock().unwrap() = Some("default".into());
    let mut probe = plain(server.addr).await;
    let in_flight =
        tokio::spawn(async move { text(probe.send_request(get("/readyz")).await.unwrap()).await });
    store.held.notified().await;

    server.stop.send(()).unwrap();
    // Open watches end; by then the listener is closed and new connections are refused.
    assert_eq!(line(&mut watch, &mut buf).await, None);
    assert!(
        TcpStream::connect(server.addr).await.is_err(),
        "still accepting after shutdown started"
    );
    // The server waits for the request in flight, which then completes: not ready.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !server.done.is_finished(),
        "stopped before the request in flight finished"
    );
    store.release.notify_one();
    let (status, body) = in_flight.await.unwrap();
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, "shutting down\n")
    );
    let result = tokio::time::timeout(Duration::from_secs(5), server.done)
        .await
        .expect("server did not stop")
        .unwrap();
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn shutdown_ends_cached_watches_and_stops_the_cache() {
    let store = Arc::new(Flaky::default());
    let app = App::new(store.clone(), Tokens::fixed([(TOKEN, "alice")]));
    // Routes kept past shutdown keep the cache's state, not its feeders.
    let routes = Api { router: app.router() };
    wait_for_cache(&routes, &store).await;
    let server = start(app, None).await;

    let watches = store.watch_calls();
    let res = plain(server.addr)
        .await
        .send_request(get(&format!("{PREFIX}/namespaces?watch=true")))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(store.watch_calls(), watches, "not served by the cache");
    let mut watch = res.into_body();
    let mut buf = Vec::new();
    routes.create("/namespaces", namespace("team")).await;
    assert!(line(&mut watch, &mut buf).await.unwrap().contains("\"ADDED\""));

    server.stop.send(()).unwrap();
    assert_eq!(line(&mut watch, &mut buf).await, None);
    assert_eq!(server.done.await.unwrap(), Ok(()));
    // The feeders are gone: only the test and the kept routes hold the store.
    tokio::time::timeout(Duration::from_secs(5), async {
        while Arc::strong_count(&store) > 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the cache still runs after shutdown");
}

#[tokio::test]
async fn plain_http_serves_the_api() {
    let app = App::new(Arc::new(Flaky::default()), Tokens::fixed([(TOKEN, "alice")]));
    let server = start(app, None).await;
    let mut send = plain(server.addr).await;
    let (status, body) = text(send.send_request(get("/healthz")).await.unwrap()).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, "ok\n"));
    let (status, body) = text(
        send.send_request(get(&format!("{PREFIX}/namespaces")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    drop(server.stop);
    assert_eq!(server.done.await.unwrap(), Ok(()));
}

/// A CA, and a server certificate for `localhost` signed by it.
struct Pki {
    ca: CertificateDer<'static>,
    cert_pem: String,
    key_pem: String,
}

fn pki(name: &str) -> Pki {
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name.push(DnType::CommonName, name);
    let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    Pki {
        ca: ca.der().clone(),
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mola-apiserver-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes the files and makes sure their stamp changed.
fn install(tls: &ServerTls, pki: &Pki) {
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&tls.cert_file, &pki.cert_pem).unwrap();
    std::fs::write(&tls.key_file, &pki.key_pem).unwrap();
}

#[allow(deprecated, reason = "the server uses ring too")]
fn connector(ca: &CertificateDer<'static>, alpn: &[&[u8]]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(ca.clone()).unwrap();
    let mut config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

async fn tls_connect(
    addr: SocketAddr,
    ca: &CertificateDer<'static>,
    alpn: &[&[u8]],
) -> std::io::Result<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await?;
    connector(ca, alpn)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
}

async fn tls_http1(addr: SocketAddr, ca: &CertificateDer<'static>) -> http1::SendRequest<Full<Bytes>> {
    let stream = tls_connect(addr, ca, &[b"http/1.1"])
        .await
        .expect("TLS handshake");
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    let (send, conn) = http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(conn);
    send
}

#[tokio::test]
async fn tls_serves_new_certificates_without_restart() {
    let dir = scratch("tls");
    let tls = ServerTls {
        cert_file: dir.join("server.crt"),
        key_file: dir.join("server.key"),
    };
    let first = pki("first CA");
    install(&tls, &first);
    let app = App::new(Arc::new(Flaky::default()), Tokens::fixed([(TOKEN, "alice")]));
    let server = start(app, Some(tls.clone())).await;

    let mut old = tls_http1(server.addr, &first.ca).await;
    let (status, _) = text(
        old.send_request(get(&format!("{PREFIX}/namespaces")))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // HTTP/2 is offered through ALPN.
    let stream = tls_connect(server.addr, &first.ca, &[b"h2", b"http/1.1"])
        .await
        .unwrap();
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    let (mut h2, conn) = http2::handshake::<_, _, Full<Bytes>>(TokioExecutor::new(), TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get(format!("https://localhost{PREFIX}/namespaces"))
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Full::default())
        .unwrap();
    let res = h2.send_request(req).await.unwrap();
    assert_eq!(res.version(), hyper::Version::HTTP_2);
    assert_eq!(text(res).await.0, StatusCode::OK);

    // Replace the files: new connections get the new certificate.
    let second = pki("second CA");
    install(&tls, &second);
    let refused = tls_connect(server.addr, &first.ca, &[]).await;
    assert!(refused.is_err(), "the old CA still verifies the server");
    let mut new = tls_http1(server.addr, &second.ca).await;
    let (status, _) = text(new.send_request(get("/healthz")).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    // A connection opened before keeps working.
    let (status, _) = text(old.send_request(get("/healthz")).await.unwrap()).await;
    assert_eq!(status, StatusCode::OK);

    // Broken files keep the last good certificate.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&tls.cert_file, "not a certificate").unwrap();
    tls_http1(server.addr, &second.ca).await;
    // A key that does not match the certificate too.
    install(&tls, &first);
    std::fs::write(&tls.key_file, &second.key_pem).unwrap();
    tls_http1(server.addr, &second.ca).await;
    // Fixed files are used again.
    install(&tls, &first);
    tls_http1(server.addr, &first.ca).await;

    // Plain HTTP on the TLS port gets no answer.
    let tcp = TcpStream::connect(server.addr).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(5), async move {
        let (mut send, conn) = http1::handshake(TokioIo::new(tcp)).await?;
        tokio::spawn(conn);
        send.send_request(get("/healthz")).await
    })
    .await
    .expect("plain HTTP on the TLS port hung");
    assert!(result.is_err());

    drop(server.stop);
    assert_eq!(server.done.await.unwrap(), Ok(()));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn tls_files_must_load_at_start() {
    let dir = scratch("tls-start");
    let tls = ServerTls {
        cert_file: dir.join("missing.crt"),
        key_file: dir.join("missing.key"),
    };
    let app = App::new(Arc::new(Flaky::default()), Tokens::fixed([(TOKEN, "alice")]));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err = app
        .serve(listener, Some(&tls), std::future::pending())
        .await
        .unwrap_err();
    assert!(err.contains("missing.crt"), "{err}");

    let ca = pki("ca");
    std::fs::write(&tls.cert_file, &ca.cert_pem).unwrap();
    std::fs::write(&tls.key_file, pki("other").key_pem).unwrap();
    let app = App::new(Arc::new(Flaky::default()), Tokens::fixed([(TOKEN, "alice")]));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err = app
        .serve(listener, Some(&tls), std::future::pending())
        .await
        .unwrap_err();
    assert!(err.contains("certificate and key"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}
