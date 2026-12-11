//! OpenAPI document for the resource types, written to `api/resources/openapi.json`.

use schemars::{JsonSchema, generate::SchemaSettings};
use serde_json::{Value, json};

use crate::meta::{API_VERSION, Resource};
use crate::resources::{
    ApiKey, ApiKeyHash, ClusterRole, ClusterRoleBinding, Model, Namespace, Provider, Role, RoleBinding,
    ServiceAccount,
};

/// OpenAPI 3.1 document with every resource under `components.schemas`.
///
/// Each top-level resource schema carries `x-mola-kind` and `x-mola-scope`.
/// Paths come with the API server.
pub fn document() -> Value {
    let mut settings = SchemaSettings::draft2020_12();
    settings.definitions_path = "/components/schemas".into();
    settings.meta_schema = None;
    let mut generator = settings.into_generator();

    let mut kinds = Vec::new();
    add::<Namespace>(&mut generator, &mut kinds);
    add::<Provider>(&mut generator, &mut kinds);
    add::<Model>(&mut generator, &mut kinds);
    add::<ApiKey>(&mut generator, &mut kinds);
    add::<ApiKeyHash>(&mut generator, &mut kinds);
    add::<Role>(&mut generator, &mut kinds);
    add::<ClusterRole>(&mut generator, &mut kinds);
    add::<RoleBinding>(&mut generator, &mut kinds);
    add::<ClusterRoleBinding>(&mut generator, &mut kinds);
    add::<ServiceAccount>(&mut generator, &mut kinds);

    let mut schemas = generator.take_definitions(true);
    for (name, kind, scope) in kinds {
        if let Some(Value::Object(s)) = schemas.get_mut(&name) {
            s.insert("x-mola-kind".into(), json!(kind));
            s.insert("x-mola-scope".into(), json!(scope));
        }
    }

    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "mola resources",
            "version": API_VERSION,
            "license": { "name": "Apache-2.0", "identifier": "Apache-2.0" }
        },
        "paths": {},
        "components": { "schemas": schemas }
    })
}

fn add<R: Resource + JsonSchema>(
    generator: &mut schemars::SchemaGenerator,
    kinds: &mut Vec<(String, &'static str, &'static str)>,
) {
    generator.subschema_for::<R>();
    kinds.push((R::schema_name().into_owned(), R::KIND, R::SCOPE.as_str()));
}

/// [`document`] as pretty JSON with a trailing newline, the form committed to the repository.
pub fn document_string() -> String {
    let mut s = serde_json::to_string_pretty(&document()).expect("serialize OpenAPI document");
    s.push('\n');
    s
}
