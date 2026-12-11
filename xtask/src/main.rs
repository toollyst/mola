//! Repository tasks. `cargo xtask <command>`
//!
//! - `deps`: checks crate dependency direction
//!   - contracts → contracts
//!   - core → contracts, core
//!   - parts → contracts
//!   - bins → anything
//! - `openapi`: regenerates `api/resources/openapi.json` from the `mola-types` types

use std::{
    collections::HashMap,
    fs,
    path::Path,
    process::{Command, ExitCode},
};

const GROUPS: [&str; 3] = ["contracts", "core", "parts"];

fn allowed(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("contracts", "contracts") | ("core", "contracts" | "core") | ("parts", "contracts")
    )
}

/// A crate under `crates/`: its group and manifest.
struct Member {
    group: &'static str,
    manifest: String,
}

/// Crates under `crates/<group>/`, by package name. Directory names may differ from it.
fn crate_groups(root: &Path) -> Result<HashMap<String, Member>, String> {
    let mut m = HashMap::new();
    for group in GROUPS {
        let Ok(rd) = fs::read_dir(root.join("crates").join(group)) else {
            continue;
        };
        for e in rd.flatten() {
            let path = e.path().join("Cargo.toml");
            let Ok(manifest) = fs::read_to_string(&path) else {
                continue;
            };
            let name =
                package_name(&manifest).ok_or_else(|| format!("{}: no package name", path.display()))?;
            m.insert(name, Member { group, manifest });
        }
    }
    Ok(m)
}

/// The `name` in the `[package]` section.
fn package_name(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
            continue;
        }
        if in_package
            && let Some((key, value)) = t.split_once('=')
            && key.trim() == "name"
        {
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Dependency names listed in `[*dependencies]` sections.
fn deps_of(manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_deps = false;
    for line in manifest.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_deps = t.ends_with("dependencies]");
            continue;
        }
        if in_deps
            && !t.is_empty()
            && !t.starts_with('#')
            && let Some((name, _)) = t.split_once('=')
        {
            // Dotted keys like `mola-x.workspace = true` keep only the name.
            let name = name.trim().trim_matches('"');
            out.push(name.split('.').next().unwrap_or(name).to_string());
        }
    }
    out
}

fn check_deps(root: &Path) -> Result<usize, Vec<String>> {
    let members = crate_groups(root).map_err(|e| vec![e])?;
    let mut errs = Vec::new();
    for (name, member) in &members {
        let from = member.group;
        for d in deps_of(&member.manifest) {
            if let Some(to) = members.get(&d).map(|m| m.group)
                && !allowed(from, to)
            {
                errs.push(format!("{name} ({from}) → {d} ({to}): not allowed"));
            }
        }
    }
    if errs.is_empty() {
        Ok(members.len())
    } else {
        errs.sort();
        Err(errs)
    }
}

/// The freshness test in `mola-types` writes the file when `MOLA_BLESS` is set, so the
/// generator lives in one place and xtask stays free of dependencies.
fn openapi(root: &Path) -> ExitCode {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(root)
        .args(["test", "--quiet", "--package", "mola-types", "--test", "openapi"])
        .env("MOLA_BLESS", "1")
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("openapi: wrote api/resources/openapi.json");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("openapi: generation failed");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root");
    match std::env::args().nth(1).as_deref() {
        Some("deps") => match check_deps(root) {
            Ok(n) => {
                println!("deps: dependency direction ok for {n} crates");
                ExitCode::SUCCESS
            }
            Err(errs) => {
                for e in errs {
                    eprintln!("deps: {e}");
                }
                ExitCode::FAILURE
            }
        },
        Some("openapi") => openapi(root),
        _ => {
            eprintln!("usage: cargo xtask <deps|openapi>");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        assert!(allowed("core", "contracts"));
        assert!(allowed("core", "core"));
        assert!(allowed("parts", "contracts"));
        assert!(!allowed("parts", "parts"));
        assert!(!allowed("parts", "core"));
        assert!(!allowed("core", "parts"));
        assert!(!allowed("contracts", "core"));
    }

    #[test]
    fn parses_dependency_sections() {
        let m = "[package]\nname = \"x\"\n[dependencies]\nmola-parts = { workspace = true }\n# c\n[dev-dependencies]\nmola-fakes.workspace = true\n[lints]\nworkspace = true\n";
        assert_eq!(deps_of(m), vec!["mola-parts", "mola-fakes"]);
    }

    #[test]
    fn reads_the_package_name() {
        let m = "[package]\nversion = \"0.1\"\nname = \"mola-x\"\n[dependencies]\nname = \"y\"\n";
        assert_eq!(package_name(m).as_deref(), Some("mola-x"));
        assert_eq!(package_name("[dependencies]\nname = \"y\"\n"), None);
    }

    #[test]
    fn checks_the_real_workspace() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let members = crate_groups(root).unwrap();
        // Directory names drop the `mola-` prefix; the check goes by package name.
        assert_eq!(members["mola-apiserver"].group, "core");
        assert_eq!(members["mola-store-postgres"].group, "parts");
        assert_eq!(members["mola-types"].group, "contracts");
        assert!(check_deps(root).is_ok());
    }
}
