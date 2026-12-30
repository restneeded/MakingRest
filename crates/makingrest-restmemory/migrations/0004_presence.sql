-- The run that each installation was last heard from with. There is nothing here about what the
-- run does or who or where the installation is, and no column may be added that says so.
--
-- The role of the server needs, besides what 0001 to 0003 list:
--   SELECT, INSERT, DELETE on restmemory_presence,
--   and UPDATE on its columns run_hash, last_seen and ended_at.

CREATE TABLE restmemory_presence (
    -- The key, so that an installation has one current run at most.
    installation_id uuid PRIMARY KEY REFERENCES restmemory_installations,
    run_hash bytea NOT NULL,
    -- The times are those of the server, in Unix seconds.
    last_seen bigint NOT NULL,
    ended_at bigint,

    CONSTRAINT restmemory_presence_run_hash CHECK (octet_length(run_hash) = 32)
);
