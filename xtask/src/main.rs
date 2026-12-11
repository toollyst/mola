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

fn crate_groups(root: &Path) -> HashMap<String, &'static str> {
    let mut m = HashMap::new();
    for g in GROUPS {
        let Ok(rd) = fs::read_dir(root.join("crates").join(g)) else {
            continue;
        };
        for e in rd.flatten() {
            if e.path().join("Cargo.toml").exists() {
                m.insert(e.file_name().to_string_lossy().into_owned(), g);
            }
        }
    }
    m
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
    let groups = crate_groups(root);
    let mut errs = Vec::new();
    for (name, from) in &groups {
        let manifest = fs::read_to_string(root.join("crates").join(from).join(name).join("Cargo.toml"))
            .expect("read Cargo.toml");
        for d in deps_of(&manifest) {
            if let Some(to) = groups.get(&d)
                && !allowed(from, to)
            {
                errs.push(format!("{name} ({from}) → {d} ({to}): not allowed"));
            }
        }
    }
    if errs.is_empty() {
        Ok(groups.len())
    } else {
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
}
