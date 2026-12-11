//! JSON shape and validation of roles, bindings and service accounts.

use mola_types::*;
use serde_json::json;

fn rule(verbs: &[&str], resources: &[&str]) -> PolicyRule {
    PolicyRule {
        verbs: verbs.iter().map(|v| v.to_string()).collect(),
        resources: resources.iter().map(|r| r.to_string()).collect(),
        resource_names: Vec::new(),
    }
}

fn role(rules: Vec<PolicyRule>) -> Role {
    Role::new(ObjectMeta::namespaced("acme", "reader"), RoleSpec { rules })
}

fn subject(kind: &str, name: &str, namespace: Option<&str>) -> Subject {
    Subject {
        kind: kind.into(),
        name: name.into(),
        namespace: namespace.map(Into::into),
    }
}

fn spec(role_kind: &str, subjects: Vec<Subject>) -> BindingSpec {
    BindingSpec {
        role_ref: RoleRef {
            kind: role_kind.into(),
            name: "view".into(),
        },
        subjects,
    }
}

fn role_binding(spec: BindingSpec) -> RoleBinding {
    RoleBinding::new(ObjectMeta::namespaced("acme", "b"), spec)
}

fn cluster_binding(spec: BindingSpec) -> ClusterRoleBinding {
    ClusterRoleBinding::new(ObjectMeta::named("b"), ClusterBindingSpec(spec))
}

#[test]
fn json_shape() {
    let mut r = rule(&["get"], &["models"]);
    r.resource_names = vec!["m".into()];
    let v = serde_json::to_value(role(vec![r, rule(&["list"], &["models"])])).unwrap();
    assert_eq!(
        v["spec"]["rules"],
        json!([
            { "verbs": ["get"], "resources": ["models"], "resourceNames": ["m"] },
            { "verbs": ["list"], "resources": ["models"] },
        ])
    );
    // A cluster binding's spec is a plain binding spec.
    let b = cluster_binding(spec(
        "ClusterRole",
        vec![subject("ServiceAccount", "bot", Some("acme"))],
    ));
    let v = serde_json::to_value(&b).unwrap();
    assert_eq!(
        v["spec"],
        json!({
            "roleRef": { "kind": "ClusterRole", "name": "view" },
            "subjects": [{ "kind": "ServiceAccount", "name": "bot", "namespace": "acme" }],
        })
    );
    let back: ClusterRoleBinding = serde_json::from_value(v).unwrap();
    assert_eq!(back, b);
    // Rules and subjects may be left out.
    let r: ClusterRole = serde_json::from_value(json!({
        "apiVersion": "core/v1", "kind": "ClusterRole", "metadata": { "name": "none" }, "spec": {}
    }))
    .unwrap();
    assert!(r.spec.rules.is_empty());
    r.validate().unwrap();
    let sa: ServiceAccount = serde_json::from_value(json!({
        "apiVersion": "core/v1", "kind": "ServiceAccount", "metadata": { "namespace": "acme", "name": "bot" }, "spec": {}
    }))
    .unwrap();
    sa.validate().unwrap();
}

#[test]
fn scopes() {
    let mut r = role(vec![]);
    r.metadata.namespace = None;
    assert!(r.validate().unwrap_err().has("metadata.namespace"));
    let c = ClusterRole::new(ObjectMeta::namespaced("acme", "x"), RoleSpec::default());
    assert!(c.validate().unwrap_err().has("metadata.namespace"));
    let sa = ServiceAccount::new(ObjectMeta::named("bot"), ServiceAccountSpec {});
    assert!(sa.validate().unwrap_err().has("metadata.namespace"));
}

#[test]
fn rules_name_known_verbs_and_resources() {
    let every_verb: Vec<&str> = VERBS.to_vec();
    let every_resource: Vec<&str> = RESOURCES.to_vec();
    role(vec![
        rule(&every_verb, &every_resource),
        rule(&["*"], &["*"]),
        rule(&["get"], &["*/status"]),
    ])
    .validate()
    .unwrap();

    let e = role(vec![rule(&[], &[])]).validate().unwrap_err();
    assert!(
        e.has("spec.rules[0].verbs") && e.has("spec.rules[0].resources"),
        "{e}"
    );
    let e = role(vec![
        rule(&["get"], &["models"]),
        rule(&["read", "get"], &["models", "pods", "*/tokens"]),
    ])
    .validate()
    .unwrap_err();
    assert!(e.has("spec.rules[1].verbs[0]"), "{e}");
    assert!(
        e.has("spec.rules[1].resources[1]") && e.has("spec.rules[1].resources[2]"),
        "{e}"
    );
    assert_eq!(e.errors.len(), 3, "{e}");
    let mut named = rule(&["get"], &["models"]);
    named.resource_names = vec!["ok".into(), "Not OK".into()];
    assert!(
        role(vec![named])
            .validate()
            .unwrap_err()
            .has("spec.rules[0].resourceNames[1]")
    );
}

#[test]
fn bindings_name_a_role_and_subjects() {
    let all = vec![
        subject("User", "alice@example.com", None),
        subject("Group", "system:authenticated", None),
        subject("ServiceAccount", "bot", None),
        subject("ServiceAccount", "bot", Some("other")),
    ];
    role_binding(spec("Role", all.clone())).validate().unwrap();
    role_binding(spec("ClusterRole", vec![])).validate().unwrap();

    let mut bad = spec("Pod", vec![]);
    bad.role_ref.name = "Bad Name".into();
    let e = role_binding(bad).validate().unwrap_err();
    assert!(e.has("spec.roleRef.kind") && e.has("spec.roleRef.name"), "{e}");

    let e = role_binding(spec(
        "ClusterRole",
        vec![
            subject("User", " ", None),
            subject("Group", "g", Some("acme")),
            subject("ServiceAccount", "Bot", Some("Bad_NS")),
            subject("Robot", "r", None),
        ],
    ))
    .validate()
    .unwrap_err();
    for field in [
        "spec.subjects[0].name",
        "spec.subjects[1].namespace",
        "spec.subjects[2].name",
        "spec.subjects[2].namespace",
        "spec.subjects[3].kind",
    ] {
        assert!(e.has(field), "{field}: {e}");
    }
}

#[test]
fn cluster_bindings_give_cluster_roles_to_named_accounts() {
    cluster_binding(spec(
        "ClusterRole",
        vec![
            subject("ServiceAccount", "bot", Some("acme")),
            subject("User", "u", None),
        ],
    ))
    .validate()
    .unwrap();
    let e = cluster_binding(spec("Role", vec![subject("ServiceAccount", "bot", None)]))
        .validate()
        .unwrap_err();
    assert!(
        e.has("spec.roleRef.kind") && e.has("spec.subjects[0].namespace"),
        "{e}"
    );
    assert_eq!(e.errors.len(), 2, "{e}");
}
