//! The watch cache: one store watch per kind, shared by every API watch of that kind.
//!
//! For each kind a feeder lists the store, then watches it from the list's revision, and
//! keeps the current objects and the last `history` changes in memory. An API watch reads
//! from there instead of opening a store watch of its own:
//!
//! | Watch from | Served by |
//! |---|---|
//! | no revision | the cached objects as `ADDED`, then the changes after them |
//! | a revision the buffer still covers | the buffered changes after it, then new ones |
//! | a revision newer than the cache | the changes after it, once the cache gets there |
//! | a revision older than the buffer | not the cache: the caller watches the store itself |
//!
//! A watch that falls more than `history` changes behind ends with a 410 `ERROR` line, so a
//! slow client cannot make the server hold an unbounded backlog. When the feeder loses the
//! store (an error, or history the store no longer has), it lists again and starts over; the
//! watches it was serving end with a 410 `ERROR` line, because changes may have been missed
//! in between. Until a kind's cache is ready, watches of that kind go to the store.
//!
//! The feeders run until the server shuts down or the routes that own the cache are gone.
//!
//! The kinds RBAC is built from (see `rbac::POLICY_KINDS`) are followed even when the cache
//! is off for API watches: after every change to one of them, the policy is built again from
//! all of them, once all are ready.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::{body::Bytes, http::StatusCode};
use futures::{Stream, StreamExt, stream};
use mola_parts::resource_store::{ChangeKind, Query, ResourceStore};
use mola_types::Revision;
use serde_json::Value;
use tokio::sync::watch;

use crate::{
    error::ApiError,
    handlers::event,
    kinds::KINDS,
    rbac::{POLICY_KINDS, Policy},
    tokens::TOKEN_KIND,
};

/// Which objects a watch sends, by namespace (`None` if cluster-wide) and name.
pub(crate) type Filter = Arc<dyn Fn(Option<&str>, &str) -> bool + Send + Sync>;

/// Watch cache settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchCache {
    /// Off: every API watch opens a store watch of its own. RBAC still follows its kinds.
    pub enabled: bool,
    /// Changes kept per kind for watches that start from a revision, and the most a watch
    /// may fall behind before it is ended.
    pub history: usize,
}

impl Default for WatchCache {
    fn default() -> Self {
        Self {
            enabled: true,
            history: 1000,
        }
    }
}

/// The caches of all kinds.
pub(crate) struct Caches {
    kinds: HashMap<&'static str, Arc<KindCache>>,
    /// The policy, built again after each change to a policy kind.
    policy: watch::Receiver<Arc<Policy>>,
    /// Dropped with the caches, which ends the feeders.
    _alive: watch::Receiver<()>,
}

impl Caches {
    /// Starts a feeder per kind. They run until `stop` becomes true or the caches are dropped.
    pub fn start(store: Arc<dyn ResourceStore>, config: &WatchCache, stop: watch::Receiver<bool>) -> Self {
        let (alive_tx, alive) = watch::channel(());
        let (policy_tx, policy) = watch::channel(Arc::new(Policy::empty()));
        let all = KINDS.iter().map(|k| k.kind).chain([TOKEN_KIND]);
        let mut kinds = HashMap::new();
        for kind in all {
            let for_policy = POLICY_KINDS.contains(&kind);
            let serve = config.enabled && KINDS.iter().any(|k| k.kind == kind);
            if serve || for_policy {
                kinds.insert(kind, Arc::new(KindCache::new(config.history.max(1), serve)));
            }
        }
        let policy_caches: Arc<Vec<(&'static str, Arc<KindCache>)>> =
            Arc::new(POLICY_KINDS.iter().map(|k| (*k, kinds[k].clone())).collect());
        let rebuild: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let mut objects = HashMap::new();
            for (kind, cache) in policy_caches.iter() {
                match cache.snapshot() {
                    Some(objs) => objects.insert(*kind, objs),
                    // Keep the last policy until every kind follows the store again.
                    None => return,
                };
            }
            policy_tx.send_replace(Arc::new(Policy::build(&objects)));
        });
        for (kind, cache) in &kinds {
            let after = POLICY_KINDS.contains(kind).then(|| rebuild.clone());
            let feeder = feed(kind, cache.clone(), store.clone(), after);
            let stop = stop.clone();
            let alive_tx = alive_tx.clone();
            tokio::spawn(async move {
                tokio::select! {
                    () = feeder => {}
                    () = crate::stopping(stop) => {}
                    () = alive_tx.closed() => {}
                }
            });
        }
        Self {
            kinds,
            policy,
            _alive: alive,
        }
    }

    pub fn policy(&self) -> watch::Receiver<Arc<Policy>> {
        self.policy.clone()
    }

    /// A watch served from the cache, or `None` if the caller must watch the store: the cache
    /// is off or not ready, or `from` is older than its buffer.
    pub fn subscribe(
        &self,
        kind: &str,
        filter: Filter,
        from: Option<Revision>,
    ) -> Option<impl Stream<Item = Bytes> + Send + 'static> {
        self.kinds.get(kind).filter(|c| c.serve)?.subscribe(filter, from)
    }
}

struct Event {
    revision: Revision,
    kind: ChangeKind,
    namespace: Option<String>,
    name: String,
    object: Value,
}

/// Objects are keyed by namespace (`""` if cluster-wide) and name: the store's list order.
type Key = (String, String);

struct State {
    /// Whether the objects and changes follow the store right now.
    ready: bool,
    /// Grows each time the cache stops following the store; a watch that began under another
    /// generation may have missed changes.
    generation: u64,
    /// The newest revision applied.
    revision: Revision,
    objects: BTreeMap<Key, Value>,
    /// Changes in revision order. Every change after `floor` is here.
    events: VecDeque<Event>,
    floor: Revision,
}

struct KindCache {
    history: usize,
    /// Serves API watches; otherwise it only feeds the policy.
    serve: bool,
    state: RwLock<State>,
    /// Bumped after every change to `state`.
    changed: watch::Sender<u64>,
}

fn namespace_of(obj: &Value) -> Option<String> {
    obj["metadata"]["namespace"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn key_of(obj: &Value) -> Key {
    (
        namespace_of(obj).unwrap_or_default(),
        obj["metadata"]["name"].as_str().unwrap_or_default().to_owned(),
    )
}

impl KindCache {
    fn new(history: usize, serve: bool) -> Self {
        Self {
            history,
            serve,
            state: RwLock::new(State {
                ready: false,
                generation: 0,
                revision: Revision(0),
                objects: BTreeMap::new(),
                events: VecDeque::new(),
                floor: Revision(0),
            }),
            changed: watch::channel(0).0,
        }
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.write().unwrap_or_else(|e| e.into_inner()));
        self.changed.send_modify(|n| *n += 1);
    }

    /// The current objects, if the cache follows the store.
    fn snapshot(&self) -> Option<Vec<Value>> {
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        st.ready.then(|| st.objects.values().cloned().collect())
    }

    /// Starts following the store from a list. The cache is new or was lost, so it holds
    /// no changes, and no watch is served from it.
    fn reset(&self, items: Vec<Value>, revision: Revision) {
        self.update(|st| {
            st.ready = true;
            st.revision = revision;
            st.objects = items.into_iter().map(|o| (key_of(&o), o)).collect();
            st.floor = revision;
        });
    }

    /// Stops following the store; the watches it serves end.
    fn lose(&self) {
        self.update(|st| {
            st.ready = false;
            st.generation += 1;
            st.objects.clear();
            st.events.clear();
        });
    }

    fn apply(&self, kind: ChangeKind, object: Value, revision: Revision) {
        let history = self.history;
        self.update(|st| {
            let key = key_of(&object);
            match kind {
                ChangeKind::Deleted => {
                    st.objects.remove(&key);
                }
                ChangeKind::Added | ChangeKind::Modified => {
                    st.objects.insert(key, object.clone());
                }
            }
            let (_, name) = key_of(&object);
            st.events.push_back(Event {
                revision,
                kind,
                namespace: namespace_of(&object),
                name,
                object,
            });
            while st.events.len() > history {
                if let Some(old) = st.events.pop_front() {
                    st.floor = old.revision;
                }
            }
            st.revision = revision;
        });
    }

    fn subscribe(
        self: &Arc<Self>,
        filter: Filter,
        from: Option<Revision>,
    ) -> Option<impl Stream<Item = Bytes> + Send + 'static> {
        let rx = self.changed.subscribe();
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !st.ready {
            return None;
        }
        let mut pending = VecDeque::new();
        let last = match from {
            Some(rev) if rev < st.floor => return None,
            Some(rev) => rev,
            None => {
                for ((ns, name), obj) in &st.objects {
                    let ns = Some(ns.as_str()).filter(|n| !n.is_empty());
                    if filter(ns, name) {
                        pending.push_back(event("ADDED", obj.clone()));
                    }
                }
                st.revision
            }
        };
        let sub = Subscriber {
            cache: self.clone(),
            generation: st.generation,
            last,
            filter,
            rx,
            pending,
            done: false,
        };
        drop(st);
        Some(stream::unfold(sub, |mut sub| async move {
            let line = sub.next().await?;
            Some((line, sub))
        }))
    }
}

struct Subscriber {
    cache: Arc<KindCache>,
    generation: u64,
    /// The newest revision looked at, matching or not.
    last: Revision,
    filter: Filter,
    rx: watch::Receiver<u64>,
    pending: VecDeque<Bytes>,
    done: bool,
}

fn gone(message: &str) -> Bytes {
    event(
        "ERROR",
        ApiError::new(StatusCode::GONE, "Expired", message).body(),
    )
}

impl Subscriber {
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if let Some(line) = self.pending.pop_front() {
                return Some(line);
            }
            if self.done {
                return None;
            }
            // Seen before reading, so a change made while we read wakes the wait below.
            self.rx.borrow_and_update();
            {
                let st = self.cache.state.read().unwrap_or_else(|e| e.into_inner());
                if st.generation != self.generation {
                    self.done = true;
                    self.pending.push_back(gone(
                        "the watch cache restarted and may have missed changes; list again",
                    ));
                    continue;
                }
                if self.last < st.floor {
                    self.done = true;
                    self.pending
                        .push_back(gone("this watch fell too far behind; list again"));
                    continue;
                }
                let start = st.events.partition_point(|e| e.revision <= self.last);
                for e in st.events.range(start..) {
                    if (self.filter)(e.namespace.as_deref(), &e.name) {
                        let kind = match e.kind {
                            ChangeKind::Added => "ADDED",
                            ChangeKind::Modified => "MODIFIED",
                            ChangeKind::Deleted => "DELETED",
                        };
                        self.pending.push_back(event(kind, e.object.clone()));
                    }
                    self.last = e.revision;
                }
            }
            if self.pending.is_empty() && self.rx.changed().await.is_err() {
                return None;
            }
        }
    }
}

/// How long a feeder waits before it lists the store again.
#[derive(Default)]
struct Retry {
    failures: u32,
}

impl Retry {
    /// 1s, 2s, 4s ... up to 30s while tries keep failing.
    fn next(&mut self) -> Duration {
        let wait = Duration::from_secs(1 << self.failures.min(5)).min(Duration::from_secs(30));
        self.failures += 1;
        wait
    }

    /// After a watch is lost. One that delivered changes was working, so the next wait is
    /// short again; one that failed at once counts as another failed try.
    fn after_loss(&mut self, delivered: bool) -> Duration {
        if delivered {
            self.failures = 0;
        }
        self.next()
    }
}

/// Keeps one kind's cache following the store, calling `after` after every change to it.
/// Never returns; the caller drops it to stop.
async fn feed(
    kind: &'static str,
    cache: Arc<KindCache>,
    store: Arc<dyn ResourceStore>,
    after: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let after = || {
        if let Some(f) = &after {
            f();
        }
    };
    let q = Query {
        kind: kind.into(),
        namespace: None,
    };
    let mut retry = Retry::default();
    loop {
        let started = async {
            let listed = store.list(&q).await?;
            let changes = store.watch(&q, listed.revision).await?;
            Ok::<_, mola_parts::resource_store::StoreError>((listed, changes))
        };
        let (listed, mut changes) = match started.await {
            Ok(ok) => ok,
            Err(e) => {
                let wait = retry.next();
                tracing::warn!(kind, error = %e, retry_in_ms = wait.as_millis() as u64, "watch cache cannot start");
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        tracing::info!(
            kind,
            revision = listed.revision.0,
            items = listed.items.len(),
            "watch cache ready"
        );
        cache.reset(listed.items, listed.revision);
        after();
        let mut applied = false;
        let why = loop {
            match changes.next().await {
                Some(Ok(c)) => {
                    cache.apply(c.kind, c.object, c.revision);
                    after();
                    applied = true;
                }
                Some(Err(e)) => break e.to_string(),
                None => break "the store ended the watch".to_owned(),
            }
        };
        cache.lose();
        let wait = retry.after_loss(applied);
        tracing::warn!(kind, reason = %why, retry_in_ms = wait.as_millis() as u64, "watch cache lost the store; starting over");
        tokio::time::sleep(wait).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(waits: impl IntoIterator<Item = Duration>) -> Vec<u64> {
        waits.into_iter().map(|d| d.as_secs()).collect()
    }

    #[test]
    fn retries_slow_down_to_30s() {
        let mut retry = Retry::default();
        assert_eq!(secs((0..8).map(|_| retry.next())), [1, 2, 4, 8, 16, 30, 30, 30]);
    }

    #[test]
    fn a_working_watch_makes_the_next_wait_short() {
        let mut retry = Retry::default();
        for _ in 0..6 {
            retry.next();
        }
        assert_eq!(secs([retry.after_loss(true), retry.next()]), [1, 2]);
        // A watch that failed before delivering anything does not.
        assert_eq!(secs([retry.after_loss(false), retry.after_loss(false)]), [4, 8]);
    }
}
