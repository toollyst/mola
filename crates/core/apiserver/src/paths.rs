//! Resource paths under `/apis/core/v1/`.
//!
//! | Path | Means |
//! |---|---|
//! | `{plural}` | cluster-wide collection; for a list, every namespace too |
//! | `{plural}/{name}` | a cluster-wide resource |
//! | `{plural}/{name}/status` | its status |
//! | `namespaces/{ns}/{plural}` | the collection in one namespace |
//! | `namespaces/{ns}/{plural}/{name}` | a resource in a namespace |
//! | `namespaces/{ns}/{plural}/{name}/status` | its status |
//! | `namespaces/{ns}/serviceaccounts/{name}/tokens[/{id}]` | a service account's tokens |
//!
//! `accessreviews` and `apikeyreviews` take a POST and are not resources. `apikeyhashes`
//! can only be read: the API server writes them with ApiKeys (see the `keys` module).
//!
//! Kinds without a status part (roles, bindings, service accounts) have no `status` path.
//! `namespaces/{name}/status` is the status of a Namespace: `status` is never a plural.

use mola_types::Scope;

use crate::{
    error::ApiError,
    kinds::{self, Kind},
};

pub(crate) const PREFIX: &str = "/apis/core/v1/";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Collection {
        namespace: Option<String>,
    },
    Item {
        namespace: Option<String>,
        name: String,
    },
    Status {
        namespace: Option<String>,
        name: String,
    },
    /// The tokens of a service account.
    Tokens {
        namespace: String,
        name: String,
    },
    Token {
        namespace: String,
        name: String,
        id: String,
    },
}

/// Reads a path below [`PREFIX`] and checks it fits the kind's scope.
pub(crate) fn parse(rest: &str) -> Result<(&'static Kind, Target), ApiError> {
    let segs: Vec<&str> = rest.split('/').collect();
    if segs.iter().any(|s| s.is_empty()) {
        return Err(ApiError::not_found(format!("no such path: {PREFIX}{rest}")));
    }
    let (plural, target) = match segs.as_slice() {
        ["namespaces", ns, "serviceaccounts", name, "tokens"] => (
            "serviceaccounts",
            Target::Tokens {
                namespace: ns.to_string(),
                name: name.to_string(),
            },
        ),
        ["namespaces", ns, "serviceaccounts", name, "tokens", id] => (
            "serviceaccounts",
            Target::Token {
                namespace: ns.to_string(),
                name: name.to_string(),
                id: id.to_string(),
            },
        ),
        [p] => (*p, Target::Collection { namespace: None }),
        ["namespaces", name, "status"] => (
            "namespaces",
            Target::Status {
                namespace: None,
                name: name.to_string(),
            },
        ),
        ["namespaces", ns, p] => (
            *p,
            Target::Collection {
                namespace: Some(ns.to_string()),
            },
        ),
        ["namespaces", ns, p, name] => (
            *p,
            Target::Item {
                namespace: Some(ns.to_string()),
                name: name.to_string(),
            },
        ),
        ["namespaces", ns, p, name, "status"] => (
            *p,
            Target::Status {
                namespace: Some(ns.to_string()),
                name: name.to_string(),
            },
        ),
        [p, name] => (
            *p,
            Target::Item {
                namespace: None,
                name: name.to_string(),
            },
        ),
        [p, name, "status"] => (
            *p,
            Target::Status {
                namespace: None,
                name: name.to_string(),
            },
        ),
        _ => return Err(ApiError::not_found(format!("no such path: {PREFIX}{rest}"))),
    };
    let kind = kinds::by_plural(plural)
        .ok_or_else(|| ApiError::not_found(format!("no resource type {plural:?}")))?;
    if matches!(target, Target::Status { .. }) && !kind.status {
        return Err(ApiError::not_found(format!("{} has no status", kind.kind)));
    }
    let namespace = match &target {
        Target::Collection { namespace }
        | Target::Item { namespace, .. }
        | Target::Status { namespace, .. } => namespace.as_deref(),
        Target::Tokens { namespace, .. } | Target::Token { namespace, .. } => Some(namespace.as_str()),
    };
    match (kind.scope, namespace, &target) {
        (Scope::Cluster, Some(_), _) => Err(ApiError::not_found(format!(
            "{} is cluster-wide: use {PREFIX}{}",
            kind.kind, kind.plural
        ))),
        // Listing a namespaced kind across every namespace is fine; the rest needs one.
        (Scope::Namespaced, None, Target::Item { .. } | Target::Status { .. }) => {
            Err(ApiError::not_found(format!(
                "{} lives in a namespace: use {PREFIX}namespaces/{{namespace}}/{}",
                kind.kind, kind.plural
            )))
        }
        _ => Ok((kind, target)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(rest: &str) -> (&'static str, Target) {
        let (k, t) = parse(rest).unwrap_or_else(|e| panic!("{rest}: {}", e.message));
        (k.kind, t)
    }

    fn ns(s: &str) -> Option<String> {
        Some(s.into())
    }

    #[test]
    fn paths() {
        assert_eq!(
            ok("namespaces"),
            ("Namespace", Target::Collection { namespace: None })
        );
        assert_eq!(
            ok("namespaces/a"),
            (
                "Namespace",
                Target::Item {
                    namespace: None,
                    name: "a".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/status"),
            (
                "Namespace",
                Target::Status {
                    namespace: None,
                    name: "a".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/models"),
            ("Model", Target::Collection { namespace: ns("a") })
        );
        assert_eq!(
            ok("namespaces/a/models/m"),
            (
                "Model",
                Target::Item {
                    namespace: ns("a"),
                    name: "m".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/apikeys/k/status"),
            (
                "ApiKey",
                Target::Status {
                    namespace: ns("a"),
                    name: "k".into()
                }
            )
        );
        assert_eq!(ok("models"), ("Model", Target::Collection { namespace: None }));
        assert_eq!(
            ok("namespaces/a/serviceaccounts/ci/tokens"),
            (
                "ServiceAccount",
                Target::Tokens {
                    namespace: "a".into(),
                    name: "ci".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/serviceaccounts/ci/tokens/0a1b"),
            (
                "ServiceAccount",
                Target::Token {
                    namespace: "a".into(),
                    name: "ci".into(),
                    id: "0a1b".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/rolebindings/b"),
            (
                "RoleBinding",
                Target::Item {
                    namespace: ns("a"),
                    name: "b".into()
                }
            )
        );
        // Provider may be cluster-wide or in a namespace.
        assert_eq!(
            ok("providers/p"),
            (
                "Provider",
                Target::Item {
                    namespace: None,
                    name: "p".into()
                }
            )
        );
        assert_eq!(
            ok("namespaces/a/providers/p"),
            (
                "Provider",
                Target::Item {
                    namespace: ns("a"),
                    name: "p".into()
                }
            )
        );
    }

    #[test]
    fn rejected() {
        for bad in [
            "",
            "widgets",
            "models/m",
            "models/m/status",
            "namespaces/a/namespaces",
            "namespaces/a/namespaces/b",
            "namespaces/a/models/m/extra",
            "namespaces//models",
            "models/",
            "namespaces/a/roles/r/status",
            "clusterroles/r/status",
            "namespaces/a/serviceaccounts/ci/status",
            "namespaces/a/models/m/tokens",
            "namespaces/a/serviceaccounts/ci/tokens/x/y",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} must be rejected");
        }
    }
}
