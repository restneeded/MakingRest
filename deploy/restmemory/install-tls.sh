#!/usr/bin/env bash
# Checks a certificate and gives it to the proxy. It is also the deploy hook of certbot.
#
#   install-tls.sh [directory with fullchain.pem and privkey.pem]
source "$(dirname -- "${BASH_SOURCE[0]}")/common.sh"

main() {
    local from file host_check certificate_key private_key
    need openssl docker
    load_settings
    lock
    from=${1:-${RENEWED_LINEAGE:-/etc/letsencrypt/live/$RESTMEMORY_DOMAIN}}
    for file in fullchain.pem privkey.pem; do
        [[ -f $from/$file ]] || die "$from/$file does not exist"
    done
    # It also exits with 0 for another host.
    host_check=$(openssl x509 -in "$from/fullchain.pem" -noout -checkhost "$RESTMEMORY_DOMAIN") || true
    [[ $host_check == *'does match certificate'* ]] || die "the certificate is not for RESTMEMORY_DOMAIN"
    openssl x509 -in "$from/fullchain.pem" -noout -checkend 86400 >/dev/null ||
        die "the certificate expires within a day"
    certificate_key=$(openssl x509 -in "$from/fullchain.pem" -noout -pubkey)
    private_key=$(openssl pkey -in "$from/privkey.pem" -pubout)
    [[ $certificate_key == "$private_key" ]] || die "the key does not belong to the certificate"

    # 101 is the user of the proxy.
    install -d -o 101 -g 101 -m 0500 -- "$STATE/tls"
    for file in fullchain.pem privkey.pem; do
        install -o 101 -g 101 -m 0400 -- "$from/$file" "$STATE/tls/$file.new"
    done
    for file in fullchain.pem privkey.pem; do
        mv -f -- "$STATE/tls/$file.new" "$STATE/tls/$file"
    done
    if [[ -n $(dc ps --quiet --status running proxy) ]]; then
        dc exec -T proxy nginx -t -q || die "the proxy rejects the certificate and keeps the old one"
        dc exec -T proxy nginx -s reload
        say "the proxy uses the new certificate"
    else
        say "the certificate is installed, and the proxy is not running"
    fi
}

main "$@"
exit
