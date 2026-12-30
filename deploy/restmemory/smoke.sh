#!/usr/bin/env bash
# Tests the security limits of the running deployment from this host. It stores nothing.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

# A route that needs a token, whatever the body is.
PROTECTED=/v1/artifacts

request() {
    curl -sS -o /dev/null -w '%{http_code}' --max-time 15 --noproxy '*' -H 'Expect:' \
        --resolve "$RESTMEMORY_DOMAIN:$RESTMEMORY_PUBLIC_PORT:$ADDRESS" "$@" 2>/dev/null || true
}

expect() {
    local wanted=$1 what=$2 code
    shift 2
    code=$(request "$@")
    [[ $code == "$wanted" ]] || die "$what: expected $wanted, got ${code:-nothing}"
    say "ok: $what"
}

main() {
    local base json unknown path host ports logs codes
    (($# == 0)) || die "usage: smoke.sh"
    bash "$HERE/health.sh"
    need docker curl
    load_settings
    ADDRESS=$RESTMEMORY_PUBLIC_IP
    [[ $ADDRESS != 0.0.0.0 ]] || ADDRESS=127.0.0.1
    base=https://$RESTMEMORY_DOMAIN:$RESTMEMORY_PUBLIC_PORT
    json='Content-Type: application/json'

    expect 401 "no token is refused" -X POST -H "$json" --data '{}' "$base$PROTECTED"
    unknown='{"installation_id":"00000000-0000-4000-8000-000000000000","installation_token":"not-a-token"}'
    expect 401 "an unknown token is refused" -X POST -H "$json" --data "$unknown" "$base$PROTECTED"
    head -c 90000 /dev/zero |
        expect 413 "a body over 80 KiB is refused" -X POST -H "$json" --data-binary @- "$base$PROTECTED"
    for path in / /admin /v1/admin /v1/admin/pause /v1/x/%2e%2e/admin/pause /portal /metrics; do
        expect 404 "no public route $path" --path-as-is "$base$path"
    done

    ports=$(docker port "$(dc ps --quiet server)")
    [[ $ports == "8081/tcp -> $RESTMEMORY_TAILSCALE_IP:$RESTMEMORY_ADMIN_PORT" ]] ||
        die "the server is published on other addresses than Tailscale: $ports"
    [[ -z $(docker port "$(dc ps --quiet db)") ]] || die "the database is published"
    for host in 127.0.0.1 $(hostname -I); do
        [[ $host != "$RESTMEMORY_TAILSCALE_IP" && $host != *:* ]] || continue
        if curl -s -o /dev/null --max-time 3 --noproxy '*' "http://$host:$RESTMEMORY_ADMIN_PORT/"; then
            die "the admin port answers on $host"
        fi
    done
    say "ok: the admin port is only on Tailscale"

    codes=$(request -w '%{http_code}\n' "$base/healthz?[1-80]")
    grep -qx 429 <<<"$codes" || die "80 fast requests were not limited"
    say "ok: fast requests are limited"

    logs=$(dc logs --no-log-prefix --no-color proxy server 2>&1)
    # The addresses that the server listens on are no clients.
    logs=${logs//0.0.0.0/}
    logs=${logs//"$RESTMEMORY_ADMIN_NET.2"/}
    if grep -Eq '([0-9]{1,3}\.){3}[0-9]{1,3}|not-a-token|/healthz' <<<"$logs"; then
        die "the logs of proxy or server have an address, a token or a request"
    fi
    say "ok: the logs name no client or request"
    # Lets the limit recover before the next caller on this host.
    sleep 3
    say "smoke test passed"
}

main "$@"
exit
