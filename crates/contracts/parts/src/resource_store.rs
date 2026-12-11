//! ResourceStore contract: where the API server keeps resources.
//!
//! - Required: create, get, list, update and delete with revision checks; watch from a revision
//! - Optional capabilities: —
//!
//! The store is kind-agnostic: it keeps each resource as JSON keyed by
//! `(kind, metadata.namespace, metadata.name)`. Typing and validation happen above it.
//!
//! The store owns these metadata fields and overwrites whatever the caller sent:
//!
//! | Field | create | update |
//! |---|---|---|
//! | `uid` | new | kept |
//! | `createdAt` | now | kept |
//! | `revision` | next | next |
//! | `generation` | 1 | +1 when `spec` changed, else kept |
//!
//! Revisions are store-wide: every write (create, update, delete) takes the next one, so they
//! order all changes. `list` returns the revision it saw, and `watch` from that revision
//! delivers every later change exactly once, in order.

use std::fmt;

use async_trait::async_trait;
use futures::stream::BoxStream;
use mola_types::Revision;
use serde_json::Value;

/// Contract name.
pub const CONTRACT: &str = "resource_store";
/// Current contract version.
pub const VERSION: crate::ContractVersion = crate::ContractVersion { major: 0, minor: 1 };

/// Identifies one resource.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResKey {
    pub kind: String,
    /// `None` for cluster-wide resources.
    pub namespace: Option<String>,
    pub name: String,
}

impl ResKey {
    /// Reads the key from a resource's `kind`, `metadata.namespace` and `metadata.name`.
    pub fn of(obj: &Value) -> Result<ResKey, StoreError> {
        fn text(v: Option<&Value>) -> Option<&str> {
            v.and_then(Value::as_str).filter(|s| !s.is_empty())
        }
        let kind = text(obj.get("kind")).ok_or_else(|| StoreError::Invalid("kind is required".into()))?;
        let meta = obj.get("metadata");
        let name = text(meta.and_then(|m| m.get("name")))
            .ok_or_else(|| StoreError::Invalid("metadata.name is required".into()))?;
        let namespace = text(meta.and_then(|m| m.get("namespace")));
        Ok(ResKey {
            kind: kind.into(),
            namespace: namespace.map(Into::into),
            name: name.into(),
        })
    }
}

impl fmt::Display for ResKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(ns) => write!(f, "{}/{}/{}", self.kind, ns, self.name),
            None => write!(f, "{}/{}", self.kind, self.name),
        }
    }
}

/// Which resources `list` and `watch` cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub kind: String,
    /// `Some`: only that namespace. `None`: every namespace and the cluster-wide ones.
    pub namespace: Option<String>,
}

impl Query {
    pub fn matches(&self, key: &ResKey) -> bool {
        key.kind == self.kind && (self.namespace.is_none() || key.namespace == self.namespace)
    }
}

/// Result of `list`.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    /// Ordered by namespace, then name.
    pub items: Vec<Value>,
    /// The store revision this list reflects. Pass it to `watch` to continue from here.
    pub revision: Revision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One change seen by `watch`.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    /// The resource after the change; for `Deleted`, the last state before it.
    pub object: Value,
    /// Revision of this change.
    pub revision: Revision,
}

pub type ChangeStream = BoxStream<'static, Result<Change, StoreError>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// `create` for a key that exists.
    AlreadyExists(ResKey),
    /// `update` or `delete` for a key that does not exist.
    NotFound(ResKey),
    /// The expected revision is not the current one.
    Conflict { key: ResKey, current: Revision },
    /// `watch` from a revision the store no longer keeps history for. List again.
    Expired { requested: Revision },
    /// The object cannot be stored as given, such as a missing `metadata.name`.
    Invalid(String),
    /// The backend failed. Retrying may help.
    Unavailable(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::AlreadyExists(k) => write!(f, "{k} already exists"),
            StoreError::NotFound(k) => write!(f, "{k} not found"),
            StoreError::Conflict { key, current } => {
                write!(f, "{key} was changed: current revision is {current}")
            }
            StoreError::Expired { requested } => {
                write!(f, "revision {requested} is too old to watch from; list again")
            }
            StoreError::Invalid(m) => write!(f, "invalid object: {m}"),
            StoreError::Unavailable(m) => write!(f, "store unavailable: {m}"),
        }
    }
}

impl std::error::Error for StoreError {}

#[async_trait]
pub trait ResourceStore: Send + Sync {
    /// Stores a new resource and returns it with store-owned metadata filled in.
    async fn create(&self, obj: Value) -> Result<Value, StoreError>;

    async fn get(&self, key: &ResKey) -> Result<Option<Value>, StoreError>;

    async fn list(&self, q: &Query) -> Result<Listed, StoreError>;

    /// Replaces a resource, `status` included. With `expect`, fails with `Conflict` unless the
    /// current revision equals it.
    async fn update(&self, obj: Value, expect: Option<Revision>) -> Result<Value, StoreError>;

    /// Removes a resource and returns its last state. With `expect`, fails with `Conflict`
    /// unless the current revision equals it.
    async fn delete(&self, key: &ResKey, expect: Option<Revision>) -> Result<Value, StoreError>;

    /// Changes matching `q` with a revision greater than `from`, oldest first, then live.
    ///
    /// Fails with `Expired` when history after `from` is gone. The stream may also end with
    /// `Expired` if the consumer falls too far behind; the caller then lists again.
    async fn watch(&self, q: &Query, from: Revision) -> Result<ChangeStream, StoreError>;
}
