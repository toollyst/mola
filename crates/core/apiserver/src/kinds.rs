//! The resource kinds the API serves, and their checks.

use mola_types::{
    ApiKey, ApiKeyHash, ClusterRole, ClusterRoleBinding, FieldError, Model, Namespace, Provider, Resource,
    Role, RoleBinding, Scope, ServiceAccount, ValidationError,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

/// One kind of resource.
pub(crate) struct Kind {
    pub kind: &'static str,
    /// Lowercase plural used in paths, such as `models`.
    pub plural: &'static str,
    pub scope: Scope,
    /// Has a `status` part, served at `{resource}/status`.
    pub status: bool,
    /// Written only by the API server itself: it can be read, listed and watched.
    pub read_only: bool,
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
        status: true,
        read_only: false,
        check: check::<Namespace>,
    },
    Kind {
        kind: Provider::KIND,
        plural: "providers",
        scope: Provider::SCOPE,
        status: true,
        read_only: false,
        check: check::<Provider>,
    },
    Kind {
        kind: Model::KIND,
        plural: "models",
        scope: Model::SCOPE,
        status: true,
        read_only: false,
        check: check::<Model>,
    },
    Kind {
        kind: ApiKey::KIND,
        plural: "apikeys",
        scope: ApiKey::SCOPE,
        status: true,
        read_only: false,
        check: check::<ApiKey>,
    },
    Kind {
        kind: ApiKeyHash::KIND,
        plural: "apikeyhashes",
        scope: ApiKeyHash::SCOPE,
        status: false,
        read_only: true,
        check: check::<ApiKeyHash>,
    },
    Kind {
        kind: Role::KIND,
        plural: "roles",
        scope: Role::SCOPE,
        status: false,
        read_only: false,
        check: check::<Role>,
    },
    Kind {
        kind: ClusterRole::KIND,
        plural: "clusterroles",
        scope: ClusterRole::SCOPE,
        status: false,
        read_only: false,
        check: check::<ClusterRole>,
    },
    Kind {
        kind: RoleBinding::KIND,
        plural: "rolebindings",
        scope: RoleBinding::SCOPE,
        status: false,
        read_only: false,
        check: check::<RoleBinding>,
    },
    Kind {
        kind: ClusterRoleBinding::KIND,
        plural: "clusterrolebindings",
        scope: ClusterRoleBinding::SCOPE,
        status: false,
        read_only: false,
        check: check::<ClusterRoleBinding>,
    },
    Kind {
        kind: ServiceAccount::KIND,
        plural: "serviceaccounts",
        scope: ServiceAccount::SCOPE,
        status: false,
        read_only: false,
        check: check::<ServiceAccount>,
    },
];

pub(crate) fn by_plural(plural: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.plural == plural)
}

/// Kinds users put inside a namespace: what must be gone before the namespace can go.
pub(crate) fn in_namespaces() -> impl Iterator<Item = &'static Kind> {
    KINDS.iter().filter(|k| k.scope != Scope::Cluster && !k.read_only)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RBAC rules name the kinds by plural; every one must be nameable, and nothing else.
    #[test]
    fn rbac_knows_every_kind() {
        let mut named: Vec<&str> = mola_types::RESOURCES
            .iter()
            .copied()
            .filter(|r| !r.contains('/') && !r.ends_with("reviews"))
            .collect();
        named.sort_unstable();
        let mut plurals: Vec<&str> = KINDS.iter().map(|k| k.plural).collect();
        plurals.sort_unstable();
        assert_eq!(named, plurals);
        for k in KINDS {
            let status = format!("{}/status", k.plural);
            assert_eq!(
                mola_types::RESOURCES.contains(&status.as_str()),
                k.status,
                "{status}"
            );
        }
    }
}
