//! Service account tokens.
//!
//! | Request | Does |
//! |---|---|
//! | `POST namespaces/{ns}/serviceaccounts/{name}/tokens` | issues a token; the response is the only place it appears |
//! | `GET namespaces/{ns}/serviceaccounts/{name}/tokens` | lists the account's tokens, without the tokens themselves |
//! | `DELETE namespaces/{ns}/serviceaccounts/{name}/tokens/{id}` | revokes one |
//!
//! The create body may set `expiresAt`; without it the token does not expire. Several tokens
//! can be live at once, so a new one can be rolled out before the old one is revoked.
//!
//! The store keeps each token as an internal `ServiceAccountToken` object holding the
//! SHA-256 of the token, never the token. These objects are not served by the API; the
//! public view leaves the hash out. A token works only while its service account exists as
//! the one it was issued for: deleting the account, or deleting and creating it again,
//! revokes its tokens.

use std::fmt::Write as _;

use jiff::Timestamp;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};

use crate::rbac::TokenEntry;

/// The internal kind tokens are stored as.
pub(crate) const TOKEN_KIND: &str = "ServiceAccountToken";

/// Every service account token starts with this.
pub(crate) const PREFIX: &str = "mola_sa_";

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// `len` random bytes as hex.
pub(crate) fn random_hex(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system random source works");
    hex(&bytes)
}

/// The SHA-256 of a token, as stored. Tokens carry 256 random bits, so a plain hash is
/// enough: there is nothing to guess.
pub(crate) fn hash(token: &str) -> String {
    hex(digest::digest(&digest::SHA256, token.as_bytes()).as_ref())
}

/// A new token for a service account: what to store, and the token to hand out once.
pub(crate) fn issue(
    namespace: &str,
    service_account: &str,
    service_account_uid: &str,
    expires_at: Option<Timestamp>,
) -> (Value, String) {
    let token = format!("{PREFIX}{}", random_hex(32));
    let mut spec = json!({
        "serviceAccount": service_account,
        "serviceAccountUid": service_account_uid,
    });
    if let Some(t) = expires_at {
        spec["expiresAt"] = json!(t.to_string());
    }
    let stored = json!({
        "apiVersion": mola_types::API_VERSION,
        "kind": TOKEN_KIND,
        "metadata": { "namespace": namespace, "name": random_hex(8) },
        "spec": spec,
        "hash": hash(&token),
    });
    (stored, token)
}

/// A stored token without its hash.
pub(crate) fn public(stored: &Value) -> Value {
    let mut v = stored.clone();
    if let Some(obj) = v.as_object_mut() {
        obj.remove("hash");
    }
    v
}

/// Whether a stored token belongs to the named service account.
pub(crate) fn belongs_to(stored: &Value, service_account: &str) -> bool {
    stored["spec"]["serviceAccount"] == service_account
}

/// The hash and owner of a stored token, for the policy.
pub(crate) fn entry(stored: &Value) -> Option<(String, TokenEntry)> {
    let expires_at = match stored["spec"]["expiresAt"].as_str() {
        None => None,
        Some(t) => Some(t.parse().ok()?),
    };
    Some((
        stored["hash"].as_str()?.to_owned(),
        TokenEntry {
            namespace: stored["metadata"]["namespace"].as_str()?.to_owned(),
            service_account: stored["spec"]["serviceAccount"].as_str()?.to_owned(),
            service_account_uid: stored["spec"]["serviceAccountUid"].as_str()?.to_owned(),
            expires_at,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_tokens() {
        let expires: Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let (stored, token) = issue("team", "ci", "uid-1", Some(expires));
        assert!(token.starts_with(PREFIX));
        assert_eq!(token.len(), PREFIX.len() + 64);
        assert_eq!(stored["hash"], hash(&token));
        assert!(
            !stored.to_string().contains(&token),
            "the token itself is not stored"
        );
        assert_eq!(stored["metadata"]["name"].as_str().unwrap().len(), 16);
        assert!(belongs_to(&stored, "ci") && !belongs_to(&stored, "cd"));

        let (h, e) = entry(&stored).unwrap();
        assert_eq!(h, hash(&token));
        assert_eq!(
            (
                e.namespace.as_str(),
                e.service_account.as_str(),
                e.service_account_uid.as_str()
            ),
            ("team", "ci", "uid-1")
        );
        assert_eq!(e.expires_at, Some(expires));
        assert!(public(&stored).get("hash").is_none());

        let (other, other_token) = issue("team", "ci", "uid-1", None);
        assert_ne!(token, other_token);
        assert_ne!(stored["metadata"]["name"], other["metadata"]["name"]);
        assert_eq!(entry(&other).unwrap().1.expires_at, None);
    }

    #[test]
    fn hash_is_sha256() {
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
