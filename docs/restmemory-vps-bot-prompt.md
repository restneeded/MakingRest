# Prompt for the VPS bot

Commit the server and these files first. Then replace `<REPOSITORY>`, `<COMMIT>` and `<DOMAIN>`, and
paste everything below the line.

---

Deploy the RestMemory server on this VPS and test it. You need root.

- Repository: `<REPOSITORY>`, commit `<COMMIT>`, checked out in `/opt/makingrest`
- Public host name: `<DOMAIN>`

Read `docs/restmemory-deployment.md` and `docs/restmemory-contract.md` in the checkout first. The
scripts are in `deploy/restmemory`; run them with `bash`.

## Rules

- Never print, log or report a secret, token, key, `.env` content or the Tailscale address. Do not
  run `compose.sh config`, `docker inspect` on whole containers, or `set -x`.
- If a check fails, stop and report it. Do not edit the repository, weaken a check, open a port,
  loosen a permission or use `--discard-newer` in production to get past it.
- Do not change or delete anything on this host that is not part of RestMemory. If port 80, 443,
  8444, 8481 or 8482 is in use, stop and report which one.
- Production history cannot be deleted. Run every test that writes in the test deployment.
- If the server lacks a command, variable or route that `docs/restmemory-deployment.md` expects,
  report BLOCKED with its name. Do not work around it.

## 1. Prepare

1. Check the requirements in the deployment document: Docker Engine 28 or newer, Compose, Git, curl,
   OpenSSL, certbot, and a connected Tailscale. Check that `<DOMAIN>` points to this host.
2. Install the systemd file from the document that makes Docker wait for Tailscale. Do not restart
   Docker if other containers are running.
3. Check out the commit, and check that `git status --porcelain` is empty.
4. Create the production settings: `generate-secrets.sh RESTMEMORY_DOMAIN=<DOMAIN>`. If `.env`
   exists already, stop and report it.
5. Get the certificate with certbot and the deploy hook, as in the document. Run `install-tls.sh`,
   then `certbot renew --dry-run`.

## 2. Test deployment

In one shell, set `RESTMEMORY_ENV_FILE=/etc/restmemory/test.env` and create the second deployment
from the document. Keep the variable set for all of this section. Its public API is
`https://<DOMAIN>:8444` on 127.0.0.1, so use `curl --resolve <DOMAIN>:8444:127.0.0.1`. Its admin port
is 8482.

1. **Migration:** `update.sh` succeeds. Run it again; that has to succeed too, with the same database
   version.
2. **Health:** `health.sh` and `smoke.sh` pass.
3. **Authentication:** register an installation. Its token works. No token, a wrong token and a
   revoked installation are refused. A submission with a nonce that was used is refused.
4. **Memory:** submit an artifact and read it back unchanged. Add a revision that supersedes it, then
   a retraction. The history has all of them, and the retracted value is no longer current.
5. **Protocol:** an unknown field, wrong JSON, a wrong hash, a wrong revision and a body over 80 KiB
   are each refused with a 4xx status and store nothing. A snapshot has a valid signature and a
   higher number than the one before. Pausing in the admin API stops publishing; resume it after.
6. **Persistence:** run `compose.sh down` without `--volumes`, then `compose.sh up -d --no-build
   --wait`. The artifacts, the token and the snapshot number are still there.
7. **Backup:** `backup.sh`, then `restore.sh --verify` with the directory it printed.
8. **Restore:** submit one more artifact. `restore.sh --replace` with that backup has to refuse. With
   `--discard-newer` it succeeds, the last artifact is gone and the earlier ones are there.
9. **Rollback:** run `rollback.sh`. Without an earlier release it has to refuse and change nothing.
10. **Logs:** the output of `compose.sh logs` has no client address, token or submitted value.

Then remove the test deployment. First check that `RESTMEMORY_ENV_FILE` is `/etc/restmemory/test.env`
and that this file has `RESTMEMORY_PROJECT=restmemory-test`. Only then run
`compose.sh down --volumes`, and delete `/etc/restmemory/test.env` and `/var/lib/restmemory-test`.
Unset the variable.

## 3. Production

1. `update.sh`, then `health.sh`. Submit nothing.
2. `backup.sh`, then `restore.sh --verify` with its directory.
3. Set up the nightly backup from the document.
4. From a machine outside Tailscale, or through the public address, check that port 8481 does not
   connect and that `https://<DOMAIN>/v1/admin` returns 404.
5. From another device in the tailnet that is allowed to, check that `/healthz` on port 8481 returns
   200. If you have no such device, report the check as not done. Do not replace it with a request
   from this host.
6. Ask the owner to confirm that the Tailscale ACLs allow port 8481 only for administrators, and that
   a copy of `.env` is stored outside this server.

## Report

Report only this, without logs, addresses, paths or values:

```text
Endpoint: https://<DOMAIN>
Status: LIVE | FAILED | BLOCKED
Migration, health, authentication, memory, protocol, persistence, backup, restore, rollback,
logs, admin only on Tailscale: PASS | FAIL | NOT DONE for each
If not PASS: the step and the error message of the script, with secrets and addresses removed
Owner has to: what is left from step 3.6
```
