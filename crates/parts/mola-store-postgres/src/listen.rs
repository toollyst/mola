//! One `LISTEN` connection per database, shared by every watch stream.
//!
//! Notifications only wake watchers; they then read `changes` themselves. So a lost
//! notification or a reconnect costs at most one poll interval, never a missed change.

use std::{sync::Mutex, time::Duration};

use futures::{StreamExt, stream};
use tokio::{sync::watch, task::JoinHandle};
use tokio_postgres::{AsyncMessage, NoTls};

const RETRY: Duration = Duration::from_secs(1);
const IDLE_CHECK: Duration = Duration::from_secs(5);

pub(crate) struct Listener {
    config: tokio_postgres::Config,
    channel: String,
    running: Mutex<Option<(watch::Sender<u64>, JoinHandle<()>)>>,
}

impl Listener {
    pub(crate) fn new(config: tokio_postgres::Config, channel: String) -> Self {
        Self {
            config,
            channel,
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
        let task = tokio::spawn(run(self.config.clone(), self.channel.clone(), tx.clone()));
        *running = Some((tx, task));
        rx
    }
}

/// Keeps one connection listening until every receiver is gone, reconnecting on failure.
async fn run(config: tokio_postgres::Config, channel: String, tx: watch::Sender<u64>) {
    let wake = |tx: &watch::Sender<u64>| tx.send_modify(|v| *v = v.wrapping_add(1));
    loop {
        if tx.is_closed() {
            return;
        }
        let Ok((client, mut conn)) = config.connect(NoTls).await else {
            tokio::time::sleep(RETRY).await;
            continue;
        };
        let mut messages = stream::poll_fn(move |cx| conn.poll_message(cx));
        let sql = format!("LISTEN \"{channel}\"");
        {
            let listen = client.batch_execute(&sql);
            tokio::pin!(listen);
            let mut listening = false;
            loop {
                tokio::select! {
                    r = &mut listen, if !listening => {
                        if r.is_err() {
                            break;
                        }
                        listening = true;
                        // Changes may have landed while we were not listening.
                        wake(&tx);
                    }
                    m = messages.next() => match m {
                        Some(Ok(AsyncMessage::Notification(_))) => wake(&tx),
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                    _ = tokio::time::sleep(IDLE_CHECK) => {
                        if tx.is_closed() {
                            return;
                        }
                    }
                }
            }
        }
        drop(client);
        tokio::time::sleep(RETRY).await;
    }
}
