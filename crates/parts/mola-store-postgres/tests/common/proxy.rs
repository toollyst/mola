//! A TCP proxy in front of the test database, for faults a real network can cause.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use mola_store_postgres::Config;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp},
    sync::watch,
};

/// The 8-byte message a client sends to ask for TLS.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

pub struct Proxy {
    /// Connections numbered below this forward nothing more.
    frozen_below: watch::Sender<u64>,
    next: Arc<AtomicU64>,
}

impl Proxy {
    /// Starts a proxy to the database in `cfg.url` and points `cfg.url` at it, keeping the
    /// host name `localhost` so TLS host checks still pass. With `decline_tls`, the proxy
    /// answers a client's TLS request with "no", as a server without TLS, or an attacker in
    /// the middle, would.
    pub async fn start(cfg: &mut Config, decline_tls: bool) -> Self {
        let parsed: tokio_postgres::Config = cfg.url.parse().unwrap();
        let port = *parsed.get_ports().first().unwrap();
        let at = format!("@localhost:{port}");
        assert!(cfg.url.contains(&at), "unexpected test URL: {}", cfg.url);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = listener.local_addr().unwrap().port();
        cfg.url = cfg.url.replacen(&at, &format!("@localhost:{own}"), 1);

        let (frozen_below, _) = watch::channel(0);
        let next = Arc::new(AtomicU64::new(0));
        let (frozen, counter) = (frozen_below.clone(), next.clone());
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let id = counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(id, client, port, decline_tls, frozen.subscribe()));
            }
        });
        Self { frozen_below, next }
    }

    /// Makes every connection open now go silent: nothing more arrives on either side, and
    /// nothing closes, like a dropped NAT entry or a dead network path.
    pub fn freeze_current(&self) {
        self.frozen_below.send_replace(self.next.load(Ordering::SeqCst));
    }
}

async fn serve(id: u64, mut client: TcpStream, port: u16, decline_tls: bool, frozen: watch::Receiver<u64>) {
    let Ok(server) = TcpStream::connect(("127.0.0.1", port)).await else {
        return;
    };
    let mut first = [0; 8];
    if client.read_exact(&mut first).await.is_err() {
        return;
    }
    let (sr, mut sw) = server.into_split();
    let sent = if decline_tls && first == SSL_REQUEST {
        client.write_all(b"N").await
    } else {
        sw.write_all(&first).await
    };
    if sent.is_err() {
        return;
    }
    let (cr, cw) = client.into_split();
    tokio::spawn(pipe(id, cr, sw, frozen.clone()));
    pipe(id, sr, cw, frozen).await;
}

async fn pipe(
    id: u64,
    mut from: tcp::OwnedReadHalf,
    mut to: tcp::OwnedWriteHalf,
    frozen_below: watch::Receiver<u64>,
) {
    let mut buf = vec![0; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if id < *frozen_below.borrow() {
            std::future::pending::<()>().await;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}
