//! [`ResourceStore`] on Postgres.

use std::{collections::VecDeque, sync::Arc};

use async_trait::async_trait;
use deadpool_postgres::Transaction;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use mola_parts::{
    ContractVersion, Part,
    resource_store::{
        self, Change, ChangeKind, ChangeStream, Listed, Query, ResKey, ResourceStore, StoreError,
    },
};
use mola_types::Revision;
use serde_json::{Map, Value, json};
use tokio_postgres::IsolationLevel;

use crate::{Inner, channel, unavailable};

/// Rows read per query while catching up a watcher.
const BATCH: i64 = 500;

#[derive(Clone)]
pub struct PgStore {
    db: Arc<Inner>,
}

impl PgStore {
    pub(crate) fn new(db: Arc<Inner>) -> Self {
        Self { db }
    }

    fn t(&self, table: &str) -> String {
        format!("\"{}\".{table}", self.db.schema)
    }

    /// Takes the next revision. Locks the counter row until commit, which orders all writes.
    async fn next_revision(&self, tx: &Transaction<'_>) -> Result<(i64, String, Timestamp), StoreError> {
        let row = tx
            .query_one(
                &format!(
                    "UPDATE {} SET value = value + 1 RETURNING value, gen_random_uuid()::text, now()",
                    self.t("revision")
                ),
                &[],
            )
            .await
            .map_err(db)?;
        Ok((row.get(0), row.get(1), row.get(2)))
    }

    /// Records the change, trims old history and wakes watchers (delivered on commit).
    async fn log(
        &self,
        tx: &Transaction<'_>,
        rev: i64,
        key: &ResKey,
        change: ChangeKind,
        object: &Value,
    ) -> Result<(), StoreError> {
        let code: i16 = match change {
            ChangeKind::Added => 0,
            ChangeKind::Modified => 1,
            ChangeKind::Deleted => 2,
        };
        tx.execute(
            &format!(
                "INSERT INTO {} (revision, kind, namespace, name, change, object) VALUES ($1, $2, $3, $4, $5, $6)",
                self.t("changes")
            ),
            &[&rev, &key.kind, &ns(key), &key.name, &code, object],
        )
        .await
        .map_err(db)?;
        tx.execute(
            &format!("DELETE FROM {} WHERE revision <= $1", self.t("changes")),
            &[&(rev - self.db.history)],
        )
        .await
        .map_err(db)?;
        tx.execute("SELECT pg_notify($1, '')", &[&channel(&self.db.schema)])
            .await
            .map_err(db)?;
        Ok(())
    }

    /// The current row for `key`, locked for this transaction. Writes already queue on the
    /// counter row in [`Self::next_revision`]; this lock keeps the row safe even if that order
    /// changes.
    async fn current(&self, tx: &Transaction<'_>, key: &ResKey) -> Result<(i64, Value), StoreError> {
        let row = tx
            .query_opt(
                &format!(
                    "SELECT revision, object FROM {} WHERE kind = $1 AND namespace = $2 AND name = $3 FOR UPDATE",
                    self.t("resources")
                ),
                &[&key.kind, &ns(key), &key.name],
            )
            .await
            .map_err(db)?
            .ok_or_else(|| StoreError::NotFound(key.clone()))?;
        Ok((row.get(0), row.get(1)))
    }
}

fn db(e: tokio_postgres::Error) -> StoreError {
    StoreError::Unavailable(unavailable(e))
}

fn ns(key: &ResKey) -> &str {
    key.namespace.as_deref().unwrap_or("")
}

fn rev_u(r: i64) -> Revision {
    Revision(u64::try_from(r).unwrap_or(0))
}

fn rev_i(r: Revision) -> i64 {
    i64::try_from(r.0).unwrap_or(i64::MAX)
}

fn check_expect(key: &ResKey, current: i64, expect: Option<Revision>) -> Result<(), StoreError> {
    match expect {
        Some(e) if rev_i(e) != current => Err(StoreError::Conflict {
            key: key.clone(),
            current: rev_u(current),
        }),
        _ => Ok(()),
    }
}

fn meta_mut(obj: &mut Value) -> Result<&mut Map<String, Value>, StoreError> {
    obj.get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| StoreError::Invalid("metadata must be an object".into()))
}

impl Part for PgStore {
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
impl ResourceStore for PgStore {
    async fn create(&self, mut obj: Value) -> Result<Value, StoreError> {
        let key = ResKey::of(&obj)?;
        meta_mut(&mut obj)?;
        self.db
            .with_conn(StoreError::Unavailable, async move |client| {
                let tx = client.transaction().await.map_err(db)?;
                let (rev, uid, now) = self.next_revision(&tx).await?;
                let meta = meta_mut(&mut obj)?;
                meta.insert("uid".into(), json!(uid));
                meta.insert("createdAt".into(), json!(now));
                meta.insert("revision".into(), json!(rev.to_string()));
                meta.insert("generation".into(), json!(1));
                let inserted = tx
            .execute(
                &format!(
                    "INSERT INTO {} (kind, namespace, name, revision, object) VALUES ($1, $2, $3, $4, $5) \
                     ON CONFLICT DO NOTHING",
                    self.t("resources")
                ),
                &[&key.kind, &ns(&key), &key.name, &rev, &obj],
            )
            .await
            .map_err(db)?;
                if inserted == 0 {
                    return Err(StoreError::AlreadyExists(key));
                }
                self.log(&tx, rev, &key, ChangeKind::Added, &obj).await?;
                tx.commit().await.map_err(db)?;
                Ok(obj)
            })
            .await
    }

    async fn get(&self, key: &ResKey) -> Result<Option<Value>, StoreError> {
        self.db
            .with_conn(StoreError::Unavailable, async move |client| {
                let row = client
                    .query_opt(
                        &format!(
                            "SELECT object FROM {} WHERE kind = $1 AND namespace = $2 AND name = $3",
                            self.t("resources")
                        ),
                        &[&key.kind, &ns(key), &key.name],
                    )
                    .await
                    .map_err(db)?;
                Ok(row.map(|r| r.get(0)))
            })
            .await
    }

    async fn list(&self, q: &Query) -> Result<Listed, StoreError> {
        self.db
            .with_conn(StoreError::Unavailable, async move |client| {
                // One snapshot for both reads, so the revision matches the items.
                let tx = client
                    .build_transaction()
                    .isolation_level(IsolationLevel::RepeatableRead)
                    .read_only(true)
                    .start()
                    .await
                    .map_err(db)?;
                let rev: i64 = tx
                    .query_one(&format!("SELECT value FROM {}", self.t("revision")), &[])
                    .await
                    .map_err(db)?
                    .get(0);
                let rows = tx
                    .query(
                        &format!(
                            "SELECT object FROM {} WHERE kind = $1 AND ($2::text IS NULL OR namespace = $2) \
                     ORDER BY namespace, name",
                            self.t("resources")
                        ),
                        &[&q.kind, &q.namespace],
                    )
                    .await
                    .map_err(db)?;
                tx.commit().await.map_err(db)?;
                Ok(Listed {
                    items: rows.iter().map(|r| r.get(0)).collect(),
                    revision: rev_u(rev),
                })
            })
            .await
    }

    async fn update(&self, mut obj: Value, expect: Option<Revision>) -> Result<Value, StoreError> {
        let key = ResKey::of(&obj)?;
        meta_mut(&mut obj)?;
        self.db
            .with_conn(StoreError::Unavailable, async move |client| {
                let tx = client.transaction().await.map_err(db)?;
                let (rev, _, _) = self.next_revision(&tx).await?;
                let (cur_rev, current) = self.current(&tx, &key).await?;
                check_expect(&key, cur_rev, expect)?;
                let old = &current["metadata"];
                let mut generation = old["generation"].as_u64().unwrap_or(1);
                if current.get("spec") != obj.get("spec") {
                    generation += 1;
                }
                let meta = meta_mut(&mut obj)?;
                meta.insert("uid".into(), old["uid"].clone());
                meta.insert("createdAt".into(), old["createdAt"].clone());
                meta.insert("revision".into(), json!(rev.to_string()));
                meta.insert("generation".into(), json!(generation));
                tx.execute(
            &format!(
                "UPDATE {} SET revision = $4, object = $5 WHERE kind = $1 AND namespace = $2 AND name = $3",
                self.t("resources")
            ),
            &[&key.kind, &ns(&key), &key.name, &rev, &obj],
        )
        .await
        .map_err(db)?;
                self.log(&tx, rev, &key, ChangeKind::Modified, &obj).await?;
                tx.commit().await.map_err(db)?;
                Ok(obj)
            })
            .await
    }

    async fn delete(&self, key: &ResKey, expect: Option<Revision>) -> Result<Value, StoreError> {
        self.db
            .with_conn(StoreError::Unavailable, async move |client| {
                let tx = client.transaction().await.map_err(db)?;
                let (rev, _, _) = self.next_revision(&tx).await?;
                let (cur_rev, current) = self.current(&tx, key).await?;
                check_expect(key, cur_rev, expect)?;
                tx.execute(
                    &format!(
                        "DELETE FROM {} WHERE kind = $1 AND namespace = $2 AND name = $3",
                        self.t("resources")
                    ),
                    &[&key.kind, &ns(key), &key.name],
                )
                .await
                .map_err(db)?;
                self.log(&tx, rev, key, ChangeKind::Deleted, &current).await?;
                tx.commit().await.map_err(db)?;
                Ok(current)
            })
            .await
    }

    async fn watch(&self, q: &Query, from: Revision) -> Result<ChangeStream, StoreError> {
        // Subscribe first, so a change committed after the first read still wakes us.
        let wake = self.db.listener.subscribe();
        let w = Watcher {
            store: self.clone(),
            q: q.clone(),
            last: rev_i(from),
            buf: VecDeque::new(),
            wake,
        };
        let mut w = w;
        w.fill().await?;
        let s = stream::unfold(Some(w), |w| async move {
            let mut w = w?;
            loop {
                if let Some(c) = w.buf.pop_front() {
                    return Some((Ok(c), Some(w)));
                }
                if let Err(e) = w.fill().await {
                    return Some((Err(e), None));
                }
                if w.buf.is_empty() {
                    let poll = w.store.db.poll_interval;
                    let _ = tokio::time::timeout(poll, w.wake.changed()).await;
                }
            }
        });
        Ok(s.boxed())
    }
}

struct Watcher {
    store: PgStore,
    q: Query,
    /// Newest revision read so far, matching or not.
    last: i64,
    buf: VecDeque<Change>,
    wake: tokio::sync::watch::Receiver<u64>,
}

impl Watcher {
    /// Reads changes after `last` into `buf`. `Expired` if history after `last` is gone.
    async fn fill(&mut self) -> Result<(), StoreError> {
        let inner = self.store.db.clone();
        inner
            .with_conn(StoreError::Unavailable, async |client| {
                let rows = client
                    .query(
                        &format!(
                            "SELECT revision, change, kind = $2 AND ($3::text IS NULL OR namespace = $3), \
                     CASE WHEN kind = $2 AND ($3::text IS NULL OR namespace = $3) THEN object END \
                     FROM {} WHERE revision > $1 ORDER BY revision LIMIT $4",
                            self.store.t("changes")
                        ),
                        &[&self.last, &self.q.kind, &self.q.namespace, &BATCH],
                    )
                    .await
                    .map_err(db)?;
                // Revisions have no gaps, so a jump means the rows in between were trimmed. With no
                // rows there is nothing to check yet: the newest change is always kept, so a change
                // after `last` shows up in a later read, and a trimmed gap with it.
                if rows.first().is_some_and(|r| r.get::<_, i64>(0) != self.last + 1) {
                    return Err(StoreError::Expired {
                        requested: rev_u(self.last),
                    });
                }
                for row in rows {
                    let rev: i64 = row.get(0);
                    self.last = rev;
                    if row.get::<_, bool>(2) {
                        let kind = match row.get::<_, i16>(1) {
                            0 => ChangeKind::Added,
                            1 => ChangeKind::Modified,
                            _ => ChangeKind::Deleted,
                        };
                        self.buf.push_back(Change {
                            kind,
                            object: row.get(3),
                            revision: rev_u(rev),
                        });
                    }
                }
                Ok(())
            })
            .await
    }
}
