#!/usr/bin/env bash
# Runs the DB-backed test jobs from .github/workflows/rust.yml
# Opt-in: enabled via `git config hooks.runDbTests true` (see build-tools/hooks/pre-push).

set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

COMPOSE_FILE=build-tools/docker-compose.yml
COMPOSE_PROJECT=sea-orm-db-tests
SERVICES=(mysql_lts mariadb_lts postgres_16)

# --- container engine / compose detection ----------------------------------

ENGINE=${CONTAINER_ENGINE:-}

if [ -n "$ENGINE" ]; then
    if ! command -v "$ENGINE" >/dev/null 2>&1; then
        echo "run-db-tests: CONTAINER_ENGINE=$ENGINE but $ENGINE is not installed" >&2
        exit 1
    fi
elif command -v podman >/dev/null 2>&1; then
    ENGINE=podman
elif command -v docker >/dev/null 2>&1; then
    ENGINE=docker
else
    echo "run-db-tests: neither podman nor docker found, skipping DB-backed tests" >&2
    exit 1
fi

# Both engines ship a `compose` subcommand these days; the standalone binaries
# are the fallback for older installs.
case "$ENGINE" in
    podman) candidates=("podman compose" "podman-compose") ;;
    docker) candidates=("docker compose" "docker-compose") ;;
    *)
        echo "run-db-tests: unsupported engine '$ENGINE' (expected podman or docker)" >&2
        exit 1
        ;;
esac

COMPOSE=()
for candidate in "${candidates[@]}"; do
    read -r -a parts <<<"$candidate"
    command -v "${parts[0]}" >/dev/null 2>&1 || continue
    if "${parts[@]}" version >/dev/null 2>&1; then
        COMPOSE=("${parts[@]}")
        break
    fi
done

if [ ${#COMPOSE[@]} -eq 0 ]; then
    echo "run-db-tests: no working compose command for $ENGINE (tried: ${candidates[*]})" >&2
    exit 1
fi

echo "==> using engine: $ENGINE, compose: ${COMPOSE[*]}"

compose() {
    "${COMPOSE[@]}" -f "$COMPOSE_FILE" -p "$COMPOSE_PROJECT" "$@"
}

cleanup() {
    local code=$?
    echo
    echo "==> compose stop ${SERVICES[*]}"
    if ! compose stop "${SERVICES[@]}" >/dev/null; then
        echo "run-db-tests: failed to stop the containers, they may still be running" >&2
    fi
    exit "$code"
}
trap cleanup EXIT

step() {
    echo
    echo "==> $*"
    "$@"
}

echo "==> compose up -d ${SERVICES[*]}"
compose up -d "${SERVICES[@]}"

container_id() {
    local service=$1 id name
    # docker compose and recent podman-compose both stamp these labels
    id=$($ENGINE ps -q \
        --filter "label=com.docker.compose.project=$COMPOSE_PROJECT" \
        --filter "label=com.docker.compose.service=$service" 2>/dev/null | head -n1)
    if [ -n "$id" ]; then
        echo "$id"
        return 0
    fi
    # fall back to the generated names: podman-compose uses underscores,
    # docker compose uses dashes
    for name in "${COMPOSE_PROJECT}_${service}_1" "${COMPOSE_PROJECT}-${service}-1"; do
        if $ENGINE inspect "$name" >/dev/null 2>&1; then
            echo "$name"
            return 0
        fi
    done
    echo "run-db-tests: could not find a container for service '$service'" >&2
    return 1
}

wait_healthy() {
    local cid=$1 timeout=90 waited=0 status
    echo "==> waiting for $cid to be healthy"
    while true; do
        status=$($ENGINE inspect "$cid" \
            --format '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' 2>/dev/null || echo "unknown")
        # a container without a healthcheck reports an empty status
        [ -z "$status" ] && status=none
        [ "$status" = "healthy" ] && return 0
        if [ "$status" = "none" ]; then
            echo "run-db-tests: $cid has no healthcheck, assuming it is ready"
            return 0
        fi
        waited=$((waited + 3))
        if [ "$waited" -ge "$timeout" ]; then
            echo "run-db-tests: $cid did not become healthy within ${timeout}s (status: $status)" >&2
            return 1
        fi
        sleep 3
    done
}

host_port() {
    # podman: "3306/tcp -> 0.0.0.0:34193", docker: "0.0.0.0:34193"
    local cid=$1 port=$2 mapped
    mapped=$($ENGINE port "$cid" "$port" | head -n1 | sed -E 's#.*:([0-9]+)$#\1#')
    if [ -z "$mapped" ]; then
        echo "run-db-tests: no host port published for $cid:$port" >&2
        return 1
    fi
    echo "$mapped"
}

mysql_id=$(container_id mysql_lts)
mariadb_id=$(container_id mariadb_lts)
postgres_id=$(container_id postgres_16)

for cid in "$mysql_id" "$mariadb_id" "$postgres_id"; do
    wait_healthy "$cid"
done

mysql_port=$(host_port "$mysql_id" 3306)
mariadb_port=$(host_port "$mariadb_id" 3306)
postgres_port=$(host_port "$postgres_id" 5432)

# Note: the migration crate gates its integration tests per backend via
# `required-features`, so `--test '*'` hard-errors there (a glob must satisfy
# every matched target). Name the relevant targets explicitly instead.

# --- sqlite (no container needed) ------------------------------------------
step env DATABASE_URL="sqlite::memory:" \
    cargo test --test '*' --features tests-features,sqlx-sqlite,runtime-tokio --no-run
step env DATABASE_URL="sqlite::memory:" \
    cargo test --test '*' --features tests-features,sqlx-sqlite,runtime-tokio
step env DATABASE_URL="sqlite::memory:" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first \
    --features entity-first,sqlx-sqlite,runtime-tokio-native-tls --no-run
step env DATABASE_URL="sqlite::memory:" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first \
    --features entity-first,sqlx-sqlite,runtime-tokio-native-tls

# --- mysql -------------------------------------------------------------
mysql_url="mysql://root:@localhost:${mysql_port}"
step env DATABASE_URL="$mysql_url" \
    cargo test --test '*' --features tests-features,sqlx-mysql,runtime-tokio-native-tls --no-run
step env DATABASE_URL="$mysql_url" \
    cargo test --test '*' --features tests-features,sqlx-mysql,runtime-tokio-native-tls
step env DATABASE_URL="$mysql_url" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first_multi_schema_mysql \
    --features entity-first,sqlx-mysql,runtime-tokio-native-tls --no-run
step env DATABASE_URL="$mysql_url" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first_multi_schema_mysql \
    --features entity-first,sqlx-mysql,runtime-tokio-native-tls

# --- mariadb (root crate only, matches CI's mariadb job) -------------------
mariadb_url="mysql://root:@localhost:${mariadb_port}"
step env DATABASE_URL="$mariadb_url" \
    cargo test --test '*' --features tests-features,sqlx-mysql,runtime-tokio-native-tls --no-run
step env DATABASE_URL="$mariadb_url" \
    cargo test --test '*' --features tests-features,sqlx-mysql,runtime-tokio-native-tls

# --- postgres ----------------------------------------------------------
postgres_url="postgres://root:root@localhost:${postgres_port}"
step env DATABASE_URL="$postgres_url" \
    cargo test --test '*' --features tests-features,sqlx-postgres,runtime-tokio-native-tls --no-run
step env DATABASE_URL="$postgres_url" \
    cargo test --test '*' --features tests-features,sqlx-postgres,runtime-tokio-native-tls
step env DATABASE_URL="$postgres_url" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first_multi_schema_postgres \
    --features entity-first,sqlx-postgres,runtime-tokio-native-tls --no-run
step env DATABASE_URL="$postgres_url" \
    cargo test --manifest-path sea-orm-migration/Cargo.toml --test main --test entity_first_multi_schema_postgres \
    --features entity-first,sqlx-postgres,runtime-tokio-native-tls

echo
echo "run-db-tests: all DB-backed tests passed"
