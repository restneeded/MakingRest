# shellcheck shell=bash
# Shared by the scripts next to it, which source it. Any failure ends the script.
set -Eeuo pipefail
umask 077
export LC_ALL=C
unset COMPOSE_PROJECT_NAME COMPOSE_PROFILES COMPOSE_FILE COMPOSE_ENV_FILES
# Only the settings file can turn on the portal.
unset RESTMEMORY_ADMIN_PASSWORD

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
ROOT=$(cd -- "$HERE/../.." && pwd -P)
ENV_FILE=${RESTMEMORY_ENV_FILE:-$ROOT/.env}
OWNER=restmemory_owner
DATABASE=restmemory

SECRETS=(POSTGRES_PASSWORD RESTMEMORY_APP_PASSWORD RESTMEMORY_TOKEN_HASH_KEY
    RESTMEMORY_MASTER_SIGNING_KEY)
SETTINGS=("${SECRETS[@]}" RESTMEMORY_DOMAIN RESTMEMORY_PUBLIC_IP RESTMEMORY_PUBLIC_PORT
    RESTMEMORY_TAILSCALE_IP RESTMEMORY_ADMIN_PORT RESTMEMORY_STATE_DIR RESTMEMORY_PROJECT
    RESTMEMORY_ADMIN_NET)

# Printed after a failure, when something has to be done next.
NEXT_STEP=
# A database that is only being tried out, and is dropped at the end.
SCRATCH=
# A dump that is not encrypted. It only exists while a script needs it, and never in a backup.
PLAINTEXT=

say() { printf 'restmemory: %s\n' "$*"; }
die() {
    printf 'restmemory: error: %s\n' "$*" >&2
    exit 1
}
finish() {
    local status=$?
    trap - EXIT ERR
    # First, because the database may not answer.
    remove_plaintext || say "$PLAINTEXT is not encrypted and could not be deleted" >&2
    if [[ -n $SCRATCH ]]; then
        drop_database "$SCRATCH" || say "database $SCRATCH could not be dropped" >&2
    fi
    if ((status != 0)) && [[ -n $NEXT_STEP ]]; then
        printf 'restmemory: next step: %s\n' "$NEXT_STEP" >&2
    fi
    exit "$status"
}
trap finish EXIT
trap 'printf "restmemory: error: %s line %s failed\n" "${BASH_SOURCE[0]##*/}" "$LINENO" >&2' ERR

need() {
    local tool
    for tool; do
        command -v "$tool" >/dev/null || die "$tool is not installed"
    done
}

is_setting() {
    local name
    for name in "${SETTINGS[@]}"; do
        [[ $name != "$1" ]] || return 0
    done
    return 1
}

is_ipv4() {
    local part parts
    [[ $1 =~ ^(0|[1-9][0-9]{0,2})(\.(0|[1-9][0-9]{0,2})){3}$ ]] || return 1
    IFS=. read -r -a parts <<<"$1"
    for part in "${parts[@]}"; do
        ((part <= 255)) || return 1
    done
}

is_port() { [[ $1 =~ ^[1-9][0-9]{0,4}$ ]] && (($1 <= 65535)); }

# Reads the settings as data. The file is never run, and no message repeats a value.
load_settings() {
    local line name value number=0 mode owner
    local -A seen=()
    [[ $(id -u) == 0 ]] || die "run this as root"
    [[ -f $ENV_FILE && ! -L $ENV_FILE ]] ||
        die "$ENV_FILE is missing or not a regular file; run generate-secrets.sh"
    read -r mode owner < <(stat -c '%a %u' -- "$ENV_FILE")
    [[ $mode == 600 || $mode == 400 ]] || die "$ENV_FILE has mode $mode, it has to be 600"
    [[ $owner == 0 ]] || die "$ENV_FILE does not belong to root"
    while IFS= read -r line || [[ -n $line ]]; do
        number=$((number + 1))
        [[ -n $line && $line != '#'* ]] || continue
        [[ $line =~ ^([A-Z][A-Z0-9_]*)=([A-Za-z0-9_./:-]+)$ ]] ||
            die "$ENV_FILE line $number is not NAME=value, is empty, or has a character that is not allowed"
        name=${BASH_REMATCH[1]} value=${BASH_REMATCH[2]}
        # The password of the portal is the only setting that may be missing.
        is_setting "$name" || [[ $name == RESTMEMORY_ADMIN_PASSWORD ]] ||
            die "$ENV_FILE line $number: $name is not a known setting"
        [[ -z ${seen[$name]:-} ]] || die "$ENV_FILE line $number: $name is there twice"
        seen[$name]=1
        export "$name=$value"
    done <"$ENV_FILE"
    for name in "${SETTINGS[@]}"; do
        [[ -n ${seen[$name]:-} ]] || die "$ENV_FILE has no $name"
    done
    check_settings
    STATE=$RESTMEMORY_STATE_DIR
    BACKUPS=$STATE/backups
}

check_settings() {
    local name
    local -A used=()
    for name in "${SECRETS[@]}"; do
        [[ ${!name} =~ ^[0-9a-f]{64}$ ]] || die "$name is not 64 lowercase hexadecimal digits"
        [[ -z ${used[${!name}]:-} ]] || die "$name is the same as ${used[${!name}]}"
        used[${!name}]=$name
    done
    if [[ -n ${RESTMEMORY_ADMIN_PASSWORD:-} ]]; then
        ((${#RESTMEMORY_ADMIN_PASSWORD} >= 16)) ||
            die "RESTMEMORY_ADMIN_PASSWORD has fewer than 16 characters"
        name=${used[$RESTMEMORY_ADMIN_PASSWORD]:-}
        [[ -z $name ]] || die "RESTMEMORY_ADMIN_PASSWORD is the same as $name"
    fi
    [[ $RESTMEMORY_DOMAIN =~ ^([a-z0-9]([a-z0-9-]*[a-z0-9])?\.)+[a-z][a-z0-9-]*$ ]] ||
        die "RESTMEMORY_DOMAIN is not a lowercase host name"
    [[ $RESTMEMORY_DOMAIN != *example.com ]] || die "RESTMEMORY_DOMAIN is still the example"
    is_ipv4 "$RESTMEMORY_PUBLIC_IP" || die "RESTMEMORY_PUBLIC_IP is not an IPv4 address"
    is_port "$RESTMEMORY_PUBLIC_PORT" || die "RESTMEMORY_PUBLIC_PORT is not a port"
    is_port "$RESTMEMORY_ADMIN_PORT" || die "RESTMEMORY_ADMIN_PORT is not a port"
    [[ $RESTMEMORY_ADMIN_PORT != "$RESTMEMORY_PUBLIC_PORT" ]] ||
        die "the admin port is the same as the public port"
    is_ipv4 "$RESTMEMORY_TAILSCALE_IP" || die "RESTMEMORY_TAILSCALE_IP is not an IPv4 address"
    [[ $RESTMEMORY_TAILSCALE_IP =~ ^100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\. ]] ||
        die "RESTMEMORY_TAILSCALE_IP is not in 100.64.0.0/10, so it is no Tailscale address"
    is_ipv4 "$RESTMEMORY_ADMIN_NET.0" || die "RESTMEMORY_ADMIN_NET is not three numbers"
    [[ $RESTMEMORY_ADMIN_NET =~ ^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.) ]] ||
        die "RESTMEMORY_ADMIN_NET is not a private network"
    [[ $RESTMEMORY_PROJECT =~ ^[a-z0-9][a-z0-9_-]*$ ]] || die "RESTMEMORY_PROJECT is not valid"
    [[ $RESTMEMORY_STATE_DIR == /?* && $RESTMEMORY_STATE_DIR != *//* &&
        $RESTMEMORY_STATE_DIR != */ && /$RESTMEMORY_STATE_DIR/ != */./* &&
        /$RESTMEMORY_STATE_DIR/ != */../* ]] || die "RESTMEMORY_STATE_DIR is not a plain absolute path"
    [[ $RESTMEMORY_STATE_DIR/ != "$ROOT"/* ]] || die "RESTMEMORY_STATE_DIR is inside the repository"
}

prepare_state() {
    local mode owner
    mkdir -p -- "$STATE" "$BACKUPS"
    read -r mode owner < <(stat -c '%a %u' -- "$STATE")
    [[ $mode == 700 && $owner == 0 ]] || die "$STATE has to belong to root with mode 700"
}

# One change at a time.
lock() {
    need flock openssl
    prepare_state
    exec 9>"$STATE/lock"
    flock -w 300 9 || die "another RestMemory script has been running for 5 minutes"
    # Left behind if the host or a script was killed.
    rm -f -- "$STATE/plaintext.dump"
}

check_host() {
    local addresses version
    need docker tailscale curl
    docker info >/dev/null 2>&1 || die "the Docker daemon cannot be reached"
    # Older ones let neighbours in the same network connect to the admin port in the container.
    version=$(docker version --format '{{.Server.Version}}')
    [[ $version =~ ^(2[89]|[3-9][0-9])\. ]] ||
        die "Docker Engine 28 or newer is needed, and this is $version"
    docker compose version >/dev/null 2>&1 || die "the Docker Compose plugin is not installed"
    addresses=$(tailscale ip -4 2>/dev/null) || die "Tailscale is not connected"
    grep -Fxq -- "$RESTMEMORY_TAILSCALE_IP" <<<"$addresses" ||
        die "RESTMEMORY_TAILSCALE_IP is not the address of this host in Tailscale"
    dc config --quiet || die "docker-compose.yml is not valid with these settings"
}

# The settings come from load_settings, so Compose reads no file itself.
dc() {
    RESTMEMORY_IMAGE_TAG=${RESTMEMORY_IMAGE_TAG:-none} docker compose \
        --project-directory "$ROOT" --file "$ROOT/docker-compose.yml" --env-file /dev/null "$@"
}

# `current`, `previous` and `pending` each have a commit and its database version.
read_release() {
    local file=$STATE/$1
    [[ -f $file ]] || return 1
    read -r RELEASE RELEASE_SCHEMA <"$file" || die "$file is empty"
    [[ $RELEASE =~ ^[0-9a-f]{40}$ && $RELEASE_SCHEMA =~ ^[0-9]+$ ]] || die "$file is not valid"
}

write_release() {
    printf '%s %s\n' "$2" "$3" >"$STATE/$1.new"
    mv -f -- "$STATE/$1.new" "$STATE/$1"
}

use_current() {
    read_release current || die "nothing is deployed yet; run update.sh"
    export RESTMEMORY_IMAGE_TAG=$RELEASE
}

require_clean_checkout() {
    need git
    local changes
    changes=$(git -C "$ROOT" status --porcelain) || die "$ROOT is not a usable Git checkout"
    [[ -z $changes ]] || die "the checkout has local changes, so no commit describes it"
}

# SQL comes from stdin, so passwords are in no list of processes.
sql() {
    dc exec -T db psql -X -q -A -t -F ' ' -v ON_ERROR_STOP=1 -U "$OWNER" -d "$1"
}

drop_database() {
    [[ $1 == restmemory_restore_* ]] || die "refusing to drop database $1"
    sql postgres <<<"DROP DATABASE IF EXISTS $1" && SCRATCH=
}

# 0 for a database without tables.
schema_version() {
    local found
    found=$(sql "$1" <<<"SELECT to_regclass('public.restmemory_migrations') IS NOT NULL")
    case $found in
        t) sql "$1" <<<"SELECT coalesce(max(version), 0) FROM restmemory_migrations" ;;
        f) echo 0 ;;
        *) die "the version of database $1 cannot be read" ;;
    esac
}

# Numbers of artifacts, retractions, snapshots, installations and revoked installations. They
# can only grow, so a database with a lower one lacks something.
ledger_size() {
    local installations="0, 0" found
    found=$(sql "$1" <<<"SELECT to_regclass('public.restmemory_installations') IS NOT NULL")
    [[ $found != t ]] || installations="(SELECT count(*) FROM restmemory_installations),
        (SELECT count(*) FROM restmemory_installations WHERE revoked)"
    sql "$1" <<<"SELECT count(*), count(*) FILTER (WHERE readiness = 'retracted'),
        (SELECT coalesce(max(sequence), 0) FROM restmemory_snapshots), $installations
        FROM restmemory_artifacts"
}

# Whether the first numbers of ledger_size have one that is higher than in the second.
has_more() {
    local -a a b
    local i
    read -r -a a <<<"$1"
    read -r -a b <<<"$2"
    ((${#a[@]} == 5 && ${#b[@]} == 5)) || die "the size of a database cannot be read"
    for i in "${!a[@]}"; do
        ((a[i] <= b[i])) || return 0
    done
    return 1
}

# Makes the roles and their passwords what the settings say.
apply_roles() {
    sql postgres <<SQL
SELECT 'CREATE ROLE restmemory_app'
    WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'restmemory_app') \gexec
ALTER ROLE restmemory_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS
    CONNECTION LIMIT 50 PASSWORD '$RESTMEMORY_APP_PASSWORD';
ALTER ROLE $OWNER PASSWORD '$POSTGRES_PASSWORD';
SQL
}

apply_grants() { sql "$DATABASE" <"$HERE/grants.sql"; }

migrate() { dc run --rm --no-deps -T migrate; }

start_database() { dc up -d --no-build --wait --wait-timeout 120 db; }
start_all() { dc up -d --no-build --wait --wait-timeout 180 db server proxy; }
stop_public() { dc stop proxy server; }

# Starts a file for a dump that is not encrypted. The lock is held, and only root can read STATE.
new_plaintext() {
    PLAINTEXT=$STATE/plaintext.dump
    rm -f -- "$PLAINTEXT"
}

remove_plaintext() {
    [[ -n $PLAINTEXT ]] || return 0
    rm -f -- "$PLAINTEXT" && PLAINTEXT=
}

# Encrypts stdin to stdout, or decrypts it with -d. Restoring needs the same options, so another
# choice needs a new backup format. The key is in no list of processes.
cipher() {
    openssl enc "$@" -aes-256-cbc -salt -pbkdf2 -iter 600000 -md sha256 \
        -pass env:RESTMEMORY_MASTER_SIGNING_KEY
}

# Sets BACKUP to a new directory with a complete, encrypted dump.
make_backup() {
    local version size partial hash created
    version=$(schema_version "$DATABASE")
    ((version > 0)) || die "database $DATABASE has no tables to back up"
    # From before the dump, which therefore has at least as many.
    size=$(ledger_size "$DATABASE")
    created=$(date -u +%Y%m%dT%H%M%SZ)
    BACKUP=$BACKUPS/$created
    partial=$BACKUPS/.partial-$created
    [[ ! -e $BACKUP ]] || die "$BACKUP exists already"
    new_plaintext
    # Diagnostics have to be deleted after some days, and backups are kept.
    dc exec -T db pg_dump -U "$OWNER" -d "$DATABASE" --format=custom --no-owner --no-privileges \
        --exclude-table-data=public.restmemory_diagnostics --exclude-table-data=public.restmemory_presence >"$PLAINTEXT" ||
        die "pg_dump failed"
    dc exec -T db pg_restore --list <"$PLAINTEXT" >/dev/null || die "the dump cannot be read"
    hash=$(sha256sum <"$PLAINTEXT")
    mkdir -- "$partial"
    cipher <"$PLAINTEXT" >"$partial/database.dump" ||
        die "the dump cannot be encrypted; $partial is incomplete"
    remove_plaintext
    [[ $(cipher -d <"$partial/database.dump" | sha256sum) == "$hash" ]] ||
        die "the encrypted dump cannot be decrypted; $partial is not usable"
    # Of the encrypted file, so a copy can be checked without the key.
    hash=$(sha256sum <"$partial/database.dump")
    printf '%s\n' "format=2" "schema=$version" "size=$size" "sha256=${hash%% *}" >"$partial/info"
    sync -- "$partial/database.dump" "$partial/info"
    mv -- "$partial" "$BACKUP"
}

# Loads a backup into a new database, SCRATCH, and checks it. Sets BACKUP_SCHEMA.
# Backups with format 1 are from before the encryption.
load_backup() {
    local directory=$1 dump=$1/database.dump info format hash size triggers name expected
    [[ -f $directory/info && -f $dump ]] || die "$directory is not a backup"
    info=$(tr '\n' ' ' <"$directory/info")
    [[ $info =~ ^format=([12])\ schema=([0-9]+)\ size=([0-9]+(\ [0-9]+){4})\ sha256=([0-9a-f]{64})\ $ ]] ||
        die "$directory/info is not valid"
    format=${BASH_REMATCH[1]} BACKUP_SCHEMA=${BASH_REMATCH[2]}
    size=${BASH_REMATCH[3]} expected=${BASH_REMATCH[5]}
    hash=$(sha256sum <"$dump")
    [[ ${hash%% *} == "$expected" ]] || die "the dump does not match its SHA-256"
    if [[ $format == 2 ]]; then
        new_plaintext
        cipher -d <"$dump" >"$PLAINTEXT" ||
            die "the dump cannot be decrypted; it needs the RESTMEMORY_MASTER_SIGNING_KEY it was made with"
        dump=$PLAINTEXT
        # A wrong key is not always noticed by the decryption.
        dc exec -T db pg_restore --list <"$dump" >/dev/null ||
            die "the decrypted dump cannot be read; RESTMEMORY_MASTER_SIGNING_KEY may be a different one"
    fi

    name=restmemory_restore_$(date -u +%Y%m%d%H%M%S)
    sql postgres <<<"CREATE DATABASE $name TEMPLATE template0"
    SCRATCH=$name
    # Checks every hash, revision and column again, because they are constraints.
    # Its errors can quote rows of the backup, so they are neither shown nor logged by the database.
    dc exec -T -e PGOPTIONS="-c log_min_messages=panic" db pg_restore -U "$OWNER" -d "$name" \
        --exit-on-error --single-transaction --no-owner --no-privileges <"$dump" 2>/dev/null ||
        die "the dump cannot be restored; the reason is hidden, because it can quote the backup"
    remove_plaintext
    [[ $(schema_version "$name") == "$BACKUP_SCHEMA" ]] || die "the dump has another database version"
    expected=$size
    size=$(ledger_size "$name")
    ! has_more "$expected" "$size" || die "the dump lacks data that existed when it was made"
    triggers=$(sql "$name" <<<"SELECT count(*) >= 3 AND bool_and(tgenabled = 'A')
        FROM pg_trigger WHERE NOT tgisinternal")
    [[ $triggers == t ]] || die "the restored tables are not protected against changes"
}

# Puts a loaded backup in the place of the database, which is kept under another name.
# The argument is `discard` if newer data may be left out.
swap_database() {
    local live restored old
    live=$(ledger_size "$DATABASE")
    restored=$(ledger_size "$SCRATCH")
    if [[ ${1:-} != discard ]] && has_more "$live" "$restored"; then
        die "the database has data that the backup lacks. Artifacts, retractions, snapshots, \
installations, revoked ones: now $live, backup $restored. Retracted values and revoked \
installations could return, and clients reject repeated snapshot numbers. \
To accept that, add --discard-newer"
    fi
    old=restmemory_before_${SCRATCH#restmemory_restore_}
    sql postgres <<SQL
BEGIN;
ALTER DATABASE $DATABASE RENAME TO $old;
ALTER DATABASE $SCRATCH RENAME TO $DATABASE;
COMMIT;
SQL
    SCRATCH=
    sql postgres <<<"REVOKE ALL ON DATABASE $old FROM PUBLIC, restmemory_app"
    # No server will delete the old diagnostics in it.
    sql "$old" <<'SQL'
SELECT 'TRUNCATE public.restmemory_diagnostics'
    WHERE to_regclass('public.restmemory_diagnostics') IS NOT NULL \gexec
SELECT 'TRUNCATE public.restmemory_presence'
    WHERE to_regclass('public.restmemory_presence') IS NOT NULL \gexec
SQL
    say "the replaced database is kept as $old"
}
