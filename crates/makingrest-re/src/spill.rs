//! Keeps large tool output out of the conversation.
//!
//! A result under the cap goes to the model as it is. A larger one is written whole to
//! the session's scratch folder under a handle such as `rs_3f9a0c12d4e5`, and the model
//! gets a short outline of it instead: its size, the evidence ids in it, and a shallow
//! preview. `re_evidence` reads any part of a spilled file back by line, or the lines
//! matching a word, so nothing is lost and nothing large is sent unasked.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Inline output limit when the config does not set one: about 1,500 tokens.
pub const DEFAULT_CAP_BYTES: usize = 6 * 1024;
/// Most lines one `re_evidence` read returns.
pub const MAX_READ_LINES: usize = 200;
/// Evidence ids listed in an outline.
const OUTLINE_IDS: usize = 12;

#[derive(Debug, Clone)]
pub struct Spill {
    dir: PathBuf,
    cap: usize,
}

/// A result ready for the model.
#[derive(Debug, Clone, PartialEq)]
pub struct Capped {
    /// What the model sees.
    pub value: Value,
    /// Set when the full result was written to a file.
    pub handle: Option<String>,
    pub path: Option<PathBuf>,
    /// Size of the full result.
    pub bytes: usize,
    pub evidence_ids: Vec<String>,
}

impl Spill {
    pub fn new(dir: impl Into<PathBuf>, cap: usize) -> Self {
        Self {
            dir: dir.into(),
            cap: cap.max(512),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Returns `payload` inline when it fits, or writes it to a file and returns an
    /// outline with a handle.
    pub fn cap_value(&self, tool: &str, payload: &Value) -> Capped {
        let compact = payload.to_string();
        let evidence_ids = evidence_ids(&compact);
        if compact.len() <= self.cap {
            return Capped {
                value: payload.clone(),
                handle: None,
                path: None,
                bytes: compact.len(),
                evidence_ids,
            };
        }
        let pretty = serde_json::to_string_pretty(payload).unwrap_or(compact.clone());
        let (handle, path) = match self.write(tool, "json", &pretty) {
            Ok(written) => written,
            Err(e) => {
                // Without a scratch file the result is cut, never sent whole.
                return Capped {
                    value: json!({
                        "truncated": true,
                        "spill_error": e,
                        "preview": crate::clip(&compact, self.cap / 2),
                    }),
                    handle: None,
                    path: None,
                    bytes: compact.len(),
                    evidence_ids,
                };
            }
        };
        let lines = pretty.lines().count();
        let mut outline = json!({
            "handle": handle,
            "bytes": compact.len(),
            "lines": lines,
            "evidence_ids": evidence_ids.iter().take(OUTLINE_IDS).collect::<Vec<_>>(),
            "more_evidence_ids": evidence_ids.len().saturating_sub(OUTLINE_IDS),
            "read_more": format!("re_evidence {{\"handle\": \"{handle}\", \"offset\": 0, \"limit\": 80}} or add \"grep\""),
        });
        // The preview gets what is left of the cap after the outline itself.
        let room = self.cap.saturating_sub(outline.to_string().len() + 32);
        outline["preview"] = shrink(payload, room);
        Capped {
            value: outline,
            handle: Some(handle),
            path: Some(path),
            bytes: compact.len(),
            evidence_ids,
        }
    }

    /// Writes a payload to a file whatever its size, for records that are always kept
    /// behind a handle. Returns the handle, the file, and its size.
    pub fn keep(&self, tool: &str, payload: &Value) -> Result<(String, PathBuf, usize), String> {
        let pretty = serde_json::to_string_pretty(payload).map_err(|e| e.to_string())?;
        let (handle, path) = self.write(tool, "json", &pretty)?;
        Ok((handle, path, pretty.len()))
    }

    /// Like `cap_value` for plain text, such as a log.
    pub fn cap_text(&self, tool: &str, text: &str) -> Capped {
        let evidence_ids = evidence_ids(text);
        if text.len() <= self.cap {
            return Capped {
                value: Value::String(text.to_string()),
                handle: None,
                path: None,
                bytes: text.len(),
                evidence_ids,
            };
        }
        match self.write(tool, "txt", text) {
            Ok((handle, path)) => {
                let head = crate::clip(text, self.cap / 2);
                Capped {
                    value: json!({
                        "handle": handle,
                        "bytes": text.len(),
                        "lines": text.lines().count(),
                        "evidence_ids": evidence_ids.iter().take(OUTLINE_IDS).collect::<Vec<_>>(),
                        "head": head,
                    }),
                    handle: Some(handle),
                    path: Some(path),
                    bytes: text.len(),
                    evidence_ids,
                }
            }
            Err(e) => Capped {
                value: json!({"truncated": true, "spill_error": e, "head": crate::clip(text, self.cap / 2)}),
                handle: None,
                path: None,
                bytes: text.len(),
                evidence_ids,
            },
        }
    }

    /// Writes a payload under its content hash, so the same output is stored once.
    fn write(&self, tool: &str, ext: &str, text: &str) -> Result<(String, PathBuf), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("could not create {}: {e}", self.dir.display()))?;
        let handle = handle_for(text);
        let path = self.dir.join(format!("{handle}.{ext}"));
        if !path.is_file() {
            std::fs::write(&path, text)
                .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            let _ = std::fs::write(self.dir.join(format!("{handle}.tool")), tool);
        }
        Ok((handle, path))
    }

    /// The file behind a handle in this session's folder.
    pub fn find(&self, handle: &str) -> Option<PathBuf> {
        if !valid_handle(handle) {
            return None;
        }
        ["json", "txt"]
            .iter()
            .map(|ext| self.dir.join(format!("{handle}.{ext}")))
            .find(|p| p.is_file())
    }
}

/// The handle of a stored text: the start of its content hash.
pub(crate) fn handle_for(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("rs_{hex}")
}

/// Lists a file another tool already wrote, holding exactly `text`, in the evidence index
/// at `memory_db`, so it can be read by the returned handle like any spilled result. The
/// file is not copied.
pub fn index_file(
    memory_db: &Path,
    path: &Path,
    text: &str,
    made_by: &str,
) -> Result<String, String> {
    let handle = handle_for(text);
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    makingrest_memory::SqliteStore::open(memory_db)
        .and_then(|store| {
            store.re_record_spill(
                &handle,
                &path.display().to_string(),
                made_by,
                None,
                text.len(),
            )
        })
        .map_err(|e| e.to_string())?;
    Ok(handle)
}

/// Whether `handle` looks like one this module makes. Handles become file names, so
/// anything else is refused.
pub fn valid_handle(handle: &str) -> bool {
    handle.len() == 15
        && handle.starts_with("rs_")
        && handle[3..].chars().all(|c| c.is_ascii_hexdigit())
}

/// Lines `offset..offset+limit` of a file, numbered from 1, or with `grep` only the
/// lines containing it (case ignored) from `offset` on. Capped to `cap` bytes.
pub fn read_lines(
    path: &Path,
    offset: usize,
    limit: usize,
    grep: Option<&str>,
    cap: usize,
) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("could not read {}: {e}", path.display()))?;
    let total = text.lines().count();
    let limit = limit.clamp(1, MAX_READ_LINES);
    let needle = grep.map(str::to_ascii_lowercase).filter(|g| !g.is_empty());
    let mut out = String::new();
    let mut shown = 0;
    let mut next = None;
    for (i, line) in text.lines().enumerate().skip(offset) {
        if let Some(n) = &needle
            && !line.to_ascii_lowercase().contains(n.as_str())
        {
            continue;
        }
        let row = format!("{:>6}| {}\n", i + 1, crate::clip(line, 400));
        if shown >= limit || out.len() + row.len() > cap {
            next = Some(i);
            break;
        }
        out.push_str(&row);
        shown += 1;
    }
    Ok(json!({
        "total_lines": total,
        "shown": shown,
        "next_offset": next,
        "lines": out,
    }))
}

/// Every distinct REA evidence id (`ev_` and 64 hex digits) in `text`, in order.
pub fn evidence_ids(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(pos) = text[i..].find("ev_") {
        let start = i + pos;
        let digits = &bytes[start + 3..];
        let run = digits
            .iter()
            .take_while(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(*b))
            .count();
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        if run == 64 && before_ok {
            let id = text[start..start + 67].to_string();
            if !found.contains(&id) {
                found.push(id);
            }
            i = start + 67;
        } else {
            i = start + 3;
        }
    }
    found
}

/// A shallow copy of `value` that fits in about `budget` bytes: long strings clipped,
/// long arrays shown by their first items and a count, deep objects summarised.
pub fn shrink(value: &Value, budget: usize) -> Value {
    for (depth, items, chars) in [(4, 6, 160), (3, 4, 100), (2, 3, 60), (1, 2, 40)] {
        let small = shrink_at(value, depth, items, chars);
        if small.to_string().len() <= budget {
            return small;
        }
    }
    json!(format!("{} bytes; read by handle", value.to_string().len()))
}

fn shrink_at(value: &Value, depth: usize, items: usize, chars: usize) -> Value {
    match value {
        Value::String(s) => Value::String(crate::clip(s, chars)),
        Value::Array(list) => {
            if depth == 0 {
                return json!(format!("[{} items]", list.len()));
            }
            let mut out: Vec<Value> = list
                .iter()
                .take(items)
                .map(|v| shrink_at(v, depth - 1, items, chars))
                .collect();
            if list.len() > items {
                out.push(json!(format!("... {} more", list.len() - items)));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            if depth == 0 {
                return json!(format!("{{{} keys}}", map.len()));
            }
            let mut out = Map::new();
            for (k, v) in map.iter().take(items * 3) {
                out.insert(k.clone(), shrink_at(v, depth - 1, items, chars));
            }
            if map.len() > items * 3 {
                out.insert(
                    "...".into(),
                    json!(format!("{} more keys", map.len() - items * 3)),
                );
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_evidence_id(seed: &str) -> String {
        let digest = Sha256::digest(format!("evidence:{seed}").as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("ev_{hex}")
    }

    #[test]
    fn small_results_stay_inline() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::new(dir.path(), 1024);
        let capped = spill.cap_value("t", &json!({"a": 1}));
        assert_eq!(capped.value, json!({"a": 1}));
        assert!(capped.handle.is_none());
        assert_eq!(
            std::fs::read_dir(dir.path())
                .map(|d| d.count())
                .unwrap_or(0),
            0
        );
    }

    #[test]
    fn large_results_spill_with_a_handle_and_stay_under_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::new(dir.path(), 2048);
        let ids: Vec<String> = (0..20).map(|i| mock_evidence_id(&i.to_string())).collect();
        let rows: Vec<Value> = (0..5000)
            .map(|i| json!({"address": format!("0x{i:x}"), "evidence": ids[i % 20]}))
            .collect();
        let payload = json!({"rows": rows});
        let capped = spill.cap_value("re_search", &payload);
        let handle = capped.handle.clone().unwrap();
        assert!(valid_handle(&handle));
        assert!(
            capped.value.to_string().len() <= 2048,
            "{}",
            capped.value.to_string().len()
        );
        assert_eq!(capped.evidence_ids.len(), 20);
        assert_eq!(capped.value["evidence_ids"].as_array().unwrap().len(), 12);
        // The same payload is stored once, under the same handle.
        assert_eq!(
            spill.cap_value("re_search", &payload).handle.unwrap(),
            handle
        );
        let path = spill.find(&handle).unwrap();
        let page = read_lines(&path, 0, 10, None, 4096).unwrap();
        assert_eq!(page["shown"], 10);
        assert_eq!(page["next_offset"], 10);
        let hits = read_lines(&path, 0, 5, Some("0x1f3"), 4096).unwrap();
        assert!(hits["lines"].as_str().unwrap().contains("0x1f3"));
        assert!(spill.find("../etc/passwd").is_none());
    }

    #[test]
    fn evidence_ids_are_found_once_and_only_whole() {
        let id = mock_evidence_id("x");
        let text = format!("a {id} b {id} c ev_1234 xev_{}", &id[3..]);
        assert_eq!(evidence_ids(&text), vec![id]);
    }

    #[test]
    fn shrinking_respects_the_budget() {
        let big = json!({"list": (0..1000).collect::<Vec<_>>(), "text": "x".repeat(10_000)});
        for budget in [64, 300, 2000] {
            assert!(
                shrink(&big, budget).to_string().len() <= budget + 8,
                "{budget}"
            );
        }
    }
}
