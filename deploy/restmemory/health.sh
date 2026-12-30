#!/usr/bin/env bash
# A quick check that changes nothing, for monitoring: containers, HTTPS and the admin listener.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local service id state address code
    (($# == 0)) || die "usage: health.sh"
    need docker curl
    load_settings
    for service in db server proxy; do
        id=$(dc ps --quiet "$service")
        [[ -n $id ]] || die "$service is not running"
        state=$(docker inspect --format '{{.State.Status}} {{.State.Health.Status}}' "$id")
        [[ $state == "running healthy" ]] || die "$service is $state"
    done
    address=$RESTMEMORY_PUBLIC_IP
    [[ $address != 0.0.0.0 ]] || address=127.0.0.1
    code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 --noproxy '*' \
        --resolve "$RESTMEMORY_DOMAIN:$RESTMEMORY_PUBLIC_PORT:$address" \
        "https://$RESTMEMORY_DOMAIN:$RESTMEMORY_PUBLIC_PORT/healthz") || die "HTTPS does not work"
    [[ $code == 200 ]] || die "public /healthz answers $code instead of 200"
    code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 10 --noproxy '*' \
        "http://$RESTMEMORY_TAILSCALE_IP:$RESTMEMORY_ADMIN_PORT/healthz") ||
        die "the admin listener does not answer"
    [[ $code == 200 ]] || die "admin /healthz answers $code instead of 200"
    say "healthy"
}

main "$@"
exit
