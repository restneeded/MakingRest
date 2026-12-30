#!/usr/bin/env bash
# Creates the settings file with new secrets, which are not printed. It never replaces a file.
#
#   generate-secrets.sh RESTMEMORY_DOMAIN=api.example.org [NAME=value ...]
#
# The Tailscale address is looked up unless it is given.
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local argument name line secret
    local -A given=()
    need openssl tailscale
    [[ $(id -u) == 0 ]] || die "run this as root"
    [[ ! -e $ENV_FILE && ! -L $ENV_FILE ]] ||
        die "$ENV_FILE exists. New secrets would make tokens and snapshots invalid"
    for argument; do
        [[ $argument == *=* ]] || die "$argument is not NAME=value"
        name=${argument%%=*}
        is_setting "$name" || die "$name is not a known setting"
        for secret in "${SECRETS[@]}"; do
            [[ $name != "$secret" ]] || die "$name is generated, and may not be an argument"
        done
        given[$name]=${argument#*=}
    done
    [[ -n ${given[RESTMEMORY_DOMAIN]:-} ]] || die "RESTMEMORY_DOMAIN=<host name> is missing"
    if [[ -z ${given[RESTMEMORY_TAILSCALE_IP]:-} ]]; then
        given[RESTMEMORY_TAILSCALE_IP]=$(tailscale ip -4) || die "Tailscale is not connected"
    fi
    for name in "${SECRETS[@]}"; do
        given[$name]=$(openssl rand -hex 32)
    done

    mkdir -p -- "$(dirname -- "$ENV_FILE")"
    # Fails if the file has appeared by now.
    set -o noclobber
    while IFS= read -r line; do
        name=${line%%=*}
        if [[ $line == [A-Z]*=* && -n ${given[$name]:-} ]]; then
            line=$name=${given[$name]}
        fi
        printf '%s\n' "$line"
    done <"$ROOT/.env.example" >"$ENV_FILE"
    set +o noclobber
    NEXT_STEP="correct $ENV_FILE; its secrets are not in use yet"
    load_settings
    say "created $ENV_FILE. Keep a copy of it outside this server"
}

main "$@"
exit
