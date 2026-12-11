# mola

An AI platform you install on premises. Give it servers and the network between them; it handles the rest: placement, execution, restarts and the request path.
Like Kubernetes, you attach nodes and it runs model serving and training on them. On top of that, a horizontally scaled dispatcher handles the request path Kubernetes does not have: API keys, RPM/TPM limits, token counting, tracing and usage.

## Repository layout

| Path | Contents | May depend on |
|---|---|---|
| `api/` | Contract sources: resource schemas (`resources/`), gRPC for external parts (`proto/`) | — |
| `crates/contracts/` | Contract crates: resource types, part traits, conformance tests, fakes | contracts |
| `crates/core/` | The core: API server, scheduler, controllers, dispatcher, node agent, collector, serving | contracts, core |
| `crates/parts/` | Part implementations, each with its own owner | contracts |
| `bins/` | The seven binaries. They only assemble the core and default parts | anything |
| `plugins/` | Official external parts (gRPC, any language) | `api/proto` |
| `sdk/` | SDKs generated from `api/resources` | — |
| `dev/` | Local setup for contributors | — |
| `tests/e2e/` | End-to-end tests with the default parts | — |
| `xtask/` | Repository tasks (`cargo xtask deps`, ...) | — |

Installation (packages, air-gapped bundles, cloud setup) lives in a separate repository, not here.

## Development

```sh
cargo build
cargo nextest run          # or cargo test
cargo xtask deps           # dependency direction check
cargo deny check           # licenses and security advisories
```

## License

Apache-2.0. Contributions are accepted under the DCO (`Signed-off-by` on every commit). See [CONTRIBUTING.md](CONTRIBUTING.md).
