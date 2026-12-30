-- What the server may do. It runs as the owner after every migration and restore.
-- A migration that adds a table has to add its rights here, or the update stops at the end.
BEGIN;

SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC, restmemory_app', current_database()) \gexec
SELECT format('GRANT CONNECT ON DATABASE %I TO restmemory_app', current_database()) \gexec
REVOKE ALL ON SCHEMA public FROM PUBLIC, restmemory_app;
GRANT USAGE ON SCHEMA public TO restmemory_app;
REVOKE ALL ON ALL TABLES IN SCHEMA public FROM PUBLIC, restmemory_app;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO restmemory_app;

GRANT SELECT ON restmemory_migrations, restmemory_heads, restmemory_current_retractions
    TO restmemory_app;
GRANT SELECT, INSERT ON restmemory_artifacts, restmemory_snapshots TO restmemory_app;
GRANT SELECT, UPDATE ON restmemory_control TO restmemory_app;
GRANT SELECT, INSERT, UPDATE (revoked) ON restmemory_installations TO restmemory_app;
GRANT SELECT, INSERT, DELETE ON restmemory_admissions TO restmemory_app;
GRANT SELECT, INSERT, DELETE, UPDATE (responded_at, bundle, bundle_sha256)
    ON restmemory_diagnostics TO restmemory_app;
GRANT SELECT, INSERT, DELETE, UPDATE (run_hash, last_seen, ended_at)
    ON restmemory_presence TO restmemory_app;

DO $$
DECLARE
    unlisted text;
BEGIN
    SELECT string_agg(relname, ', ' ORDER BY relname) INTO unlisted
    FROM pg_class
    WHERE relnamespace = 'public'::regnamespace
        AND relkind IN ('r', 'p', 'v', 'm', 'f')
        AND NOT has_any_column_privilege('restmemory_app', oid, 'SELECT');
    IF unlisted IS NOT NULL THEN
        RAISE EXCEPTION 'deploy/restmemory/grants.sql gives no rights on: %', unlisted;
    END IF;
END
$$;

COMMIT;
