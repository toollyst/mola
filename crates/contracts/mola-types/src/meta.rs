//! Metadata shared by every resource, and the [`Resource`] trait.

use std::{borrow::Cow, collections::BTreeMap, fmt};

use jiff::Timestamp;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::validate::{
    Errors, ValidationError, check_label_key, check_label_value, check_name, check_namespace,
};

/// `apiVersion` of every resource in this crate.
pub const API_VERSION: &str = "core/v1";

/// Where a resource lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// No namespace. `metadata.namespace` must be empty.
    Cluster,
    /// Inside one namespace. `metadata.namespace` is required.
    Namespaced,
    /// Either. Without a namespace the resource is shared by all namespaces.
    Any,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Cluster => "Cluster",
            Scope::Namespaced => "Namespaced",
            Scope::Any => "Any",
        }
    }
}

/// Metadata of a resource. Users set `name`, `namespace` and `labels`; the store sets the rest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObjectMeta {
    /// Unique per kind within its namespace (or the cluster).
    pub name: String,
    /// Empty for cluster-wide resources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Set by the store on create. Never reused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<Uuid>,
    /// Set by the store on every write. Updates must carry the revision they read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    /// Bumped by the store when `spec` changes. Status writes leave it alone.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
    /// Set by the store on create.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>", extend("format" = "date-time"))]
    pub created_at: Option<Timestamp>,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

impl ObjectMeta {
    /// Metadata for a cluster-wide or shared resource.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Metadata for a resource inside `namespace`.
    pub fn namespaced(namespace: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            namespace: Some(namespace.into()),
            ..Self::default()
        }
    }
}

/// Store-wide write counter. A string in JSON, because JSON numbers lose precision past 2^53.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for Revision {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Revision {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = Cow::<str>::deserialize(d)?;
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return Err(serde::de::Error::custom("revision must be a string of digits"));
        }
        s.parse().map(Revision).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Revision {
    fn schema_name() -> Cow<'static, str> {
        "Revision".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "Store-wide write counter, as a decimal string.",
            "type": "string",
            "pattern": "^[0-9]+$"
        })
    }
}

/// A status condition, as in Kubernetes: one observed fact with when it last changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// What the condition is about, such as `Ready`.
    #[serde(rename = "type")]
    pub kind: String,
    pub status: ConditionStatus,
    /// Short CamelCase cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[schemars(with = "String", extend("format" = "date-time"))]
    pub last_transition_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ConditionStatus {
    True,
    False,
    Unknown,
}

/// A kind of resource: an `apiVersion`/`kind` pair with metadata, a user-written `spec` and a
/// system-written `status`.
pub trait Resource {
    const KIND: &'static str;
    const SCOPE: Scope;
    type Spec;
    type Status;

    fn api_version(&self) -> &str;
    fn kind(&self) -> &str;
    fn metadata(&self) -> &ObjectMeta;
    fn spec(&self) -> &Self::Spec;
    fn status(&self) -> Option<&Self::Status>;

    /// Checks of `spec` for this kind. Field paths start at `spec`.
    fn validate_spec(&self, errs: &mut Errors);

    /// Checks everything a user can write: `apiVersion`, `kind`, metadata, scope and `spec`.
    /// `status` and store-set metadata are not checked.
    fn validate(&self) -> Result<(), ValidationError> {
        let mut errs = Errors::default();
        if self.api_version() != API_VERSION {
            errs.add("apiVersion", format!("must be {API_VERSION}"));
        }
        if self.kind() != Self::KIND {
            errs.add("kind", format!("must be {}", Self::KIND));
        }
        let meta = self.metadata();
        // A Namespace's name is used as `metadata.namespace` elsewhere, so it follows that rule.
        if Self::KIND == "Namespace" {
            check_namespace(&mut errs, "metadata.name", &meta.name);
        } else {
            check_name(&mut errs, "metadata.name", &meta.name);
        }
        match (Self::SCOPE, &meta.namespace) {
            (Scope::Cluster, Some(_)) => errs.add("metadata.namespace", "must be empty: cluster-wide kind"),
            (Scope::Namespaced, None) => errs.add("metadata.namespace", "required: namespaced kind"),
            (_, Some(ns)) => check_namespace(&mut errs, "metadata.namespace", ns),
            _ => {}
        }
        for (k, v) in &meta.labels {
            check_label_key(&mut errs, &format!("metadata.labels[{k}]"), k);
            check_label_value(&mut errs, &format!("metadata.labels[{k}]"), v);
        }
        self.validate_spec(&mut errs);
        errs.into_result()
    }
}

/// Defines a resource struct and its [`Resource`] impl.
macro_rules! resource {
    (
        $(#[$doc:meta])*
        $name:ident { kind: $kind:literal, scope: $scope:expr, spec: $spec:ty, status: $status:ty $(,)? }
    ) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, ::serde::Serialize, ::serde::Deserialize, ::schemars::JsonSchema)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            #[schemars(extend("const" = $crate::meta::API_VERSION))]
            pub api_version: String,
            #[schemars(extend("const" = $kind))]
            pub kind: String,
            pub metadata: $crate::meta::ObjectMeta,
            pub spec: $spec,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub status: Option<$status>,
        }

        impl $name {
            pub fn new(metadata: $crate::meta::ObjectMeta, spec: $spec) -> Self {
                Self {
                    api_version: $crate::meta::API_VERSION.to_string(),
                    kind: $kind.to_string(),
                    metadata,
                    spec,
                    status: None,
                }
            }
        }

        impl $crate::meta::Resource for $name {
            const KIND: &'static str = $kind;
            const SCOPE: $crate::meta::Scope = $scope;
            type Spec = $spec;
            type Status = $status;

            fn api_version(&self) -> &str {
                &self.api_version
            }
            fn kind(&self) -> &str {
                &self.kind
            }
            fn metadata(&self) -> &$crate::meta::ObjectMeta {
                &self.metadata
            }
            fn spec(&self) -> &$spec {
                &self.spec
            }
            fn status(&self) -> Option<&$status> {
                self.status.as_ref()
            }
            fn validate_spec(&self, errs: &mut $crate::validate::Errors) {
                self.spec.validate(errs);
            }
        }
    };
}

pub(crate) use resource;
