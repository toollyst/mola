//! A TCP proxy in front of the test database, for faults a real network can cause.

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use mola_store_postgres::Config;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, tcp},
};

/// The 8-byte message a client sends to ask for TLS.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

#[derive(Default)]
struct State {
    /// Plain-text connections whose startup message names a `*-listen` application.
    listeners: HashSet<u64>,
    /// Connections that forward nothing more.
    frozen: HashSet<u64>,
    /// Every connection so far.
    all: HashSet<u64>,
}

pub struct Proxy {
    state: Arc<Mutex<State>>,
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

        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        tokio::spawn(async move {
            let next = AtomicU64::new(0);
            while let Ok((client, _)) = listener.accept().await {
                let id = next.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(serve(id, client, port, decline_tls, shared.clone()));
            }
        });
        Self { state }
    }

    /// Makes the notification connections open now go silent: nothing more arrives on
    /// either side, and nothing closes, like a dropped NAT entry or a dead network path.
    /// Only plain-text connections can be told apart.
    pub fn freeze_listeners(&self) {
        let mut st = self.state.lock().unwrap();
        let ids: Vec<u64> = st.listeners.iter().copied().collect();
        st.frozen.extend(ids);
    }

    /// Like [`Proxy::freeze_listeners`], for every connection open now, pooled ones
    /// included. Connections opened later work.
    pub fn freeze_all(&self) {
        let mut st = self.state.lock().unwrap();
        let ids: Vec<u64> = st.all.iter().copied().collect();
        st.frozen.extend(ids);
    }
}

async fn serve(id: u64, mut client: TcpStream, port: u16, decline_tls: bool, state: Arc<Mutex<State>>) {
    let Ok(server) = TcpStream::connect(("127.0.0.1", port)).await else {
        return;
    };
    state.lock().unwrap().all.insert(id);
    let (sr, mut sw) = server.into_split();
    let mut first = [0; 8];
    if client.read_exact(&mut first).await.is_err() {
        return;
    }
    let sent = if first == SSL_REQUEST {
        if decline_tls {
            client.write_all(b"N").await
        } else {
            sw.write_all(&first).await
        }
    } else {
        // A plain startup message: length, protocol version, then name/value pairs.
        let len = u32::from_be_bytes([first[0], first[1], first[2], first[3]]) as usize;
        let mut rest = vec![0; len.saturating_sub(8)];
        if client.read_exact(&mut rest).await.is_err() {
            return;
        }
        if rest.windows(8).any(|w| w == b"-listen\0") {
            state.lock().unwrap().listeners.insert(id);
        }
        let mut whole = first.to_vec();
        whole.extend_from_slice(&rest);
        sw.write_all(&whole).await
    };
    if sent.is_err() {
        return;
    }
    let (cr, cw) = client.into_split();
    tokio::spawn(pipe(id, cr, sw, state.clone()));
    pipe(id, sr, cw, state).await;
}

async fn pipe(id: u64, mut from: tcp::OwnedReadHalf, mut to: tcp::OwnedWriteHalf, state: Arc<Mutex<State>>) {
    let mut buf = vec![0; 16 * 1024];
    loop {
        let n = match from.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        if state.lock().unwrap().frozen.contains(&id) {
            std::future::pending::<()>().await;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}
