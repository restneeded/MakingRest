#!/usr/bin/env bash
# Tests authentication, storage and snapshots through the real API. It stores artifacts that
# cannot be deleted, so it only runs in a deployment whose project name ends in -test.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    [[ $# == 1 && $1 =~ ^(write|check|extra|gone)$ ]] || die "usage: api-test.sh write | check | extra | gone
  write  tests everything, and remembers what it stored
  check  tests that what write stored is still there, after a restart or restore
  extra  stores one more artifact, after a backup
  gone   like check, and the extra artifact is not there, after restoring that backup"
    need docker python3 openssl
    load_settings
    [[ $RESTMEMORY_PROJECT == *-test ]] ||
        die "this stores test data for good, and project $RESTMEMORY_PROJECT is no test deployment"
    RESTMEMORY_PUBLIC_KEY=$(dc logs --no-log-prefix --no-color server 2>/dev/null |
        sed -n 's/^snapshot public key: \([0-9a-f]\{64\}\)\r\{0,1\}$/\1/p' | tail -n 1)
    [[ -n $RESTMEMORY_PUBLIC_KEY ]] || die "the server did not log its snapshot public key"
    export RESTMEMORY_PUBLIC_KEY
    python3 -I "$HERE/api_test.py" "$1" || die "the API test failed"
}

main "$@"
exit
