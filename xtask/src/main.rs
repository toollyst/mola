//! 저장소 작업. `cargo xtask <명령>`
//!
//! - `deps`: 크레이트 의존 방향 검사
//!   - contracts → contracts
//!   - core → contracts, core
//!   - parts → contracts
//!   - bins → 아무거나

use std::{collections::HashMap, fs, path::Path, process::ExitCode};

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

/// `[dependencies]` 계열 절에 나오는 의존 이름.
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
            // `mola-x.workspace = true` 같은 점 표기도 이름만 뗀다.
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
            .expect("Cargo.toml 읽기");
        for d in deps_of(&manifest) {
            if let Some(to) = groups.get(&d)
                && !allowed(from, to)
            {
                errs.push(format!("{name} ({from}) → {d} ({to}): 허용 안 됨"));
            }
        }
    }
    if errs.is_empty() {
        Ok(groups.len())
    } else {
        Err(errs)
    }
}

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("저장소 루트");
    match std::env::args().nth(1).as_deref() {
        Some("deps") => match check_deps(root) {
            Ok(n) => {
                println!("deps: {n}개 크레이트 의존 방향 통과");
                ExitCode::SUCCESS
            }
            Err(errs) => {
                for e in errs {
                    eprintln!("deps: {e}");
                }
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("사용법: cargo xtask deps");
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
