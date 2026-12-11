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

## Before opening a pull request

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo xtask deps
```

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
