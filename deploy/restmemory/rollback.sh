#!/usr/bin/env bash
# Goes back to the release before a failed update or, if none failed, to the previous release.
# Check out its commit first; without that, the script names it.
#
#   rollback.sh
#   rollback.sh --restore <backup> [--discard-newer]
#
# The second form is needed when the update changed the tables. It also restores the backup
# from before the update.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local backup='' discard='' commit schema head live
    case $#:${1:-}:${3:-} in
        0::) ;;
        2:--restore:) backup=$2 ;;
        3:--restore:--discard-newer) backup=$2 discard=discard ;;
        *) die "usage: rollback.sh [--restore <backup> [--discard-newer]]" ;;
    esac
    need docker sha256sum
    load_settings
    lock
    check_host
    if [[ -f $STATE/pending ]]; then
        read_release current || die "the first installation has nothing to go back to"
    else
        read_release previous || die "there is no previous release"
    fi
    commit=$RELEASE schema=$RELEASE_SCHEMA
    require_clean_checkout
    head=$(git -C "$ROOT" rev-parse --verify 'HEAD^{commit}')
    [[ $head == "$commit" ]] || die "check out the release first: git checkout --detach $commit"
    docker image inspect "makingrest-restmemory:$commit" >/dev/null 2>&1 ||
        die "the image of $commit is gone; build it with: compose.sh build server"
    export RESTMEMORY_IMAGE_TAG=$commit

    start_database
    live=$(schema_version "$DATABASE")
    if [[ -z $backup ]]; then
        [[ $live == "$schema" ]] ||
            die "the database has version $live, and $commit needs $schema. \
Use --restore with the backup from before the update, in $BACKUPS"
    else
        load_backup "$backup"
        [[ $BACKUP_SCHEMA == "$schema" ]] ||
            die "the backup has database version $BACKUP_SCHEMA, and $commit needs $schema"
    fi

    NEXT_STEP="the API is stopped. Correct the error and run the same command again"
    stop_public
    if [[ -n $backup ]]; then
        swap_database "$discard"
        NEXT_STEP="the API is stopped, and the backup is in place. Correct the error and run rollback.sh without --restore"
    fi
    apply_roles
    apply_grants
    start_all
    if ! bash "$HERE/smoke.sh"; then
        dc stop proxy
        die "the smoke test failed, so the public API is stopped"
    fi
    write_release current "$commit" "$schema"
    rm -f -- "$STATE/pending" "$STATE/previous"
    NEXT_STEP=
    say "release $commit is running again"
}

main "$@"
exit
