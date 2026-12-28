#!/usr/bin/env bash
# Tries an image like a user would: same options as compose.yml, two machines, a restart.
set -euo pipefail
image="$1"
name=roselet-sync-smoke
url=http://127.0.0.1:18470
work=$(mktemp -d)
cleanup() {
    docker logs "$name" 2>&1 | tail -20 || true
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker volume rm "$name" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

wait_ready() {
    for _ in $(seq 30); do
        if docker exec "$name" /roselet-sync health >/dev/null 2>&1; then return; fi
        sleep 1
    done
    echo "the server does not start" >&2
    exit 1
}
expect() {
    if [ "$2" != "$3" ]; then
        echo "$1: expected $2, got $3" >&2
        exit 1
    fi
    echo "ok: $1"
}
status() { curl -s -o "$work/body" -w '%{http_code}' "$@"; }

docker run -d --name "$name" -p 127.0.0.1:18470:8470 -v "$name:/data" \
    --read-only --cap-drop ALL --security-opt no-new-privileges "$image" >/dev/null
wait_ready
pc=$(docker exec "$name" /roselet-sync add pc 2>/dev/null)
laptop=$(docker exec "$name" /roselet-sync add laptop 2>/dev/null)
printf 'age-encryption.org/v1\nsmoke' >"$work/file"

expect "no token" 401 "$(status "$url/v1/data")"
expect "first upload" 204 "$(status -H "Authorization: Bearer $pc" -H 'roselet-base: 0' -T "$work/file" "$url/v1/data")"
expect "late upload" 409 "$(status -H "Authorization: Bearer $laptop" -H 'roselet-base: 0' -T "$work/file" "$url/v1/data")"
docker exec "$name" /roselet-sync revoke laptop >/dev/null
expect "revoked machine" 401 "$(status -H "Authorization: Bearer $laptop" "$url/v1/data")"

docker exec "$name" /roselet-sync create alice >/dev/null
alice=$(docker exec "$name" /roselet-sync add alice/pc 2>/dev/null)
expect "another space is empty" 204 "$(status -H "Authorization: Bearer $alice" "$url/v1/data")"

docker restart "$name" >/dev/null
wait_ready
expect "download after a restart" 200 "$(status -H "Authorization: Bearer $pc" "$url/v1/data")"
cmp "$work/file" "$work/body"
expect "user of the program" 65532:65532 "$(docker inspect -f '{{.Config.User}}' "$name")"
