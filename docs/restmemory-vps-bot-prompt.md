# Prompt for the VPS bot

Commit the server and these files first. `.gitignore` ignores `.env.example`, so a change to it needs
`git add -f .env.example`. Then replace `<REPOSITORY>`, `<COMMIT>` and `<DOMAIN>`, and
paste everything below the line.

---

Deploy the RestMemory server on this VPS and test it. You need root.

- Repository: `<REPOSITORY>`, commit `<COMMIT>`, checked out in `/opt/makingrest`
- Public host name: `<DOMAIN>`

Read `docs/restmemory-deployment.md` and `docs/restmemory-contract.md` in the checkout first. The
scripts are in `deploy/restmemory`; run them with `bash`.

## Rules

- Never print, log or report a secret, token, key, `.env` content, backup content or the Tailscale
  address. Do not run `compose.sh config`, `docker inspect` on whole containers, or `set -x`.
- If a check fails, stop and report it. Do not edit the repository, weaken a check, open a port,
  loosen a permission or use `--discard-newer` in production to get past it.
- Do not change or delete anything on this host that is not part of RestMemory. If port 80, 443,
  8444, 8481 or 8482 is in use, stop and report which one.
- Production history cannot be deleted. Run every test that writes in the test deployment.
- If the server lacks a command, variable or route that `docs/restmemory-deployment.md` expects,
  report BLOCKED with its name. Do not work around it.

## 1. Prepare

1. Check the requirements in the deployment document: Docker Engine 28 or newer, Compose, Git, curl,
   OpenSSL, certbot, Python 3, and a connected Tailscale. Check that `<DOMAIN>` points to this host.
2. Install the systemd file from the document that makes Docker wait for Tailscale. Do not restart
   Docker if other containers are running.
3. Check out the commit, and check that `git status --porcelain` is empty.
4. Create the production settings: `generate-secrets.sh RESTMEMORY_DOMAIN=<DOMAIN>`. If `.env`
   exists already, stop and report it.
5. Get the certificate with certbot and the deploy hook, as in the document. Run `install-tls.sh`,
   then `certbot renew --dry-run`.

## 2. Test deployment

In one shell, set `RESTMEMORY_ENV_FILE=/etc/restmemory/test.env` and create the second deployment
from the document, up to `install-tls.sh`. Keep the variable set for all of this section. Its public
API is on 127.0.0.1:8444 and its admin port is 8482.

`api-test.sh` makes the API requests and checks the answers. It prints only the names of checks and
status codes. Do not write your own requests with tokens.

1. **Secrets:** `generate-secrets.sh` printed no secret, and `/etc/restmemory/test.env` belongs to
   root with mode 600.
2. **Migration:** `update.sh` succeeds. Run it again; that has to succeed too.
3. **Health:** `health.sh` and `smoke.sh` pass.
4. **Authentication, memory, diagnostics and protocol:** `api-test.sh write` passes. It covers wrong,
   missing and revoked tokens, repeated and old requests, wrong bodies, revisions, retractions,
   signed snapshots, rollback of a snapshot, the publishing pause, and a one-time diagnostics
   request/answer that only the administrator can read.
5. **Persistence:** run `compose.sh down` without `--volumes`. Then run `update.sh`, which starts the
   same release again, and `api-test.sh check`.
6. **Backup:** `backup.sh`, then `restore.sh --verify` with the directory it printed.
   Check that the backup is encrypted, without printing any of it: in its directory,
   `grep -qx format=2 info` and `head -c 8 database.dump | grep -q '^Salted__$'` both succeed. After
   both scripts, `/var/lib/restmemory-test/plaintext.dump` does not exist.
7. **Restore:** `api-test.sh extra`. Then `restore.sh --replace` with that backup has to refuse. With
   `--discard-newer` it succeeds, and `api-test.sh gone` passes. This proves that the data survives
   encryption and decryption. `plaintext.dump` does not exist afterwards.
8. **Release rollback:** run `rollback.sh`. Without an earlier release it has to refuse, and
   `health.sh` still passes.
9. **Logs:** run `smoke.sh` again. It searches the logs for addresses and tokens.

Then remove the test deployment. First check that `RESTMEMORY_ENV_FILE` is `/etc/restmemory/test.env`
and that this file has `RESTMEMORY_PROJECT=restmemory-test`. Only then run
`compose.sh down --volumes`, and delete `/etc/restmemory/test.env` and `/var/lib/restmemory-test`.
Unset the variable.

## 3. Production

1. `update.sh`, then `health.sh`. Submit nothing.
2. `backup.sh`, then `restore.sh --verify` with its directory.
3. Set up the nightly backup and its check from the document.
4. From a machine outside Tailscale, or through the public address, check that port 8481 does not
   connect and that `https://<DOMAIN>/v1/admin` returns 404.
5. From another device in the tailnet that is allowed to, check that `/healthz` on port 8481 returns
   200. If you have no such device, report the check as not done. Do not replace it with a request
   from this host.
6. Ask the owner to confirm each of these. Do not print a path, key or value when you ask:
   - The Tailscale ACLs allow port 8481 only for administrators.
   - A copy of the latest encrypted backup, both files, is stored outside this server, and new
     backups will be copied too. At this point the latest is the one from step 2.
   - An encrypted copy of `.env` is stored outside this server, in another place than the backups.
     Without it no backup can be restored.

## Report

Report only this, without logs, addresses, paths or values:

```text
Endpoint: https://<DOMAIN>
Status: LIVE | FAILED | BLOCKED
Migration, health, authentication, memory, protocol, persistence, backup, restore, rollback,
logs, admin only on Tailscale, backup copy off host, .env copy off host: PASS | FAIL | NOT DONE for each
If not PASS: the step and the error message of the script, with secrets and addresses removed
Owner has to: what is left from step 3.6
```
