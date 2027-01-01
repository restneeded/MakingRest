//! Bounded queries over one stored JSON result.
//!
//! A query names the rows with a JSON path, keeps those that pass every filter, and
//! projects the fields asked for. It is data only: there is no expression language, so
//! nothing in a query is ever evaluated. Every row carries the concrete path it came from,
//! and a page says how many rows matched in all, so a short answer never looks complete
//! when it is not.

use crate::{clip, spill};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Most bytes one query answer takes, whatever the run's own output cap allows.
pub const MAX_INLINE_BYTES: usize = 4 * 1024;
/// Largest stored result a query parses.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 200;
const MAX_SELECT: usize = 24;
const MAX_FILTERS: usize = 8;
const MAX_PATH_CHARS: usize = 512;
/// Kept free in a page for the cursor, the counts, and the note about a clipped row.
const PAGE_RESERVE: usize = 220;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Key(String),
    Index(usize),
    /// Every item of an array, or every value of an object.
    All,
}

/// A JSON path: `frames[*].actors[0].name`, with `["a.b"]` for keys that are not plain.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JsonPath(Vec<Step>);

impl JsonPath {
    fn parse(text: &str) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "malformed JSON path `{}`: {why}. Use keys, [0], [*], and [\"odd.key\"], as in frames[*].actors[0].name",
                clip(text, 80)
            )
        };
        let trimmed = text.trim();
        if trimmed.chars().count() > MAX_PATH_CHARS {
            return Err(bad("it is too long"));
        }
        let mut rest = match trimmed.strip_prefix('$') {
            Some(after) if after.is_empty() || after.starts_with(['.', '[']) => after,
            _ => trimmed,
        };
        // Only a path that starts at `$` may start with a dot.
        let rooted = rest.len() != trimmed.len();
        if trimmed.is_empty() {
            return Err(bad("it is empty; `$` is the whole result"));
        }
        let mut steps = Vec::new();
        while !rest.is_empty() {
            if let Some(inner) = rest.strip_prefix('[') {
                let (step, after) = bracket(inner).map_err(bad)?;
                steps.push(step);
                rest = after;
                continue;
            }
            rest = match rest.strip_prefix('.') {
                Some(_) if steps.is_empty() && !rooted => {
                    return Err(bad("it starts with a dot"));
                }
                Some(after) => after,
                None if steps.is_empty() => rest,
                None => return Err(bad("a dot is missing after `]`")),
            };
            let end = rest.find(['.', '[']).unwrap_or(rest.len());
            let key = &rest[..end];
            if key.is_empty() {
                return Err(bad("a key is empty"));
            }
            if key.contains([']', '"', '\'']) {
                return Err(bad("a bracket or quote is out of place"));
            }
            steps.push(match key {
                "*" => Step::All,
                key => Step::Key(key.to_string()),
            });
            rest = &rest[end..];
        }
        Ok(Self(steps))
    }

    fn has_wildcard(&self) -> bool {
        self.0.contains(&Step::All)
    }

    /// Every value the path names, with the concrete path to each.
    fn rows<'a>(&self, root: &'a Value) -> Vec<(String, &'a Value)> {
        let mut out = Vec::new();
        walk(root, &self.0, &mut Vec::new(), &mut |at, value| {
            out.push((render(at), value));
        });
        out
    }

    fn values<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut out = Vec::new();
        walk(root, &self.0, &mut Vec::new(), &mut |_, value| {
            out.push(value)
        });
        out
    }
}

/// Reads what follows a `[`, up to and past its `]`.
fn bracket(inner: &str) -> Result<(Step, &str), &'static str> {
    if let Some(quote) = inner.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        let mut key = String::new();
        let mut chars = inner.char_indices().skip(1);
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                key.push(chars.next().ok_or("a quote is not closed")?.1);
            } else if c == quote {
                let after = inner[i + 1..]
                    .strip_prefix(']')
                    .ok_or("a `]` is missing after a quoted key")?;
                return Ok((Step::Key(key), after));
            } else {
                key.push(c);
            }
        }
        return Err("a quote is not closed");
    }
    let (body, after) = inner.split_once(']').ok_or("a `[` is not closed")?;
    if body == "*" {
        return Ok((Step::All, after));
    }
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return Err("brackets hold an index from 0, *, or a quoted key");
    }
    let index = body.parse().map_err(|_| "an index is too large")?;
    Ok((Step::Index(index), after))
}

fn walk<'a>(
    value: &'a Value,
    steps: &[Step],
    at: &mut Vec<Step>,
    found: &mut dyn FnMut(&[Step], &'a Value),
) {
    let Some((step, rest)) = steps.split_first() else {
        found(at, value);
        return;
    };
    let mut go = |step: Step, child: &'a Value| {
        at.push(step);
        walk(child, rest, at, found);
        at.pop();
    };
    match (step, value) {
        (Step::Key(key), Value::Object(map)) => {
            if let Some(child) = map.get(key) {
                go(step.clone(), child);
            }
        }
        (Step::Index(i), Value::Array(items)) => {
            if let Some(child) = items.get(*i) {
                go(step.clone(), child);
            }
        }
        (Step::All, Value::Array(items)) => {
            for (i, child) in items.iter().enumerate() {
                go(Step::Index(i), child);
            }
        }
        (Step::All, Value::Object(map)) => {
            for (key, child) in map {
                go(Step::Key(key.clone()), child);
            }
        }
        _ => {}
    }
}

/// The path as text that parses back to the same steps.
fn render(steps: &[Step]) -> String {
    if steps.is_empty() {
        return "$".into();
    }
    let mut out = String::new();
    for step in steps {
        match step {
            Step::Index(i) => out.push_str(&format!("[{i}]")),
            Step::All => out.push_str("[*]"),
            Step::Key(key) => {
                let plain = !key.is_empty()
                    && key.trim() == key
                    && !key.contains(['.', '[', ']', '"', '\'', '$', '*']);
                if plain {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(key);
                } else {
                    let quoted = key.replace('\\', "\\\\").replace('"', "\\\"");
                    out.push_str(&format!("[\"{quoted}\"]"));
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Test {
    Eq(Value),
    /// Null or absent, or with `false` the opposite.
    Null(bool),
}

#[derive(Debug, Clone, PartialEq)]
struct Filter {
    path: JsonPath,
    test: Test,
}

impl Filter {
    fn parse(value: &Value) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "malformed filter {}: {why}. Use {{\"path\": \"team\", \"eq\": 2}} or {{\"path\": \"owner\", \"null\": true}}",
                clip(&value.to_string(), 80)
            )
        };
        let fields = value
            .as_object()
            .ok_or_else(|| bad("it is not an object"))?;
        if let Some(key) = fields
            .keys()
            .find(|k| !matches!(k.as_str(), "path" | "eq" | "null"))
        {
            return Err(bad(&format!("unknown key `{}`", clip(key, 40))));
        }
        let path = fields
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("`path` is not a string"))?;
        let test = match (fields.get("eq"), fields.get("null")) {
            (Some(Value::Null), None) => Test::Null(true),
            (Some(Value::Array(_) | Value::Object(_)), None) => {
                return Err(bad("`eq` takes a string, number, or boolean"));
            }
            (Some(wanted), None) => Test::Eq(wanted.clone()),
            (None, Some(Value::Bool(null))) => Test::Null(*null),
            (None, Some(_)) => return Err(bad("`null` is not a boolean")),
            _ => return Err(bad("give one of `eq` and `null`")),
        };
        Ok(Self {
            path: JsonPath::parse(path)?,
            test,
        })
    }

    /// Whether a row passes. With a wildcard, any equal value is enough.
    fn passes(&self, row: &Value) -> bool {
        let values = self.path.values(row);
        match &self.test {
            Test::Eq(wanted) => values.iter().any(|v| same(v, wanted)),
            Test::Null(null) => values.iter().all(|v| v.is_null()) == *null,
        }
    }

    fn describe(&self) -> Value {
        let path = render(&self.path.0);
        match &self.test {
            Test::Eq(wanted) => json!({"path": path, "eq": wanted}),
            // Not named `null`: the macro would read that as the literal.
            Test::Null(wanted) => json!({"path": path, "null": wanted}),
        }
    }
}

/// Equality by value: 1 and 1.0 are the same number. Whole numbers are compared exactly,
/// since a 64-bit address does not survive a trip through a float.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            x == y || ((x.is_f64() || y.is_f64()) && x.as_f64() == y.as_f64())
        }
        _ => a == b,
    }
}

/// A checked query, ready to run on its source.
#[derive(Debug, Clone)]
pub struct Query {
    path: JsonPath,
    select: Vec<(String, JsonPath)>,
    filters: Vec<Filter>,
    limit: usize,
    offset: usize,
    /// Ties a cursor to the handle, path, and filters it was made for.
    tag: String,
    pub save: bool,
}

/// What a query found: every matching row, before paging.
#[derive(Debug)]
pub struct Matches {
    at: Vec<String>,
    rows: Vec<Value>,
    /// Rows the path named, before filtering.
    scanned: usize,
}

impl Query {
    /// Checks the arguments. Nothing is read until they are all good.
    pub fn parse(handle: &str, args: &Value) -> Result<Self, String> {
        let path = match &args["path"] {
            Value::Null => JsonPath(Vec::new()),
            Value::String(text) => JsonPath::parse(text)?,
            _ => return Err("malformed JSON path: `path` is not a string".into()),
        };
        let mut select: Vec<(String, JsonPath)> = Vec::new();
        for item in list(args, "select", MAX_SELECT)? {
            let name = item
                .as_str()
                .ok_or("malformed select: every item is a path, such as \"pos.x\"")?
                .trim();
            let parsed = JsonPath::parse(name)?;
            if !select.iter().any(|(known, _)| known == name) {
                select.push((name.to_string(), parsed));
            }
        }
        let filters = list(args, "where", MAX_FILTERS)?
            .iter()
            .map(Filter::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let limit = match &args["limit"] {
            Value::Null => DEFAULT_LIMIT,
            n => n
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("malformed limit: give a whole number from 1 to 200")?
                .min(MAX_LIMIT as u64) as usize,
        };
        let save = match &args["save"] {
            Value::Null => false,
            Value::Bool(save) => *save,
            _ => return Err("malformed save: give true or false".into()),
        };
        let mut query = Self {
            path,
            select,
            filters,
            limit,
            offset: 0,
            tag: String::new(),
            save,
        };
        let identity = json!([handle, render(&query.path.0), query.described_filters()]);
        query.tag = Sha256::digest(identity.to_string().as_bytes())
            .iter()
            .take(4)
            .map(|b| format!("{b:02x}"))
            .collect();
        query.offset = match &args["cursor"] {
            Value::Null => 0,
            cursor => {
                let text = cursor.as_str().unwrap_or_default();
                let (offset, tag) = text
                    .split_once('-')
                    .and_then(|(n, tag)| Some((n.parse::<usize>().ok()?, tag)))
                    .ok_or("malformed cursor: pass `next_cursor` back as it was given")?;
                if tag != query.tag {
                    return Err("malformed cursor: it belongs to another query; keep `handle`, `path`, and `where` the same, or start without a cursor".into());
                }
                offset
            }
        };
        Ok(query)
    }

    /// The row path, to name what a saved result holds.
    pub fn path_text(&self) -> String {
        render(&self.path.0)
    }

    fn described_filters(&self) -> Vec<Value> {
        self.filters.iter().map(Filter::describe).collect()
    }

    pub fn run(&self, source: &Value) -> Matches {
        let named = self.path.rows(source);
        let scanned = named.len();
        let mut at = Vec::new();
        let mut rows = Vec::new();
        for (path, row) in named {
            if self.filters.iter().all(|f| f.passes(row)) {
                at.push(path);
                rows.push(self.project(row));
            }
        }
        Matches { at, rows, scanned }
    }

    /// The fields asked for, under the paths they were asked by. An absent field is left
    /// out, so it cannot be taken for a null the source really holds.
    fn project(&self, row: &Value) -> Value {
        if self.select.is_empty() {
            return row.clone();
        }
        let mut out = Map::new();
        for (name, path) in &self.select {
            let values = path.values(row);
            if path.has_wildcard() {
                out.insert(name.clone(), json!(values));
            } else if let Some(value) = values.first() {
                out.insert(name.clone(), (*value).clone());
            }
        }
        Value::Object(out)
    }

    /// Every match as a result of its own, with the query and source it came from.
    pub fn derived(&self, handle: &str, found: &Matches) -> Value {
        json!({
            "derived_from": {
                "handle": handle,
                "path": self.path_text(),
                "select": self.select.iter().map(|(name, _)| name).collect::<Vec<_>>(),
                "where": self.described_filters(),
            },
            "total": found.rows.len(),
            "at": found.at,
            "rows": found.rows,
        })
    }

    /// One page that fits in `cap` bytes. `head` holds the source and any saved handle. At
    /// least one row is always shown, clipped when it is too large, so paging always ends.
    pub fn page(&self, head: Map<String, Value>, found: &Matches, cap: usize) -> Value {
        let mut out = head;
        out.insert("total".into(), json!(found.rows.len()));
        out.insert("scanned".into(), json!(found.scanned));
        let used = Value::Object(out.clone()).to_string().len() + PAGE_RESERVE;
        let mut room = cap.saturating_sub(used);
        let mut at: Vec<Value> = Vec::new();
        let mut rows: Vec<Value> = Vec::new();
        let matched = found.at.iter().zip(&found.rows);
        for (path, row) in matched.skip(self.offset).take(self.limit) {
            let place = json!(path);
            let size = place.to_string().len() + row.to_string().len() + 2;
            if size <= room {
                room -= size;
                at.push(place);
                rows.push(row.clone());
                continue;
            }
            if rows.is_empty() {
                let place = json!(clip(path, 200));
                let left = room.saturating_sub(place.to_string().len() + 2);
                rows.push(spill::shrink(row, left));
                at.push(place);
                out.insert(
                    "clipped".into(),
                    json!("this row is too large to show whole; select fewer fields or use a longer path"),
                );
            }
            break;
        }
        let next = self.offset.saturating_add(rows.len());
        out.insert("shown".into(), json!(rows.len()));
        out.insert("rows".into(), json!(rows));
        out.insert("at".into(), json!(at));
        if next < found.rows.len() {
            out.insert("next_cursor".into(), json!(format!("{next}-{}", self.tag)));
        }
        Value::Object(out)
    }
}

fn list<'a>(args: &'a Value, key: &str, most: usize) -> Result<&'a [Value], String> {
    match &args[key] {
        Value::Null => Ok(&[]),
        Value::Array(items) if items.len() <= most => Ok(items),
        Value::Array(_) => Err(format!("malformed {key}: at most {most} items")),
        _ => Err(format!("malformed {key}: give an array")),
    }
}

/// Reads a stored result as JSON. Several JSON values, one per line, are read as an array.
pub fn load(handle: &str, path: &Path) -> Result<Value, String> {
    let fail = |e: std::io::Error| format!("could not read {}: {e}", path.display());
    let size = std::fs::metadata(path).map_err(fail)?.len();
    if size > MAX_SOURCE_BYTES {
        return Err(format!(
            "stored result `{handle}` is too large to query ({size} bytes)"
        ));
    }
    let bytes = std::fs::read(path).map_err(fail)?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    if let Ok(value) = serde_json::from_str(text) {
        return Ok(value);
    }
    let lines: Option<Vec<Value>> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).ok())
        .collect();
    lines
        .filter(|lines| !lines.is_empty())
        .map(Value::Array)
        .ok_or_else(|| format!("stored result `{handle}` is not JSON"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three frames of actors, with a null, an absent, and a set `owner` in each.
    pub(crate) fn frames() -> Value {
        let frames: Vec<Value> = (0..3)
            .map(|f| {
                json!({"frame": f, "actors": [
                    {"id": f * 10, "team": 1, "owner": null, "pos": {"x": 1.5, "y": f}},
                    {"id": f * 10 + 1, "team": 2, "pos": {"x": 2.0, "y": f}, "tags": ["a", "b"]},
                    {"id": f * 10 + 2, "team": 2, "owner": "p1", "pos": {"x": 3, "y": f}},
                ]})
            })
            .collect();
        json!({"ok": true, "frames": frames, "odd.key": {"a\"b": 7}})
    }

    fn run(args: Value) -> Value {
        let q = Query::parse("rs_0", &args).unwrap();
        q.page(Map::new(), &q.run(&frames()), MAX_INLINE_BYTES)
    }

    #[test]
    fn paths_project_nested_rows_across_frames() {
        let out = run(
            json!({"path": "frames[*].actors[*]", "select": ["id", "pos.x", "tags[*]", "owner"]}),
        );
        assert_eq!(out["total"], 9);
        assert_eq!(out["scanned"], 9);
        assert_eq!(out["at"][4], "frames[1].actors[1]");
        // An explicit null stays; an absent field is left out.
        assert_eq!(
            out["rows"][0],
            json!({"id": 0, "pos.x": 1.5, "tags[*]": [], "owner": null})
        );
        assert_eq!(
            out["rows"][1],
            json!({"id": 1, "pos.x": 2.0, "tags[*]": ["a", "b"]})
        );
        assert!(out.get("next_cursor").is_none());

        assert_eq!(
            run(json!({"path": "$.frames[2].frame"}))["rows"],
            json!([2])
        );
        let odd = run(json!({"path": "[\"odd.key\"][*]"}));
        assert_eq!(odd["rows"], json!([7]));
        // The path of a row can be given back as a query.
        assert_eq!(run(json!({"path": odd["at"][0]}))["rows"], json!([7]));
        let none = run(json!({"path": "frames[9].actors[*]"}));
        assert_eq!((&none["total"], &none["scanned"]), (&json!(0), &json!(0)));
    }

    #[test]
    fn filters_match_equal_and_null_values() {
        let ids = |filters: Value| {
            run(json!({"path": "frames[0].actors[*]", "select": ["id"], "where": filters}))["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].as_i64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(json!([{"path": "team", "eq": 2}])), [1, 2]);
        assert_eq!(ids(json!([{"path": "pos.x", "eq": 3.0}])), [2]);
        assert_eq!(ids(json!([{"path": "team", "eq": "2"}])), [0i64; 0]);
        assert_eq!(ids(json!([{"path": "tags[*]", "eq": "b"}])), [1]);
        assert_eq!(ids(json!([{"path": "owner", "null": true}])), [0, 1]);
        assert_eq!(ids(json!([{"path": "owner", "eq": null}])), [0, 1]);
        assert_eq!(ids(json!([{"path": "owner", "null": false}])), [2]);
        assert_eq!(
            ids(json!([{"path": "team", "eq": 2}, {"path": "owner", "null": true}])),
            [1]
        );
        // Neighbouring 64-bit addresses are equal as floats, but not here.
        assert!(!same(&json!(u64::MAX), &json!(u64::MAX - 1)));
    }

    #[test]
    fn malformed_queries_say_what_is_wrong() {
        for path in [
            "",
            "a..b",
            "a.",
            ".a",
            "a[",
            "a[]",
            "a[-1]",
            "a[x]",
            "a[0]b",
            "a]",
            "[\"a]",
            "a[?(@.x==1)]",
            "a[99999999999999999999999]",
        ] {
            let err = Query::parse("rs_0", &json!({"path": path})).unwrap_err();
            assert!(err.starts_with("malformed JSON path"), "{path}: {err}");
        }
        for args in [
            json!({"path": 1}),
            json!({"select": "id"}),
            json!({"select": [1]}),
            json!({"where": {"path": "a"}}),
            json!({"where": [{"path": "a"}]}),
            json!({"where": [{"path": "a", "eq": 1, "null": true}]}),
            json!({"where": [{"path": "a", "eq": [1]}]}),
            json!({"where": [{"path": "a", "gt": 1}]}),
            json!({"where": [{"eq": 1}]}),
            json!({"limit": 0}),
            json!({"limit": -3}),
            json!({"save": "yes"}),
            json!({"cursor": "x"}),
            json!({"cursor": 5}),
            json!({"cursor": "5-00000000"}),
        ] {
            let err = Query::parse("rs_0", &args).unwrap_err();
            assert!(err.starts_with("malformed "), "{args}: {err}");
        }
    }

    #[test]
    fn a_cursor_visits_every_match_once_and_only_for_its_own_query() {
        let mut args = json!({"path": "frames[*].actors[*]", "select": ["id"],
            "where": [{"path": "team", "eq": 2}], "limit": 4});
        let first = run(args.clone());
        assert_eq!(
            (&first["total"], &first["scanned"], &first["shown"]),
            (&json!(6), &json!(9), &json!(4))
        );
        args["cursor"] = first["next_cursor"].clone();
        let second = run(args.clone());
        assert_eq!(second["rows"], json!([{"id": 21}, {"id": 22}]));
        assert!(second.get("next_cursor").is_none());
        // A page size or projection may change on the way; the matches may not.
        args["limit"] = json!(1);
        args["select"] = json!(["team"]);
        assert_eq!(run(args.clone())["rows"], json!([{"team": 2}]));
        args["where"] = json!([]);
        assert!(Query::parse("rs_0", &args).is_err());

        // Null and not null are different queries, in cursors and in a saved lineage.
        let owner = |absent: bool| {
            json!({"path": "frames[*].actors[*]", "limit": 1,
            "where": [{"path": "owner", "null": absent}]})
        };
        let mut other = owner(false);
        other["cursor"] = run(owner(true))["next_cursor"].clone();
        assert!(other["cursor"].is_string());
        assert!(Query::parse("rs_0", &other).is_err());
        let q = Query::parse("rs_0", &owner(false)).unwrap();
        let derived = q.derived("rs_0", &q.run(&frames()));
        assert_eq!(
            derived["derived_from"]["where"][0]["null"],
            Value::Bool(false)
        );
    }

    #[test]
    fn pages_stay_under_the_cap_and_always_move_on() {
        let source = json!({"rows": (0..300)
            .map(|i| json!({"i": i, "text": "\"é".repeat(if i == 7 { 9000 } else { 40 })}))
            .collect::<Vec<_>>()});
        let mut args = json!({"path": "rows[*]", "limit": 200});
        let (mut seen, mut clipped) = (0, 0);
        loop {
            let q = Query::parse("rs_0", &args).unwrap();
            let page = q.page(Map::new(), &q.run(&source), MAX_INLINE_BYTES);
            assert!(page.to_string().len() <= MAX_INLINE_BYTES, "{page}");
            assert_eq!(page["total"], 300);
            assert_eq!(page["at"][0], format!("rows[{seen}]"));
            seen += page["shown"].as_u64().unwrap();
            clipped += usize::from(page.get("clipped").is_some());
            match page.get("next_cursor") {
                Some(next) => args["cursor"] = next.clone(),
                None => break,
            }
        }
        assert_eq!((seen, clipped), (300, 1));
    }

    #[test]
    fn sources_may_be_one_value_or_one_per_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "{\"frame\":0}\r\n\n{\"frame\":1}\n").unwrap();
        assert_eq!(
            load("rs_0", &path).unwrap(),
            json!([{"frame": 0}, {"frame": 1}])
        );
        for text in ["plain words", "", "{\"cut\": [1, "] {
            std::fs::write(&path, text).unwrap();
            assert!(load("rs_0", &path).unwrap_err().ends_with("is not JSON"));
        }
    }
}
