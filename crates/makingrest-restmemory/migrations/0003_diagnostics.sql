-- The mailbox for diagnostics. A row is a request to one installation and, once that answered,
-- its bundle. There is nothing here about who or where an installation is, and no column may be
-- added that says so or that repeats something from inside a bundle.
--
-- The role of the server needs, besides what 0001 and 0002 list:
--   SELECT, INSERT, DELETE on restmemory_diagnostics,
--   and UPDATE on its columns responded_at, bundle and bundle_sha256.

CREATE TABLE restmemory_diagnostics (
    request_id uuid PRIMARY KEY,
    installation_id uuid NOT NULL REFERENCES restmemory_installations,
    run_hash bytea,
    -- The times are those of the server, in Unix seconds.
    created_at bigint NOT NULL,
    expires_at bigint NOT NULL,
    responded_at bigint,
    bundle bytea,
    bundle_sha256 bytea,

    CONSTRAINT restmemory_diagnostics_run_hash CHECK (octet_length(run_hash) = 32),
    CONSTRAINT restmemory_diagnostics_ttl
        CHECK (expires_at > created_at AND expires_at - created_at <= 900),
    CONSTRAINT restmemory_diagnostics_response
        CHECK (num_nonnulls(responded_at, bundle, bundle_sha256) IN (0, 3)),
    CONSTRAINT restmemory_diagnostics_in_time CHECK (responded_at < expires_at),
    CONSTRAINT restmemory_diagnostics_size CHECK (octet_length(bundle) BETWEEN 1 AND 262144),
    CONSTRAINT restmemory_diagnostics_hash CHECK (bundle_sha256 = sha256(bundle))
);

CREATE INDEX restmemory_diagnostics_pending
    ON restmemory_diagnostics (installation_id, created_at, request_id)
    WHERE responded_at IS NULL;
-- For deleting what is too old.
CREATE INDEX restmemory_diagnostics_age
    ON restmemory_diagnostics ((coalesce(responded_at, expires_at)));

-- A request can be answered once, and nothing else about it can change.
CREATE FUNCTION restmemory_only_respond() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.responded_at IS NULL AND NEW.responded_at IS NOT NULL
        AND NEW.request_id = OLD.request_id
        AND NEW.installation_id = OLD.installation_id
        AND NEW.run_hash IS NOT DISTINCT FROM OLD.run_hash
        AND NEW.created_at = OLD.created_at
        AND NEW.expires_at = OLD.expires_at THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'a diagnostics request can only be answered once'
        USING ERRCODE = 'restrict_violation';
END
$$;

CREATE TRIGGER restmemory_only_respond
    BEFORE UPDATE ON restmemory_diagnostics
    FOR EACH ROW EXECUTE FUNCTION restmemory_only_respond();
ALTER TABLE restmemory_diagnostics ENABLE ALWAYS TRIGGER restmemory_only_respond;
