# Deploying the RestMemory server

The deployment has three containers: PostgreSQL 17, `makingrest-restmemory-server` and an nginx
HTTPS proxy. There is no AI or embedding service. What the server stores and promises is in
[restmemory-contract.md](restmemory-contract.md). To let a bot install and test it, use
[restmemory-vps-bot-prompt.md](restmemory-vps-bot-prompt.md).

```text
internet  --> public address:443 --> proxy --> server:8080 --> db
Tailscale --> 100.x.y.z:8481 ----------------> server:8081
```

- The proxy only passes on `/v1/` and `/healthz`. `/v1/admin`, `/portal` and all other paths return
  404.
- The admin listener has its own network, which the proxy is not in. Its port is published on the
  Tailscale address only.
- PostgreSQL has no published port and is in a network without internet access.
- The proxy has no access log, and it removes the headers that identify a client. It keeps
  addresses in memory only, to count requests for the rate limits.

## What these files need from the server

If one of these changes, the deployment files have to change with it.

| Item | Behaviour |
| --- | --- |
| Binary | `makingrest-restmemory-server` in the crate `makingrest-restmemory` |
| `serve` | Runs both listeners and logs the snapshot public key. Does not migrate, and refuses a database that is not up to date |
| `migrate` | Migrates as the owner of the tables, then exits. Changes everything or nothing |
| `healthcheck` | Exits with 0 if the running server and its database work. The image has no shell or curl |
| `RESTMEMORY_DATABASE_URL` | PostgreSQL URL, for `serve` and `migrate` |
| `RESTMEMORY_TOKEN_HASH_KEY` | Key of the HMAC of installation tokens, 64 lowercase hexadecimal digits, for `serve` |
| `RESTMEMORY_MASTER_SIGNING_KEY` | Ed25519 seed, 64 lowercase hexadecimal digits, for `serve` |
| `RESTMEMORY_ADMIN_PASSWORD` | Optional password of the [portal](#portal), for `serve`. Without it, or if it is empty, every `/portal` path returns 404 |
| `RESTMEMORY_PUBLIC_BIND`, `RESTMEMORY_ADMIN_BIND` | Address and port of each listener |
| `RESTMEMORY_MAX_BODY_BYTES` | Largest request body, 81920, on all routes but `POST /v1/diagnostics/respond`, which takes 614400. The proxy lets 600 KiB through on every route, and the server refuses the rest |
| `GET /healthz` | 200 on both listeners, without a token |
| `POST /v1/artifacts` | 401 without a valid `installation_id` and `installation_token` in the JSON body, whatever else it has |
| Admin routes and `/portal` | On the admin listener only |
| Logs | No client addresses, tokens, requests or bodies |

`migrate` gets only the database URL. The proxy passes on responses of any size, so signed
snapshots fit.

A migration that adds a table also has to add its rights to `deploy/restmemory/grants.sql`. If it
does not, the update stops and names the table.

## Secrets

`generate-secrets.sh` creates them in `.env`, which only root can read.

| Secret | Purpose | If it is lost or replaced |
| --- | --- | --- |
| `POSTGRES_PASSWORD` | Owner of the database, for migrations | Can be replaced; `update.sh` sets it |
| `RESTMEMORY_APP_PASSWORD` | Restricted role of the running server | Can be replaced; `update.sh` sets it |
| `RESTMEMORY_TOKEN_HASH_KEY` | Hashes of installation tokens | All tokens stop working |
| `RESTMEMORY_MASTER_SIGNING_KEY` | Signs snapshots and encrypts backups | Clients reject new snapshots, and backups made with the old key cannot be restored |

`RESTMEMORY_ADMIN_PASSWORD` is optional and not generated; see [Portal](#portal).

The second password exists because the server must not own its tables: an owner could switch off the
triggers that keep the history append-only.

**Backups do not contain the secrets, and cannot be restored without them.** Keep an encrypted copy of
`.env` outside the server, and not in the same place as the backups: together they can be read. If
you replace the signing key, keep the old `.env` for as long as you keep its backups.
Anyone who can use Docker on the host can read the secrets from the containers.

## Requirements

- A Linux host with Docker Engine 28 or newer, the Compose plugin, Git, curl, OpenSSL and certbot.
  `api-test.sh` also needs Python 3.
- Tailscale, connected. Its ACLs decide who can use the admin API, because the admin listener has
  no token of its own. Allow the admin port only for the administrators. The password of the portal
  protects only the portal, not the admin API on the same port.
- A DNS record for the host name. Port 443 must be open, and port 80 for certbot.
- The files committed, including `.env.example`. `.gitignore` ignores that one, so it needs
  `git add -f .env.example`.

Docker publishes ports past ufw, so ufw rules do not protect them. Here only the addresses in
`docker-compose.yml` count.

Docker cannot publish the admin port before Tailscale has its address. Make it wait after a reboot:

```ini
# /etc/systemd/system/docker.service.d/tailscale.conf
[Unit]
After=tailscaled.service
Wants=tailscaled.service

[Service]
ExecStartPre=/bin/sh -c 'for i in $(seq 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 0'
```

Then run `systemctl daemon-reload`. The file works from the next start of Docker.

## First installation

Run everything as root, in a checkout of the commit to install.

```bash
cd deploy/restmemory
bash generate-secrets.sh RESTMEMORY_DOMAIN=api.example.org
certbot certonly --standalone -d api.example.org \
    --deploy-hook "bash $PWD/install-tls.sh"
bash install-tls.sh
bash update.sh
```

Certbot runs the hook again after every renewal.

## Operation

| Command | What it does |
| --- | --- |
| `health.sh` | Quick check of containers, HTTPS and the admin listener, for monitoring |
| `smoke.sh` | Also checks tokens, limits, private routes, published ports and logs. Stores nothing |
| `api-test.sh` | Tests the whole API in a test deployment. Stores artifacts for good, so it refuses production |
| `backup.sh` | Makes a backup while the server runs, and prints its directory |
| `restore.sh --verify <backup>` | Restores into a temporary database and checks it |
| `restore.sh --replace <backup>` | Makes the backup the live database |
| `update.sh` | Installs the commit that is checked out |
| `rollback.sh` | Goes back to the previous release |
| `compose.sh <arguments>` | Runs `docker compose` with the checked settings. `config` prints secrets |

The scripts stop at the first error and say what to do next. They never delete backups or replaced
databases, so watch the disk space.

### Portal

Web pages that show which installations have a run right now, and ask one of them for its
diagnostics. They can do nothing else. They are off until `.env` has a password, which is at least 16
characters long:

```bash
printf 'RESTMEMORY_ADMIN_PASSWORD=%s\n' "$(openssl rand -hex 32)" >>/opt/makingrest/.env
bash /opt/makingrest/deploy/restmemory/compose.sh up -d server
```

Then open `http://<Tailscale address>:8481/portal` on a device in the tailnet. The address is `http`
because Tailscale encrypts the connection; do not publish the port in any other way.

- "Request diagnostics" asks the installation for a bundle, which it can send for 15 minutes. The page
  of the request waits for it, and unpacks it in the browser. A bundle comes from the installation, so
  do not trust what it says.
- A session ends after 8 hours, when you log out, or when the server restarts. The list of requests of
  a session ends with it; the bundles stay for 7 days.
- After 10 wrong passwords within a minute nobody can log in until that minute is over. Sessions that
  are open go on.
- To replace the password, change it in `.env` and run the last command again. To turn the pages off,
  delete the line and do the same.

### Backups

They are in `/var/lib/restmemory/backups`, one directory each. Copy them to another machine. This makes
a backup every night, and then tries to restore the newest one:

```cron
# /etc/cron.d/restmemory
17 3 * * * root bash /opt/makingrest/deploy/restmemory/backup.sh >/dev/null
47 3 * * * root bash /opt/makingrest/deploy/restmemory/restore.sh --verify "$(ls -d /var/lib/restmemory/backups/2* | tail -n 1)" >/dev/null
```

`restore.sh` takes the key from `.env`, so the nightly check needs nothing else.

New backups are encrypted, so they are safe to copy off the host as they are. Never copy a decrypted
dump. A backup has two files:

- `database.dump`: the dump of `pg_dump`, encrypted by `openssl enc` with AES-256-CBC. The key comes
  from `RESTMEMORY_MASTER_SIGNING_KEY` through PBKDF2 with SHA-256, 600000 iterations and a random salt.
- `info`, not encrypted: `format=2`, the database version, the numbers of stored entries, and the
  SHA-256 of the encrypted file. The checksum finds damage. It does not prove who made the backup, so
  only restore backups from a place you trust.

While a script makes or restores a backup, the decrypted dump is in `/var/lib/restmemory/plaintext.dump`,
which only root can read. This needs free space for one more dump. The scripts delete the file on
success and on errors. If the host loses power or a script is killed, the next script that takes the
lock deletes it.

If PostgreSQL refuses a dump, the script says only that it cannot be restored. The errors of
`pg_restore` can quote stored rows, so they are neither shown nor written to the database log.

Backups with `format=1` are from before the encryption. `restore.sh` and `rollback.sh` still read them.
They are not encrypted, so do not copy them off the host without encrypting them.

They have no diagnostics, because those have to be deleted after 7 days, and no active runs. A restore
therefore empties both, also in the database that it replaces.

### Restore

`--replace` refuses a backup that lacks data of the live database. Without that data, retracted
values and revoked installations could return, and clients reject snapshot numbers they have seen.
`--discard-newer` accepts the loss. The replaced database stays as `restmemory_before_<time>`.

On a new host, copy back `.env` and the backup, correct the Tailscale address, and do the first
installation without `generate-secrets.sh`. Then run `restore.sh --replace`. `.env` has to be the one
the backup was made with, or the backup cannot be decrypted.

### Update

```bash
git fetch && git checkout --detach <commit>
bash deploy/restmemory/update.sh
```

It builds the image, stops the API, makes a backup, migrates, starts and runs the smoke test. If the
smoke test fails, the public API stays stopped.

### Rollback

Check out the previous commit, then run `rollback.sh`. If you run it from another commit, it prints
the right one. After an update that changed the tables, it refuses and asks for the backup:

```bash
bash deploy/restmemory/rollback.sh --restore /var/lib/restmemory/backups/<time>
```

The scripts of a release from before the encryption only read `format=1`, and `update.sh` makes a
`format=2` backup. So before the first update to a release with encryption, while the old commit is
still checked out, run `compose.sh stop proxy server` and `backup.sh`. Use that backup if you have to
go back.

## A second deployment for tests

Tests that write do not belong in production, where the history cannot be deleted. Give a test
deployment its own settings file:

```bash
export RESTMEMORY_ENV_FILE=/etc/restmemory/test.env
bash generate-secrets.sh RESTMEMORY_DOMAIN=api.example.org RESTMEMORY_PROJECT=restmemory-test \
    RESTMEMORY_STATE_DIR=/var/lib/restmemory-test RESTMEMORY_ADMIN_NET=172.31.251 \
    RESTMEMORY_PUBLIC_IP=127.0.0.1 RESTMEMORY_PUBLIC_PORT=8444 RESTMEMORY_ADMIN_PORT=8482
bash install-tls.sh /etc/letsencrypt/live/api.example.org
bash update.sh
bash api-test.sh write
```

After a restart or a restore, `api-test.sh check` tests that everything it stored is still there.

All scripts use it while `RESTMEMORY_ENV_FILE` is set. `compose.sh down --volumes` then deletes the
test database, and does the same to production if the variable is not set.
