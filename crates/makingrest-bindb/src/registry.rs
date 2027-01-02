//! The registry of imported artifacts: where each one is from, what it describes, and its
//! semantic graph.
//!
//! An artifact is immutable, and its id is a digest of its identity, source, adapter,
//! dependencies, diagnostics, and graph. So the same import is stored once, and any other one
//! is another artifact. When and in which run it was imported is not part of the id: the first
//! import is the one that is kept. What was found out about an artifact later is appended as a
//! validation. Importing proves nothing about a running game.
//!
//! No table refers to `binaries`, so an artifact outlives the binary it was made for.

use crate::facts::db_err;
use crate::restmemory::is_sha256;
use crate::shared::read_transaction;
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, now_ms};
use rusqlite::types::{Type, Value};
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

pub const MAX_NODES: usize = 250_000;
pub const MAX_EDGES: usize = 1_000_000;
pub const MAX_DIAGNOSTICS: usize = 256;
pub const MAX_DEPENDENCIES: usize = 256;
pub const MAX_NODE_TRANSFORMS: usize = 8;
/// The most the properties of one node can take as JSON without spaces, in UTF-8 bytes.
pub const MAX_PROPERTY_BYTES: usize = 16 * 1024;
/// The most the properties of all nodes of an artifact can take together, counted like
/// [`MAX_PROPERTY_BYTES`]. A node without properties counts as the 2 bytes of `{}`.
pub const MAX_ARTIFACT_PROPERTY_BYTES: usize = 64 * 1024 * 1024;
/// How many arrays and objects of a property can be inside each other.
pub const MAX_PROPERTY_DEPTH: usize = 16;
/// The most rows one page can have.
pub const MAX_INSPECT: usize = 200;
/// The longest any single text can be, in UTF-8 bytes.
pub const MAX_TEXT_BYTES: usize = 1024;

const INVALID: &str = "RegistryArtifactInvalid";

const TABLES: [&str; 7] = [
    "registry_artifacts",
    "registry_dependencies",
    "registry_nodes",
    "registry_transforms",
    "registry_edges",
    "registry_diagnostics",
    "registry_validations",
];

// The row of an artifact is written last, which seals it: the triggers then refuse any more
// rows of it. That needs the references to it to be deferred.
const TABLES_SQL: &str = "
CREATE TABLE IF NOT EXISTS registry_artifacts (
    id INTEGER PRIMARY KEY,
    artifact_id TEXT NOT NULL UNIQUE,
    graph_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    game TEXT NOT NULL,
    module TEXT,
    binary_sha256 TEXT,
    build TEXT,
    asset TEXT,
    source_tool TEXT NOT NULL,
    source_version TEXT NOT NULL,
    source_commit TEXT,
    source_sha256 TEXT NOT NULL,
    source_name TEXT NOT NULL,
    source_bytes INTEGER NOT NULL,
    adapter TEXT NOT NULL,
    adapter_version TEXT NOT NULL,
    imported_at INTEGER NOT NULL,
    run_id TEXT,
    session_id TEXT,
    node_count INTEGER NOT NULL,
    edge_count INTEGER NOT NULL,
    diagnostic_count INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS registry_dependencies (
    artifact INTEGER NOT NULL REFERENCES registry_artifacts(id) DEFERRABLE INITIALLY DEFERRED,
    role TEXT NOT NULL,
    depends_on INTEGER NOT NULL REFERENCES registry_artifacts(id),
    PRIMARY KEY (artifact, role, depends_on)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registry_nodes (
    artifact INTEGER NOT NULL REFERENCES registry_artifacts(id) DEFERRABLE INITIALLY DEFERRED,
    position INTEGER NOT NULL,
    node_key TEXT NOT NULL,
    class TEXT NOT NULL,
    name TEXT NOT NULL,
    -- A JSON object without spaces, with the keys of every object in order.
    properties TEXT NOT NULL,
    PRIMARY KEY (artifact, position),
    UNIQUE (artifact, node_key)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registry_transforms (
    artifact INTEGER NOT NULL,
    node INTEGER NOT NULL,
    name TEXT NOT NULL,
    space TEXT NOT NULL,
    -- 12 little-endian f64. A REAL column would not keep a negative zero.
    matrix BLOB NOT NULL CHECK (length(matrix) = 96),
    PRIMARY KEY (artifact, node, name),
    FOREIGN KEY (artifact, node) REFERENCES registry_nodes(artifact, position)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registry_edges (
    artifact INTEGER NOT NULL,
    position INTEGER NOT NULL,
    from_node INTEGER NOT NULL,
    kind TEXT NOT NULL,
    to_node INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    PRIMARY KEY (artifact, position),
    FOREIGN KEY (artifact, from_node) REFERENCES registry_nodes(artifact, position),
    FOREIGN KEY (artifact, to_node) REFERENCES registry_nodes(artifact, position)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registry_diagnostics (
    artifact INTEGER NOT NULL REFERENCES registry_artifacts(id) DEFERRABLE INITIALLY DEFERRED,
    position INTEGER NOT NULL,
    severity TEXT NOT NULL,
    code TEXT NOT NULL,
    message TEXT NOT NULL,
    subject TEXT,
    PRIMARY KEY (artifact, position)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS registry_validations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    artifact INTEGER NOT NULL REFERENCES registry_artifacts(id) DEFERRABLE INITIALLY DEFERRED,
    check_name TEXT NOT NULL,
    outcome TEXT NOT NULL,
    tool TEXT NOT NULL,
    tool_version TEXT NOT NULL,
    binary_sha256 TEXT,
    evidence_sha256 TEXT,
    detail TEXT,
    run_id TEXT,
    session_id TEXT,
    at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_registry_artifacts_game ON registry_artifacts(game);
CREATE INDEX IF NOT EXISTS idx_registry_artifacts_binary ON registry_artifacts(binary_sha256);
CREATE INDEX IF NOT EXISTS idx_registry_edges_from ON registry_edges(artifact, from_node, position);
CREATE INDEX IF NOT EXISTS idx_registry_edges_to ON registry_edges(artifact, to_node, position);
CREATE INDEX IF NOT EXISTS idx_registry_validations_check
    ON registry_validations(artifact, check_name, id);
";

/// Adds the tables and triggers that are missing.
pub(crate) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let mut sql = String::from(TABLES_SQL);
    for table in TABLES {
        for op in ["UPDATE", "DELETE"] {
            sql.push_str(&format!(
                "CREATE TRIGGER IF NOT EXISTS {table}_no_{op} BEFORE {op} ON {table}
                 BEGIN SELECT RAISE(ABORT, '{table} is append-only'); END;\n"
            ));
        }
        // `INSERT OR REPLACE` deletes without a delete trigger, so inserts are checked too.
        let taken = match table {
            "registry_artifacts" => {
                "registry_artifacts WHERE id = NEW.id OR artifact_id = NEW.artifact_id"
            }
            "registry_validations" => "registry_validations WHERE id = NEW.id",
            _ => "registry_artifacts WHERE id = NEW.artifact",
        };
        sql.push_str(&format!(
            "CREATE TRIGGER IF NOT EXISTS {table}_sealed BEFORE INSERT ON {table}
             WHEN EXISTS (SELECT 1 FROM {taken})
             BEGIN SELECT RAISE(ABORT, '{table} is immutable'); END;\n"
        ));
    }
    conn.execute_batch(&sql)
}

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name { $($(#[$doc])* #[serde(rename = $text)] $variant),+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = TypedFailure;

            fn from_str(text: &str) -> Result<Self, TypedFailure> {
                Self::ALL.iter().copied().find(|v| v.as_str() == text).ok_or_else(|| {
                    TypedFailure::invalid_argument(
                        concat!("unknown ", stringify!($name)),
                        concat!("use one of:", $(" ", $text),+),
                    )
                })
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(
                value: rusqlite::types::ValueRef<'_>,
            ) -> rusqlite::types::FromSqlResult<Self> {
                value.as_str()?.parse().map_err(|e: TypedFailure| {
                    rusqlite::types::FromSqlError::Other(e.message.into())
                })
            }
        }
    };
}

text_enum! {
    /// What a validation is about. The first three say what an import is, the others what was
    /// shown about it later.
    Check {
        GeneratedLayout = "generated_layout",
        ImportedCandidate = "imported_candidate",
        AssetTopology = "asset_topology",
        /// A root of it was followed in the running game.
        LiveRoot = "live_root",
        /// Its transforms were compared with the running game.
        Transform = "transform",
        /// It still belongs to the current build. The artifact is stale when this failed.
        Freshness = "freshness",
    }
}

text_enum! {
    Outcome {
        Pending = "pending",
        Passed = "passed",
        Failed = "failed",
        Unsupported = "unsupported",
    }
}

text_enum! {
    Severity {
        Info = "info",
        Warning = "warning",
        Error = "error",
    }
}

text_enum! {
    /// What the translation and axes of a transform are relative to.
    Space {
        World = "world",
        Model = "model",
        Parent = "parent",
        /// The source does not say.
        Unknown = "unknown",
    }
}

/// What an artifact describes. It needs a build, a binary, or an asset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactIdentity {
    /// The type of artifact, such as `roblox_place`.
    pub kind: String,
    pub game: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_sha256: Option<String>,
    /// The build as the game names it, with its channel when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
}

/// The file that was imported and the tool that made it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactSource {
    pub tool: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// SHA-256 of the whole file.
    pub sha256: String,
    /// The file name without its folder.
    pub name: String,
    pub bytes: u64,
}

/// What read the file into a graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub name: String,
    pub version: String,
}

/// When and where an import ran. It is not part of the artifact's id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportContext {
    /// Unix milliseconds, or 0 for now.
    #[serde(default)]
    pub imported_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Another artifact of the registry that this one was made with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    pub role: String,
    pub artifact_id: String,
}

/// A named affine transform of a node. `matrix` has the three rows of a 3x4 matrix for column
/// vectors, so the translation is at 3, 7, and 11.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transform {
    pub name: String,
    pub space: Space,
    pub matrix: [f64; 12],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// What the source identifies the node by. It is unique in the artifact.
    pub key: String,
    pub class: String,
    /// It can be empty and need not be unique.
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transforms: Vec<Transform>,
    /// What else the source says about the node, such as an offset, a size, an RVA, or a
    /// confidence. Together they take up to [`MAX_PROPERTY_BYTES`], and each name and text has
    /// the limit of [`MAX_TEXT_BYTES`]. `1` and `1.0` are different values.
    ///
    /// A null is refused at any depth, because `serde_json` makes one of a number that is not
    /// finite. Leave out what is not known.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, Json>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    /// The key of a node.
    pub from: String,
    pub kind: String,
    /// The key of a node.
    pub to: String,
    /// The place among edges of one kind, such as that of a child. The order of the edges in
    /// an import is not kept.
    #[serde(default)]
    pub ordinal: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    /// What it is about. This can be something the graph has no node of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// A validation to append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validation {
    pub check: Check,
    pub outcome: Outcome,
    pub tool: String,
    pub tool_version: String,
    /// The binary it was checked against. A passed [`Check::LiveRoot`] or
    /// [`Check::Transform`] needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Unix milliseconds, or 0 for now.
    #[serde(default)]
    pub at: u64,
}

/// Everything an adapter has to give for one artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactImport {
    pub identity: ArtifactIdentity,
    pub source: ArtifactSource,
    pub adapter: Adapter,
    #[serde(default)]
    pub context: ImportContext,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    #[serde(default)]
    pub diagnostics: Vec<Diagnostic>,
    /// The first validations, at least one of which passed and says what the import is. They
    /// are not part of the id, and are not appended again when it is already stored.
    pub validations: Vec<Validation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOutcome {
    pub artifact_id: String,
    pub graph_id: String,
    /// False when the artifact was already stored. Nothing was changed then.
    pub created: bool,
}

/// A stored artifact without its graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    /// Where it is in the registry, for [`Page::after`].
    pub position: u64,
    pub artifact_id: String,
    pub graph_id: String,
    pub identity: ArtifactIdentity,
    pub source: ArtifactSource,
    pub adapter: Adapter,
    /// Of the first import.
    pub context: ImportContext,
    pub node_count: u64,
    pub edge_count: u64,
    pub diagnostic_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactStatus {
    pub artifact: ArtifactRecord,
    /// The latest outcome of every check that has one.
    pub checks: BTreeMap<Check, Outcome>,
    pub stale: bool,
}

impl ArtifactStatus {
    /// Whether the latest `check` passed and the artifact is not stale.
    pub fn holds(&self, check: Check) -> bool {
        !self.stale && self.checks.get(&check) == Some(&Outcome::Passed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactDetail {
    pub status: ArtifactStatus,
    pub dependencies: Vec<Dependency>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub position: u64,
    pub node: Node,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeRecord {
    pub position: u64,
    pub edge: Edge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationRecord {
    pub position: u64,
    pub validation: Validation,
}

/// Which rows to read: up to `limit` of those after the position `after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub after: u64,
    /// 1 to [`MAX_INSPECT`].
    pub limit: usize,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            after: 0,
            limit: 50,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paged<T> {
    pub items: Vec<T>,
    /// The `after` of the next page, or `None` when this is the last one.
    pub next: Option<u64>,
}

/// Exact matches. An empty filter matches every artifact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArtifactFilter {
    pub kind: Option<String>,
    pub game: Option<String>,
    pub module: Option<String>,
    pub binary_sha256: Option<String>,
    pub build: Option<String>,
    pub asset: Option<String>,
    pub source_tool: Option<String>,
    pub source_sha256: Option<String>,
    pub run_id: Option<String>,
    /// The latest outcome of a check.
    pub check: Option<(Check, Outcome)>,
    pub stale: Option<bool>,
}

/// Exact matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodeFilter {
    pub key: Option<String>,
    pub class: Option<String>,
    pub name: Option<String>,
}

/// Exact matches. `from` and `to` are node keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EdgeFilter {
    pub from: Option<String>,
    pub to: Option<String>,
    pub kind: Option<String>,
}

fn invalid(message: impl Into<String>) -> TypedFailure {
    TypedFailure::new(
        INVALID,
        message,
        "correct what the adapter gives; the registry was not changed",
    )
}

/// The failures do not repeat the text, which is untrusted.
fn bounded(what: &str, text: &str) -> Result<(), TypedFailure> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(invalid(format!(
            "{what} is longer than {MAX_TEXT_BYTES} bytes"
        )));
    }
    Ok(())
}

fn required(what: &str, text: &str) -> Result<(), TypedFailure> {
    if text.trim().is_empty() {
        return Err(invalid(format!("{what} is empty")));
    }
    bounded(what, text)
}

fn optional(what: &str, text: &Option<String>) -> Result<(), TypedFailure> {
    text.as_ref().map_or(Ok(()), |text| required(what, text))
}

fn sha256(what: &str, text: &str) -> Result<(), TypedFailure> {
    if !is_sha256(text) {
        return Err(invalid(format!("{what} is not a lowercase SHA-256")));
    }
    Ok(())
}

fn at_most(what: &str, count: usize, limit: usize) -> Result<(), TypedFailure> {
    if count > limit {
        return Err(invalid(format!(
            "{count} {what} are more than the limit of {limit}"
        )));
    }
    Ok(())
}

fn integer(what: &str, value: u64) -> Result<i64, TypedFailure> {
    i64::try_from(value).map_err(|_| invalid(format!("{what} is too large")))
}

/// Unix milliseconds to store, where 0 is now. The value was checked with [`integer`].
fn stored_time(value: u64) -> i64 {
    (if value == 0 { now_ms() } else { value }) as i64
}

/// A digest of values that cannot run into each other: every text has its length before it.
struct Canonical(Sha256);

impl Canonical {
    fn new(domain: &str) -> Self {
        let mut out = Self(Sha256::new());
        out.text(domain);
        out
    }

    fn number(&mut self, value: u64) {
        self.0.update(value.to_le_bytes());
    }

    fn text(&mut self, text: &str) {
        self.number(text.len() as u64);
        self.0.update(text.as_bytes());
    }

    fn option(&mut self, text: &Option<String>) {
        self.number(text.is_some().into());
        if let Some(text) = text {
            self.text(text);
        }
    }

    fn finish(self) -> String {
        hex(&self.0.finalize())
    }
}

/// Appends `value` to `out` as JSON without spaces. The keys are sorted here, because the order
/// of a `serde_json` object depends on the features of the build.
fn write_json(out: &mut String, value: &Json, depth: usize) -> Result<(), TypedFailure> {
    match value {
        Json::Null => {
            return Err(invalid(
                "a property has a null, which a number that is not finite also becomes",
            ));
        }
        Json::Bool(_) | Json::Number(_) => out.push_str(&value.to_string()),
        Json::String(text) => {
            bounded("a property text", text)?;
            out.push_str(&value.to_string());
        }
        Json::Array(_) | Json::Object(_) if depth == MAX_PROPERTY_DEPTH => {
            return Err(invalid(format!(
                "a property is nested more than {MAX_PROPERTY_DEPTH} deep"
            )));
        }
        Json::Array(items) => {
            out.push('[');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_json(out, item, depth + 1)?;
            }
            out.push(']');
        }
        Json::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by_key(|&(name, _)| name);
            write_object(out, entries, depth + 1)?;
        }
    }
    // Checked after every value, so a huge one is not written out first.
    if out.len() > MAX_PROPERTY_BYTES {
        return Err(invalid(format!(
            "the properties of a node are longer than {MAX_PROPERTY_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Appends an object whose `entries` are in order. Its values are at `depth`.
fn write_object<'a>(
    out: &mut String,
    entries: impl IntoIterator<Item = (&'a String, &'a Json)>,
    depth: usize,
) -> Result<(), TypedFailure> {
    out.push('{');
    for (at, (name, value)) in entries.into_iter().enumerate() {
        required("a property name", name)?;
        if at > 0 {
            out.push(',');
        }
        out.push_str(&Json::from(name.as_str()).to_string());
        out.push(':');
        write_json(out, value, depth)?;
    }
    out.push('}');
    Ok(())
}

fn canonical_properties(properties: &BTreeMap<String, Json>) -> Result<String, TypedFailure> {
    let mut out = String::new();
    write_object(&mut out, properties, 0)?;
    // The last brace comes after the last check.
    if out.len() > MAX_PROPERTY_BYTES {
        return Err(invalid(format!(
            "the properties of a node are longer than {MAX_PROPERTY_BYTES} bytes"
        )));
    }
    Ok(out)
}

/// A checked node with its transforms in order and its properties as canonical JSON.
struct PreparedNode<'a> {
    node: &'a Node,
    transforms: Vec<&'a Transform>,
    properties: String,
}

/// A checked import in the order it is stored in. The position of a node or edge is its index
/// plus 1.
struct Prepared<'a> {
    nodes: Vec<PreparedNode<'a>>,
    /// From, kind, to, and ordinal, with the positions of the nodes.
    edges: Vec<(i64, &'a str, i64, u32)>,
    dependencies: Vec<&'a Dependency>,
    graph_id: String,
    artifact_id: String,
}

fn prepare(import: &ArtifactImport) -> Result<Prepared<'_>, TypedFailure> {
    at_most("nodes", import.nodes.len(), MAX_NODES)?;
    at_most("edges", import.edges.len(), MAX_EDGES)?;
    at_most("diagnostics", import.diagnostics.len(), MAX_DIAGNOSTICS)?;
    at_most("dependencies", import.dependencies.len(), MAX_DEPENDENCIES)?;
    check_metadata(import)?;

    let mut dependencies: Vec<_> = import.dependencies.iter().collect();
    for dependency in &dependencies {
        required("a dependency role", &dependency.role)?;
        sha256("a dependency", &dependency.artifact_id)?;
    }
    dependencies.sort_unstable();
    if dependencies.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("a dependency is repeated"));
    }

    let nodes = sorted_nodes(&import.nodes)?;
    let edges = sorted_edges(&import.edges, &nodes)?;
    let graph_id = graph_id(&nodes, &edges);
    let artifact_id = artifact_id(import, &dependencies, &graph_id);
    Ok(Prepared {
        nodes,
        edges,
        dependencies,
        graph_id,
        artifact_id,
    })
}

/// Checks a graph and its diagnostics as an import does, without storing anything.
pub fn check_graph(
    nodes: &[Node],
    edges: &[Edge],
    diagnostics: &[Diagnostic],
) -> Result<(), TypedFailure> {
    at_most("nodes", nodes.len(), MAX_NODES)?;
    at_most("edges", edges.len(), MAX_EDGES)?;
    at_most("diagnostics", diagnostics.len(), MAX_DIAGNOSTICS)?;
    check_diagnostics(diagnostics)?;
    sorted_edges(edges, &sorted_nodes(nodes)?)?;
    Ok(())
}

fn check_diagnostics(diagnostics: &[Diagnostic]) -> Result<(), TypedFailure> {
    for diagnostic in diagnostics {
        required("a diagnostic code", &diagnostic.code)?;
        required("a diagnostic message", &diagnostic.message)?;
        optional("a diagnostic subject", &diagnostic.subject)?;
    }
    Ok(())
}

fn check_metadata(import: &ArtifactImport) -> Result<(), TypedFailure> {
    let identity = &import.identity;
    required("the artifact kind", &identity.kind)?;
    required("the game", &identity.game)?;
    optional("the module", &identity.module)?;
    optional("the build", &identity.build)?;
    optional("the asset", &identity.asset)?;
    if let Some(binary) = &identity.binary_sha256 {
        sha256("the binary", binary)?;
    }
    if identity.build.is_none() && identity.binary_sha256.is_none() && identity.asset.is_none() {
        return Err(invalid("the identity has no build, binary, or asset"));
    }

    let source = &import.source;
    required("the source tool", &source.tool)?;
    required("the source version", &source.version)?;
    optional("the source commit", &source.commit)?;
    sha256("the source digest", &source.sha256)?;
    required("the source name", &source.name)?;
    // A folder would give one file another id on every machine, and can name its user.
    if source.name.contains(['/', '\\']) {
        return Err(invalid("the source name has a folder"));
    }
    integer("the source size", source.bytes)?;
    required("the adapter", &import.adapter.name)?;
    required("the adapter version", &import.adapter.version)?;
    integer("the import time", import.context.imported_at)?;
    optional("the run", &import.context.run_id)?;
    optional("the session", &import.context.session_id)?;

    check_diagnostics(&import.diagnostics)?;

    at_most("validations", import.validations.len(), Check::ALL.len())?;
    let mut classified = false;
    for validation in &import.validations {
        check_validation(validation, identity.binary_sha256.as_deref())?;
        if validation.outcome == Outcome::Passed {
            match validation.check {
                Check::GeneratedLayout | Check::ImportedCandidate | Check::AssetTopology => {
                    classified = true;
                }
                Check::LiveRoot | Check::Transform => {
                    return Err(invalid("an import cannot pass a live check"));
                }
                Check::Freshness => {}
            }
        }
    }
    if !classified {
        return Err(invalid(
            "no validation says that this is a generated layout, an imported candidate, or an asset topology",
        ));
    }
    Ok(())
}

fn check_validation(
    validation: &Validation,
    artifact_binary: Option<&str>,
) -> Result<(), TypedFailure> {
    required("the validation tool", &validation.tool)?;
    required("the validation tool version", &validation.tool_version)?;
    integer("the validation time", validation.at)?;
    optional("the validation detail", &validation.detail)?;
    optional("the validation run", &validation.run_id)?;
    optional("the validation session", &validation.session_id)?;
    if let Some(evidence) = &validation.evidence_sha256 {
        sha256("the validation evidence", evidence)?;
    }
    if let Some(binary) = &validation.binary_sha256 {
        sha256("the validated binary", binary)?;
    }
    if validation.outcome == Outcome::Passed
        && matches!(validation.check, Check::LiveRoot | Check::Transform)
    {
        match (&validation.binary_sha256, artifact_binary) {
            (None, _) => return Err(invalid("a passed live check needs its binary")),
            (Some(tested), Some(own)) if tested != own => {
                return Err(invalid("a live check passed on another binary"));
            }
            _ => {}
        }
    }
    Ok(())
}

fn sorted_nodes(nodes: &[Node]) -> Result<Vec<PreparedNode<'_>>, TypedFailure> {
    let mut out = Vec::with_capacity(nodes.len());
    let mut property_bytes = 0;
    for node in nodes {
        required("a node key", &node.key)?;
        required("a node class", &node.class)?;
        bounded("a node name", &node.name)?;
        at_most(
            "transforms of a node",
            node.transforms.len(),
            MAX_NODE_TRANSFORMS,
        )?;
        let mut transforms: Vec<_> = node.transforms.iter().collect();
        transforms.sort_by(|a, b| a.name.cmp(&b.name));
        for transform in &transforms {
            required("a transform name", &transform.name)?;
            if !transform.matrix.iter().all(|value| value.is_finite()) {
                return Err(invalid("a transform has a value that is not finite"));
            }
        }
        if transforms
            .windows(2)
            .any(|pair| pair[0].name == pair[1].name)
        {
            return Err(invalid("a node repeats a transform name"));
        }
        let properties = canonical_properties(&node.properties)?;
        // Checked as they are made, so no more than the limit is ever held.
        property_bytes += properties.len();
        if property_bytes > MAX_ARTIFACT_PROPERTY_BYTES {
            return Err(invalid(format!(
                "the properties of all nodes are longer than {MAX_ARTIFACT_PROPERTY_BYTES} bytes"
            )));
        }
        out.push(PreparedNode {
            node,
            transforms,
            properties,
        });
    }
    out.sort_by(|a, b| a.node.key.cmp(&b.node.key));
    if out
        .windows(2)
        .any(|pair| pair[0].node.key == pair[1].node.key)
    {
        return Err(invalid("a node key is repeated"));
    }
    Ok(out)
}

fn sorted_edges<'a>(
    edges: &'a [Edge],
    nodes: &[PreparedNode<'_>],
) -> Result<Vec<(i64, &'a str, i64, u32)>, TypedFailure> {
    let positions: HashMap<&str, i64> = nodes
        .iter()
        .zip(1..)
        .map(|(prepared, position)| (prepared.node.key.as_str(), position))
        .collect();
    let find = |key: &str| {
        positions
            .get(key)
            .copied()
            .ok_or_else(|| invalid("an edge has an end that is not a node"))
    };
    let mut out = Vec::with_capacity(edges.len());
    for edge in edges {
        required("an edge kind", &edge.kind)?;
        out.push((
            find(&edge.from)?,
            edge.kind.as_str(),
            find(&edge.to)?,
            edge.ordinal,
        ));
    }
    out.sort_unstable_by_key(|&(from, kind, to, ordinal)| (from, kind, ordinal, to));
    if out.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("an edge is repeated"));
    }
    Ok(out)
}

fn graph_id(nodes: &[PreparedNode<'_>], edges: &[(i64, &str, i64, u32)]) -> String {
    let mut digest = Canonical::new("makingrest.registry.graph.v1");
    digest.number(nodes.len() as u64);
    for PreparedNode {
        node,
        transforms,
        properties,
    } in nodes
    {
        digest.text(&node.key);
        digest.text(&node.class);
        digest.text(&node.name);
        digest.text(properties);
        digest.number(transforms.len() as u64);
        for transform in transforms {
            digest.text(&transform.name);
            digest.text(transform.space.as_str());
            for value in transform.matrix {
                digest.number(value.to_bits());
            }
        }
    }
    digest.number(edges.len() as u64);
    for &(from, kind, to, ordinal) in edges {
        digest.number(from as u64);
        digest.text(kind);
        digest.number(to as u64);
        digest.number(ordinal.into());
    }
    digest.finish()
}

fn artifact_id(import: &ArtifactImport, dependencies: &[&Dependency], graph_id: &str) -> String {
    let ArtifactImport {
        identity,
        source,
        adapter,
        diagnostics,
        ..
    } = import;
    let mut digest = Canonical::new("makingrest.registry.artifact.v1");
    digest.text(&identity.kind);
    digest.text(&identity.game);
    digest.option(&identity.module);
    digest.option(&identity.binary_sha256);
    digest.option(&identity.build);
    digest.option(&identity.asset);
    digest.text(&source.tool);
    digest.text(&source.version);
    digest.option(&source.commit);
    digest.text(&source.sha256);
    digest.text(&source.name);
    digest.number(source.bytes);
    digest.text(&adapter.name);
    digest.text(&adapter.version);
    digest.number(dependencies.len() as u64);
    for dependency in dependencies {
        digest.text(&dependency.role);
        digest.text(&dependency.artifact_id);
    }
    digest.number(diagnostics.len() as u64);
    for diagnostic in diagnostics {
        digest.text(diagnostic.severity.as_str());
        digest.text(&diagnostic.code);
        digest.text(&diagnostic.message);
        digest.option(&diagnostic.subject);
    }
    digest.text(graph_id);
    digest.finish()
}

fn row_of(conn: &Connection, artifact_id: &str) -> Result<Option<i64>, TypedFailure> {
    conn.prepare_cached("SELECT id FROM registry_artifacts WHERE artifact_id = ?1")
        .and_then(|mut stmt| stmt.query_row([artifact_id], |r| r.get(0)).optional())
        .map_err(db_err("find registry artifact"))
}

pub(crate) fn import(
    conn: &mut Connection,
    import: &ArtifactImport,
) -> Result<ImportOutcome, TypedFailure> {
    let prepared = prepare(import)?;
    // Takes the write lock first, so that no other process can add the same artifact between
    // the check and the write. Dropping the transaction before the commit rolls it back.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err("begin registry import"))?;
    let created = row_of(&tx, &prepared.artifact_id)?.is_none();
    if created {
        let mut dependencies = Vec::with_capacity(prepared.dependencies.len());
        for dependency in &prepared.dependencies {
            let row = row_of(&tx, &dependency.artifact_id)?.ok_or_else(|| {
                TypedFailure::new(
                    "RegistryDependencyMissing",
                    format!(
                        "dependency {} is not in the registry",
                        dependency.artifact_id
                    ),
                    "import the artifact it depends on first",
                )
            })?;
            dependencies.push((dependency.role.as_str(), row));
        }
        write(&tx, import, &prepared, &dependencies).map_err(db_err("write registry artifact"))?;
        tx.commit().map_err(db_err("commit registry import"))?;
    }
    Ok(ImportOutcome {
        artifact_id: prepared.artifact_id,
        graph_id: prepared.graph_id,
        created,
    })
}

fn write(
    tx: &Transaction<'_>,
    import: &ArtifactImport,
    prepared: &Prepared<'_>,
    dependencies: &[(&str, i64)],
) -> rusqlite::Result<()> {
    let id: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id), 0) + 1 FROM registry_artifacts",
        [],
        |r| r.get(0),
    )?;
    let mut stmt = tx.prepare(
        "INSERT INTO registry_dependencies(artifact, role, depends_on) VALUES (?1, ?2, ?3)",
    )?;
    for (role, depends_on) in dependencies {
        stmt.execute(params![id, role, depends_on])?;
    }
    let mut node_stmt = tx.prepare(
        "INSERT INTO registry_nodes(artifact, position, node_key, class, name, properties)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut transform_stmt = tx.prepare(
        "INSERT INTO registry_transforms(artifact, node, name, space, matrix)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (prepared, position) in prepared.nodes.iter().zip(1i64..) {
        let node = prepared.node;
        node_stmt.execute(params![
            id,
            position,
            node.key,
            node.class,
            node.name,
            prepared.properties
        ])?;
        for transform in &prepared.transforms {
            let matrix: Vec<u8> = transform
                .matrix
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect();
            transform_stmt.execute(params![
                id,
                position,
                transform.name,
                transform.space.as_str(),
                matrix
            ])?;
        }
    }
    let mut stmt = tx.prepare(
        "INSERT INTO registry_edges(artifact, position, from_node, kind, to_node, ordinal)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (&(from, kind, to, ordinal), position) in prepared.edges.iter().zip(1i64..) {
        stmt.execute(params![id, position, from, kind, to, ordinal])?;
    }
    let mut stmt = tx.prepare(
        "INSERT INTO registry_diagnostics(artifact, position, severity, code, message, subject)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for (diagnostic, position) in import.diagnostics.iter().zip(1i64..) {
        stmt.execute(params![
            id,
            position,
            diagnostic.severity.as_str(),
            diagnostic.code,
            diagnostic.message,
            diagnostic.subject
        ])?;
    }
    for validation in &import.validations {
        insert_validation(tx, id, validation)?;
    }

    let ArtifactImport {
        identity,
        source,
        adapter,
        context,
        ..
    } = import;
    tx.execute(
        &format!(
            "INSERT INTO registry_artifacts({ARTIFACT_COLUMNS})
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20, ?21, ?22, ?23)"
        ),
        params![
            id,
            prepared.artifact_id,
            prepared.graph_id,
            identity.kind,
            identity.game,
            identity.module,
            identity.binary_sha256,
            identity.build,
            identity.asset,
            source.tool,
            source.version,
            source.commit,
            source.sha256,
            source.name,
            source.bytes as i64,
            adapter.name,
            adapter.version,
            stored_time(context.imported_at),
            context.run_id,
            context.session_id,
            prepared.nodes.len() as i64,
            prepared.edges.len() as i64,
            import.diagnostics.len() as i64,
        ],
    )?;
    Ok(())
}

fn insert_validation(conn: &Connection, artifact: i64, v: &Validation) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO registry_validations(artifact, check_name, outcome, tool, tool_version,
             binary_sha256, evidence_sha256, detail, run_id, session_id, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            artifact,
            v.check.as_str(),
            v.outcome.as_str(),
            v.tool,
            v.tool_version,
            v.binary_sha256,
            v.evidence_sha256,
            v.detail,
            v.run_id,
            v.session_id,
            stored_time(v.at),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub(crate) fn validate(
    conn: &mut Connection,
    artifact_id: &str,
    validation: &Validation,
) -> Result<ArtifactStatus, TypedFailure> {
    check_id(artifact_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err("begin registry validation"))?;
    let record = record(&tx, artifact_id)?.ok_or_else(|| {
        TypedFailure::new(
            "RegistryArtifactNotFound",
            format!("artifact {artifact_id} is not in the registry"),
            "import it first",
        )
    })?;
    check_validation(validation, record.identity.binary_sha256.as_deref())?;
    insert_validation(&tx, record.position as i64, validation)
        .map_err(db_err("write registry validation"))?;
    let status = status_of(&tx, record)?;
    tx.commit().map_err(db_err("commit registry validation"))?;
    Ok(status)
}

const ARTIFACT_COLUMNS: &str = "id, artifact_id, graph_id, kind, game, module, binary_sha256,
    build, asset, source_tool, source_version, source_commit, source_sha256, source_name,
    source_bytes, adapter, adapter_version, imported_at, run_id, session_id, node_count,
    edge_count, diagnostic_count";

fn read_record(r: &Row<'_>) -> rusqlite::Result<ArtifactRecord> {
    let number = |column| r.get::<_, i64>(column).map(|value| value as u64);
    Ok(ArtifactRecord {
        position: number(0)?,
        artifact_id: r.get(1)?,
        graph_id: r.get(2)?,
        identity: ArtifactIdentity {
            kind: r.get(3)?,
            game: r.get(4)?,
            module: r.get(5)?,
            binary_sha256: r.get(6)?,
            build: r.get(7)?,
            asset: r.get(8)?,
        },
        source: ArtifactSource {
            tool: r.get(9)?,
            version: r.get(10)?,
            commit: r.get(11)?,
            sha256: r.get(12)?,
            name: r.get(13)?,
            bytes: number(14)?,
        },
        adapter: Adapter {
            name: r.get(15)?,
            version: r.get(16)?,
        },
        context: ImportContext {
            imported_at: number(17)?,
            run_id: r.get(18)?,
            session_id: r.get(19)?,
        },
        node_count: number(20)?,
        edge_count: number(21)?,
        diagnostic_count: number(22)?,
    })
}

/// Whether the DB has the registry. One opened for reading only can be older.
fn has_registry(conn: &Connection) -> Result<bool, TypedFailure> {
    let sql = format!(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('{}')",
        TABLES.join("', '")
    );
    let found: i64 = conn
        .query_row(&sql, [], |r| r.get(0))
        .map_err(db_err("find registry"))?;
    Ok(found == TABLES.len() as i64)
}

fn check_id(artifact_id: &str) -> Result<(), TypedFailure> {
    if !is_sha256(artifact_id) {
        return Err(TypedFailure::invalid_argument(
            "the artifact id is not 64 lowercase hex characters",
            "pass the whole artifact_id of an import or a status",
        ));
    }
    Ok(())
}

/// The conditions of a query, each with its own values.
#[derive(Default)]
struct Conditions {
    sql: String,
    values: Vec<Value>,
}

impl Conditions {
    /// Adds `sql`, which has one `?` for each of `values`.
    fn add(&mut self, sql: &str, values: impl IntoIterator<Item = Value>) {
        self.sql.push_str(" AND ");
        self.sql.push_str(sql);
        self.values.extend(values);
    }

    fn equal(&mut self, column: &str, value: &Option<String>) {
        if let Some(value) = value {
            self.add(&format!("{column} = ?"), [value.clone().into()]);
        }
    }

    /// Reads the rows of `select`, which ends in a `WHERE`, that come after `page.after`.
    fn read<T>(
        mut self,
        conn: &Connection,
        select: &str,
        position: &str,
        page: Page,
        row: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
        position_of: impl Fn(&T) -> u64,
    ) -> Result<Paged<T>, TypedFailure> {
        // No position is above `i64::MAX`, so a larger one is past the end too.
        let after = i64::try_from(page.after).unwrap_or(i64::MAX);
        self.add(&format!("{position} > ?"), [after.into()]);
        // One more row tells whether there is another page.
        let sql = format!(
            "{select} 1{} ORDER BY {position} LIMIT {}",
            self.sql,
            page.limit + 1
        );
        let mut items: Vec<T> = conn
            .prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map(params_from_iter(self.values), row)?
                    .collect()
            })
            .map_err(db_err("read registry page"))?;
        let more = items.len() > page.limit;
        items.truncate(page.limit);
        let next = items.last().filter(|_| more).map(position_of);
        Ok(Paged { items, next })
    }
}

fn check_page(page: Page) -> Result<(), TypedFailure> {
    if !(1..=MAX_INSPECT).contains(&page.limit) {
        return Err(TypedFailure::invalid_argument(
            format!("a page of {} rows is not possible", page.limit),
            format!("use a limit of 1 to {MAX_INSPECT}"),
        ));
    }
    Ok(())
}

fn empty<T>() -> Paged<T> {
    Paged {
        items: Vec::new(),
        next: None,
    }
}

const LATEST_OUTCOME: &str = "(SELECT outcome FROM registry_validations
    WHERE artifact = registry_artifacts.id AND check_name = ? ORDER BY id DESC LIMIT 1)";

pub(crate) fn status(
    conn: &Connection,
    filter: &ArtifactFilter,
    page: Page,
) -> Result<Paged<ArtifactStatus>, TypedFailure> {
    check_page(page)?;
    let _tx = read_transaction(conn)?;
    if !has_registry(conn)? {
        return Ok(empty());
    }
    let mut conditions = Conditions::default();
    for (column, value) in [
        ("kind", &filter.kind),
        ("game", &filter.game),
        ("module", &filter.module),
        ("binary_sha256", &filter.binary_sha256),
        ("build", &filter.build),
        ("asset", &filter.asset),
        ("source_tool", &filter.source_tool),
        ("source_sha256", &filter.source_sha256),
        ("run_id", &filter.run_id),
    ] {
        conditions.equal(column, value);
    }
    let text = |text: &str| Value::from(text.to_string());
    if let Some((check, outcome)) = filter.check {
        conditions.add(
            &format!("{LATEST_OUTCOME} = ?"),
            [text(check.as_str()), text(outcome.as_str())],
        );
    }
    if let Some(stale) = filter.stale {
        conditions.add(
            &format!("({LATEST_OUTCOME} IS ?) = ?"),
            [
                text(Check::Freshness.as_str()),
                text(Outcome::Failed.as_str()),
                i64::from(stale).into(),
            ],
        );
    }
    let found = conditions.read(
        conn,
        &format!("SELECT {ARTIFACT_COLUMNS} FROM registry_artifacts WHERE"),
        "id",
        page,
        read_record,
        |record| record.position,
    )?;
    let items = found
        .items
        .into_iter()
        .map(|record| status_of(conn, record))
        .collect::<Result<_, _>>()?;
    Ok(Paged {
        items,
        next: found.next,
    })
}

fn record(conn: &Connection, artifact_id: &str) -> Result<Option<ArtifactRecord>, TypedFailure> {
    conn.query_row(
        &format!("SELECT {ARTIFACT_COLUMNS} FROM registry_artifacts WHERE artifact_id = ?1"),
        [artifact_id],
        read_record,
    )
    .optional()
    .map_err(db_err("read registry artifact"))
}

fn status_of(conn: &Connection, artifact: ArtifactRecord) -> Result<ArtifactStatus, TypedFailure> {
    // SQLite takes the other columns from the row that has the maximum.
    let checks: BTreeMap<Check, Outcome> = conn
        .prepare_cached(
            "SELECT check_name, outcome, MAX(id) FROM registry_validations
             WHERE artifact = ?1 GROUP BY check_name",
        )
        .and_then(|mut stmt| {
            stmt.query_map([artifact.position as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .map_err(db_err("read registry checks"))?;
    Ok(ArtifactStatus {
        artifact,
        stale: checks.get(&Check::Freshness) == Some(&Outcome::Failed),
        checks,
    })
}

pub(crate) fn artifact(
    conn: &Connection,
    artifact_id: &str,
) -> Result<Option<ArtifactDetail>, TypedFailure> {
    check_id(artifact_id)?;
    let _tx = read_transaction(conn)?;
    if !has_registry(conn)? {
        return Ok(None);
    }
    let Some(record) = record(conn, artifact_id)? else {
        return Ok(None);
    };
    let row = record.position as i64;
    let dependencies = conn
        .prepare(
            "SELECT d.role, a.artifact_id FROM registry_dependencies d
             JOIN registry_artifacts a ON a.id = d.depends_on
             WHERE d.artifact = ?1 ORDER BY d.role, a.artifact_id",
        )
        .and_then(|mut stmt| {
            stmt.query_map([row], |r| {
                Ok(Dependency {
                    role: r.get(0)?,
                    artifact_id: r.get(1)?,
                })
            })?
            .collect()
        })
        .map_err(db_err("read registry dependencies"))?;
    let diagnostics = conn
        .prepare(
            "SELECT severity, code, message, subject FROM registry_diagnostics
             WHERE artifact = ?1 ORDER BY position",
        )
        .and_then(|mut stmt| {
            stmt.query_map([row], |r| {
                Ok(Diagnostic {
                    severity: r.get(0)?,
                    code: r.get(1)?,
                    message: r.get(2)?,
                    subject: r.get(3)?,
                })
            })?
            .collect()
        })
        .map_err(db_err("read registry diagnostics"))?;
    Ok(Some(ArtifactDetail {
        status: status_of(conn, record)?,
        dependencies,
        diagnostics,
    }))
}

/// The row of an artifact to read a page of, or `None` when there is nothing to read.
fn page_row(conn: &Connection, artifact_id: &str, page: Page) -> Result<Option<i64>, TypedFailure> {
    check_id(artifact_id)?;
    check_page(page)?;
    match has_registry(conn)? {
        true => row_of(conn, artifact_id),
        false => Ok(None),
    }
}

pub(crate) fn nodes(
    conn: &Connection,
    artifact_id: &str,
    filter: &NodeFilter,
    page: Page,
) -> Result<Paged<NodeRecord>, TypedFailure> {
    let _tx = read_transaction(conn)?;
    let Some(row) = page_row(conn, artifact_id, page)? else {
        return Ok(empty());
    };
    let mut conditions = Conditions::default();
    conditions.add("artifact = ?", [row.into()]);
    conditions.equal("node_key", &filter.key);
    conditions.equal("class", &filter.class);
    conditions.equal("name", &filter.name);
    let mut found = conditions.read(
        conn,
        "SELECT position, node_key, class, name, properties FROM registry_nodes WHERE",
        "position",
        page,
        |r| {
            Ok(NodeRecord {
                position: r.get::<_, i64>(0)? as u64,
                node: Node {
                    key: r.get(1)?,
                    class: r.get(2)?,
                    name: r.get(3)?,
                    transforms: Vec::new(),
                    properties: serde_json::from_str(r.get_ref(4)?.as_str()?).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(4, Type::Text, Box::new(e))
                    })?,
                },
            })
        },
        |record| record.position,
    )?;
    let mut stmt = conn
        .prepare(
            "SELECT name, space, matrix FROM registry_transforms
             WHERE artifact = ?1 AND node = ?2 ORDER BY name",
        )
        .map_err(db_err("prepare registry transforms"))?;
    for record in &mut found.items {
        record.node.transforms = stmt
            .query_map([row, record.position as i64], |r| {
                let bytes: [u8; 96] = r.get(2)?;
                let mut matrix = [0.0; 12];
                for (value, bytes) in matrix.iter_mut().zip(bytes.as_chunks().0) {
                    *value = f64::from_le_bytes(*bytes);
                }
                Ok(Transform {
                    name: r.get(0)?,
                    space: r.get(1)?,
                    matrix,
                })
            })
            .and_then(Iterator::collect)
            .map_err(db_err("read registry transforms"))?;
    }
    Ok(found)
}

pub(crate) fn edges(
    conn: &Connection,
    artifact_id: &str,
    filter: &EdgeFilter,
    page: Page,
) -> Result<Paged<EdgeRecord>, TypedFailure> {
    let _tx = read_transaction(conn)?;
    let Some(row) = page_row(conn, artifact_id, page)? else {
        return Ok(empty());
    };
    let mut conditions = Conditions::default();
    conditions.add("e.artifact = ?", [row.into()]);
    for (column, key) in [("e.from_node", &filter.from), ("e.to_node", &filter.to)] {
        if let Some(key) = key {
            conditions.add(
                &format!(
                    "{column} = (SELECT position FROM registry_nodes
                     WHERE artifact = ? AND node_key = ?)"
                ),
                [row.into(), key.clone().into()],
            );
        }
    }
    conditions.equal("e.kind", &filter.kind);
    conditions.read(
        conn,
        // The cross joins keep the edges outermost, in the order of the page.
        "SELECT e.position, f.node_key, e.kind, t.node_key, e.ordinal FROM registry_edges e
         CROSS JOIN registry_nodes f ON f.artifact = e.artifact AND f.position = e.from_node
         CROSS JOIN registry_nodes t ON t.artifact = e.artifact AND t.position = e.to_node
         WHERE",
        "e.position",
        page,
        |r| {
            Ok(EdgeRecord {
                position: r.get::<_, i64>(0)? as u64,
                edge: Edge {
                    from: r.get(1)?,
                    kind: r.get(2)?,
                    to: r.get(3)?,
                    ordinal: r.get(4)?,
                },
            })
        },
        |record| record.position,
    )
}

pub(crate) fn validations(
    conn: &Connection,
    artifact_id: &str,
    page: Page,
) -> Result<Paged<ValidationRecord>, TypedFailure> {
    let _tx = read_transaction(conn)?;
    let Some(row) = page_row(conn, artifact_id, page)? else {
        return Ok(empty());
    };
    let mut conditions = Conditions::default();
    conditions.add("artifact = ?", [row.into()]);
    conditions.read(
        conn,
        "SELECT id, check_name, outcome, tool, tool_version, binary_sha256, evidence_sha256,
                detail, run_id, session_id, at
         FROM registry_validations WHERE",
        "id",
        page,
        |r| {
            Ok(ValidationRecord {
                position: r.get::<_, i64>(0)? as u64,
                validation: Validation {
                    check: r.get(1)?,
                    outcome: r.get(2)?,
                    tool: r.get(3)?,
                    tool_version: r.get(4)?,
                    binary_sha256: r.get(5)?,
                    evidence_sha256: r.get(6)?,
                    detail: r.get(7)?,
                    run_id: r.get(8)?,
                    session_id: r.get(9)?,
                    at: r.get::<_, i64>(10)? as u64,
                },
            })
        },
        |record| record.position,
    )
}
