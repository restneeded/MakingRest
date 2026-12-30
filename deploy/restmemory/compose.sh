#!/usr/bin/env bash
# Runs `docker compose` with the checked settings and the current release, such as
# `compose.sh ps` or `compose.sh logs server`. Note that `config` prints the secrets.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    need docker
    load_settings
    if read_release current; then
        export RESTMEMORY_IMAGE_TAG=$RELEASE
    fi
    dc "$@"
}

main "$@"
exit
