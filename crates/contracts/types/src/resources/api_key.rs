use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use uuid::Uuid;

use crate::meta::{Scope, resource};
use crate::resources::NoStatus;
use crate::validate::{Errors, check_name};

resource! {
    /// Lets clients call Models through the dispatcher with a key.
    ///
    /// Creating one issues its key, `mola_ak_` and 64 hex digits, which appears once: in the
    /// create response, as `key` next to the resource. The key cannot be shown again or
    /// changed; to replace it, create another ApiKey and delete this one. The API server keeps
    /// only its SHA-256, in the [`ApiKeyHash`] of the same name, and shows it masked in
    /// `status.maskedKey`.
    ApiKey { kind: "ApiKey", scope: Scope::Namespaced, spec: ApiKeySpec, status: ApiKeyStatus }
}

/// What every ApiKey's key starts with.
pub const API_KEY_PREFIX: &str = "mola_ak_";

/// `models` entry that allows every Model in the namespace.
pub const ALL_MODELS: &str = "*";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeySpec {
    /// Model names this key may call, in the key's namespace. `*` allows all of them.
    pub models: Vec<String>,
    /// Requests per minute. Unset means no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm: Option<u32>,
    /// Tokens per minute, input and output together. Unset means no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm: Option<u64>,
    /// After this time the key is rejected. Unset means it does not expire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub expires_at: Option<Timestamp>,
}

impl ApiKeySpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        if self.models.is_empty() {
            errs.add("spec.models", "at least one model, or \"*\" for all");
        }
        for (i, m) in self.models.iter().enumerate() {
            if m != ALL_MODELS {
                check_name(errs, &format!("spec.models[{i}]"), m);
            }
        }
        if self.rpm == Some(0) {
            errs.add("spec.rpm", "must be greater than 0; leave unset for no limit");
        }
        if self.tpm == Some(0) {
            errs.add("spec.tpm", "must be greater than 0; leave unset for no limit");
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyStatus {
    /// The key with all but its first and last four hex digits hidden, such as
    /// `mola_ak_3f9a...c71e`, to tell keys apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_key: Option<String>,
    /// When the dispatcher last accepted the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub last_used_at: Option<Timestamp>,
}

resource! {
    /// The SHA-256 of an ApiKey's key, for the dispatcher to check keys against without
    /// knowing them. The API server writes it when it creates the ApiKey, in the same
    /// namespace and with the same name, and deletes it with the ApiKey; it cannot be written
    /// through the API.
    ApiKeyHash { kind: "ApiKeyHash", scope: Scope::Namespaced, spec: ApiKeyHashSpec, status: NoStatus }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyHashSpec {
    /// The `metadata.uid` of the ApiKey. A key whose ApiKey was deleted and created again
    /// under the same name does not match the new one.
    pub api_key_uid: Uuid,
    /// SHA-256 of the key, 64 lowercase hex digits.
    pub sha256: String,
}

impl ApiKeyHashSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        let hex = self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !hex {
            errs.add("spec.sha256", "must be 64 lowercase hex digits");
        }
    }
}
