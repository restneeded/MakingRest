//! Project identity, from docs/memory-v2.md (tiers and scopes).
//!
//! A project id is the truncated SHA 256 of the repository's first commit when the folder
//! is in a git repository, else of the normalized `origin` URL, else of the canonical
//! folder path. A subfolder resolves to the nearest git root. So two folders called
//! `app` no longer share memory, and a clone that is renamed or moved keeps it.
//!
//! Records written before memory v2 carry `project:<name>`. The first run in a folder
//! whose display name matches claims them for its id.

use crate::sqlite::{backend, push_history};
use crate::{ChangeKind, MemoryError, Scope, SqliteStore};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Hex characters kept from the SHA 256 for a project id.
const PROJECT_ID_HEX_LEN: usize = 16;

fn hash_id(kind: &str, value: &str) -> String {
    let digest = Sha256::digest(format!("{kind}:{value}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..PROJECT_ID_HEX_LEN].to_string()
}

/// The id for a project known only by the name given with `--project` and not yet in
/// the projects table.
pub fn legacy_project_id(name: &str) -> String {
    hash_id("name", name)
}

/// The same remote written in any of its usual forms gives the same text: no scheme,
/// user, port, or `.git`, a lowercased host, and `host/owner/repo` for scp style URLs.
pub fn normalize_remote(url: &str) -> String {
    let mut rest = url.trim();
    if let Some((_, after)) = rest.split_once("://") {
        rest = after;
    } else if let Some((before, after)) = rest.split_once(':')
        && !before.contains('/')
        && before.len() > 1
    {
        // scp style: git@github.com:owner/repo.git
        return normalize_remote(&format!("ssh://{before}/{after}"));
    }
    let rest = rest.rsplit_once('@').map_or(rest, |(_, host)| host);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() {
        host
    } else {
        format!("{host}/{path}")
    }
}

/// A folder path in one form on every run: canonical, without the Windows `\\?\`
/// prefix, with forward slashes, and lowercased on Windows where case does not matter.
fn canonical_folder(path: &Path) -> String {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// The nearest folder at or above `dir` that holds a `.git` folder or file.
fn git_root(dir: &Path) -> Option<PathBuf> {
    let start = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    start
        .ancestors()
        .find(|p| p.join(".git").exists())
        .map(Path::to_path_buf)
}

/// Runs a read only git command in `root` and returns its trimmed output, or None when
/// git is missing or the command fails.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Who a working folder belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIdentity {
    pub id: String,
    /// A display name: the git root's folder name, or the folder's own name.
    pub name: String,
    pub root_commit: Option<String>,
    pub remote: Option<String>,
    /// The git root, or the folder itself outside a repository.
    pub root: PathBuf,
}

impl ProjectIdentity {
    /// Resolves the project for a working folder, asking git for the first commit and
    /// the `origin` remote. Without git, or outside a repository, the folder path is used.
    pub fn resolve(dir: &Path) -> Self {
        match git_root(dir) {
            Some(root) => {
                // A repository can have several root commits after a merge of unrelated
                // histories. The smallest hash is stable whichever one a clone lists first.
                let root_commit = git(&root, &["rev-list", "--max-parents=0", "HEAD"])
                    .and_then(|out| out.lines().map(str::trim).min().map(str::to_string));
                let remote = git(&root, &["config", "--get", "remote.origin.url"]);
                Self::from_parts(&root, root_commit.as_deref(), remote.as_deref())
            }
            None => Self::from_parts(dir, None, None),
        }
    }

    /// The identity from what is known about a folder, without running anything.
    pub fn from_parts(root: &Path, root_commit: Option<&str>, remote: Option<&str>) -> Self {
        let remote = remote.map(normalize_remote).filter(|r| !r.is_empty());
        let id = match (root_commit, &remote) {
            (Some(commit), _) => hash_id("commit", commit),
            (None, Some(remote)) => hash_id("remote", remote),
            (None, None) => hash_id("path", &canonical_folder(root)),
        };
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "default".into());
        Self {
            id,
            name,
            root_commit: root_commit.map(str::to_string),
            remote,
            root: root.to_path_buf(),
        }
    }

    pub fn scope(&self) -> Scope {
        Scope::Project(self.id.clone())
    }
}

/// A row of the `projects` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub root_commit: Option<String>,
    pub remote: Option<String>,
    /// Folders this project has been seen in, comma separated.
    pub paths: String,
    pub created_at: i64,
    pub scanned_at: Option<i64>,
    pub manifest_hash: Option<String>,
}

fn row_to_project(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRow> {
    Ok(ProjectRow {
        id: row.get(0)?,
        name: row.get(1)?,
        root_commit: row.get(2)?,
        remote: row.get(3)?,
        paths: row.get(4)?,
        created_at: row.get(5)?,
        scanned_at: row.get(6)?,
        manifest_hash: row.get(7)?,
    })
}

const PROJECT_COLUMNS: &str =
    "id, name, root_commit, remote, paths, created_at, scanned_at, manifest_hash";

impl SqliteStore {
    /// Adds the project if it is new, and notes the folder it was seen in. The first
    /// display name stays, so a project keeps its name when a clone has another.
    pub fn upsert_project(&mut self, project: &ProjectIdentity) -> Result<(), MemoryError> {
        let folder = canonical_folder(&project.root);
        let now = self.clock.now_ms();
        let existing = self.project(&project.id)?;
        match existing {
            None => {
                self.conn
                    .execute(
                        "INSERT INTO projects (id, name, root_commit, remote, paths, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![project.id, project.name, project.root_commit, project.remote, folder, now],
                    )
                    .map_err(backend)?;
            }
            Some(row) => {
                let mut paths: Vec<&str> = row.paths.split(',').filter(|p| !p.is_empty()).collect();
                if !paths.contains(&folder.as_str()) {
                    paths.push(&folder);
                }
                self.conn
                    .execute(
                        "UPDATE projects SET paths = ?1, root_commit = COALESCE(root_commit, ?2), remote = COALESCE(remote, ?3) WHERE id = ?4",
                        params![paths.join(","), project.root_commit, project.remote, project.id],
                    )
                    .map_err(backend)?;
            }
        }
        Ok(())
    }

    /// One project by id.
    pub fn project(&self, id: &str) -> Result<Option<ProjectRow>, MemoryError> {
        self.conn
            .query_row(
                &format!("SELECT {PROJECT_COLUMNS} FROM projects WHERE id = ?1"),
                params![id],
                row_to_project,
            )
            .optional()
            .map_err(backend)
    }

    /// Every known project, oldest first.
    pub fn projects(&self) -> Result<Vec<ProjectRow>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {PROJECT_COLUMNS} FROM projects ORDER BY created_at, id"
            ))
            .map_err(backend)?;
        let rows = stmt.query_map([], row_to_project).map_err(backend)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(backend)
    }

    /// Projects with this display name, oldest first.
    pub fn projects_named(&self, name: &str) -> Result<Vec<ProjectRow>, MemoryError> {
        Ok(self
            .projects()?
            .into_iter()
            .filter(|p| p.name == name)
            .collect())
    }

    /// Gives legacy `project:<name>` records that no project has claimed yet to the
    /// project `id`. Their scope becomes `project:<id>`, and the old name is kept in each
    /// record's history. Returns how many records were claimed.
    pub fn claim_legacy(&mut self, id: &str, name: &str) -> Result<usize, MemoryError> {
        let legacy = Scope::Project(name.to_string()).to_db();
        let now = self.clock.now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let ids: Vec<i64> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM records WHERE project_id IS NULL AND scope = ?1 ORDER BY id",
                )
                .map_err(backend)?;
            let rows = stmt
                .query_map(params![legacy], |row| row.get(0))
                .map_err(backend)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(backend)?
        };
        let new_scope = Scope::Project(id.to_string()).to_db();
        for record in &ids {
            tx.execute(
                "UPDATE records SET project_id = ?1, scope = ?2 WHERE id = ?3",
                params![id, new_scope, record],
            )
            .map_err(backend)?;
            push_history(
                &tx,
                now,
                *record,
                ChangeKind::Claimed,
                &format!("claimed by project {id}, was {legacy}"),
                &[],
            )?;
        }
        tx.commit().map_err(backend)?;
        Ok(ids.len())
    }

    /// Legacy project names that still have records no project has claimed, with how
    /// many records each has.
    pub fn unclaimed_projects(&self) -> Result<Vec<(String, usize)>, MemoryError> {
        let mut stmt = self
            .conn
            .prepare("SELECT scope, COUNT(*) FROM records WHERE project_id IS NULL AND scope LIKE 'project:%' GROUP BY scope ORDER BY scope")
            .map_err(backend)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (scope, count) = row.map_err(backend)?;
            if let Some(Scope::Project(name)) = Scope::from_db(&scope) {
                out.push((name, count.max(0) as usize));
            }
        }
        Ok(out)
    }

    /// The project for a run in a folder: added to the table if new, and given the
    /// legacy records that carry its display name.
    pub fn resolve_project(&mut self, project: &ProjectIdentity) -> Result<String, MemoryError> {
        self.upsert_project(project)?;
        self.claim_legacy(&project.id, &project.name)?;
        Ok(project.id.clone())
    }

    /// The project a name given with `--project` stands for. A known name maps to the
    /// oldest project with it. An unknown name gets an id of its own, and claims the
    /// legacy records with that name.
    pub fn project_for_name(&mut self, name: &str) -> Result<String, MemoryError> {
        if let Some(row) = self.projects_named(name)?.into_iter().next() {
            self.claim_legacy(&row.id, name)?;
            return Ok(row.id);
        }
        let id = legacy_project_id(name);
        let now = self.clock.now_ms();
        self.conn
            .execute(
                "INSERT OR IGNORE INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
                params![id, name, now],
            )
            .map_err(backend)?;
        self.claim_legacy(&id, name)?;
        Ok(id)
    }

    /// The display name of a project id, if the projects table knows it.
    pub fn project_name(&self, id: &str) -> Result<Option<String>, MemoryError> {
        Ok(self.project(id)?.map(|p| p.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_normalize_to_one_form() {
        let want = "github.com/owner/repo";
        for url in [
            "https://github.com/owner/repo.git",
            "https://user@GitHub.com/owner/repo",
            "git@github.com:owner/repo.git",
            "ssh://git@github.com:22/owner/repo.git",
            "http://github.com/owner/repo/",
        ] {
            assert_eq!(normalize_remote(url), want, "{url}");
        }
    }

    #[test]
    fn the_first_commit_wins_then_the_remote_then_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let a = ProjectIdentity::from_parts(dir.path(), Some("abc"), Some("git@x.org:o/r.git"));
        let b = ProjectIdentity::from_parts(dir.path(), Some("abc"), None);
        assert_eq!(a.id, b.id);
        let c = ProjectIdentity::from_parts(dir.path(), None, Some("https://x.org/o/r"));
        let d = ProjectIdentity::from_parts(dir.path(), None, Some("git@x.org:o/r.git"));
        assert_eq!(c.id, d.id);
        assert_ne!(a.id, c.id);
        let e = ProjectIdentity::from_parts(dir.path(), None, None);
        assert_ne!(e.id, c.id);
        assert_eq!(e.id.len(), PROJECT_ID_HEX_LEN);
    }
}
