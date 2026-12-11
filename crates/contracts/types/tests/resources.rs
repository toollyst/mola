//! JSON round-trips and validation of every resource kind.

use mola_types::*;
use serde_json::{Value, json};

fn roundtrip<R>(r: &R) -> Value
where
    R: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let v = serde_json::to_value(r).unwrap();
    let back: R = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(&back, r);
    v
}

fn full_meta(namespace: Option<&str>, name: &str) -> ObjectMeta {
    ObjectMeta {
        name: name.into(),
        namespace: namespace.map(Into::into),
        labels: [("team".to_string(), "search".to_string())].into(),
        uid: Some("6f2b1c1e-3f7a-4c55-9d43-0b8a1a2d9e10".parse().unwrap()),
        revision: Some(Revision(u64::MAX)),
        generation: 3,
        created_at: Some("2026-12-11T05:00:00Z".parse().unwrap()),
    }
}

fn provider() -> Provider {
    Provider::new(
        ObjectMeta::named("openai"),
        ProviderSpec {
            format: ApiFormat::Openai,
            base_url: "https://api.openai.com/v1".into(),
            api_key: Some(SecretKeyRef {
                name: "openai".into(),
                key: "token".into(),
            }),
        },
    )
}

fn model() -> Model {
    Model::new(
        ObjectMeta::namespaced("acme", "gpt-4.1-mini"),
        ModelSpec {
            task: ModelTask::Chat,
            targets: vec![
                Target::Provider(ProviderTarget {
                    name: "openai".into(),
                    model: "gpt-4.1-mini".into(),
                }),
                Target::Provider(ProviderTarget {
                    name: "backup".into(),
                    model: "gpt-4.1-mini".into(),
                }),
            ],
            timeouts: Some(Timeouts {
                first_token_ms: Some(10_000),
                total_ms: Some(120_000),
            }),
        },
    )
}

fn api_key() -> ApiKey {
    ApiKey::new(
        ObjectMeta::namespaced("acme", "ontology-svc"),
        ApiKeySpec {
            models: vec!["gpt-4.1-mini".into()],
            rpm: Some(600),
            tpm: Some(2_000_000),
            expires_at: Some("2027-06-30T00:00:00Z".parse().unwrap()),
        },
    )
}

#[test]
fn every_kind_roundtrips_with_full_metadata_and_status() {
    let mut ns = Namespace::new(full_meta(None, "acme"), NamespaceSpec {});
    ns.status = Some(NamespaceStatus {
        phase: Some(NamespacePhase::Active),
    });
    roundtrip(&ns);

    let mut p = provider();
    p.metadata = full_meta(None, "openai");
    p.status = Some(ProviderStatus {
        conditions: vec![Condition {
            kind: "Ready".into(),
            status: ConditionStatus::True,
            reason: Some("Reachable".into()),
            message: None,
            last_transition_at: "2026-12-11T05:01:00Z".parse().unwrap(),
        }],
    });
    roundtrip(&p);

    let mut m = model();
    m.metadata = full_meta(Some("acme"), "gpt-4.1-mini");
    m.status = Some(ModelStatus::default());
    roundtrip(&m);

    let mut k = api_key();
    k.metadata = full_meta(Some("acme"), "ontology-svc");
    k.status = Some(ApiKeyStatus {
        masked_key: Some("mola_ak_3f9a...c71e".into()),
        last_used_at: Some("2026-12-11T06:00:00Z".parse().unwrap()),
    });
    let v = roundtrip(&k);
    assert_eq!(v["status"]["maskedKey"], "mola_ak_3f9a...c71e");

    let mut h = ApiKeyHash::new(
        full_meta(Some("acme"), "ontology-svc"),
        ApiKeyHashSpec {
            api_key_uid: "6f2b1c1e-3f7a-4c55-9d43-0b8a1a2d9e10".parse().unwrap(),
            sha256: "ab".repeat(32),
        },
    );
    h.status = Some(NoStatus {});
    let v = roundtrip(&h);
    assert_eq!(v["spec"]["apiKeyUid"], "6f2b1c1e-3f7a-4c55-9d43-0b8a1a2d9e10");
    h.validate().unwrap();
}

#[test]
fn api_key_hashes_are_sha256_hex() {
    let hash = |sha256: String| {
        ApiKeyHash::new(
            ObjectMeta::namespaced("acme", "k"),
            ApiKeyHashSpec {
                api_key_uid: "6f2b1c1e-3f7a-4c55-9d43-0b8a1a2d9e10".parse().unwrap(),
                sha256,
            },
        )
    };
    hash("0123456789abcdef".repeat(4)).validate().unwrap();
    for bad in [
        "ab".repeat(31),
        "ab".repeat(33),
        "AB".repeat(32),
        "gg".repeat(32),
        String::new(),
    ] {
        assert!(
            hash(bad.clone()).validate().unwrap_err().has("spec.sha256"),
            "{bad}"
        );
    }
    let mut h = hash("ab".repeat(32));
    h.metadata.namespace = None;
    assert!(h.validate().unwrap_err().has("metadata.namespace"));
    assert!(API_KEY_PREFIX.starts_with("mola_") && API_KEY_PREFIX.ends_with('_'));
}

#[test]
fn json_shape() {
    let mut m = model();
    m.metadata.revision = Some(Revision(9_007_199_254_740_993)); // past 2^53
    let v = roundtrip(&m);
    assert_eq!(v["apiVersion"], "core/v1");
    assert_eq!(v["kind"], "Model");
    assert_eq!(v["metadata"]["revision"], "9007199254740993");
    assert_eq!(v["spec"]["task"], "chat");
    assert_eq!(
        v["spec"]["targets"][0],
        json!({ "provider": { "name": "openai", "model": "gpt-4.1-mini" } })
    );
    assert_eq!(v["spec"]["timeouts"]["firstTokenMs"], 10_000);
    // Unset store fields and empty status are left out, not written as null.
    assert!(v["metadata"].get("uid").is_none());
    assert!(v["metadata"].get("generation").is_none());
    assert!(v.get("status").is_none());
}

#[test]
fn revision_must_be_a_digit_string() {
    let bad = |rev: Value| {
        let mut v = serde_json::to_value(api_key()).unwrap();
        v["metadata"]["revision"] = rev;
        serde_json::from_value::<ApiKey>(v).is_err()
    };
    assert!(bad(json!(5)));
    assert!(bad(json!("")));
    assert!(bad(json!("-1")));
    assert!(bad(json!("1e3")));
    assert!(bad(json!("18446744073709551616"))); // u64::MAX + 1
}

#[test]
fn reads_minimal_user_json() {
    let k: ApiKey = serde_json::from_value(json!({
        "apiVersion": "core/v1",
        "kind": "ApiKey",
        "metadata": { "namespace": "acme", "name": "svc" },
        "spec": { "models": ["*"] }
    }))
    .unwrap();
    k.validate().unwrap();
    assert_eq!(k.spec.rpm, None);
}

#[test]
fn valid_examples_pass() {
    Namespace::new(ObjectMeta::named("acme"), NamespaceSpec {})
        .validate()
        .unwrap();
    provider().validate().unwrap();
    model().validate().unwrap();
    api_key().validate().unwrap();
    // A Provider may also live in one namespace.
    let mut p = provider();
    p.metadata.namespace = Some("acme".into());
    p.validate().unwrap();
}

#[test]
fn scope_is_enforced() {
    let ns = Namespace::new(ObjectMeta::namespaced("acme", "other"), NamespaceSpec {});
    assert!(ns.validate().unwrap_err().has("metadata.namespace"));

    let mut m = model();
    m.metadata.namespace = None;
    assert!(m.validate().unwrap_err().has("metadata.namespace"));

    let mut k = api_key();
    k.metadata.namespace = None;
    assert!(k.validate().unwrap_err().has("metadata.namespace"));

    let mut p = provider();
    p.metadata.namespace = Some("Bad_NS".into());
    assert!(p.validate().unwrap_err().has("metadata.namespace"));
}

#[test]
fn names_are_checked() {
    for bad in ["", "Upper", "-x", "x-", "a_b", "a..b", "한글"] {
        let mut m = model();
        m.metadata.name = bad.into();
        assert!(m.validate().unwrap_err().has("metadata.name"), "{bad:?}");
    }
    // Namespace names follow the stricter label rule: no dots.
    let ns = Namespace::new(ObjectMeta::named("a.b"), NamespaceSpec {});
    assert!(ns.validate().unwrap_err().has("metadata.name"));

    let mut m = model();
    m.metadata.labels.insert("bad key!".into(), "v".into());
    assert!(m.validate().unwrap_err().has("metadata.labels[bad key!]"));
}

#[test]
fn api_version_and_kind_are_checked() {
    let mut k = api_key();
    k.api_version = "core/v2".into();
    k.kind = "Model".into();
    let e = k.validate().unwrap_err();
    assert!(e.has("apiVersion") && e.has("kind"));
}

#[test]
fn spec_rules() {
    let mut p = provider();
    p.spec.base_url = "ftp://x".into();
    p.spec.api_key = Some(SecretKeyRef {
        name: "Bad".into(),
        key: "".into(),
    });
    let e = p.validate().unwrap_err();
    assert!(e.has("spec.baseUrl") && e.has("spec.apiKey.name") && e.has("spec.apiKey.key"));
    for bad in ["https://", "http:///v1", "api.openai.com"] {
        let mut p = provider();
        p.spec.base_url = bad.into();
        assert!(p.validate().unwrap_err().has("spec.baseUrl"), "{bad:?}");
    }

    let mut m = model();
    m.spec.targets.clear();
    assert!(m.validate().unwrap_err().has("spec.targets"));
    let mut m = model();
    m.spec.targets[1] = Target::Provider(ProviderTarget {
        name: "x".into(),
        model: " ".into(),
    });
    assert!(m.validate().unwrap_err().has("spec.targets[1].provider.model"));
    let mut m = model();
    m.spec.timeouts = Some(Timeouts {
        first_token_ms: Some(5_000),
        total_ms: Some(1_000),
    });
    assert!(m.validate().unwrap_err().has("spec.timeouts.firstTokenMs"));
    let mut m = model();
    m.spec.timeouts = Some(Timeouts {
        first_token_ms: None,
        total_ms: Some(0),
    });
    assert!(m.validate().unwrap_err().has("spec.timeouts.totalMs"));

    let mut k = api_key();
    k.spec.models = vec![];
    assert!(k.validate().unwrap_err().has("spec.models"));
    let mut k = api_key();
    k.spec.models = vec!["ok".into(), "Not OK".into()];
    k.spec.rpm = Some(0);
    k.spec.tpm = Some(0);
    let e = k.validate().unwrap_err();
    assert!(e.has("spec.models[1]") && e.has("spec.rpm") && e.has("spec.tpm"));
    assert_eq!(e.errors.len(), 3, "{e}");
}
