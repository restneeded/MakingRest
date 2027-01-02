//! The SQLite store handle and high-level operations.

use crate::facts;
use crate::projection;
use crate::registry;
use crate::restmemory::{ArtifactEnvelope, ArtifactRole};
use crate::schema;
use makingrest_wbcore::TypedFailure;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

const INSTALLATION_KEY: &str = "shared_installation";

/// The binary DB. Cheap to open; migrations run on open.
pub struct BinaryDb {
    conn: Connection,
}

fn carry_key(binary_id: &str) -> String {
    format!("carried_to:{binary_id}")
}

impl BinaryDb {
    pub fn open(path: &Path) -> Result<Self, TypedFailure> {
        Ok(Self {
            conn: facts::open_conn(path)?,
        })
    }

    /// Opens an existing DB for reading only, or gives `None` when there is none at `path`.
    /// It never creates or migrates one, so a DB without a schema is a failure.
    pub fn open_read_only(path: &Path) -> Result<Option<Self>, TypedFailure> {
        let Some(conn) = facts::open_read_only(path)? else {
            return Ok(None);
        };
        schema::check(&conn)?;
        Ok(Some(Self { conn }))
    }

    pub fn open_in_memory() -> Result<Self, TypedFailure> {
        let conn = Connection::open_in_memory().map_err(|e| {
            TypedFailure::new(
                "DbOpenFailed",
                format!("could not open in-memory binary DB: {e}"),
                "report this as a bug",
            )
        })?;
        schema::migrate(&conn)?;
        Ok(Self { conn })
    }

    /// Wraps an already-open connection (for tests or tools that need the raw handle).
    pub fn from_connection(conn: Connection) -> Result<Self, TypedFailure> {
        schema::migrate(&conn)?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn upsert_binary(&self, row: &facts::BinaryRow) -> Result<(), TypedFailure> {
        facts::upsert_binary(&self.conn, row)
    }

    pub fn record_fact(
        &mut self,
        write: &facts::FactWrite,
    ) -> Result<facts::FactRecord, TypedFailure> {
        facts::record_fact(&mut self.conn, write)
    }

    /// Records every fact in one transaction, or none of them when any write fails.
    pub fn record_facts(
        &mut self,
        writes: &[facts::FactWrite],
    ) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        facts::record_facts(&mut self.conn, writes)
    }

    /// The current facts of a binary, with the usable shared artifacts of the cached snapshot
    /// as confirmed facts. Those have a negative id and no source, and are not stored. A local
    /// fact is replaced by the shared one, and is stale when that is withdrawn.
    pub fn facts(&self, binary_id: &str) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        projection::facts(&self.conn, binary_id, None)
    }

    /// Those of [`Self::facts`] that are of one kind.
    pub fn facts_of_kind(
        &self,
        binary_id: &str,
        kind: &str,
    ) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        projection::facts(&self.conn, binary_id, Some(kind))
    }

    /// The newest revision `run_id` wrote of each fact, even when a later revision is
    /// current now. Read only: the binary DB never writes a source while it is only being
    /// looked at.
    pub fn facts_for_run(&self, run_id: &str) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        facts::facts_for_run(&self.conn, run_id)
    }

    /// Confirms, refutes, or marks stale the current revision of a fact.
    pub fn update_fact_status(&mut self, fact_id: i64, op: &str) -> Result<(), TypedFailure> {
        facts::update_fact_status(&mut self.conn, fact_id, op)
    }

    pub fn find_fact(
        &self,
        binary_id: &str,
        kind: &str,
        key: &str,
    ) -> Result<Option<facts::FactRecord>, TypedFailure> {
        facts::find_fact(&self.conn, binary_id, kind, key)
    }

    pub fn fact_by_id(&self, id: i64) -> Result<Option<facts::FactRecord>, TypedFailure> {
        facts::fact_by_id(&self.conn, id)
    }

    pub fn explain(&self, fact_id: i64) -> Result<facts::Explain, TypedFailure> {
        facts::explain(&self.conn, fact_id)
    }

    pub fn mark_stale(&self, fact_id: i64, reason: &str) -> Result<(), TypedFailure> {
        facts::mark_stale(&self.conn, fact_id, reason)
    }

    pub fn stale_facts(&self) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        facts::stale_facts(&self.conn)
    }

    pub fn brief(
        &self,
        binary_id: Option<&str>,
        goal: Option<&str>,
        max_bytes: usize,
    ) -> Result<String, TypedFailure> {
        crate::brief::brief(&self.conn, binary_id, goal, max_bytes)
    }

    /// Which visual data of a binary can be read, and what `feature` or a later one that the
    /// recipe has a role of still needs.
    pub fn visual_status(
        &self,
        binary_id: &str,
        feature: crate::visual::Feature,
    ) -> Result<crate::visual::VisualStatus, TypedFailure> {
        crate::visual::visual_status(&self.conn, binary_id, feature)
    }

    /// Binds visual roles to stored facts, all of them or none. `true` is for a role that
    /// was confirmed.
    pub fn bind_visual_roles(
        &mut self,
        binary_id: &str,
        bindings: Vec<(crate::visual::RoleBinding, bool)>,
        source: &makingrest_wbcore::Source,
    ) -> Result<(Vec<facts::FactRecord>, crate::visual::VisualStatus), TypedFailure> {
        crate::visual::bind_roles(&mut self.conn, binary_id, bindings, source)
    }

    pub fn find(
        &self,
        kind: Option<&str>,
        query: &str,
    ) -> Result<Vec<facts::FactRecord>, TypedFailure> {
        crate::query::find(&self.conn, kind, query)
    }

    pub fn export_jsonl(&self) -> Result<String, TypedFailure> {
        crate::export::export_jsonl(&self.conn)
    }

    pub fn import_jsonl(
        &mut self,
        text: &str,
    ) -> Result<crate::export::ImportReport, TypedFailure> {
        crate::export::import_jsonl(&mut self.conn, text)
    }

    /// The cached shared snapshot: its sequence and every envelope it was stored with, also
    /// the retractions. The sequence is 0 when there is none.
    pub fn load_shared_snapshot(&self) -> Result<(u64, Vec<ArtifactEnvelope>), TypedFailure> {
        crate::shared::load(&self.conn)
    }

    /// Replaces the cached shared snapshot and its sequence, or changes nothing on a failure.
    /// The caller must have verified the snapshot.
    ///
    /// An older sequence is refused, and so is the cached one with other envelopes. A slot can
    /// have one artifact and one retraction. A retraction stays known to
    /// [`crate::restmemory::local_artifacts`] when a later snapshot leaves it out.
    pub fn replace_shared_snapshot(
        &mut self,
        sequence: u64,
        envelopes: &[ArtifactEnvelope],
    ) -> Result<(), TypedFailure> {
        crate::shared::replace(&mut self.conn, sequence, envelopes)
    }

    /// The envelopes of the cached snapshot for exactly this binary, whatever their readiness
    /// and validity: which of them can be used is for
    /// [`crate::restmemory::local_artifacts`] to say.
    pub fn shared_artifacts(
        &self,
        binary_sha256: &str,
        role: Option<ArtifactRole>,
    ) -> Result<Vec<ArtifactEnvelope>, TypedFailure> {
        crate::shared::artifacts(&self.conn, binary_sha256, role)
    }

    /// The text that [`Self::set_shared_installation`] stored. It has a secret, so it must not
    /// be shown or logged. No export has it.
    pub fn shared_installation(&self) -> Result<Option<String>, TypedFailure> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![INSTALLATION_KEY],
                |r| r.get(0),
            )
            .optional()
            .map_err(facts::db_err("read shared installation"))
    }

    /// Stores the credentials of this installation for the shared memory, in place of the ones
    /// before. What the text looks like is up to the client that sends them.
    pub fn set_shared_installation(&mut self, text: &str) -> Result<(), TypedFailure> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                params![INSTALLATION_KEY, text],
            )
            .map_err(facts::db_err("write shared installation"))?;
        Ok(())
    }

    /// Stores an artifact and its graph, or nothing on a failure. One that is already stored is
    /// left as it is, with the context and validations of its first import.
    pub fn registry_import(
        &mut self,
        import: &registry::ArtifactImport,
    ) -> Result<registry::ImportOutcome, TypedFailure> {
        registry::import(&mut self.conn, import)
    }

    /// Appends a validation to an artifact and gives its status with it.
    pub fn registry_validate(
        &mut self,
        artifact_id: &str,
        validation: &registry::Validation,
    ) -> Result<registry::ArtifactStatus, TypedFailure> {
        registry::validate(&mut self.conn, artifact_id, validation)
    }

    /// The artifacts that match `filter`, in the order they were imported. Like the other reads
    /// of the registry, it finds nothing in an older DB that was opened for reading only.
    pub fn registry_status(
        &self,
        filter: &registry::ArtifactFilter,
        page: registry::Page,
    ) -> Result<registry::Paged<registry::ArtifactStatus>, TypedFailure> {
        registry::status(&self.conn, filter, page)
    }

    /// One artifact with its dependencies and diagnostics, or `None` when it is not stored.
    pub fn registry_artifact(
        &self,
        artifact_id: &str,
    ) -> Result<Option<registry::ArtifactDetail>, TypedFailure> {
        registry::artifact(&self.conn, artifact_id)
    }

    /// The nodes of an artifact in the order of their keys. An artifact that is not stored has
    /// none: [`Self::registry_artifact`] tells it from one with an empty graph.
    pub fn registry_nodes(
        &self,
        artifact_id: &str,
        filter: &registry::NodeFilter,
        page: registry::Page,
    ) -> Result<registry::Paged<registry::NodeRecord>, TypedFailure> {
        registry::nodes(&self.conn, artifact_id, filter, page)
    }

    /// The edges of an artifact in the order of their `from` key, kind, ordinal, and `to` key.
    pub fn registry_edges(
        &self,
        artifact_id: &str,
        filter: &registry::EdgeFilter,
        page: registry::Page,
    ) -> Result<registry::Paged<registry::EdgeRecord>, TypedFailure> {
        registry::edges(&self.conn, artifact_id, filter, page)
    }

    /// Every validation of an artifact, oldest first.
    pub fn registry_validations(
        &self,
        artifact_id: &str,
        page: registry::Page,
    ) -> Result<registry::Paged<registry::ValidationRecord>, TypedFailure> {
        registry::validations(&self.conn, artifact_id, page)
    }

    pub fn stats(&self) -> Result<crate::stats::DbStats, TypedFailure> {
        crate::stats::stats(&self.conn)
    }

    /// Deletes a binary and its facts. The artifacts of the registry stay.
    pub fn delete_binary(&mut self, binary_id: &str) -> Result<(), TypedFailure> {
        self.conn
            .execute(
                "DELETE FROM binaries WHERE binary_id = ?1",
                params![binary_id],
            )
            .map_err(facts::db_err("delete binary"))?;
        self.conn
            .execute(
                "DELETE FROM meta WHERE key = ?1",
                params![carry_key(binary_id)],
            )
            .map_err(facts::db_err("delete carry mark"))?;
        Ok(())
    }

    /// What a carry from `binary_id` would bring now. It is another one after any write to
    /// that binary's facts, or when other signatures of it are shared.
    pub fn carry_mark(&self, binary_id: &str) -> Result<String, TypedFailure> {
        let revision: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(r.id), 0) FROM fact_revisions r
                 JOIN facts f ON f.id = r.fact_id WHERE f.binary_id = ?1",
                params![binary_id],
                |r| r.get(0),
            )
            .map_err(facts::db_err("read carry mark"))?;
        let shared = projection::signature_mark(&self.conn, binary_id)?;
        let shared = shared.map(|mark| format!(":{mark}")).unwrap_or_default();
        Ok(format!("{binary_id}:{revision}{shared}"))
    }

    /// The mark of the last carry to `binary_id` that ran to its end. A carry that failed
    /// leaves none, so it runs again.
    pub fn finished_carry(&self, binary_id: &str) -> Result<Option<String>, TypedFailure> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![carry_key(binary_id)],
                |r| r.get(0),
            )
            .optional()
            .map_err(facts::db_err("read finished carry"))
    }

    pub fn set_finished_carry(&self, binary_id: &str, mark: &str) -> Result<(), TypedFailure> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
                params![carry_key(binary_id), mark],
            )
            .map_err(facts::db_err("write finished carry"))?;
        Ok(())
    }

    /// Registers engine/anti-cheat facts as metadata on the binary row (independent
    /// columns; neither implies the other).
    pub fn set_binary_facts(
        &self,
        binary_id: &str,
        engine: Option<&str>,
        anti_cheat: Option<&str>,
    ) -> Result<(), TypedFailure> {
        self.conn
            .execute(
                "UPDATE binaries SET engine = COALESCE(?2, engine), anti_cheat = COALESCE(?3, anti_cheat), updated_at = ?4 WHERE binary_id = ?1",
                params![
                    binary_id,
                    engine,
                    anti_cheat,
                    makingrest_wbcore::error::now_ms() as i64
                ],
            )
            .map_err(facts::db_err("set binary facts"))?;
        Ok(())
    }

    pub fn binaries(&self) -> Result<Vec<facts::BinaryRow>, TypedFailure> {
        let mut stmt = self
            .conn
            .prepare("SELECT binary_id, path, size, arch, image_base, pe_timestamp, engine, anti_cheat, first_seen, updated_at FROM binaries ORDER BY first_seen DESC")
            .map_err(facts::db_err("prepare binaries"))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(facts::BinaryRow {
                    binary_id: r.get(0)?,
                    path: r.get(1)?,
                    size: r.get::<_, i64>(2)? as u64,
                    arch: r.get(3)?,
                    image_base: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                    pe_timestamp: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                    engine: r.get(6)?,
                    anti_cheat: r.get(7)?,
                    first_seen: r.get::<_, i64>(8)? as u64,
                    updated_at: r.get::<_, i64>(9)? as u64,
                })
            })
            .map_err(facts::db_err("query binaries"))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(facts::db_err("read binary"))?);
        }
        Ok(out)
    }
}
