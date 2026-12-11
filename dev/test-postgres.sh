#!/usr/bin/env sh
# A throwaway Postgres for the tests that need one. Data lives in memory and is gone on `down`.
#
#   dev/test-postgres.sh up      start it (port 35432 on localhost)
#   dev/test-postgres.sh url     print the URL for MOLA_TEST_POSTGRES_URL
#   dev/test-postgres.sh down    stop and remove it
#
#   export MOLA_TEST_POSTGRES_URL=$(dev/test-postgres.sh url)
set -eu

NAME=mola-test-postgres
PORT=${MOLA_TEST_POSTGRES_PORT:-35432}
URL="postgres://postgres:mola@127.0.0.1:$PORT/postgres"

case "${1:-}" in
up)
    if [ -z "$(docker ps -aq --filter "name=^${NAME}\$")" ]; then
        docker run -d --name "$NAME" \
            -e POSTGRES_PASSWORD=mola \
            -p "127.0.0.1:$PORT:5432" \
            --tmpfs /var/lib/postgresql/data \
            postgres:17 >/dev/null
    else
        docker start "$NAME" >/dev/null
    fi
    i=0
    until docker exec "$NAME" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1; do
        i=$((i + 1))
        [ "$i" -lt 60 ] || { echo "postgres did not become ready" >&2; exit 1; }
        sleep 0.5
    done
    echo "$URL"
    ;;
url) echo "$URL" ;;
down) docker rm -f "$NAME" >/dev/null 2>&1 || true ;;
*)
    echo "usage: $0 up|url|down" >&2
    exit 2
    ;;
esac
