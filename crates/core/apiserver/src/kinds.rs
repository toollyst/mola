//! The resource kinds the API serves, and their checks.

use mola_types::{ApiKey, FieldError, Model, Namespace, Provider, Resource, Scope, ValidationError};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

/// One kind of resource.
pub(crate) struct Kind {
    pub kind: &'static str,
    /// Lowercase plural used in paths, such as `models`.
    pub plural: &'static str,
    pub scope: Scope,
    /// Reads the object as this kind, checks it, and returns it in normal form: unknown
    /// fields dropped and defaults filled in.
    pub check: fn(Value) -> Result<Value, ValidationError>,
}

fn check<R: Resource + Serialize + DeserializeOwned>(v: Value) -> Result<Value, ValidationError> {
    let r: R = serde_json::from_value(v).map_err(|e| ValidationError {
        errors: vec![FieldError {
            field: "body".into(),
            message: e.to_string(),
        }],
    })?;
    r.validate()?;
    Ok(serde_json::to_value(&r).expect("a resource serializes"))
}

pub(crate) const KINDS: &[Kind] = &[
    Kind {
        kind: Namespace::KIND,
        plural: "namespaces",
        scope: Namespace::SCOPE,
        check: check::<Namespace>,
    },
    Kind {
        kind: Provider::KIND,
        plural: "providers",
        scope: Provider::SCOPE,
        check: check::<Provider>,
    },
    Kind {
        kind: Model::KIND,
        plural: "models",
        scope: Model::SCOPE,
        check: check::<Model>,
    },
    Kind {
        kind: ApiKey::KIND,
        plural: "apikeys",
        scope: ApiKey::SCOPE,
        check: check::<ApiKey>,
    },
];

pub(crate) fn by_plural(plural: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.plural == plural)
}

/// Kinds that can live inside a namespace.
pub(crate) fn in_namespaces() -> impl Iterator<Item = &'static Kind> {
    KINDS.iter().filter(|k| k.scope != Scope::Cluster)
}
