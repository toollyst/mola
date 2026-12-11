#!/usr/bin/env sh
# A throwaway Postgres for the tests that need one, with TLS. Data lives in memory and is
# gone on `down`.
#
#   dev/test-postgres.sh up      create certificates and start it (port 35432 on localhost)
#   dev/test-postgres.sh url     print the URL for MOLA_TEST_POSTGRES_URL
#   dev/test-postgres.sh certs   print the certificate folder for MOLA_TEST_POSTGRES_CERTS
#   dev/test-postgres.sh down    stop and remove it
#
#   export MOLA_TEST_POSTGRES_URL=$(dev/test-postgres.sh up)
#   export MOLA_TEST_POSTGRES_CERTS=$(dev/test-postgres.sh certs)
#
# The certificate folder holds a test CA (ca.crt), an unrelated CA (other-ca.crt), and a
# client certificate (client.crt, client.key) for the role mola_mtls, which may only log in
# with it. The server certificate names only `localhost`.
set -eu

NAME=mola-test-postgres
PORT=${MOLA_TEST_POSTGRES_PORT:-35432}
URL="postgres://postgres:mola@localhost:$PORT/postgres"
# Outside the repository's target/, which build caches may replace.
CERTS="${TMPDIR:-/tmp}"
CERTS="${CERTS%/}/mola-test-postgres"

# Writes CA, server and client certificates to $CERTS.
make_certs() {
    rm -rf "$CERTS"
    mkdir -p "$CERTS"
    cd "$CERTS"
    cat >ext.cnf <<'EOF'
[ca]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost
[client]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = clientAuth
EOF
    key() { openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1" 2>/dev/null; }
    for ca in ca other-ca; do
        key "$ca.key"
        openssl req -new -key "$ca.key" -subj "/CN=mola $ca" -out "$ca.csr" 2>/dev/null
        openssl x509 -req -in "$ca.csr" -signkey "$ca.key" -days 30 \
            -extfile ext.cnf -extensions ca -out "$ca.crt" 2>/dev/null
    done
    for leaf in server:localhost client:mola_mtls; do
        name=${leaf%%:*}
        key "$name.key"
        openssl req -new -key "$name.key" -subj "/CN=${leaf#*:}" -out "$name.csr" 2>/dev/null
        openssl x509 -req -in "$name.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 \
            -extfile ext.cnf -extensions "$name" -out "$name.crt" 2>/dev/null
    done
    cat >pg_hba.conf <<'EOF'
local all all trust
hostssl all mola_mtls all cert
host all mola_mtls all reject
host all all all scram-sha-256
EOF
    cat >init.sql <<'EOF'
CREATE ROLE mola_mtls LOGIN;
GRANT CREATE ON DATABASE postgres TO mola_mtls;
EOF
    chmod 644 ./*
    cd - >/dev/null
}

case "${1:-}" in
up)
    make_certs
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    # The server key must belong to the postgres user, so copy the files in before start.
    docker run -d --name "$NAME" \
        -e POSTGRES_PASSWORD=mola \
        -p "127.0.0.1:$PORT:5432" \
        --tmpfs /var/lib/postgresql/data \
        -v "$CERTS:/certs:ro" \
        --entrypoint sh \
        postgres:17 -c '
            mkdir -p /tls &&
            cp /certs/server.crt /certs/server.key /certs/ca.crt /certs/pg_hba.conf /tls/ &&
            cp /certs/init.sql /docker-entrypoint-initdb.d/ &&
            chown -R postgres:postgres /tls && chmod 600 /tls/server.key &&
            exec docker-entrypoint.sh postgres -c ssl=on \
                -c ssl_cert_file=/tls/server.crt -c ssl_key_file=/tls/server.key \
                -c ssl_ca_file=/tls/ca.crt -c hba_file=/tls/pg_hba.conf' >/dev/null
    i=0
    until docker exec "$NAME" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1; do
        i=$((i + 1))
        [ "$i" -lt 120 ] || { docker logs "$NAME" >&2; echo "postgres did not become ready" >&2; exit 1; }
        sleep 0.5
    done
    echo "$URL"
    ;;
url) echo "$URL" ;;
certs) echo "$CERTS" ;;
down)
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    rm -rf "$CERTS"
    ;;
*)
    echo "usage: $0 up|url|certs|down" >&2
    exit 2
    ;;
esac
