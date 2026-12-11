use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::meta::{Scope, resource};
use crate::validate::Errors;

resource! {
    /// A tenant boundary, usually one organization. Namespaced resources live inside one.
    Namespace { kind: "Namespace", scope: Scope::Cluster, spec: NamespaceSpec, status: NamespaceStatus }
}

/// Nothing to set yet; a Namespace is its name and labels.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceSpec {}

impl NamespaceSpec {
    pub(crate) fn validate(&self, _errs: &mut Errors) {}
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<NamespacePhase>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum NamespacePhase {
    Active,
    /// Being deleted together with everything inside it.
    Terminating,
}
