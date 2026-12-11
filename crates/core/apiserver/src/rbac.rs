//! Who may do what: the rules of every role and binding, read from the watch cache.
//!
//! A request is allowed when a rule allows it. Rules come from:
//!
//! - ClusterRoleBindings: their ClusterRole's rules apply everywhere, and to cluster-wide
//!   resources.
//! - RoleBindings in the request's namespace: their Role's or ClusterRole's rules apply
//!   there. A Namespace itself counts as being in its own namespace.
//! - Two rules every signed-in user has: reading cluster-wide Providers, and asking about
//!   their own permissions (`accessreviews` without a subject).
//!
//! Users listed as admins in the configuration are allowed everything without a binding.
//! The built-in ClusterRoles (see [`BUILTIN_ROLES`]) come from this code, not the store.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use mola_types::{
    BindingSpec, ClusterRole, ClusterRoleBinding, PolicyRule, Revision, Role, RoleBinding, Subject,
};
use serde_json::Value;

use crate::auth::User;

/// Every signed-in user is in this group.
pub(crate) const AUTHENTICATED: &str = "system:authenticated";

/// Kinds the policy is built from.
pub(crate) const POLICY_KINDS: &[&str] = &[
    "Role",
    "ClusterRole",
    "RoleBinding",
    "ClusterRoleBinding",
    "ServiceAccount",
    crate::tokens::TOKEN_KIND,
];

const READ: &[&str] = &["get", "list", "watch"];
const WRITE: &[&str] = &["get", "list", "watch", "create", "update", "delete"];

fn rule(verbs: &[&str], resources: &[&str]) -> PolicyRule {
    PolicyRule {
        verbs: verbs.iter().map(|v| v.to_string()).collect(),
        resources: resources.iter().map(|r| r.to_string()).collect(),
        resource_names: Vec::new(),
    }
}

/// The built-in ClusterRoles: their names and rules, as in Kubernetes.
///
/// | Name | For |
/// |---|---|
/// | `cluster-admin` | everything, everywhere |
/// | `admin` | everything in a namespace, including who may do what there; not status |
/// | `edit` | Models and ApiKeys in a namespace; reading the rest |
/// | `view` | reading a namespace, except its roles and bindings |
/// | `dispatcher` | what the dispatcher needs: reading ApiKeys, their hashes, Models and Providers, checking keys, and writing ApiKey status |
pub(crate) fn builtin_roles() -> Vec<(&'static str, Vec<PolicyRule>)> {
    vec![
        ("cluster-admin", vec![rule(&["*"], &["*"])]),
        (
            "admin",
            vec![
                rule(
                    WRITE,
                    &[
                        "models",
                        "apikeys",
                        "providers",
                        "roles",
                        "rolebindings",
                        "serviceaccounts",
                    ],
                ),
                rule(&["create", "list", "delete"], &["serviceaccounts/tokens"]),
                rule(READ, &["namespaces", "*/status"]),
            ],
        ),
        (
            "edit",
            vec![
                rule(WRITE, &["models", "apikeys"]),
                rule(READ, &["providers", "serviceaccounts", "namespaces", "*/status"]),
            ],
        ),
        (
            "view",
            vec![rule(
                READ,
                &[
                    "models",
                    "apikeys",
                    "providers",
                    "serviceaccounts",
                    "namespaces",
                    "*/status",
                ],
            )],
        ),
        (
            "dispatcher",
            vec![
                rule(
                    READ,
                    &["apikeys", "apikeyhashes", "models", "providers", "namespaces"],
                ),
                rule(&["create"], &["apikeyreviews"]),
                rule(&["update"], &["apikeys/status"]),
            ],
        ),
    ]
}

/// Names of the built-in ClusterRoles, which cannot be changed or deleted.
pub(crate) const BUILTIN_ROLES: &[&str] = &["cluster-admin", "admin", "edit", "view", "dispatcher"];

/// One request, as RBAC sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ask<'a> {
    pub verb: &'a str,
    /// A plural, such as `models`, or a part of one, such as `models/status`.
    pub resource: &'a str,
    /// For a Namespace itself, its own name.
    pub namespace: Option<&'a str>,
    pub name: Option<&'a str>,
}

/// Whether `rule` allows `ask`. A `*` in the ask is matched only by a `*` in the rule, so
/// this also tells whether a rule covers another rule's entry.
fn allows(rule: &PolicyRule, ask: &Ask) -> bool {
    let verb = rule.verbs.iter().any(|v| v == "*" || v == ask.verb);
    let resource = rule.resources.iter().any(|r| {
        r == "*"
            || r == ask.resource
            || r.strip_prefix("*/")
                .is_some_and(|sub| ask.resource.split_once('/').is_some_and(|(_, s)| s == sub))
    });
    let name = rule.resource_names.is_empty()
        || ask
            .name
            .is_some_and(|n| rule.resource_names.iter().any(|r| r == n));
    verb && resource && name
}

/// Whether a rule says anything about resources inside namespaces.
fn reaches_namespaces(rule: &PolicyRule) -> bool {
    const CLUSTER_ONLY: &[&str] = &[
        "clusterroles",
        "clusterrolebindings",
        "accessreviews",
        "apikeyreviews",
    ];
    rule.resources.iter().any(|r| !CLUSTER_ONLY.contains(&r.as_str()))
}

/// What every signed-in user may do without a binding: read cluster-wide Providers. (Asking
/// about one's own permissions needs no rule at all.)
fn public(ask: &Ask) -> bool {
    ask.resource == "providers" && ask.namespace.is_none() && READ.contains(&ask.verb)
}

/// Where a user may do one thing to one kind, for filtering lists and watches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Grant {
    pub everywhere: bool,
    /// Cluster-wide objects of the kind.
    pub cluster: bool,
    pub namespaces: BTreeSet<String>,
}

impl Grant {
    pub fn everything() -> Self {
        Self {
            everywhere: true,
            cluster: true,
            namespaces: BTreeSet::new(),
        }
    }

    /// Whether an object in `namespace` (for a Namespace, its own name; `None` when
    /// cluster-wide) is covered.
    pub fn covers(&self, namespace: Option<&str>) -> bool {
        self.everywhere
            || match namespace {
                None => self.cluster,
                Some(ns) => self.namespaces.contains(ns),
            }
    }

    pub fn is_empty(&self) -> bool {
        !self.everywhere && !self.cluster && self.namespaces.is_empty()
    }

    /// Whether `self` covers everything `before` did.
    pub fn includes(&self, before: &Grant) -> bool {
        self.everywhere
            || (!before.everywhere
                && (self.cluster || !before.cluster)
                && before.namespaces.is_subset(&self.namespaces))
    }
}

struct Binding {
    /// `None` for a ClusterRoleBinding.
    namespace: Option<String>,
    spec: BindingSpec,
}

/// A stored service account token, by the hash of the token.
#[derive(Debug, Clone)]
pub(crate) struct TokenEntry {
    pub namespace: String,
    pub service_account: String,
    pub service_account_uid: String,
    pub expires_at: Option<jiff::Timestamp>,
}

/// The rules in force, rebuilt whenever a role, binding, service account or token changes.
#[derive(Default)]
pub(crate) struct Policy {
    /// Built from the store at least once. Until then only configured admins are allowed.
    pub ready: bool,
    roles: HashMap<(String, String), Vec<PolicyRule>>,
    cluster_roles: HashMap<String, Vec<PolicyRule>>,
    bindings: Vec<Binding>,
    /// Service accounts by namespace and name, with their uid.
    service_accounts: HashMap<(String, String), String>,
    tokens: HashMap<String, TokenEntry>,
    /// The revision of every object it was built from, by kind, namespace (`""` if
    /// cluster-wide) and name.
    revisions: HashMap<String, HashMap<(String, String), Revision>>,
}

fn key_of(obj: &Value) -> (String, String) {
    (
        obj["metadata"]["namespace"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        obj["metadata"]["name"].as_str().unwrap_or_default().to_owned(),
    )
}

fn revision_of(obj: &Value) -> Revision {
    Revision(
        obj["metadata"]["revision"]
            .as_str()
            .and_then(|r| r.parse().ok())
            .unwrap_or(0),
    )
}

fn read<T: serde::de::DeserializeOwned>(kind: &str, obj: &Value) -> Option<T> {
    match serde_json::from_value(obj.clone()) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!(kind, object = ?key_of(obj), error = %e, "ignoring a stored object RBAC cannot read");
            None
        }
    }
}

impl Policy {
    /// Only the built-in roles: nothing is bound yet.
    pub fn empty() -> Self {
        let mut policy = Self::default();
        policy.add_builtins();
        policy
    }

    fn add_builtins(&mut self) {
        for (name, rules) in builtin_roles() {
            self.cluster_roles.insert(name.to_owned(), rules);
        }
    }

    /// From the objects of every kind in [`POLICY_KINDS`].
    pub fn build(objects: &HashMap<&'static str, Vec<Value>>) -> Self {
        let mut p = Self {
            ready: true,
            ..Self::default()
        };
        let none = Vec::new();
        let of = |kind: &str| objects.get(kind).unwrap_or(&none);
        for (kind, objs) in objects {
            let revs = p.revisions.entry((*kind).to_owned()).or_default();
            for obj in objs {
                revs.insert(key_of(obj), revision_of(obj));
            }
        }
        for obj in of("Role") {
            if let Some(r) = read::<Role>("Role", obj) {
                let (ns, name) = key_of(obj);
                p.roles.insert((ns, name), r.spec.rules);
            }
        }
        for obj in of("ClusterRole") {
            if let Some(r) = read::<ClusterRole>("ClusterRole", obj) {
                p.cluster_roles.insert(r.metadata.name, r.spec.rules);
            }
        }
        // Stored copies of the built-in roles do not count: the code is the source.
        p.add_builtins();
        for obj in of("RoleBinding") {
            if let Some(b) = read::<RoleBinding>("RoleBinding", obj) {
                p.bindings.push(Binding {
                    namespace: b.metadata.namespace,
                    spec: b.spec,
                });
            }
        }
        for obj in of("ClusterRoleBinding") {
            if let Some(b) = read::<ClusterRoleBinding>("ClusterRoleBinding", obj) {
                p.bindings.push(Binding {
                    namespace: None,
                    spec: b.spec.0,
                });
            }
        }
        for obj in of("ServiceAccount") {
            let uid = obj["metadata"]["uid"].as_str().unwrap_or_default().to_owned();
            p.service_accounts.insert(key_of(obj), uid);
        }
        for obj in of(crate::tokens::TOKEN_KIND) {
            if let Some((hash, entry)) = crate::tokens::entry(obj) {
                p.tokens.insert(hash, entry);
            }
        }
        p
    }

    /// The revision of an object it was built from, if it has the object.
    pub fn revision(&self, kind: &str, namespace: Option<&str>, name: &str) -> Option<Revision> {
        self.revisions
            .get(kind)?
            .get(&(namespace.unwrap_or_default().to_owned(), name.to_owned()))
            .copied()
    }

    /// The service account behind a token hash, if the token is known, not expired, and its
    /// service account still exists as the one it was issued for.
    pub fn token(&self, hash: &str, now: jiff::Timestamp) -> Option<&TokenEntry> {
        let entry = self.tokens.get(hash)?;
        let uid = self
            .service_accounts
            .get(&(entry.namespace.clone(), entry.service_account.clone()))?;
        let live = entry.expires_at.is_none_or(|t| t > now);
        (live && *uid == entry.service_account_uid).then_some(entry)
    }

    fn subject_matches(user: &User, subject: &Subject, binding_ns: Option<&str>) -> bool {
        match subject.kind.as_str() {
            "User" => subject.name == user.name,
            "Group" => user.groups.contains(&subject.name),
            "ServiceAccount" => {
                let ns = subject.namespace.as_deref().or(binding_ns);
                ns.is_some_and(|ns| user.name == format!("system:serviceaccount:{ns}:{}", subject.name))
            }
            _ => false,
        }
    }

    fn role_rules(&self, binding: &Binding) -> &[PolicyRule] {
        let r = &binding.spec.role_ref;
        let rules = match (r.kind.as_str(), &binding.namespace) {
            ("ClusterRole", _) => self.cluster_roles.get(&r.name),
            ("Role", Some(ns)) => self.roles.get(&(ns.clone(), r.name.clone())),
            _ => None,
        };
        rules.map_or(&[], Vec::as_slice)
    }

    /// The rules of the role a binding of `role_ref` in `namespace` would give, if the role
    /// exists.
    pub fn rules_of(&self, kind: &str, name: &str, namespace: Option<&str>) -> Option<&[PolicyRule]> {
        match kind {
            "ClusterRole" => self.cluster_roles.get(name),
            "Role" => self.roles.get(&(namespace?.to_owned(), name.to_owned())),
            _ => None,
        }
        .map(Vec::as_slice)
    }

    /// Rules that apply to `user` in `namespace`: those of ClusterRoleBindings, and of
    /// RoleBindings in `namespace`. With `None`, only those of ClusterRoleBindings.
    fn rules_for<'a>(
        &'a self,
        user: &'a User,
        namespace: Option<&'a str>,
    ) -> impl Iterator<Item = &'a PolicyRule> + 'a {
        self.bindings
            .iter()
            .filter(move |b| b.namespace.is_none() || b.namespace.as_deref() == namespace)
            .filter(move |b| {
                b.spec
                    .subjects
                    .iter()
                    .any(|s| Self::subject_matches(user, s, b.namespace.as_deref()))
            })
            .flat_map(move |b| self.role_rules(b).iter())
    }

    /// Whether a binding allows `ask`; the public rules are not counted.
    pub fn bound(&self, user: &User, ask: &Ask) -> bool {
        self.rules_for(user, ask.namespace).any(|r| allows(r, ask))
    }

    pub fn allowed(&self, user: &User, ask: &Ask) -> bool {
        public(ask) || self.bound(user, ask)
    }

    /// Whether `user` may do anything at all in `namespace`; if not, its contents are hidden.
    pub fn sees(&self, user: &User, namespace: &str) -> bool {
        self.rules_for(user, Some(namespace)).any(reaches_namespaces)
    }

    /// Where `user` may `verb` objects of `resource`, ignoring rules limited to names.
    pub fn grant(&self, user: &User, verb: &str, resource: &str) -> Grant {
        let ask = |namespace| Ask {
            verb,
            resource,
            namespace,
            name: None,
        };
        let mut g = Grant::default();
        for b in &self.bindings {
            let applies = b
                .spec
                .subjects
                .iter()
                .any(|s| Self::subject_matches(user, s, b.namespace.as_deref()));
            if !applies {
                continue;
            }
            let ns = b.namespace.as_deref();
            if self.role_rules(b).iter().any(|r| allows(r, &ask(ns))) {
                match ns {
                    None => {
                        g.everywhere = true;
                        g.cluster = true;
                    }
                    Some(ns) => {
                        g.namespaces.insert(ns.to_owned());
                    }
                }
            }
        }
        if public(&ask(None)) {
            g.cluster = true;
        }
        g
    }

    /// Whether `user` holds every permission in `rules` in `namespace` (cluster-wide when
    /// `None`) through bindings: what giving those rules to someone else requires.
    pub fn covers(&self, user: &User, rules: &[PolicyRule], namespace: Option<&str>) -> bool {
        rules.iter().all(|rule| {
            let names: Vec<Option<&str>> = if rule.resource_names.is_empty() {
                vec![None]
            } else {
                rule.resource_names.iter().map(|n| Some(n.as_str())).collect()
            };
            rule.verbs.iter().all(|verb| {
                rule.resources.iter().all(|resource| {
                    names.iter().all(|name| {
                        let ask = Ask {
                            verb,
                            resource,
                            namespace,
                            name: *name,
                        };
                        // Without a namespace only ClusterRoleBindings count.
                        self.bound(user, &ask)
                    })
                })
            })
        })
    }
}

/// A shared, swappable policy.
pub(crate) type Shared = tokio::sync::watch::Receiver<Arc<Policy>>;

#[cfg(test)]
mod tests {
    use mola_types::{RoleRef, Subject};

    use super::*;

    fn user(name: &str, groups: &[&str]) -> User {
        User {
            name: name.into(),
            groups: groups.iter().map(|g| g.to_string()).collect(),
        }
    }

    fn ask<'a>(
        verb: &'a str,
        resource: &'a str,
        namespace: Option<&'a str>,
        name: Option<&'a str>,
    ) -> Ask<'a> {
        Ask {
            verb,
            resource,
            namespace,
            name,
        }
    }

    #[test]
    fn rule_matching() {
        let r = rule(&["get", "list"], &["models", "*/status"]);
        assert!(allows(&r, &ask("get", "models", Some("a"), Some("m"))));
        assert!(allows(&r, &ask("list", "models", None, None)));
        assert!(!allows(&r, &ask("delete", "models", None, None)));
        assert!(!allows(&r, &ask("get", "apikeys", None, None)));
        assert!(allows(&r, &ask("get", "apikeys/status", None, None)));
        assert!(!allows(&r, &ask("get", "models/other", None, None)));
        // `*` asks are matched only by `*`.
        assert!(!allows(&r, &ask("*", "models", None, None)));
        assert!(!allows(&r, &ask("get", "*", None, None)));
        assert!(allows(&rule(&["*"], &["*"]), &ask("*", "*", None, None)));
        assert!(allows(
            &rule(&["*"], &["*"]),
            &ask("update", "models/status", None, None)
        ));
        // `*/status` asks need `*/status` or `*`.
        assert!(allows(&r, &ask("get", "*/status", None, None)));
        assert!(!allows(
            &rule(&["get"], &["models/status"]),
            &ask("get", "*/status", None, None)
        ));

        let named = PolicyRule {
            resource_names: vec!["m".into()],
            ..rule(&["get"], &["models"])
        };
        assert!(allows(&named, &ask("get", "models", None, Some("m"))));
        assert!(!allows(&named, &ask("get", "models", None, Some("n"))));
        assert!(!allows(&named, &ask("get", "models", None, None)));
    }

    fn policy(objects: Vec<Value>) -> Policy {
        let mut by_kind: HashMap<&'static str, Vec<Value>> = HashMap::new();
        for o in objects {
            let kind = POLICY_KINDS
                .iter()
                .find(|k| o["kind"] == **k)
                .expect("a policy kind");
            by_kind.entry(kind).or_default().push(o);
        }
        Policy::build(&by_kind)
    }

    fn binding(ns: Option<&str>, role_kind: &str, role: &str, subjects: Vec<Subject>) -> Value {
        let spec = BindingSpec {
            role_ref: RoleRef {
                kind: role_kind.into(),
                name: role.into(),
            },
            subjects,
        };
        let mut v = serde_json::json!({
            "apiVersion": "core/v1",
            "kind": if ns.is_some() { "RoleBinding" } else { "ClusterRoleBinding" },
            "metadata": { "name": format!("{role}-binding") },
            "spec": spec,
        });
        if let Some(ns) = ns {
            v["metadata"]["namespace"] = ns.into();
        }
        v
    }

    fn subject(kind: &str, name: &str) -> Subject {
        Subject {
            kind: kind.into(),
            name: name.into(),
            namespace: None,
        }
    }

    #[test]
    fn bindings_apply_where_they_live() {
        let p = policy(vec![
            binding(Some("team"), "ClusterRole", "edit", vec![subject("User", "bob")]),
            binding(None, "ClusterRole", "view", vec![subject("Group", "auditors")]),
            binding(
                Some("team"),
                "ClusterRole",
                "view",
                vec![subject("ServiceAccount", "ci")],
            ),
        ]);
        let bob = user("bob", &[]);
        assert!(p.allowed(&bob, &ask("create", "models", Some("team"), None)));
        assert!(!p.allowed(&bob, &ask("create", "models", Some("other"), None)));
        assert!(!p.allowed(&bob, &ask("create", "roles", Some("team"), None)));
        assert!(p.sees(&bob, "team") && !p.sees(&bob, "other"));
        let auditor = user("carol", &["auditors"]);
        assert!(p.allowed(&auditor, &ask("list", "models", Some("any"), None)));
        assert!(p.sees(&auditor, "any"));
        let ci = user("system:serviceaccount:team:ci", &[]);
        assert!(p.allowed(&ci, &ask("get", "models", Some("team"), Some("m"))));
        let other_ci = user("system:serviceaccount:other:ci", &[]);
        assert!(!p.allowed(&other_ci, &ask("get", "models", Some("team"), Some("m"))));

        assert_eq!(
            p.grant(&bob, "list", "models"),
            Grant {
                namespaces: ["team".to_string()].into(),
                ..Grant::default()
            }
        );
        assert!(p.grant(&auditor, "list", "models").everywhere);
        // Shared Providers are readable by everyone.
        let nobody = user("nobody", &[]);
        assert!(p.allowed(&nobody, &ask("get", "providers", None, Some("p"))));
        assert!(!p.allowed(&nobody, &ask("get", "providers", Some("team"), Some("p"))));
        assert!(p.grant(&nobody, "list", "providers").cluster);
        assert!(!p.sees(&nobody, "team"));
    }

    #[test]
    fn role_refs_resolve_in_the_binding_namespace() {
        let role = serde_json::json!({
            "apiVersion": "core/v1", "kind": "Role",
            "metadata": { "namespace": "team", "name": "reader" },
            "spec": { "rules": [{ "verbs": ["get"], "resources": ["models"] }] },
        });
        let p = policy(vec![
            role,
            binding(Some("team"), "Role", "reader", vec![subject("User", "bob")]),
            binding(Some("other"), "Role", "reader", vec![subject("User", "bob")]),
        ]);
        let bob = user("bob", &[]);
        assert!(p.allowed(&bob, &ask("get", "models", Some("team"), Some("m"))));
        // `other` has no Role named reader.
        assert!(!p.allowed(&bob, &ask("get", "models", Some("other"), Some("m"))));
    }

    #[test]
    fn stored_builtin_roles_do_not_count() {
        let tampered = serde_json::json!({
            "apiVersion": "core/v1", "kind": "ClusterRole",
            "metadata": { "name": "view" },
            "spec": { "rules": [{ "verbs": ["*"], "resources": ["*"] }] },
        });
        let p = policy(vec![
            tampered,
            binding(Some("team"), "ClusterRole", "view", vec![subject("User", "bob")]),
        ]);
        let bob = user("bob", &[]);
        assert!(!p.allowed(&bob, &ask("delete", "models", Some("team"), Some("m"))));
        assert!(p.allowed(&bob, &ask("get", "models", Some("team"), Some("m"))));
    }

    #[test]
    fn coverage_for_escalation() {
        let p = policy(vec![
            binding(Some("team"), "ClusterRole", "admin", vec![subject("User", "ann")]),
            binding(None, "ClusterRole", "view", vec![subject("User", "vic")]),
        ]);
        let ann = user("ann", &[]);
        let roles = builtin_roles();
        let rules = |name: &str| roles.iter().find(|(n, _)| *n == name).unwrap().1.clone();
        assert!(p.covers(&ann, &rules("edit"), Some("team")));
        assert!(p.covers(&ann, &rules("admin"), Some("team")));
        assert!(!p.covers(&ann, &rules("edit"), Some("other")));
        assert!(!p.covers(&ann, &rules("cluster-admin"), Some("team")));
        assert!(
            !p.covers(&ann, &rules("view"), None),
            "namespace rights are not cluster-wide"
        );
        let vic = user("vic", &[]);
        assert!(p.covers(&vic, &rules("view"), None));
        assert!(p.covers(&vic, &rules("view"), Some("team")));
        assert!(!p.covers(&vic, &rules("edit"), Some("team")));
        // Shared Provider reading is public, not a permission one can give away.
        assert!(!p.covers(&ann, &[rule(&["get"], &["providers"])], None));
        assert!(p.covers(&ann, &[], None));
    }

    #[test]
    fn grants_compare() {
        let ns = |names: &[&str]| Grant {
            namespaces: names.iter().map(|n| n.to_string()).collect(),
            ..Grant::default()
        };
        assert!(ns(&["a", "b"]).includes(&ns(&["a"])));
        assert!(!ns(&["a"]).includes(&ns(&["a", "b"])));
        assert!(Grant::everything().includes(&ns(&["a"])));
        assert!(!ns(&["a"]).includes(&Grant::everything()));
        let shared = Grant {
            cluster: true,
            ..Grant::default()
        };
        assert!(!ns(&["a"]).includes(&shared));
        assert!(shared.includes(&Grant::default()));
        assert!(Grant::default().is_empty() && !shared.is_empty());
        assert!(shared.covers(None) && !shared.covers(Some("a")));
        assert!(ns(&["a"]).covers(Some("a")) && !ns(&["a"]).covers(None));
    }
}
