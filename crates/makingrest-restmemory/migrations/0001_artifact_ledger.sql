-- The tables of docs/restmemory-contract.md. Needs PostgreSQL 11 or newer.
--
-- They are made in the first schema of the search_path. A migration that was released is never
-- edited: a change is a new file.
--
-- The owner of a table can switch its triggers off, so the server should run as another role:
--   SELECT, INSERT on restmemory_artifacts and restmemory_snapshots,
--   SELECT, UPDATE on restmemory_control,
--   SELECT on restmemory_heads and restmemory_current_retractions.

-- Every revision of every artifact, retractions too. Text is compared by its bytes.
CREATE TABLE restmemory_artifacts (
    content_hash text COLLATE "C" PRIMARY KEY,
    game_slug text COLLATE "C" NOT NULL,
    binary_sha256 text COLLATE "C" NOT NULL,
    module_name text COLLATE "C" NOT NULL,
    arch text COLLATE "C" NOT NULL,
    artifact_role text COLLATE "C" NOT NULL,
    artifact_key text COLLATE "C" NOT NULL,
    revision bigint NOT NULL,
    supersedes bigint,
    readiness text COLLATE "C" NOT NULL,
    -- The canonical JSON that content_hash covers. As jsonb it would lose its exact text.
    envelope text NOT NULL,

    CONSTRAINT restmemory_artifacts_slot_revision UNIQUE
        (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, revision),
    -- With the next one this makes revisions contiguous: each needs the one before it.
    CONSTRAINT restmemory_artifacts_supersedes CHECK
        (revision > 0 AND supersedes IS NOT DISTINCT FROM nullif(revision - 1, 0)),
    CONSTRAINT restmemory_artifacts_predecessor FOREIGN KEY
        (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, supersedes)
        REFERENCES restmemory_artifacts
        (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, revision),
    CONSTRAINT restmemory_artifacts_binary CHECK (binary_sha256 ~ '^[0-9a-f]{64}$'),
    CONSTRAINT restmemory_artifacts_role CHECK (artifact_role IN (
        'camera', 'entity_list', 'local_player', 'root_transform', 'bone_transform',
        'bone_link', 'active_buffer_selector', 'transform_composition', 'visibility',
        'signature')),
    CONSTRAINT restmemory_artifacts_readiness CHECK (readiness IN (
        'implemented_but_live_unverified', 'validated', 'stale', 'retracted')),
    CONSTRAINT restmemory_artifacts_first CHECK (revision > 1 OR readiness <> 'retracted'),
    CONSTRAINT restmemory_artifacts_size CHECK (octet_length(envelope) <= 65536),
    CONSTRAINT restmemory_artifacts_hash CHECK
        (content_hash = encode(sha256(convert_to(envelope, 'UTF8')), 'hex')),
    -- The columns are only a copy of what is in the envelope.
    CONSTRAINT restmemory_artifacts_columns CHECK (envelope::jsonb @> jsonb_build_object(
        'game_slug', game_slug,
        'binary_sha256', binary_sha256,
        'module_name', module_name,
        'arch', arch,
        'artifact_role', artifact_role,
        'artifact_key', artifact_key,
        'revision', revision,
        'supersedes', supersedes,
        'readiness', readiness))
);

CREATE INDEX restmemory_artifacts_by_binary
    ON restmemory_artifacts (binary_sha256, artifact_role);

-- The highest revision of every slot. Its readiness is not looked at, because that could bring
-- back an older revision.
CREATE VIEW restmemory_heads AS
SELECT DISTINCT ON (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key) *
FROM restmemory_artifacts
ORDER BY game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, revision DESC;

-- The latest retraction of every slot that has one, also when a newer revision follows. It is
-- read from the history, so that the two can never disagree.
CREATE VIEW restmemory_current_retractions AS
SELECT DISTINCT ON (game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key) *
FROM restmemory_artifacts
WHERE readiness = 'retracted'
ORDER BY game_slug, binary_sha256, module_name, arch, artifact_role, artifact_key, revision DESC;

-- Signed snapshots. The sequence has no gaps: each needs the one before it.
CREATE TABLE restmemory_snapshots (
    sequence bigint PRIMARY KEY,
    previous_sequence bigint REFERENCES restmemory_snapshots (sequence),
    -- The exact text that the signature covers.
    manifest text NOT NULL,
    signature bytea NOT NULL,

    CONSTRAINT restmemory_snapshots_previous CHECK
        (sequence > 0 AND previous_sequence IS NOT DISTINCT FROM nullif(sequence - 1, 0)),
    CONSTRAINT restmemory_snapshots_signature CHECK (octet_length(signature) = 64)
);

-- One row, which every write locks. It is the only thing here that can change.
CREATE TABLE restmemory_control (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    publishing_paused boolean NOT NULL DEFAULT false
);
INSERT INTO restmemory_control DEFAULT VALUES;

CREATE FUNCTION restmemory_reject_change() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% on % is not allowed', TG_OP, TG_TABLE_NAME
        USING ERRCODE = 'restrict_violation';
END
$$;

-- For each statement, so that one that matches no row fails too.
CREATE TRIGGER restmemory_append_only
    BEFORE UPDATE OR DELETE OR TRUNCATE ON restmemory_artifacts
    FOR EACH STATEMENT EXECUTE FUNCTION restmemory_reject_change();
CREATE TRIGGER restmemory_append_only
    BEFORE UPDATE OR DELETE OR TRUNCATE ON restmemory_snapshots
    FOR EACH STATEMENT EXECUTE FUNCTION restmemory_reject_change();
CREATE TRIGGER restmemory_keep_row
    BEFORE DELETE OR TRUNCATE ON restmemory_control
    FOR EACH STATEMENT EXECUTE FUNCTION restmemory_reject_change();

-- Also in a session with session_replication_role = replica.
ALTER TABLE restmemory_artifacts ENABLE ALWAYS TRIGGER restmemory_append_only;
ALTER TABLE restmemory_snapshots ENABLE ALWAYS TRIGGER restmemory_append_only;
ALTER TABLE restmemory_control ENABLE ALWAYS TRIGGER restmemory_keep_row;
