#!/usr/bin/env bash
# Installs the commit that is checked out, for the first time or as an update. The API is down
# from the backup until the smoke test.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local commit version file
    (($# == 0)) || die "usage: update.sh, after checking out the commit to install"
    need docker sha256sum
    load_settings
    lock
    check_host
    require_clean_checkout
    commit=$(git -C "$ROOT" rev-parse --verify 'HEAD^{commit}')
    for file in fullchain.pem privkey.pem; do
        [[ -f $STATE/tls/$file ]] || die "there is no certificate; run install-tls.sh"
    done
    export RESTMEMORY_IMAGE_TAG=$commit

    say "building $commit"
    dc build server || die "the build failed, and nothing was changed"
    start_database
    version=$(schema_version "$DATABASE")
    if read_release current; then
        NEXT_STEP="the API is stopped. Go back with: git checkout --detach $RELEASE, then rollback.sh"
    else
        NEXT_STEP="correct the error and run update.sh again"
    fi
    write_release pending "$commit" "$version"
    stop_public
    if ((version > 0)); then
        make_backup
        say "backup from before the update: $BACKUP"
    fi

    say "migrating the database"
    apply_roles
    migrate || die "the migration failed; it is all or nothing, so the tables are unchanged"
    apply_grants
    version=$(schema_version "$DATABASE")
    ((version > 0)) || die "the migration left no tables"
    write_release pending "$commit" "$version"

    start_all
    if ! bash "$HERE/smoke.sh"; then
        dc stop proxy
        die "the smoke test failed, so the public API is stopped"
    fi
    if read_release current && [[ $RELEASE != "$commit" ]]; then
        write_release previous "$RELEASE" "$RELEASE_SCHEMA"
    fi
    write_release current "$commit" "$version"
    rm -f -- "$STATE/pending"
    NEXT_STEP=
    say "release $commit is running with database version $version"
}

main "$@"
exit
