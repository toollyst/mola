//! One `LISTEN` connection per database, shared by every watch stream.
//!
//! Notifications only wake watchers; they then read `changes` themselves. So a lost
//! notification or a reconnect costs at most one poll interval, never a missed change.
//!
//! The connection is replaced when the server closes it, and also when it stops answering
//! a periodic `SELECT 1`: a connection dropped by the network without notice would
//! otherwise look idle forever, and watchers would only see changes when they poll.

use std::{sync::Mutex, time::Duration};

use futures::{StreamExt, stream};
use tokio::{sync::watch, task::JoinHandle, time::timeout};
use tokio_postgres::AsyncMessage;

use crate::tls::Connector;

/// Wait before connecting again after a failure.
const RETRY: Duration = Duration::from_secs(1);
/// Limit for opening the connection, including TLS and authentication.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Listener {
    config: tokio_postgres::Config,
    tls: Connector,
    channel: String,
    check: Duration,
    running: Mutex<Option<(watch::Sender<u64>, JoinHandle<()>)>>,
}

impl Listener {
    pub(crate) fn new(
        mut config: tokio_postgres::Config,
        tls: Connector,
        channel: String,
        check: Duration,
    ) -> Self {
        let name = format!("{}-listen", config.get_application_name().unwrap_or("mola"));
        config.application_name(name);
        Self {
            config,
            tls,
            channel,
            check: check.max(Duration::from_millis(10)),
            running: Mutex::new(None),
        }
    }

    /// A receiver whose value changes on every notification. Starts the listener task on
    /// first use, and again if it stopped (for example with the runtime that ran it).
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((tx, task)) = running.as_ref()
            && !task.is_finished()
        {
            return tx.subscribe();
        }
        let (tx, rx) = watch::channel(0);
        let task = tokio::spawn(run(
            self.config.clone(),
            self.tls.clone(),
            format!("LISTEN \"{}\"", self.channel),
            self.check,
            tx.clone(),
        ));
        *running = Some((tx, task));
        rx
    }
}

fn wake(tx: &watch::Sender<u64>) {
    tx.send_modify(|v| *v = v.wrapping_add(1));
}

/// Aborts the task when dropped.
struct Abort(JoinHandle<()>);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Keeps one connection listening until every receiver is gone, reconnecting on failure.
async fn run(
    config: tokio_postgres::Config,
    tls: Connector,
    listen: String,
    check: Duration,
    tx: watch::Sender<u64>,
) {
    while !tx.is_closed() {
        listen_once(&config, tls.clone(), &listen, check, &tx).await;
        if tx.is_closed() {
            return;
        }
        tokio::time::sleep(RETRY).await;
    }
}

/// One connection: listens until it fails, stops answering, or nobody is subscribed.
async fn listen_once(
    config: &tokio_postgres::Config,
    tls: Connector,
    listen: &str,
    check: Duration,
    tx: &watch::Sender<u64>,
) {
    let Ok(Ok((client, mut conn))) = timeout(CONNECT_TIMEOUT, config.connect(tls)).await else {
        return;
    };
    // Drives the connection and turns notifications into wake-ups; ends when it closes.
    let notify = tx.clone();
    let mut driver = Abort(tokio::spawn(async move {
        let mut messages = stream::poll_fn(move |cx| conn.poll_message(cx));
        while let Some(Ok(m)) = messages.next().await {
            if let AsyncMessage::Notification(_) = m {
                wake(&notify);
            }
        }
    }));
    if !matches!(timeout(check, client.batch_execute(listen)).await, Ok(Ok(()))) {
        return;
    }
    // Changes may have landed while we were not listening.
    wake(tx);
    loop {
        tokio::select! {
            _ = &mut driver.0 => return,
            _ = tokio::time::sleep(check) => {
                if tx.is_closed() {
                    return;
                }
                if !matches!(timeout(check, client.simple_query("SELECT 1")).await, Ok(Ok(_))) {
                    return;
                }
            }
        }
    }
}
