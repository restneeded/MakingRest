-- Pseudonymous installations. There is nothing here about who or where one is, and no column
-- may be added that says so.
--
-- The role of the server needs, besides what 0001 lists:
--   SELECT, INSERT on restmemory_installations, and UPDATE on its column revoked,
--   SELECT, INSERT, DELETE on restmemory_admissions.

CREATE TABLE restmemory_installations (
    installation_id uuid PRIMARY KEY,
    -- The SHA-256 of the token. The token itself is never stored.
    token_hash bytea NOT NULL,
    revoked boolean NOT NULL DEFAULT false,

    CONSTRAINT restmemory_installations_token_hash CHECK (octet_length(token_hash) = 32)
);

-- One row for each submission that was admitted. It makes a nonce usable once, and the limits
-- count these rows. The server deletes those that are too old for either.
CREATE TABLE restmemory_admissions (
    installation_id uuid NOT NULL REFERENCES restmemory_installations,
    nonce bytea NOT NULL,
    -- The time of the server, in Unix seconds.
    admitted_at bigint NOT NULL,

    PRIMARY KEY (installation_id, nonce),
    CONSTRAINT restmemory_admissions_nonce CHECK (octet_length(nonce) = 16)
);

-- An installation can be revoked, also again, and nothing else about it can change.
CREATE FUNCTION restmemory_only_revoke() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.revoked AND NEW.installation_id = OLD.installation_id
        AND NEW.token_hash = OLD.token_hash THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'an installation can only be revoked'
        USING ERRCODE = 'restrict_violation';
END
$$;

CREATE TRIGGER restmemory_only_revoke
    BEFORE UPDATE ON restmemory_installations
    FOR EACH ROW EXECUTE FUNCTION restmemory_only_revoke();
ALTER TABLE restmemory_installations ENABLE ALWAYS TRIGGER restmemory_only_revoke;
