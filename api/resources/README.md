# Resource API schemas

`openapi.json` is generated from the Rust types in `crates/contracts/mola-types`. Do not edit it by hand.

- Regenerate: `cargo xtask openapi`
- CI fails when the committed file differs from the types.
- Each resource schema carries `x-mola-kind` and `x-mola-scope` (`Cluster`, `Namespaced` or `Any`).
- `sdk/` will be generated from this file.
