//! Resource types: the source of truth for the resource API.
//!
//! Every resource has `apiVersion`, `kind`, [`ObjectMeta`], a user-written `spec` and a
//! system-written `status`. `api/resources/openapi.json` is generated from these types
//! (`cargo xtask openapi`) and CI fails when it is stale.
//!
//! ```
//! use mola_types::{ApiKey, ApiKeySpec, ObjectMeta, Resource};
//!
//! let key = ApiKey::new(
//!     ObjectMeta::namespaced("acme", "ontology-svc"),
//!     ApiKeySpec { models: vec!["qwen3-32b".into()], rpm: None, tpm: Some(2_000_000), expires_at: None },
//! );
//! key.validate().unwrap();
//! ```

mod meta;
pub mod openapi;
mod resources;
pub mod validate;

pub use meta::{API_VERSION, Condition, ConditionStatus, ObjectMeta, Resource, Revision, Scope};
pub use resources::*;
pub use validate::{FieldError, ValidationError};
