#!/usr/bin/env bash
# Restores a backup.
#
#   restore.sh --verify <backup>                     tries it in a temporary database
#   restore.sh --replace <backup> [--discard-newer]  makes it the database of the server
#
# The replaced database is renamed and not deleted. A backup that lacks artifacts,
# retractions, snapshots, installations or revocations of the database is refused without
# --discard-newer.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local mode=${1:-} backup=${2:-} discard='' live
    case $mode:$#:${3:-} in
        --verify:2: | --replace:2:) ;;
        --replace:3:--discard-newer) discard=discard ;;
        *) die "usage: restore.sh --verify <backup> | --replace <backup> [--discard-newer]" ;;
    esac
    need docker sha256sum
    load_settings
    lock
    use_current
    check_host
    start_database
    load_backup "$backup"
    if [[ $mode == --verify ]]; then
        drop_database "$SCRATCH"
        say "the backup can be restored"
        return
    fi

    live=$(schema_version "$DATABASE")
    ((BACKUP_SCHEMA <= live)) ||
        die "the backup has database version $BACKUP_SCHEMA, and this release only knows $live"
    NEXT_STEP="the API is stopped. If the database was not replaced, start it again with: compose.sh up -d --no-build"
    stop_public
    swap_database "$discard"
    NEXT_STEP="the API is stopped, and the backup is in place. Correct the error, then run update.sh"
    apply_roles
    migrate
    apply_grants
    start_all
    if ! bash "$HERE/smoke.sh"; then
        dc stop proxy
        die "the smoke test failed, so the public API is stopped"
    fi
    NEXT_STEP=
    say "restored $backup"
}

main "$@"
exit
