use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::meta::{Condition, Scope, resource};
use crate::validate::{Errors, check_name};

resource! {
    /// An upstream LLM API that Models route to. Without a namespace it is shared by all
    /// namespaces; with one, only that namespace can use it.
    Provider { kind: "Provider", scope: Scope::Any, spec: ProviderSpec, status: ProviderStatus }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSpec {
    /// Wire format the upstream speaks.
    pub format: ApiFormat,
    /// Base URL, such as `https://api.openai.com/v1`.
    pub base_url: String,
    /// Credential sent upstream. The value lives in Secrets; only its name is stored here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<SecretKeyRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ApiFormat {
    /// OpenAI-compatible HTTP API.
    Openai,
}

/// One key of one secret, read from the Secrets part at use time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeyRef {
    /// Secret name, in the same namespace as the referring resource (or cluster-wide).
    pub name: String,
    pub key: String,
}

impl SecretKeyRef {
    pub(crate) fn validate(&self, errs: &mut Errors, field: &str) {
        check_name(errs, &format!("{field}.name"), &self.name);
        if self.key.is_empty() {
            errs.add(format!("{field}.key"), "required");
        }
    }
}

impl ProviderSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        let url = &self.base_url;
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"));
        match rest {
            Some(r) if !r.is_empty() && !r.starts_with('/') => {}
            _ => errs.add("spec.baseUrl", "must be an http:// or https:// URL with a host"),
        }
        if let Some(k) = &self.api_key {
            k.validate(errs, "spec.apiKey");
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
