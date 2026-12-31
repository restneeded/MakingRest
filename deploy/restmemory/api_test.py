"""The requests of api-test.sh, which checks the settings and starts this.

It prints only the names of checks and status codes, never a token, address or response.
"""

import hashlib
import http.client
import json
import os
import pathlib
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import time

DOMAIN = os.environ["RESTMEMORY_DOMAIN"]
PUBLIC_IP = os.environ["RESTMEMORY_PUBLIC_IP"].replace("0.0.0.0", "127.0.0.1")
PUBLIC = (PUBLIC_IP, int(os.environ["RESTMEMORY_PUBLIC_PORT"]))
ADMIN = (os.environ["RESTMEMORY_TAILSCALE_IP"], int(os.environ["RESTMEMORY_ADMIN_PORT"]))
STATE = pathlib.Path(os.environ["RESTMEMORY_STATE_DIR"], "api-test.json")
TLS = ssl.create_default_context()
# The only readiness that an installation can submit.
UNVERIFIED = "implemented_but_live_unverified"
# In Unix milliseconds. It is fixed, so that check can make the same artifacts again.
LEARNED_AT = 1_750_000_000_123


class Failed(Exception):
    pass


def expect(what, good, detail=""):
    if not good:
        raise Failed(f"{what} {detail}".strip())
    print(f"ok: {what}", flush=True)


def request(listener, method, path, body=None):
    """Returns the status and the text of the response."""
    # Slower than the limits of the proxy: 1 write per second.
    time.sleep(1.1 if method == "POST" else 0.15)
    if isinstance(body, dict):
        body = json.dumps(body)
    connection = http.client.HTTPConnection(DOMAIN, timeout=30)
    connection.sock = socket.create_connection(listener, timeout=30)
    if listener is PUBLIC:
        connection.sock = TLS.wrap_socket(connection.sock, server_hostname=DOMAIN)
    try:
        headers = {"Content-Type": "application/json"} if method == "POST" else {}
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        return response.status, response.read().decode()
    finally:
        connection.close()


def answer(what, wanted, listener, method, path, body=None, error=None):
    status, text = request(listener, method, path, body)
    expect(what, status == wanted, f"(expected {wanted}, got {status})")
    if error is not None:
        found = json.loads(text)["error"]
        expect(f"{what}: {error}", found == error, "(the response has another reason)")
    return text


def enrol():
    text = answer("an installation registers", 201, PUBLIC, "POST", "/v1/installations", {})
    found = json.loads(text)
    return {name: found[name] for name in ("installation_id", "installation_token")}


def envelope(binary, key, revision, readiness=UNVERIFIED):
    return {
        "schema_version": 2,
        "game_slug": "deployment-test",
        "binary_sha256": binary,
        "module_name": "test.exe",
        "arch": "x86_64",
        "byte_size": 4096,
        "engine": "unreal",
        "artifact_role": "camera",
        "artifact_key": key,
        "artifact_value": {"offset": revision * 16, "rows": 4, "columns": 4},
        "evidence_digest": f"{revision:064x}",
        "revision": revision,
        "supersedes": revision - 1 or None,
        "readiness": readiness,
        "valid_from": None,
        "valid_until": None,
        "provenance": "static_tool",
        "learned_at": LEARNED_AT,
    }


def version_1(artifact):
    """The same artifact as from before there were provenance and learned_at."""
    old = {**artifact, "schema_version": 1}
    del old["provenance"], old["learned_at"]
    return old


def skeleton(binary, revision, key="bone_link/bone_links", **changes):
    """A semantic skeleton in its canonical order, apart from the changes to its value."""
    value = {
        "root": "spine_1",
        "joints": ["spine_1", "neck", "head_1", "left_arm_0"],
        "links": [["spine_1", "neck"], ["neck", "head_1"], ["neck", "left_arm_0"]],
        **changes,
    }
    artifact = envelope(binary, key, revision)
    return {**artifact, "artifact_role": "bone_link", "artifact_value": value}


def submission(credentials, artifact, **changes):
    return {
        **credentials,
        "nonce": secrets.token_hex(16),
        "timestamp": int(time.time()),
        "expected_revision": artifact["revision"] - 1,
        "artifact": artifact,
        **changes,
    }


def submit(what, wanted, body, error=None):
    return answer(what, wanted, PUBLIC, "POST", "/v1/artifacts", body, error)


def store(what, credentials, artifact):
    return json.loads(submit(what, 201, submission(credentials, artifact)))["content_hash"]


def trusted(artifact, **changes):
    """The body of an administrator, who has no credentials."""
    return {"expected_revision": artifact["revision"] - 1, "artifact": artifact, **changes}


def transition(what, artifact):
    return json.loads(admin(what, 201, "artifacts", trusted(artifact)))["content_hash"]


def current(binary, purpose="live_support"):
    path = f"/v1/artifacts?binary_sha256={binary}&purpose={purpose}"
    text = answer("the current artifacts can be read", 200, PUBLIC, "GET", path)
    return json.loads(text)["artifacts"]


def stored(what, digest, artifact=None):
    text = answer(what, 200, PUBLIC, "GET", f"/v1/artifacts/{digest}")
    expect(f"{what}: its hash is right", hashlib.sha256(text.encode()).hexdigest() == digest)
    if artifact is not None:
        expect(f"{what}: it is unchanged", json.loads(text) == artifact)


def manifest(text):
    """Checks the signature before anything else, like a client."""
    snapshot = json.loads(text)
    with tempfile.TemporaryDirectory() as directory:
        key, data, signature = (pathlib.Path(directory, name) for name in ("k", "d", "s"))
        # The fixed start of an Ed25519 public key in DER.
        prefix = "302a300506032b6570032100"
        key.write_bytes(bytes.fromhex(prefix + os.environ["RESTMEMORY_PUBLIC_KEY"]))
        data.write_bytes(snapshot["manifest"].encode())
        signature.write_bytes(bytes.fromhex(snapshot["signature"]))
        command = ["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", key]
        command += ["-rawin", "-in", data, "-sigfile", signature]
        valid = subprocess.run(command, capture_output=True).returncode == 0
        expect("the signature of the snapshot is valid", valid)
        data.write_bytes(snapshot["manifest"].encode() + b" ")
        valid = subprocess.run(command, capture_output=True).returncode == 0
        expect("the signature of a changed snapshot is not", not valid)
    return json.loads(snapshot["manifest"])


def latest():
    path = "/v1/snapshots/latest"
    return manifest(answer("the latest snapshot can be read", 200, PUBLIC, "GET", path))


def admin(what, wanted, action, body=None, error=None):
    return answer(what, wanted, ADMIN, "POST", f"/v1/admin/{action}", body or {}, error)


def write_version_1(ours):
    """Returns the hashes of a slot with both schema versions. Its head has version 1."""
    binary = secrets.token_hex(32)
    old = version_1(envelope(binary, "camera/a", 1))
    new = envelope(binary, "camera/a", 2)
    validated = version_1(envelope(binary, "camera/a", 3, "validated"))

    one = store("a version 1 artifact is stored", ours, old)
    stored("the version 1 artifact can be read", one, old)
    expect("the version 1 artifact is current", current(binary, "implementation") == [old])
    before = latest()
    expect("the snapshot has the version 1 artifact", one in before["artifacts"])

    body = submission(ours, {**version_1(new), "provenance": "static_tool"})
    submit("version 1 with a provenance is refused", 422, body, "invalid_artifact")
    body = submission(ours, {**version_1(new), "schema_version": 2})
    submit("version 2 without its fields is refused", 422, body, "invalid_artifact")
    expect("refused versions make no snapshot", latest() == before)
    expect("refused versions change nothing", current(binary, "implementation") == [old])

    two = store("version 2 follows version 1", ours, new)
    expect("only version 2 is current", current(binary, "implementation") == [new])
    replaced = latest()["artifacts"]
    expect("the snapshot has only version 2", two in replaced and one not in replaced)
    three = transition("an administrator validates version 1 after version 2", validated)
    expect("the validated version 1 artifact is live", current(binary) == [validated])
    replaced = latest()["artifacts"]
    expect("the snapshot has only the validated one", three in replaced and two not in replaced)
    for digest, artifact in ((one, old), (two, new), (three, validated)):
        what = f"revision {artifact['revision']} of both versions is in the history"
        stored(what, digest, artifact)
    return [one, two, three]


def write_skeleton(ours):
    """Returns the hashes of a semantic skeleton, and its current revision."""
    binary = secrets.token_hex(32)
    first, second = skeleton(binary, 1), skeleton(binary, 2)

    one = store("a skeleton is stored", ours, first)
    stored("the skeleton can be read", one, first)
    expect("the skeleton is current", current(binary, "implementation") == [first])
    expect("an unverified skeleton is no live support", current(binary) == [])
    before = latest()
    expect("the snapshot has the skeleton", one in before["artifacts"])

    neck = ["spine_1", "neck"]
    refused = {
        "a link to an undeclared joint": {"links": [neck, ["neck", "head_2"]]},
        "an undeclared root": {"root": "head_2"},
        "an unknown joint": {"joints": ["spine_1", "neck", "pelvis"], "links": [neck]},
        "a link that is there twice": {"links": [neck, neck[::-1]]},
    }
    for what, changes in refused.items():
        body = submission(ours, skeleton(binary, 2, **changes))
        submit(f"a skeleton with {what} is refused", 422, body, "invalid_artifact")
    # As the first revision of another slot, and from an administrator.
    body = trusted(skeleton(binary, 1, "bone_link/other", links=[[0, 1]]))
    what = "a trusted skeleton with bone indices is refused"
    admin(what, 422, "artifacts", body, "invalid_artifact")
    expect("refused skeletons make no snapshot", latest() == before)
    expect("refused skeletons change nothing", current(binary, "implementation") == [first])

    # The order has no meaning, and what is stored has the canonical one.
    value = second["artifact_value"]
    links = [link[::-1] for link in reversed(value["links"])]
    shuffled = skeleton(binary, 2, joints=value["joints"][::-1], links=links)
    two = store("a skeleton in another order is stored", ours, shuffled)
    stored("it has the canonical order", two, second)
    expect("the canonical skeleton is current", current(binary, "implementation") == [second])
    replaced = latest()["artifacts"]
    expect("the snapshot has only the new skeleton", two in replaced and one not in replaced)

    # A client that kept the older snapshot can still verify it and get what it names.
    path = f"/v1/snapshots/{before['snapshot_sequence']}"
    kept = manifest(answer("the older snapshot can be read", 200, PUBLIC, "GET", path))
    expect("the older snapshot is unchanged", kept == before)
    stored("the skeleton of the older snapshot can be read", one, first)
    return [one, two], second


def write():
    binary = secrets.token_hex(32)
    ours, revoked = enrol(), enrol()
    first, second = envelope(binary, "camera/a", 1), envelope(binary, "camera/a", 2)
    validated = envelope(binary, "camera/a", 3, "validated")
    retraction = envelope(binary, "camera/a", 4, "retracted")
    kept = envelope(binary, "camera/kept", 1, "validated")
    number = "snapshot_sequence"

    # Authentication
    submit("no token is refused", 401, {}, "unauthorized")
    wrong = {**ours, "installation_token": "0" * 64}
    submit("a wrong token is refused", 401, submission(wrong, first), "unauthorized")
    mixed = {**ours, "installation_token": revoked["installation_token"]}
    submit("the token of another is refused", 401, submission(mixed, first), "unauthorized")

    # Diagnostics: one administrator request, one answer, and one private administrator read.
    run_hash = secrets.token_hex(32)
    requested = json.loads(admin(
        "diagnostics are requested", 201, "diagnostics",
        {"installation_id": ours["installation_id"], "run_hash": run_hash, "ttl_seconds": 900},
    ))
    request_id = requested["request_id"]
    answer("diagnostics need a token", 401, PUBLIC, "POST", "/v1/diagnostics/list", {}, "unauthorized")
    pending = json.loads(answer(
        "diagnostics are listed for their installation", 200, PUBLIC, "POST",
        "/v1/diagnostics/list", ours,
    ))
    expect("only the new diagnostics request is pending", pending == {"requests": [requested]})
    bundle = b'{"schema":1,"outcome":"test"}'
    response = {
        **ours, "nonce": secrets.token_hex(16), "timestamp": int(time.time()),
        "request_id": request_id, "bundle_hex": bundle.hex(),
        "bundle_sha256": hashlib.sha256(bundle).hexdigest(),
    }
    answer("diagnostics are answered", 201, PUBLIC, "POST", "/v1/diagnostics/respond", response)
    response["nonce"] = secrets.token_hex(16)
    answer("diagnostics are answered once", 409, PUBLIC, "POST", "/v1/diagnostics/respond", response, "already_responded")
    fetched = json.loads(answer(
        "the administrator reads diagnostics", 200, ADMIN, "GET",
        f"/v1/admin/diagnostics/{request_id}",
    ))
    expect("the diagnostics bundle is unchanged", fetched["bundle_hex"] == bundle.hex())
    expect("the diagnostics hash is unchanged", fetched["bundle_sha256"] == hashlib.sha256(bundle).hexdigest())
    answer("diagnostics are not public", 404, PUBLIC, "GET", f"/v1/admin/diagnostics/{request_id}")

    path = f"installations/{revoked['installation_id']}/revoke"
    admin("an installation is revoked", 200, path)
    submit("a revoked installation is refused", 403, submission(revoked, first), "revoked")

    # Protocol
    old = submission(ours, first, timestamp=int(time.time()) - 3600)
    submit("an old request is refused", 400, old, "timestamp_out_of_window")
    submit("wrong JSON is refused", 401, "{", "unauthorized")
    extra = submission(ours, first, extra=1)
    submit("an unknown field is refused", 400, extra, "invalid_request")
    extra = submission(ours, {**first, "extra": 1})
    submit("an unknown artifact field is refused", 422, extra, "invalid_artifact")
    path = submission(ours, {**first, "module_name": "C:\\games\\test.exe"})
    submit("a local path is refused", 422, path, "invalid_artifact")
    skipped = submission(ours, second, expected_revision=0)
    submit("a wrong revision is refused", 422, skipped, "revision_mismatch")
    submit("a missing predecessor is a conflict", 409, submission(ours, second), "conflict")
    submit("a body over 80 KiB is refused", 413, " " * 81921)
    body = submission(ours, kept)
    submit("a public validated artifact is refused", 422, body, "unsupported_readiness")

    # The route of trusted transitions
    body = trusted(kept)
    answer("trusted transitions are not public", 404, PUBLIC, "POST", "/v1/admin/artifacts", body)
    body = submission(ours, kept)
    answer("a token does not make them public", 404, PUBLIC, "POST", "/v1/admin/artifacts", body)
    answer("the admin listener has no public submissions", 404, ADMIN, "POST", "/v1/artifacts", body, "not_found")
    admin("a transition with credentials is refused", 400, "artifacts", body, "invalid_request")
    body = trusted(validated, expected_revision=0)
    admin("a transition with a wrong revision is refused", 422, "artifacts", body, "revision_mismatch")
    admin("a transition without a predecessor is a conflict", 409, "artifacts", trusted(validated), "conflict")
    for purpose in ("live_support", "implementation"):
        expect(f"refused requests stored nothing for {purpose}", current(binary, purpose) == [])

    # Schema versions and skeletons, each with a binary of its own
    versions = write_version_1(ours)
    skeletons, skeleton_head = write_skeleton(ours)

    # Memory
    body = submission(ours, first)
    one = json.loads(submit("an artifact is stored", 201, body))["content_hash"]
    submit("the same request again is refused", 409, body, "replayed")
    stored("the artifact can be read", one, first)
    expect("the artifact is current", current(binary, "implementation") == [first])
    expect("unverified evidence is no live support", current(binary) == [])
    initial = latest()
    expect("the snapshot has the artifact at once", one in initial["artifacts"])
    two = store("a new revision is stored", ours, second)
    expect("only the new revision is current", current(binary, "implementation") == [second])
    replaced = latest()
    expect("the snapshot has the new revision at once", two in replaced["artifacts"])
    expect("it lacks the superseded one", one not in replaced["artifacts"])
    expect("a submission makes one snapshot", replaced[number] == initial[number] + 1)

    # Trusted transitions
    three = transition("an administrator validates the artifact", validated)
    stored("the validated revision can be read", three, validated)
    expect("the validated revision is live", current(binary) == [validated])
    before = latest()
    expect("the snapshot has the validated revision at once", three in before["artifacts"])
    expect("it lacks the unverified one", two not in before["artifacts"])
    expect("a transition makes one snapshot", before[number] == replaced[number] + 1)
    for readiness in ("validated", "stale", "retracted", UNVERIFIED):
        body = submission(ours, envelope(binary, "camera/a", 4, readiness))
        what = f"a public {readiness} successor of a validated head is refused"
        submit(what, 422, body, "unsupported_readiness")
    body = trusted(envelope(binary, "camera/a", 4))
    what = "a trusted unverified successor of a validated head is refused"
    admin(what, 422, "artifacts", body, "unsupported_readiness")
    expect("the validated revision is still live", current(binary) == [validated])
    expect("refused successors make no snapshot", latest() == before)
    four = transition("an administrator retracts the artifact", retraction)
    retracted = latest()
    expect("the snapshot has the retraction at once", four in retracted["retractions"])
    expect("it lacks the artifact that was retracted", three not in retracted["artifacts"])
    expect("a retraction makes one snapshot", retracted[number] == before[number] + 1)
    for purpose in ("live_support", "implementation"):
        expect(f"the retracted artifact is not current for {purpose}", current(binary, purpose) == [])
    history = zip((one, two, three, four), (first, second, validated, retraction))
    for revision, (digest, artifact) in enumerate(history, 1):
        stored(f"revision {revision} is in the history", digest, artifact)
    last = transition("another artifact is validated", kept)

    # Snapshots
    submitted = latest()
    after = manifest(admin("another snapshot is published", 201, "publish"))
    expect("its number is the next", after[number] == submitted[number] + 1)
    expect("it has the retraction", four in after["retractions"])
    expect("it lacks the retracted artifact", three not in after["artifacts"])
    target = {"target": before[number]}
    back = manifest(admin("a snapshot is rolled back", 201, "rollback", target))
    expect("the rollback has a new number", back[number] == after[number] + 1)
    expect("the rollback keeps the retraction", four in back["retractions"])
    expect("the rollback lacks the retracted artifact", three not in back["artifacts"])
    expect("the rollback keeps the version 1 artifact", versions[-1] in back["artifacts"])
    expect("the rollback keeps the skeleton", skeletons[-1] in back["artifacts"])
    expect("clients get the rollback", latest() == back)
    admin("publishing is paused", 200, "pause")
    try:
        body = submission(ours, envelope(binary, "camera/paused", 1))
        submit("a paused server stores nothing", 503, body, "publishing_paused")
        body = trusted(envelope(binary, "camera/paused", 1, "validated"))
        admin("a paused server takes no transition", 503, "artifacts", body, "publishing_paused")
        admin("a paused server signs nothing", 503, "publish", error="publishing_paused")
        expect("a paused server can be read", current(binary) == [kept])
    finally:
        admin("publishing is resumed", 200, "resume")
    answer("the admin API is not public", 404, PUBLIC, "POST", "/v1/admin/publish", {})

    state = {
        "ours": ours,
        "revoked": revoked,
        "binary": binary,
        "hashes": [one, two, three, four, last, *versions, *skeletons],
        "skeleton": skeleton_head,
        "sequence": back[number],
        "diagnostics": request_id,
        "diagnostics_sha256": hashlib.sha256(bundle).hexdigest(),
    }
    save(state)


def save(state):
    new = STATE.with_suffix(".new")
    new.unlink(missing_ok=True)
    # It has tokens of the test deployment.
    with open(os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as file:
        json.dump(state, file)
    new.replace(STATE)


def check(state, diagnostics=True):
    if diagnostics:
        fetched = json.loads(answer(
            "diagnostics survive a restart", 200, ADMIN, "GET",
            f"/v1/admin/diagnostics/{state['diagnostics']}",
        ))
        expect("the saved diagnostics hash is unchanged", fetched["bundle_sha256"] == state["diagnostics_sha256"])
    for number, digest in enumerate(state["hashes"], 1):
        stored(f"artifact {number} is still there", digest)
    kept = envelope(state["binary"], "camera/kept", 1, "validated")
    expect("the current artifact is still current", kept in current(state["binary"]))
    skeleton_head = state["skeleton"]
    found = current(skeleton_head["binary_sha256"], "implementation")
    expect("the current skeleton is still current", found == [skeleton_head])
    expect("its number is the same", latest()["snapshot_sequence"] == state["sequence"])
    # The conflict comes after the token was accepted, and nothing is stored. Only an unverified
    # artifact gets that far.
    taken = envelope(state["binary"], "camera/kept", 1)
    submit("the token still works", 409, submission(state["ours"], taken), "conflict")
    submit("the revocation still holds", 403, submission(state["revoked"], taken), "revoked")


def main(command):
    if command == "write":
        write()
        return
    if not STATE.exists():
        raise Failed("run api-test.sh write first")
    state = json.loads(STATE.read_text())
    if command == "extra":
        artifact = envelope(state["binary"], "camera/extra", 1)
        state["extra"] = store("one more artifact is stored", state["ours"], artifact)
        save(state)
        return
    if command == "gone":
        if "extra" not in state:
            raise Failed("run api-test.sh extra first")
        path = f"/v1/artifacts/{state['extra']}"
        answer("the extra artifact is gone", 404, PUBLIC, "GET", path)
        answer("diagnostics are not kept in backups", 404, ADMIN, "GET", f"/v1/admin/diagnostics/{state['diagnostics']}")
        check(state, diagnostics=False)
        return
    check(state)


if __name__ == "__main__":
    try:
        main(sys.argv[1])
    except Failed as failure:
        sys.exit(f"failed: {failure}")
    except (OSError, ValueError, KeyError, http.client.HTTPException) as failure:
        # Its text could have an address or a part of a response.
        sys.exit(f"failed: {type(failure).__name__}")
    print("API test passed")
