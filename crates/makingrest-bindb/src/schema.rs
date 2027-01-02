//! Schema creation and migration for the binary DB.

use makingrest_wbcore::TypedFailure;
use rusqlite::Connection;

/// Schema version written by this build.
pub const SCHEMA_VERSION: i64 = 1;

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS binaries (
    binary_id TEXT PRIMARY KEY,
    path TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    arch TEXT,
    image_base INTEGER,
    pe_timestamp INTEGER,
    engine TEXT,
    anti_cheat TEXT,
    first_seen INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS facts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    binary_id TEXT NOT NULL REFERENCES binaries(binary_id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    key TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(binary_id, kind, key)
);
CREATE TABLE IF NOT EXISTS fact_revisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fact_id INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    value_json TEXT NOT NULL,
    status TEXT NOT NULL,
    confidence TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    carried_from TEXT,
    stale INTEGER NOT NULL DEFAULT 0,
    stale_reason TEXT,
    superseded_by INTEGER,
    UNIQUE(fact_id, revision)
);
CREATE TABLE IF NOT EXISTS fact_sources (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fact_id INTEGER NOT NULL REFERENCES facts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    tool TEXT NOT NULL,
    version TEXT NOT NULL,
    command TEXT,
    run_id TEXT,
    session_id TEXT,
    evidence TEXT,
    provenance TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS shared_artifacts (
    binary_sha256 TEXT NOT NULL,
    artifact_role TEXT NOT NULL,
    artifact_key TEXT NOT NULL,
    game_slug TEXT NOT NULL,
    module_name TEXT NOT NULL,
    arch TEXT NOT NULL,
    -- A snapshot can have an artifact and an older retraction of one slot.
    retraction INTEGER NOT NULL,
    envelope TEXT NOT NULL,
    PRIMARY KEY (binary_sha256, artifact_role, artifact_key, game_slug, module_name, arch, retraction)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS shared_retractions (
    binary_sha256 TEXT NOT NULL,
    artifact_role TEXT NOT NULL,
    artifact_key TEXT NOT NULL,
    game_slug TEXT NOT NULL,
    module_name TEXT NOT NULL,
    arch TEXT NOT NULL,
    envelope TEXT NOT NULL,
    PRIMARY KEY (binary_sha256, artifact_role, artifact_key, game_slug, module_name, arch)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_facts_binary_kind ON facts(binary_id, kind);
CREATE INDEX IF NOT EXISTS idx_revisions_fact ON fact_revisions(fact_id, revision);
CREATE INDEX IF NOT EXISTS idx_sources_fact ON fact_sources(fact_id, revision);
"#;

/// Creates tables and checks the schema version. A newer DB is a typed failure rather
/// than a destructive migration.
pub fn migrate(conn: &Connection) -> Result<(), TypedFailure> {
    let created = conn
        .execute_batch(SCHEMA_SQL)
        .and_then(|()| crate::registry::migrate(conn));
    created.map_err(|e| {
        TypedFailure::new(
            "DbSchemaFailed",
            format!("could not create the binary DB schema: {e}"),
            "check that the state folder is writable and the DB file is not corrupt",
        )
    })?;
    let found: i64 = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| {
                let text: String = r.get(0)?;
                Ok(text.parse::<i64>().unwrap_or(0))
            },
        )
        .unwrap_or(0);
    if found == 0 {
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
            [SCHEMA_VERSION.to_string()],
        )
        .map_err(|e| {
            TypedFailure::new(
                "DbSchemaFailed",
                format!("could not record the binary DB schema version: {e}"),
                "check that the state folder is writable",
            )
        })?;
    } else if found > SCHEMA_VERSION {
        return Err(too_new(found));
    }
    Ok(())
}

/// Checks the schema version without writing.
pub(crate) fn check(conn: &Connection) -> Result<(), TypedFailure> {
    let found: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| {
            TypedFailure::new(
                "DbSchemaFailed",
                format!("could not read the binary DB schema version: {e}"),
                "check that the DB file is a MakingRest binary DB and not corrupt",
            )
        })?;
    match found.parse::<i64>() {
        Ok(found) if found > SCHEMA_VERSION => Err(too_new(found)),
        _ => Ok(()),
    }
}

fn too_new(found: i64) -> TypedFailure {
    TypedFailure::new(
        "DbSchemaTooNew",
        format!("binary DB schema {found} is newer than supported {SCHEMA_VERSION}"),
        "update MakingRest; older builds will not open this DB",
    )
}
