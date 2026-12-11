//! In-memory [`ResourceStore`].

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use mola_parts::{
    ContractVersion, Part,
    resource_store::{
        self, Change, ChangeKind, ChangeStream, Listed, Query, ResKey, ResourceStore, StoreError,
    },
};
use mola_types::Revision;
use serde_json::{Value, json};
use tokio::sync::broadcast;

/// Changes kept for `watch` replay unless set otherwise.
pub const DEFAULT_HISTORY: usize = 1024;

/// Keeps everything in memory. Clones share the same data.
#[derive(Clone)]
pub struct MemStore {
    state: Arc<Mutex<State>>,
    live: broadcast::Sender<Change>,
    history_limit: usize,
}

struct State {
    revision: u64,
    objects: BTreeMap<ResKey, Value>,
    /// The most recent changes, one per revision, oldest first.
    history: VecDeque<Change>,
    next_uid: u128,
}

impl Default for MemStore {
    fn default() -> Self {
        Self::with_history(DEFAULT_HISTORY)
    }
}

impl MemStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps only the last `limit` changes for `watch` replay, so older revisions are `Expired`.
    pub fn with_history(limit: usize) -> Self {
        let limit = limit.max(1);
        Self {
            state: Arc::new(Mutex::new(State {
                revision: 0,
                objects: BTreeMap::new(),
                history: VecDeque::new(),
                next_uid: 1,
            })),
            live: broadcast::channel(limit).0,
            history_limit: limit,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a change under the state lock, so watchers never see gaps or reordering.
    fn commit(&self, st: &mut State, kind: ChangeKind, object: Value) {
        let change = Change {
            kind,
            object,
            revision: Revision(st.revision),
        };
        st.history.push_back(change.clone());
        while st.history.len() > self.history_limit {
            st.history.pop_front();
        }
        let _ = self.live.send(change);
    }
}

fn revision_of(obj: &Value) -> Revision {
    obj.pointer("/metadata/revision")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .map(Revision)
        .unwrap_or(Revision(0))
}

fn meta_mut(obj: &mut Value) -> Result<&mut serde_json::Map<String, Value>, StoreError> {
    obj.get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| StoreError::Invalid("metadata must be an object".into()))
}

fn check_expect(key: &ResKey, current: &Value, expect: Option<Revision>) -> Result<(), StoreError> {
    let cur = revision_of(current);
    match expect {
        Some(e) if e != cur => Err(StoreError::Conflict {
            key: key.clone(),
            current: cur,
        }),
        _ => Ok(()),
    }
}

impl Part for MemStore {
    fn contract(&self) -> &'static str {
        resource_store::CONTRACT
    }
    fn contract_version(&self) -> ContractVersion {
        resource_store::VERSION
    }
    fn capabilities(&self) -> &[&'static str] {
        &[]
    }
}

#[async_trait]
impl ResourceStore for MemStore {
    async fn create(&self, mut obj: Value) -> Result<Value, StoreError> {
        let key = ResKey::of(&obj)?;
        let mut st = self.lock();
        if st.objects.contains_key(&key) {
            return Err(StoreError::AlreadyExists(key));
        }
        let uid = format!("00000000-0000-4000-8000-{:012x}", st.next_uid);
        let revision = st.revision + 1;
        let meta = meta_mut(&mut obj)?;
        meta.insert("uid".into(), json!(uid));
        meta.insert("createdAt".into(), json!(Timestamp::now()));
        meta.insert("revision".into(), json!(revision.to_string()));
        meta.insert("generation".into(), json!(1));
        st.next_uid += 1;
        st.revision = revision;
        st.objects.insert(key, obj.clone());
        self.commit(&mut st, ChangeKind::Added, obj.clone());
        Ok(obj)
    }

    async fn get(&self, key: &ResKey) -> Result<Option<Value>, StoreError> {
        Ok(self.lock().objects.get(key).cloned())
    }

    async fn list(&self, q: &Query) -> Result<Listed, StoreError> {
        let st = self.lock();
        let items = st
            .objects
            .iter()
            .filter(|(k, _)| q.matches(k))
            .map(|(_, v)| v.clone())
            .collect();
        Ok(Listed {
            items,
            revision: Revision(st.revision),
        })
    }

    async fn update(&self, mut obj: Value, expect: Option<Revision>) -> Result<Value, StoreError> {
        let key = ResKey::of(&obj)?;
        let mut st = self.lock();
        let current = st
            .objects
            .get(&key)
            .ok_or_else(|| StoreError::NotFound(key.clone()))?;
        check_expect(&key, current, expect)?;
        let old_meta = &current["metadata"];
        let mut generation = old_meta["generation"].as_u64().unwrap_or(1);
        if current.get("spec") != obj.get("spec") {
            generation += 1;
        }
        let (uid, created) = (old_meta["uid"].clone(), old_meta["createdAt"].clone());
        let revision = st.revision + 1;
        let meta = meta_mut(&mut obj)?;
        meta.insert("uid".into(), uid);
        meta.insert("createdAt".into(), created);
        meta.insert("revision".into(), json!(revision.to_string()));
        meta.insert("generation".into(), json!(generation));
        st.revision = revision;
        st.objects.insert(key, obj.clone());
        self.commit(&mut st, ChangeKind::Modified, obj.clone());
        Ok(obj)
    }

    async fn delete(&self, key: &ResKey, expect: Option<Revision>) -> Result<Value, StoreError> {
        let mut st = self.lock();
        let current = st
            .objects
            .get(key)
            .ok_or_else(|| StoreError::NotFound(key.clone()))?;
        check_expect(key, current, expect)?;
        let obj = st.objects.remove(key).expect("checked above");
        st.revision += 1;
        self.commit(&mut st, ChangeKind::Deleted, obj.clone());
        Ok(obj)
    }

    async fn watch(&self, q: &Query, from: Revision) -> Result<ChangeStream, StoreError> {
        let st = self.lock();
        // History is contiguous, so replay is complete iff it reaches back to `from + 1`.
        let oldest = st.history.front().map_or(st.revision + 1, |c| c.revision.0);
        if from.0 < st.revision && from.0 + 1 < oldest {
            return Err(StoreError::Expired { requested: from });
        }
        let replay: Vec<_> = st
            .history
            .iter()
            .filter(|c| c.revision > from && matches_change(q, c))
            .cloned()
            .map(Ok)
            .collect();
        // Subscribe before unlocking: every later change reaches `live`.
        let rx = self.live.subscribe();
        drop(st);

        // Live changes after the replay; `last` is the newest revision delivered so far.
        let last = replay.last().map_or(from, |c: &Result<Change, StoreError>| {
            c.as_ref().map_or(from, |c| c.revision)
        });
        let q = q.clone();
        let live = stream::unfold(Some((rx, last)), move |state| {
            let q = q.clone();
            async move {
                let (mut rx, last) = state?;
                loop {
                    match rx.recv().await {
                        Ok(c) if c.revision > last && matches_change(&q, &c) => {
                            let rev = c.revision;
                            return Some((Ok(c), Some((rx, rev))));
                        }
                        Ok(_) => continue,
                        // Too far behind: changes were dropped, so stop with Expired.
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            return Some((Err(StoreError::Expired { requested: last }), None));
                        }
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            }
        });
        Ok(stream::iter(replay).chain(live).boxed())
    }
}

fn matches_change(q: &Query, c: &Change) -> bool {
    ResKey::of(&c.object).is_ok_and(|k| q.matches(&k))
}
