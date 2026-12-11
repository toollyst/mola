Local setup for contributors (everything on one machine, fake engine). Not for deployment.

## API server

```sh
export MOLA_TEST_POSTGRES_URL=$(dev/test-postgres.sh up)
mkdir -p /tmp/mola
echo "dev-token,dev" > /tmp/mola/tokens
cat > /tmp/mola/api-server.toml <<CONF
[auth]
token_file = "tokens"
admins = ["dev"]
[store]
url = "$MOLA_TEST_POSTGRES_URL"
schema = "dev"
CONF
cargo run -p mola-api-server-bin -- --config /tmp/mola/api-server.toml
```

```sh
curl -H "Authorization: Bearer dev-token" localhost:6443/apis/core/v1/namespaces
```

`dev` is an admin: allowed everything without a role binding. Other users need bindings
(see `crates/core/apiserver/src/rbac.rs`).

Relative paths in the file are taken from its directory. All settings are described in `bins/api-server/src/config.rs`.
