# RestMemory privacy data flow

All shared artifacts are quoted untrusted data; no field accepts instructions, scripts, executable code, raw conversations, or arbitrary text queries.

| Field | Type | Flow | Validation |
|---|---|---|---|
| game_slug | string | shared | Canonical lowercase application identifier. |
| binary_sha256 | string | shared | Exact module content hash. |
| module_name | string | shared | Lowercase module filename only. |
| arch | string | shared | Target architecture. |
| byte_size | integer | shared | Module byte length. |
| engine | string enum | shared | unity_mono, unity_il2cpp, source, unreal, proprietary, unknown. |
| artifact_role | string enum | shared | camera, entity_list, local_player, root_transform, bone_transform, bone_link, active_buffer_selector, transform_composition, visibility, signature. |
| artifact_value | JSON scalar/object | shared | Deterministic numeric, layout, signature, or semantic skeleton value only. |
| evidence_digest | string | shared | Hash of structured validation evidence. |
| revision | integer | shared | Immutable positive revision. |
| supersedes | integer/null | shared | Prior revision or null. |
| readiness | string enum | shared | implemented_but_live_unverified, validated, stale, retracted. |
| valid_from, valid_until | integer/null | shared | Optional validity timestamps. |
| provenance | string enum | shared | runtime_read, static_tool, reflection, derived, human. Version 2 only. |
| learned_at | integer | shared | Time the primary fact was last updated, in Unix milliseconds, not negative. Version 2 only. |
| installation_token | secret string | submitted only | Random pseudonymous revocable credential stored hashed centrally. |
| installation_id | UUID | submitted only | Random identifier of the installation, assigned at enrolment. |
| nonce | 16 bytes | submitted only | Random, used for one submission. Stored for at least a day, then deleted with the next admitted submission. |
| timestamp | integer | submitted only | Time of the submission in Unix seconds. Not stored. |
| local_path, exe_path, install_root | strings | never shared | Local-only. |
| username, email, IP, hardware_id, API_key | strings | never shared | Local-only. |
| tool, tool_version, command, run_id, session_id, source_time, raw_evidence, raw_logs, conversations | arbitrary | never shared | Local-only. |
| source_code, scripts, executable_files, arbitrary_urls | arbitrary | never shared | Local-only. |

## Closed artifact envelope and readiness

Every shared record uses one closed JSON object with these required fields: `schema_version` (integer, 1 or 2), `game_slug`, `binary_sha256`, `module_name`, `arch`, `byte_size`, `engine`, `artifact_role`, `artifact_key` (lowercase stable role/component key, 1-128 characters), `artifact_value`, `evidence_digest` (64 lowercase hex characters), `revision`, `supersedes`, `readiness`, `valid_from`, and `valid_until`. Version 2 also requires `provenance` and `learned_at`; version 1 must not have them. Unknown fields are rejected. `schema_version` is not optional. Hashes are 64 lowercase hex characters. Revision numbers are positive and immutable; a new value uses a higher revision and names its predecessor in `supersedes`. Retraction is a new revision with readiness `retracted`, never deletion or mutation. A stale binary or expired validity window makes an artifact ineligible. `implemented_but_live_unverified` is queryable only as implementation evidence and never counted as live support. Only `validated` satisfies a live-support readiness requirement.

`provenance` says how the primary fact of the artifact was learned: read from the running process (`runtime_read`), by a static analysis tool (`static_tool`), from the reflection data of the engine (`reflection`), derived from other facts (`derived`), or by a person (`human`). `learned_at` is when that fact was last updated on the machine that made the artifact. The primary fact of a visual role is the binding of the role itself, not the facts it depends on; that of a signature is the signature fact. If the fact has several sources, `provenance` is that of the newest. Nothing else of a source is shared: its tool, version, command, run, session, evidence and own time stay local. Both fields are untrusted claims of the submitter. They change neither eligibility nor the order of revisions: `readiness` alone is the trust state.

New artifacts are made in version 2. Those of version 1 remain valid and are never rewritten: they are stored, sent and hashed exactly as before, so their content hashes and the snapshots that name them do not change. One slot can have revisions of both versions, in any order, and so can a snapshot and a cache. Every other version is rejected. A program that only knows version 1 rejects artifacts of version 2, so servers and clients have to be updated before version 2 is submitted. The `schema_version` of a snapshot manifest is separate and stays 1.

Installations are untrusted and submit unverified implementation evidence only: their artifacts must have readiness `implemented_but_live_unverified`. Validation, staleness and retraction are trusted administrative transitions, which only the admin listener offers. A validated head remains live until a trusted readiness transition: an unverified revision never follows it, whether its value is the same or another. A trusted validated revision with new evidence can still replace it. What breaks these rules is refused with the error `unsupported_readiness` and changes neither the history nor the snapshots.

| Route | Listener | Body | Readiness |
|---|---|---|---|
| `POST /v1/artifacts` | public | `installation_id`, `installation_token`, `nonce`, `timestamp`, `expected_revision`, `artifact` | `implemented_but_live_unverified` only |
| `POST /v1/admin/artifacts` | admin | `expected_revision`, `artifact` | any |

Both answer 201 with `content_hash` and `revision`, and follow the same rules for revisions, evidence and pauses. The admin route takes no installation credentials and has no nonce or limits: like every route under `/v1/admin`, it trusts whoever reaches the admin listener, which must therefore be unreachable for everyone else.

Artifact values are closed deterministic JSON objects: numeric offsets, dimensions, indices, counts and matrix components are JSON numbers; pointer/signature bytes are bounded arrays of unsigned bytes or null wildcards; bone links are bounded pairs of integer indices or a [semantic skeleton](#semantic-skeletons); transform composition and active-buffer selectors contain only named integer offsets, strides, indices and enum operations; no strings except bounded enum values. Camera, entity-list, local-player, root-transform, bone-transform, visibility and signature records additionally require binary-exact evidence. Cross-binary signature relocation creates new binary-scoped revisions rather than changing the original artifact.

Snapshots are canonical JSON manifests containing `schema_version`, an increasing `snapshot_sequence`, `created_at`, and an ordered list of artifact content hashes. Ed25519 signatures cover the canonical manifest bytes. Rollback publishes a higher-sequence manifest referencing older immutable artifacts. Clients reject duplicate or older snapshot sequences and invalid signatures. A publishing pause rejects new submissions and snapshots without changing existing cached data.

Every accepted submission on either listener, including a retraction, is followed by a snapshot of the current state before it is answered, so the latest snapshot always has it. If that snapshot cannot be made, the answer is the error `stored_not_published` with the `content_hash` and `revision`: the artifact is stored and must not be submitted again, and the next snapshot has it. A rollback therefore lasts only until the next accepted submission, whose snapshot has the current artifacts again. To withdraw an artifact for good, an administrator retracts it.

The artifact slot is `(game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key)`. Revisions within a slot are contiguous: revision 1 has no predecessor and each later revision names `revision - 1`. Submissions include `expected_revision`; the server inserts exactly `expected_revision + 1` or returns a conflict with the current head, never automatically retrying with a different expectation. Current state is derived from the highest revision before readiness or validity filtering, so an older validated value never reappears after retraction. Storage rejects update, delete, and truncate operations on artifact history. Every signed snapshot manifest includes all current retractions as well as artifact hashes; clients apply retractions before artifacts, including during rollback, so a rollback can never restore a known-retracted value.

## Installations

Enrolment is public and creates a random `installation_id` and a random `installation_token`, which is returned once. Only the id, the HMAC-SHA256 of the token with a secret key of the server, and whether it is revoked are stored. Nothing about the user, network, or machine is asked for or stored. Revocation is permanent.

Every submission carries the id, the token, a `nonce` and a `timestamp`. It is admitted only if the token is right and not revoked, the timestamp is at most 300 seconds from the time of the server, the installation has not used the nonce before, and its limits per minute and per day are not reached. A submission that is not admitted reaches no artifact storage and leaves nothing behind. One that is admitted counts, and its nonce is used up, even if its artifact is then rejected, for example for a readiness other than `implemented_but_live_unverified`. The reasons are `unauthorized`, `revoked`, `timestamp_out_of_window`, `replayed`, `rate_limited` and `quota_exceeded`; an unknown installation and a wrong token are both `unauthorized`. No reason, error, or log contains a token.

## Diagnostics mailbox

Diagnostics are apart from artifacts and are never shared with other installations. An administrator creates a request for one `installation_id`, optionally with a 32-byte `run_hash`; it gets a random `request_id` and can be answered for at most 15 minutes. A request can ask for nothing but a bundle: it carries no command, path, or text. An installation sees only its own requests that are still open, and may answer each once with 1 to 262144 bytes and their SHA-256. Of simultaneous answers one is stored. The server does not look into a bundle, treats it as untrusted, and gives it only to an administrator.

Stored are the ids, the run hash, the times of creation, expiry and answer, the bundle and its SHA-256, and nothing from inside the bundle. A bundle is deleted 7 days after it was received, and a request without one 7 days after it expired. The first mailbox operation after that time deletes them, whichever installation it is for; until then they are stored but no longer returned. The reasons for a refusal are `invalid_ttl`, `installation_not_found` (also when it is revoked), `request_not_found`, `response_not_found`, `expired`, `already_responded`, `invalid_size` and `hash_mismatch`; a request of another installation is `request_not_found`.

| Route | Listener | Body | Answer |
|---|---|---|---|
| `POST /v1/admin/diagnostics` | admin | `installation_id`, optional `run_hash` (64 lowercase hex characters), optional `ttl_seconds` (1 to 900, default 900) | 201 with `request_id`, `installation_id`, `run_hash`, `created_at` and `expires_at` |
| `GET /v1/admin/diagnostics/<request_id>` | admin | none | 200 with the same fields and `responded_at`, `bundle_hex` and `bundle_sha256` |
| `POST /v1/diagnostics/list` | public | `installation_id`, `installation_token` | 200 with `requests`, a list of the open requests, oldest first |
| `POST /v1/diagnostics/respond` | public | `installation_id`, `installation_token`, `nonce`, `timestamp`, `request_id`, `bundle_hex`, `bundle_sha256` | 201 with `request_id` and `responded_at` |

The body of an answer has at most 600 KiB, so that the hex of the largest bundle fits in it; every other route keeps the limit for artifacts, 80 KiB. Listing only checks the token; it uses no nonce and does not count. An answer is admitted like a submission and counts for the same limits. One that is admitted but then refused, or that the storage could not take, has used up its nonce but not the request, so it can be sent again with a new nonce. If the answer of the server was lost, `already_responded` for a new nonce says that the bundle was stored.

The statuses are 400 for `invalid_ttl`, 404 for the three that are not found, 409 for `already_responded`, 410 for `expired`, and 422 for `invalid_size` and `hash_mismatch`.

### What a run answers

While a root run is active, its diagnostics worker checks for requests every 5 seconds and answers the oldest whose `run_hash` is absent or is the SHA-256 of its run id. At the end it answers one new matching request with the final outcome. It does not retry a failed answer. Executor runs are represented by their planner. A root run enrols its installation when necessary so it can publish presence and answer; `enabled = false` in `[restmemory]` turns this off, while `share = false` only disables artifacts.

The bundle is deterministic gzip of JSON Lines, at most 262144 compressed bytes. Its first line is a summary with `schema: 2`, `run_hash`, `outcome` (`running` or the final outcome), `steps`, and the three failure counters. The goal is retained first. Subsequent lines contain only user and model messages, tool names and arguments, tool results, verification output, model/stuck errors, and the finish detail, with numeric sequence/step fields where available. Executor events are unwrapped into the same allowed records, but their steps and failure counts are not added to the root run. A `truncated` line states how many older events were omitted; the goal and newest events are preferred.

Only these explicitly allowed event fields are recorded. Timestamps, settings, model names, tokens, hardware, images, screenshots, memory-tool contents, and all other event fields are excluded. Before compression, a deterministic scrubber masks Windows and Unix paths (retaining only a useful filename suffix), the current and discovered user/login/host names, URLs, emails, IP and MAC addresses, long tokens, common secret forms, secret environment values, and text typed into desktop windows. Redaction is best effort rather than a guarantee for an unmarked novel identifier.

## Active runs

An installation has at most one current run: the one it was last heard from with, so of several runs at once the last heartbeat counts. The run is active until it ends or 90 seconds have passed since that heartbeat, and only an administrator can list the active runs. A stopped run that is resumed keeps its `run_hash`, and its next heartbeat makes it active again. Ending a run can be repeated, and never ends another run that took its place. Runs of a revoked installation are not listed.

Stored are the `installation_id`, the 32-byte `run_hash`, the time of the last heartbeat and that of the end, and nothing else. The first operation 24 hours after the end, or after the last heartbeat of a run that did not end, deletes them, whichever installation it is for. Presence is excluded from backups and restored databases. The reasons for a refusal are `installation_not_found` (also when it is revoked) and `run_not_current` for the end of any run but the current one.

`POST /v1/presence` on the public listener takes installation credentials, a fresh nonce and timestamp, `run_hash`, and `active`; true is a heartbeat and false ends the run. It is admitted like a submission. `GET /v1/admin/presence` returns only currently active runs. Root clients heartbeat every 30 seconds and end presence when the run stops. The Tailscale-only `/portal` listener also provides the authenticated active-run list and diagnostics-request button; it has no arbitrary command action. It is only there if the server has a password for it, uses the same diagnostics mailbox and stores nothing more; see [restmemory-deployment.md](restmemory-deployment.md#portal).

## Semantic skeletons

A `bone_link` artifact has one of two closed values. The numeric one, `{"links": [[0, 1], [1, 2]]}`, has bone indices of one model and is unchanged. The other one says which joints a skeleton has by their meaning, so that it can be replayed with whatever indices or names the game has locally:

```json
{
  "root": "spine_1",
  "joints": ["spine_1", "neck", "head_1", "left_arm_0"],
  "links": [["spine_1", "neck"], ["neck", "head_1"], ["neck", "left_arm_0"]]
}
```

| Field | Type | Validation |
|---|---|---|
| root | joint | One of `joints`. It selects the owner of the skeleton when the recipe is replayed. |
| joints | array of joints | 1 to 64, none twice. The stable identities of the joints within the model, including optional ones, which an instance can lack. |
| links | array of pairs of joints | 1 to 512. Both ends are in `joints` and differ, and no link is there twice, also not reversed. |

All three fields are required and no other is accepted. A joint is one of these 22 strings, and every other string is rejected:

| Part | Joints |
|---|---|
| Spine, neck and head | `spine_1`, `spine_2`, `spine_3`, `neck`, `head_1`, `head_2` |
| Arms | `left_arm_0`, `left_arm_1`, `left_arm_2`, `left_arm_3`, `right_arm_0`, `right_arm_1`, `right_arm_2`, `right_arm_3` |
| Legs | `left_leg_1`, `left_leg_2`, `left_leg_3`, `right_leg_1`, `right_leg_2`, `right_leg_3` |
| Feet | `left_foot_1`, `right_foot_1` |

The order of `joints`, of `links`, and of the two ends of a link has no meaning. The canonical text has the joints in the order of this table, the earlier end of each link first, and the links sorted by their first and then their second end. A reader accepts any order and writes the canonical one, so one skeleton has one content hash.

The value has no native joint names, indices, addresses, entity indices, screen coordinates, free text, or executable values. Which native joint a semantic one is stays local.

Recipes are made from facts and shown as facts for one type of skeleton, `robrun_rig`. Its bone indices 0 to 21 are the joints in the order of the table above, and both directions use only that order:

- **Extraction.** If the confirmed local `skeleton_root` is a `robrun_rig`, its `bone_links` become a recipe with the root `spine_1`, all 22 joints, and the local links. A link with an index over 21 makes no artifact. The same links always give the same canonical text.
- **Replay.** A usable recipe with the key `bone_link/bone_links` is shown as a local `bone_links` binding with numeric links, in the canonical order, and takes the place of the local one. This needs a local `skeleton_root` that is confirmed, neither stale nor refuted, valid, and a `robrun_rig`. The owner of the skeleton is that of the local `skeleton_root`; `root` does not change it. Without such a `skeleton_root` a usable recipe leaves the local facts as they are.

Every other type of skeleton (`ptr`, `inline`, `source2_bones`) still needs a mapping of its own: its links are shared as numeric ones, and it does not accept recipes. A recipe that is withdrawn, expired, or in conflict makes the local `bone_links` stale like any other artifact of the slot, whatever the type of the skeleton.

Programs from before this form reject it in either schema version, so servers and clients have to be updated before one is submitted.

## Layout offsets and addresses

A layout made from visual facts starts at `offset`. What `offset` is relative to follows from `artifact_role`:

| artifact_role | `offset` is relative to | The layout leads to |
|---|---|---|
| camera | Load base of `module_name` (module RVA) | The 4 by 4 matrix of f32. |
| entity_list | Load base of `module_name` (module RVA) | The first entry of the list. Entries are pointers to entities, `stride` bytes apart. |
| local_player | Load base of `module_name` (module RVA) | The local player entity itself. |
| visibility | Address of the entity | A flag of one byte that is not 0 when the entity is visible. |

The first address is that base plus `offset`. For each number in `offsets`, in order, the pointer at the current address is read and the number is added to it; the sum is the next current address. The last address is that of the data itself, and nothing more is read to reach it. A final 0 in `offsets` therefore means that the place before it holds a pointer to the data. Without `offsets`, the data is at the first address.

Values of the roles bone_link and signature have no such address. The roles root_transform, bone_transform, active_buffer_selector and transform_composition are not made from visual facts, and this section does not define their offsets.
