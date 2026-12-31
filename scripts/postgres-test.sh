#!/usr/bin/env bash
# Runs the server's tests with every store on a throwaway Postgres in docker.
set -euo pipefail

name="tidemark-postgres-test-$$"
port="${TIDEMARK_TEST_POSTGRES_PORT:-55433}"
docker run -d --rm --name "$name" -e POSTGRES_PASSWORD=test -e POSTGRES_DB=tidemark \
  -p "127.0.0.1:$port:5432" postgres:17 -c max_connections=500 > /dev/null
trap 'docker stop "$name" > /dev/null' EXIT

# While its init scripts run, Postgres listens only on its socket, so wait
# until it answers over TCP.
for _ in $(seq 60); do
  docker exec "$name" pg_isready -h 127.0.0.1 -U postgres -d tidemark > /dev/null 2>&1 && break
  sleep 1
done

TIDEMARK_TEST_POSTGRES_URL="postgres://postgres:test@127.0.0.1:$port/tidemark" \
  cargo test --locked -p tidemark-server
