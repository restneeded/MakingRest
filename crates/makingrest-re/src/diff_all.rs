//! Every function row of a comparison of two exact builds, for callers that decide on all of them.

use crate::bindiff::{self, DiffBuild};
use crate::{Analysis, classify};
use makingrest_wbcore::{BinaryId, TypedFailure};
use serde_json::{Value, json};
use std::path::Path;

/// Rows per call, the most that one may have.
const PAGE: u64 = 256;

/// The rows of every view, each complete.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffPages {
    pub identical: Vec<Value>,
    pub changed: Vec<Value>,
    pub added: Vec<Value>,
    pub removed: Vec<Value>,
    pub unmatched: Vec<Value>,
}

fn partial(view: &str, why: &str) -> TypedFailure {
    TypedFailure::new(
        "BinaryDiffPartial",
        format!("the binary diff is not complete in view `{view}`: {why}"),
        "a function it leaves out could be a second candidate, so nothing was decided; leave the native comparison out to reconcile with signatures and artifacts alone",
    )
}

fn build(side: &str, path: &Path, sha256: &str) -> Result<DiffBuild, TypedFailure> {
    let bytes = std::fs::read(path).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "pass the path of a readable binary",
        )
    })?;
    let found = BinaryId::of_bytes(&bytes).0;
    if !found.eq_ignore_ascii_case(sha256) {
        return Err(TypedFailure::new(
            "BuildPinMismatch",
            format!(
                "the {side} binary {} has SHA-256 {found}, not {sha256}",
                path.display()
            ),
            "pass the file of that build, or the SHA-256 of this one",
        ));
    }
    Ok(DiffBuild::new(path.to_path_buf(), &found))
}

/// Compares `old` with `new` and gives the rows of every page. Both must have the full SHA-256
/// given. An answer that is partial, or whose pages do not add up, is a failure.
pub fn diff_all(
    engine: &dyn Analysis,
    (old, old_sha256): (&Path, &str),
    (new, new_sha256): (&Path, &str),
    cancel: &dyn Fn() -> bool,
) -> Result<DiffPages, TypedFailure> {
    let old = build("old", old, old_sha256)?;
    let new = build("new", new, new_sha256)?;
    let failed = |message: String| {
        let kind = classify(&message);
        TypedFailure::new(kind.code, message, kind.fix)
    };
    let all = |view: &str| -> Result<Vec<Value>, TypedFailure> {
        let mut rows = Vec::new();
        let mut total = None;
        loop {
            let args = json!({
                "old_path": old.path, "new_path": new.path,
                "old_sha256": old.sha256, "new_sha256": new.sha256,
                "view": view, "limit": PAGE, "offset": rows.len(),
            });
            let req = bindiff::request(&args, old.clone(), new.clone()).map_err(failed)?;
            let mut page = engine.binary_diff(&req, cancel).map_err(failed)?;
            let gaps = page["partial"].as_array().filter(|list| !list.is_empty());
            if page["status"] == "partial" || gaps.is_some() {
                let why: Vec<&str> = gaps
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                return Err(partial(
                    view,
                    if why.is_empty() {
                        "no reason was given".into()
                    } else {
                        why.join("; ")
                    }
                    .as_str(),
                ));
            }
            let Value::Array(more) = page["rows"].take() else {
                return Err(partial(view, "a page has no rows"));
            };
            let Some(count) = page["total"].as_u64() else {
                return Err(partial(view, "a page does not say how many rows there are"));
            };
            if *total.get_or_insert(count) != count {
                return Err(partial(view, "the number of rows changed between pages"));
            }
            rows.extend(more);
            match page["next_offset"].as_u64() {
                None if rows.len() as u64 == count => return Ok(rows),
                Some(next) if next == rows.len() as u64 && next < count => {}
                _ => {
                    let why = format!("its pages have {} of {count} rows", rows.len());
                    return Err(partial(view, &why));
                }
            }
        }
    };
    Ok(DiffPages {
        identical: all("identical")?,
        changed: all("changed")?,
        added: all("added")?,
        removed: all("removed")?,
        unmatched: all("unmatched")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BinaryDiffRequest, DecompileRequest};
    use std::path::PathBuf;

    /// Answers with `rows` rows in every view, `page` at a time.
    #[derive(Debug)]
    struct Fake {
        rows: u64,
        page: u64,
        change: Value,
    }

    type Cancel<'a> = &'a dyn Fn() -> bool;

    impl Analysis for Fake {
        fn tools(&self) -> Value {
            json!({})
        }
        fn inspect(
            &self,
            _: &Path,
            _: &str,
            _: Option<&str>,
            _: Option<usize>,
            _: Cancel<'_>,
        ) -> Result<Value, String> {
            Err("unused".into())
        }
        fn search(
            &self,
            _: &Path,
            _: &str,
            _: &str,
            _: Option<usize>,
            _: Cancel<'_>,
        ) -> Result<Value, String> {
            Err("unused".into())
        }
        fn decompile(&self, _: &DecompileRequest, _: Cancel<'_>) -> Result<Value, String> {
            Err("unused".into())
        }
        fn binary_diff(&self, req: &BinaryDiffRequest, _: Cancel<'_>) -> Result<Value, String> {
            let from = req.args["offset"].as_u64().unwrap();
            let to = self.rows.min(from + self.page);
            let rows: Vec<Value> = (from..to)
                .map(|n| json!({"n": n, "view": req.view}))
                .collect();
            let mut out = json!({"status": "complete", "partial": [], "rows": rows,
                "total": self.rows, "next_offset": (to < self.rows).then_some(to)});
            for (key, value) in self.change.as_object().unwrap() {
                out[key] = value.clone();
            }
            Ok(out)
        }
    }

    fn run(rows: u64, change: Value) -> Result<DiffPages, TypedFailure> {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| -> (PathBuf, String) {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            (path, BinaryId::of_bytes(name.as_bytes()).0)
        };
        let (old, new) = (file("old"), file("new"));
        let fake = Fake {
            rows,
            page: 2,
            change,
        };
        diff_all(&fake, (&old.0, &old.1), (&new.0, &new.1), &|| false)
    }

    #[test]
    fn every_page_of_every_view_is_read() {
        for rows in [0, 2, 5] {
            let pages = run(rows, json!({})).unwrap();
            for (view, list) in [
                ("identical", &pages.identical),
                ("changed", &pages.changed),
                ("added", &pages.added),
                ("removed", &pages.removed),
                ("unmatched", &pages.unmatched),
            ] {
                let all: Vec<Value> = (0..rows).map(|n| json!({"n": n, "view": view})).collect();
                assert_eq!(list, &all);
            }
        }
    }

    #[test]
    fn what_is_not_complete_is_refused() {
        for change in [
            json!({"status": "partial"}),
            json!({"partial": ["old_function_index_partial: bounded"]}),
            json!({"next_offset": null}),
            json!({"next_offset": 0}),
            json!({"total": 9, "next_offset": null}),
            json!({"total": null}),
            json!({"rows": null}),
        ] {
            let error = run(5, change.clone()).unwrap_err();
            assert_eq!(error.code, "BinaryDiffPartial", "{change}");
        }
    }

    #[test]
    fn a_file_of_another_build_is_not_compared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.dll");
        std::fs::write(&path, "build").unwrap();
        let fake = Fake {
            rows: 0,
            page: 1,
            change: json!({}),
        };
        let (good, wrong) = (BinaryId::of_bytes(b"build").0, "0".repeat(64));
        let error = diff_all(&fake, (&path, &good), (&path, &wrong), &|| false).unwrap_err();
        assert_eq!(error.code, "BuildPinMismatch");
    }
}
