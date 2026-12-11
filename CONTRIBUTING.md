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
