//! Role-based access control, as in Kubernetes: roles hold rules, bindings give a role to
//! users, groups and service accounts.
//!
//! A [`Role`] and a [`RoleBinding`] live in a namespace and apply there. A [`ClusterRole`]
//! applies wherever it is bound: in one namespace through a `RoleBinding`, or everywhere
//! through a [`ClusterRoleBinding`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::meta::{Scope, resource};
use crate::validate::{Errors, check_name, check_namespace};

resource! {
    /// Rules that apply in the role's namespace, once bound there.
    Role { kind: "Role", scope: Scope::Namespaced, spec: RoleSpec, status: NoStatus }
}

resource! {
    /// Rules that apply in one namespace or everywhere, depending on how they are bound.
    ClusterRole { kind: "ClusterRole", scope: Scope::Cluster, spec: RoleSpec, status: NoStatus }
}

resource! {
    /// Gives a Role of the same namespace, or a ClusterRole, to subjects in this namespace.
    RoleBinding { kind: "RoleBinding", scope: Scope::Namespaced, spec: BindingSpec, status: NoStatus }
}

resource! {
    /// An identity for programs, such as product code using the SDK. It authenticates with
    /// tokens issued at `serviceaccounts/{name}/tokens` and gets permissions from bindings
    /// whose subject is `ServiceAccount` with its name and namespace.
    ServiceAccount { kind: "ServiceAccount", scope: Scope::Namespaced, spec: ServiceAccountSpec, status: NoStatus }
}

/// Nothing to set yet; a service account is its name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServiceAccountSpec {}

impl ServiceAccountSpec {
    pub(crate) fn validate(&self, _errs: &mut Errors) {}
}

resource! {
    /// Gives a ClusterRole to subjects everywhere.
    ClusterRoleBinding { kind: "ClusterRoleBinding", scope: Scope::Cluster, spec: ClusterBindingSpec, status: NoStatus }
}

/// Every verb a rule can name, besides `*` for all of them.
///
/// | Verb | Request |
/// |---|---|
/// | `get` | read one resource |
/// | `list` | read a collection |
/// | `watch` | watch a collection |
/// | `create`, `update`, `delete` | write |
/// | `bind` | bind a role without holding its permissions (on `roles`, `clusterroles`) |
/// | `escalate` | write a role with permissions one does not hold (on `roles`, `clusterroles`) |
pub const VERBS: &[&str] = &[
    "get", "list", "watch", "create", "update", "delete", "bind", "escalate",
];

/// Every resource a rule can name, besides `*` for all of them and `*/status` for every
/// status. `{plural}/status` is the status part; `serviceaccounts/tokens` are the tokens of
/// service accounts; `apikeyhashes` are the hashes of ApiKeys' keys (read-only);
/// `accessreviews` is asking about someone else's permissions; `apikeyreviews` is checking
/// an ApiKey's key.
pub const RESOURCES: &[&str] = &[
    "namespaces",
    "namespaces/status",
    "providers",
    "providers/status",
    "models",
    "models/status",
    "apikeys",
    "apikeys/status",
    "apikeyhashes",
    "roles",
    "clusterroles",
    "rolebindings",
    "clusterrolebindings",
    "serviceaccounts",
    "serviceaccounts/tokens",
    "accessreviews",
    "apikeyreviews",
];

/// No status yet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NoStatus {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoleSpec {
    /// What the role allows; a request is allowed if any rule allows it.
    #[serde(default)]
    pub rules: Vec<PolicyRule>,
}

/// Allows every verb in `verbs` on every resource in `resources`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRule {
    /// From [`VERBS`], or `*`.
    pub verbs: Vec<String>,
    /// From [`RESOURCES`], `*`, or `*/status`.
    pub resources: Vec<String>,
    /// Only resources with these names. Empty means every name. A rule with names never
    /// allows `list`, `watch` or `create`, which do not name one resource.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_names: Vec<String>,
}

impl RoleSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        for (i, rule) in self.rules.iter().enumerate() {
            let at = format!("spec.rules[{i}]");
            if rule.verbs.is_empty() {
                errs.add(format!("{at}.verbs"), "at least one verb, or \"*\" for all");
            }
            for (j, v) in rule.verbs.iter().enumerate() {
                if v != "*" && !VERBS.contains(&v.as_str()) {
                    errs.add(
                        format!("{at}.verbs[{j}]"),
                        format!("{v:?} is not \"*\" or one of {}", VERBS.join(", ")),
                    );
                }
            }
            if rule.resources.is_empty() {
                errs.add(
                    format!("{at}.resources"),
                    "at least one resource, or \"*\" for all",
                );
            }
            for (j, r) in rule.resources.iter().enumerate() {
                if r != "*" && r != "*/status" && !RESOURCES.contains(&r.as_str()) {
                    errs.add(
                        format!("{at}.resources[{j}]"),
                        format!(
                            "{r:?} is not \"*\", \"*/status\" or one of {}",
                            RESOURCES.join(", ")
                        ),
                    );
                }
            }
            for (j, n) in rule.resource_names.iter().enumerate() {
                check_name(errs, &format!("{at}.resourceNames[{j}]"), n);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BindingSpec {
    /// The role given. Cannot change after create: delete and create the binding instead.
    pub role_ref: RoleRef,
    #[serde(default)]
    pub subjects: Vec<Subject>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoleRef {
    /// `Role` (only in a RoleBinding, from the same namespace) or `ClusterRole`.
    pub kind: String,
    pub name: String,
}

/// Who a binding gives its role to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    /// `User`, `Group` or `ServiceAccount`.
    pub kind: String,
    pub name: String,
    /// The service account's namespace. Only for `ServiceAccount`; in a RoleBinding it
    /// defaults to the binding's namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

impl BindingSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        match self.role_ref.kind.as_str() {
            "Role" | "ClusterRole" => {}
            other => errs.add(
                "spec.roleRef.kind",
                format!("{other:?} is not Role or ClusterRole"),
            ),
        }
        check_name(errs, "spec.roleRef.name", &self.role_ref.name);
        for (i, s) in self.subjects.iter().enumerate() {
            let at = format!("spec.subjects[{i}]");
            match s.kind.as_str() {
                "User" | "Group" => {
                    if s.name.trim().is_empty() {
                        errs.add(format!("{at}.name"), "required");
                    }
                    if s.namespace.is_some() {
                        errs.add(format!("{at}.namespace"), "only for ServiceAccount");
                    }
                }
                "ServiceAccount" => {
                    check_name(errs, &format!("{at}.name"), &s.name);
                    if let Some(ns) = &s.namespace {
                        check_namespace(errs, &format!("{at}.namespace"), ns);
                    }
                }
                other => errs.add(
                    format!("{at}.kind"),
                    format!("{other:?} is not User, Group or ServiceAccount"),
                ),
            }
        }
    }
}

/// A [`BindingSpec`] that applies everywhere: it can only give a ClusterRole, and service
/// account subjects must name their namespace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ClusterBindingSpec(pub BindingSpec);

impl ClusterBindingSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        self.0.validate(errs);
        if self.0.role_ref.kind == "Role" {
            errs.add(
                "spec.roleRef.kind",
                "must be ClusterRole: a Role applies only in its namespace",
            );
        }
        for (i, s) in self.0.subjects.iter().enumerate() {
            if s.kind == "ServiceAccount" && s.namespace.is_none() {
                errs.add(
                    format!("spec.subjects[{i}].namespace"),
                    "required for ServiceAccount here",
                );
            }
        }
    }
}
