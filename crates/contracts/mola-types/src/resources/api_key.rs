use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::meta::{Scope, resource};
use crate::validate::{Errors, check_name};

resource! {
    /// A key clients send to the dispatcher. The key itself and its hash are not part of the
    /// resource: the API server returns the key once on create and keeps only the hash.
    ApiKey { kind: "ApiKey", scope: Scope::Namespaced, spec: ApiKeySpec, status: ApiKeyStatus }
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub last_used_at: Option<Timestamp>,
}
