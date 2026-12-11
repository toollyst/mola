//! The keys of ApiKeys.
//!
//! Creating an ApiKey issues its key, `mola_ak_` and 64 hex digits (256 random bits), and
//! returns it once, as `key` in the create response. The store keeps only the key's SHA-256,
//! in an `ApiKeyHash` with the ApiKey's namespace and name and its uid. The ApiKey shows the
//! key masked in `status.maskedKey`.
//!
//! | Request | Does |
//! |---|---|
//! | `GET [namespaces/{ns}/]apikeyhashes[?watch=true]` | lists or watches the hashes, for the dispatcher; read-only |
//! | `POST apikeyreviews` with `{"key": "..."}` | checks one key: whose it is, and whether it works |

use mola_types::API_KEY_PREFIX;
use serde_json::{Value, json};

use crate::tokens::{hash, random_hex};

/// The internal kind the hashes are stored and served as.
pub(crate) const HASH_KIND: &str = "ApiKeyHash";

/// A new key.
pub(crate) fn new_key() -> String {
    format!("{API_KEY_PREFIX}{}", random_hex(32))
}

/// What to store for `key`, the key of the ApiKey `namespace`/`name` with `uid`.
pub(crate) fn hash_object(namespace: &str, name: &str, uid: &str, key: &str) -> Value {
    json!({
        "apiVersion": mola_types::API_VERSION,
        "kind": HASH_KIND,
        "metadata": { "namespace": namespace, "name": name },
        "spec": { "apiKeyUid": uid, "sha256": hash(key) },
    })
}

/// The key with all but the first and last four hex digits hidden: `mola_ak_3f9a...c71e`.
pub(crate) fn mask(key: &str) -> String {
    let digits = key.strip_prefix(API_KEY_PREFIX).unwrap_or(key);
    let (head, tail) = (&digits[..4], &digits[digits.len() - 4..]);
    format!("{API_KEY_PREFIX}{head}...{tail}")
}

/// Whether `key` looks like an ApiKey's key at all.
pub(crate) fn well_formed(key: &str) -> bool {
    key.strip_prefix(API_KEY_PREFIX)
        .is_some_and(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_keys() {
        let key = new_key();
        let stored = hash_object("team", "ci", "00000000-0000-4000-8000-000000000001", &key);
        assert!(well_formed(&key), "{key}");
        assert_eq!(key.len(), API_KEY_PREFIX.len() + 64);
        assert_eq!(stored["spec"]["sha256"], hash(&key));
        assert_eq!(
            stored["spec"]["apiKeyUid"],
            "00000000-0000-4000-8000-000000000001"
        );
        assert_eq!(
            (
                stored["metadata"]["namespace"].as_str(),
                stored["metadata"]["name"].as_str()
            ),
            (Some("team"), Some("ci"))
        );
        assert!(!stored.to_string().contains(&key), "the key itself is not stored");
        let checked: mola_types::ApiKeyHash = serde_json::from_value(stored).unwrap();
        mola_types::Resource::validate(&checked).unwrap();
        assert_ne!(new_key(), key);
    }

    #[test]
    fn masking() {
        let key = format!("{API_KEY_PREFIX}3f9a{}c71e", "0".repeat(56));
        assert_eq!(mask(&key), "mola_ak_3f9a...c71e");
        let key = new_key();
        let masked = mask(&key);
        assert_eq!(masked.len(), API_KEY_PREFIX.len() + 11);
        assert!(
            key.starts_with(&masked[..12]) && key.ends_with(&masked[15..]),
            "{masked}"
        );
    }

    #[test]
    fn shapes() {
        let good = format!("{API_KEY_PREFIX}{}", "ab".repeat(32));
        assert!(well_formed(&good));
        for bad in [
            String::new(),
            "mola_ak_".into(),
            format!("mola_sa_{}", "ab".repeat(32)),
            format!("{API_KEY_PREFIX}{}", "ab".repeat(31)),
            format!("{API_KEY_PREFIX}{}g", "ab".repeat(31) + "a"),
            format!("{API_KEY_PREFIX}{}", "ab".repeat(33)),
        ] {
            assert!(!well_formed(&bad), "{bad}");
        }
    }
}
