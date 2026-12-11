use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::meta::{Condition, Scope, resource};
use crate::validate::{Errors, check_name};

resource! {
    /// A model name that clients call, and where requests for it go.
    Model { kind: "Model", scope: Scope::Namespaced, spec: ModelSpec, status: ModelStatus }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelSpec {
    pub task: ModelTask,
    /// Tried in order: the first is used, the next on failure.
    pub targets: Vec<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<Timeouts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelTask {
    Chat,
    Embedding,
}

/// Where a request can go. Exactly one key is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Target {
    Provider(ProviderTarget),
}

/// A model on a Provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTarget {
    /// Provider name. Looked up in the Model's namespace first, then among shared Providers.
    pub name: String,
    /// Model name the upstream expects, such as `gpt-4.1-mini`.
    pub model: String,
}

/// Request time limits. Unset means the dispatcher default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Timeouts {
    /// Until the first token (or the full response, when not streaming).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<u32>,
    /// Whole request, all retries included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u32>,
}

impl ModelSpec {
    pub(crate) fn validate(&self, errs: &mut Errors) {
        if self.targets.is_empty() {
            errs.add("spec.targets", "at least one target is required");
        }
        for (i, t) in self.targets.iter().enumerate() {
            match t {
                Target::Provider(p) => {
                    let f = format!("spec.targets[{i}].provider");
                    check_name(errs, &format!("{f}.name"), &p.name);
                    if p.model.trim().is_empty() {
                        errs.add(format!("{f}.model"), "required");
                    }
                }
            }
        }
        if let Some(t) = &self.timeouts {
            if t.first_token_ms == Some(0) {
                errs.add("spec.timeouts.firstTokenMs", "must be greater than 0");
            }
            if t.total_ms == Some(0) {
                errs.add("spec.timeouts.totalMs", "must be greater than 0");
            }
            if let (Some(a), Some(b)) = (t.first_token_ms, t.total_ms)
                && a > b
            {
                errs.add("spec.timeouts.firstTokenMs", "must not exceed totalMs");
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}
