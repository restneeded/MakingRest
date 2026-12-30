#!/usr/bin/env bash
# Makes a backup while the server runs, and prints its directory. Old ones are never deleted.
# It has no secrets: keep the settings file separately.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    (($# == 0)) || die "usage: backup.sh"
    need docker sha256sum
    load_settings
    lock
    use_current
    make_backup
    say "backup complete"
    printf '%s\n' "$BACKUP"
}

main "$@"
exit
