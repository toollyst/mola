//! `api/resources/openapi.json` must match the types. Regenerate with `cargo xtask openapi`.

use std::{fs, path::PathBuf};

#[test]
fn openapi_is_fresh() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../api/resources/openapi.json");
    let want = mola_types::openapi::document_string();
    if std::env::var_os("MOLA_BLESS").is_some() {
        fs::write(&path, &want).expect("write openapi.json");
        return;
    }
    let have = fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "api/resources/openapi.json is stale or missing. Run `cargo xtask openapi` and commit the result."
    );
}
