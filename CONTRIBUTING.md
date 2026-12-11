# Contributing

## DCO

Every commit must carry a [Developer Certificate of Origin](https://developercertificate.org/) sign-off.

```sh
git commit -s
```

CI blocks pull requests with commits that lack a `Signed-off-by: Name <email>` line.

## Core and parts

- The core (`crates/core`) and parts (`crates/parts`) depend only on the contracts (`crates/contracts`).
- The core never calls a part directly, and a part never calls another part directly. `cargo xtask deps` checks this.
- A new part implementation must pass its contract's conformance tests (`mola-conformance`).
- A pull request that changes a contract bumps the contract version, and the core keeps accepting the previous version.

## Resource types

- `mola-types` is the source of truth for resources. After changing it, run `cargo xtask openapi` and commit `api/resources/openapi.json`.

## Tests that need Postgres

`mola-store-postgres` runs the contract suites against a real database when `MOLA_TEST_POSTGRES_URL` is set, and the `mola-api-server` binary test runs the server against it. Without it these tests are skipped locally; CI always runs them.

With Docker, `dev/test-postgres.sh` starts a throwaway Postgres on port 35432 that keeps its data in memory. It also creates test certificates and turns on TLS; set `MOLA_TEST_POSTGRES_CERTS` to run the TLS tests. CI uses the same script.

```sh
export MOLA_TEST_POSTGRES_URL=$(dev/test-postgres.sh up)
export MOLA_TEST_POSTGRES_CERTS=$(dev/test-postgres.sh certs)
cargo nextest run --workspace
dev/test-postgres.sh down
```

Each test creates a schema of its own and drops it when it ends, also when it fails. Schemas left by a killed run are dropped by a later run once they are an hour old.

## Dependencies

- Add third-party crates to `[workspace.dependencies]` in the root `Cargo.toml`, then use `x.workspace = true` in the member.
- After adding or changing dependencies, run `cargo hakari generate` and `cargo hakari manage-deps` ([cargo-hakari](https://docs.rs/cargo-hakari)). The `workspace-hack` crate keeps dependency features the same across crates, so building one crate does not rebuild shared dependencies with different features.

## Before opening a pull request

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo xtask deps
cargo xtask openapi      # if mola-types changed
cargo hakari generate    # if dependencies changed
```

The workspace must also build with the oldest supported Rust, `rust-version` in the root `Cargo.toml`; CI checks it with `cargo +<rust-version> check --workspace --all-targets`.

## Fast local builds

The workspace already keeps dev builds light (line tables only for our crates, no debuginfo for dependencies).
These per-machine settings help further:

| Problem | Fix |
|---|---|
| Rebuilding dependencies after `cargo clean`, in new worktrees, or across projects | Use [sccache](https://github.com/mozilla/sccache): `[build] rustc-wrapper = "sccache"` in `~/.cargo/config.toml`. Cap it with `SCCACHE_CACHE_SIZE`. |
| `target/` keeps growing | `cargo install cargo-sweep`, then `cargo sweep --installed` (drops artifacts from old toolchains) or `cargo sweep --time 14` (drops artifacts unused for 14 days). |
| macOS: build scripts and test binaries start slowly | Add your terminal and editor under System Settings → Privacy & Security → Developer Tools, so new binaries are not scanned on first run. |
| macOS: Spotlight indexes `target/` | `touch target/.metadata_never_index` |
| rust-analyzer and `cargo` block or rebuild each other | Already set in `.vscode/settings.json`: rust-analyzer uses its own target directory. |
