//! Bounded queries over one stored JSON result.
//!
//! A query names the rows with a JSON path, keeps those that pass every filter, and
//! projects the fields asked for. It may also order the rows, keep the first few, drop
//! repeats, or count them by one field. It is data only: there is no expression language, so
//! nothing in a query is ever evaluated. Every row carries the concrete path it came from,
//! and a page says how many rows matched in all, so a short answer never looks complete
//! when it is not.
//!
//! The steps run in one fixed order: the filters, which read left rows; the join; then
//! sort, distinct or group, top, and the page, which all read the joined pair. A diff comes
//! before the filters instead: filtering one side first would make rows look added.

mod diff;
mod join;

use crate::{clip, spill};
use diff::Diff;
use join::{Budget, Join, Other, Right, Row};
use serde_json::{Map, Number, Value, json};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::Path;

/// Most bytes one query answer takes, whatever the run's own output cap allows.
pub const MAX_INLINE_BYTES: usize = 4 * 1024;
/// Largest stored result a query parses.
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 200;
const MAX_SELECT: usize = 24;
const MAX_FILTERS: usize = 8;
const MAX_SORT: usize = 4;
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
pub(crate) struct JsonPath(Vec<Step>);

impl JsonPath {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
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

    pub(crate) fn has_wildcard(&self) -> bool {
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

    pub(crate) fn values<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        values_at(root, &self.0)
    }

    /// Whether the path names nothing only because each array a `[*]` in it reads is empty.
    pub(crate) fn over_nothing(&self, root: &Value) -> bool {
        // The steps past the last place the path gets to.
        let reached = (0..self.0.len()).rev().find_map(|n| {
            let values = values_at(root, &self.0[..n]);
            (!values.is_empty()).then_some((n, values))
        });
        reached.is_some_and(|(n, values)| {
            self.0[n] == Step::All
                && values
                    .iter()
                    .all(|value| value.as_array().is_some_and(Vec::is_empty))
        })
    }

    /// The path as text that parses back to it.
    pub(crate) fn text(&self) -> String {
        render(&self.0)
    }

    pub(crate) fn starts_with(&self, key: &str) -> bool {
        matches!(self.0.first(), Some(Step::Key(first)) if first == key)
    }

    /// For a path that names nothing: how far it gets, and what is there.
    pub(crate) fn nearest(&self, root: &Value) -> String {
        for n in (0..=self.0.len()).rev() {
            let Some(value) = values_at(root, &self.0[..n]).first().copied() else {
                continue;
            };
            let what = match value {
                Value::Object(map) => {
                    let keys: Vec<&str> = map.keys().take(20).map(String::as_str).collect();
                    format!("an object with {}", clip(&keys.join(", "), 200))
                }
                Value::Array(items) => format!("an array of {}", items.len()),
                other => clip(&other.to_string(), 60),
            };
            return format!("`{}` is {what}", clip(&render(&self.0[..n]), 120));
        }
        "the result is empty".into()
    }
}

fn values_at<'a>(root: &'a Value, steps: &[Step]) -> Vec<&'a Value> {
    let mut out = Vec::new();
    walk(root, steps, &mut Vec::new(), &mut |_, value| {
        out.push(value)
    });
    out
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

    /// Whether a row passes, by the values its path names there. With a wildcard, any equal
    /// value is enough.
    fn passes(&self, values: &[&Value]) -> bool {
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

/// A value's place in the one order that sorting, distinct, and grouping share, or `None`
/// for a field the row does not have. Kinds come first: numbers, hex addresses, other
/// text, booleans, arrays, objects, null, then absent. Two places are equal only when they
/// hold the same value, so 1 and 1.0 are one value, and "0xa" and "0xA" are two.
#[derive(Debug, Clone, Copy)]
struct Place<'a>(Option<&'a Value>);

impl Place<'_> {
    fn kind(&self) -> u8 {
        match self.0 {
            Some(Value::Number(_)) => 0,
            Some(Value::String(text)) if address(text).is_some() => 1,
            Some(Value::String(_)) => 2,
            Some(Value::Bool(_)) => 3,
            Some(Value::Array(_)) => 4,
            Some(Value::Object(_)) => 5,
            Some(Value::Null) => 6,
            None => 7,
        }
    }

    /// Order of two values of one kind.
    fn within(&self, other: &Self) -> Ordering {
        match (self.0, other.0) {
            (Some(Value::Number(a)), Some(Value::Number(b))) => number_order(a, b),
            (Some(Value::String(a)), Some(Value::String(b))) => {
                address(a).cmp(&address(b)).then_with(|| a.cmp(b))
            }
            (Some(Value::Bool(a)), Some(Value::Bool(b))) => a.cmp(b),
            (Some(Value::Array(a)), Some(Value::Array(b))) => a
                .iter()
                .map(|v| Place(Some(v)))
                .cmp(b.iter().map(|v| Place(Some(v)))),
            // A map keeps its keys in order.
            (Some(Value::Object(a)), Some(Value::Object(b))) => a
                .iter()
                .map(|(k, v)| (k, Place(Some(v))))
                .cmp(b.iter().map(|(k, v)| (k, Place(Some(v))))),
            _ => Ordering::Equal,
        }
    }
}

impl Ord for Place<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.kind()
            .cmp(&other.kind())
            .then_with(|| self.within(other))
    }
}

impl PartialOrd for Place<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Place<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Place<'_> {}

/// The number in text like `0x7ff6a0001000`. As plain text, 0x9 would come after 0x10.
fn address(text: &str) -> Option<u64> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    // The parser alone would take a sign.
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

/// Exact order of two numbers. A whole number is never rounded to a float to compare it.
fn number_order(a: &Number, b: &Number) -> Ordering {
    let whole = |n: &Number| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    };
    let float = |n: &Number| n.as_f64().unwrap_or_default();
    let floats = |x: f64, y: f64| x.partial_cmp(&y).unwrap_or(Ordering::Equal);
    let mixed = |x: i128, y: f64| {
        let cut = y.trunc();
        x.cmp(&(cut as i128)).then_with(|| floats(0.0, y - cut))
    };
    match (whole(a), whole(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(x), None) => mixed(x, float(b)),
        (None, Some(y)) => mixed(y, float(a)).reverse(),
        (None, None) => floats(float(a), float(b)),
    }
}

/// One field to order by.
#[derive(Debug, Clone, PartialEq)]
struct SortKey {
    path: JsonPath,
    descending: bool,
}

impl SortKey {
    fn parse(value: &Value) -> Result<Self, String> {
        let bad = |why: &str| {
            format!(
                "malformed sort {}: {why}. Use {{\"path\": \"pos.x\", \"order\": \"desc\"}}",
                clip(&value.to_string(), 80)
            )
        };
        let fields = value
            .as_object()
            .ok_or_else(|| bad("it is not an object"))?;
        if let Some(key) = fields
            .keys()
            .find(|k| !matches!(k.as_str(), "path" | "order"))
        {
            return Err(bad(&format!("unknown key `{}`", clip(key, 40))));
        }
        let path = fields
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("`path` is not a string"))?;
        let path = JsonPath::parse(path)?;
        if path.has_wildcard() {
            return Err(bad("`path` must name one value, without *"));
        }
        let descending = match fields.get("order").and_then(Value::as_str) {
            Some("asc") => false,
            Some("desc") => true,
            _ => return Err(bad("`order` is asc or desc")),
        };
        Ok(Self { path, descending })
    }

    /// The direction turns values around within their kind only. The kinds keep their
    /// places, so null and absent values are last either way.
    fn order(&self, a: &Place, b: &Place) -> Ordering {
        let within = a.within(b);
        a.kind().cmp(&b.kind()).then(if self.descending {
            within.reverse()
        } else {
            within
        })
    }

    fn describe(&self) -> Value {
        let order = if self.descending { "desc" } else { "asc" };
        json!({"path": render(&self.path.0), "order": order})
    }
}

/// A checked query, ready to run on its source.
#[derive(Debug, Clone)]
pub struct Query {
    path: JsonPath,
    select: Vec<(String, JsonPath)>,
    filters: Vec<Filter>,
    join: Option<Join>,
    diff: Option<Diff>,
    sort: Vec<SortKey>,
    /// Keep only this many rows, once they are in order.
    top: Option<usize>,
    distinct: bool,
    group: Option<JsonPath>,
    limit: usize,
    offset: usize,
    /// Ties a cursor to the handle and everything that decides which rows come when.
    tag: String,
    pub save: bool,
}

/// What a query found: every row of the answer, before paging.
#[derive(Debug, Default)]
pub struct Matches {
    /// Where each row is in the source. For a distinct value or a group, its first row.
    /// `None` only for a diff record that the left side does not have.
    at: Vec<Option<String>>,
    /// Where each row's right side is in its own source, or `None` where nothing matched.
    /// Only for a join or diff.
    right_at: Option<Vec<Option<String>>>,
    rows: Vec<Value>,
    /// How many rows hold each distinct value. Only for distinct.
    counts: Option<Vec<usize>>,
    /// Rows the path named, before filtering.
    scanned: usize,
    /// Rows that passed the filters, when the answer's rows are not those.
    matched: Option<usize>,
    /// Rows of the answer before `top` cut it.
    before_top: Option<usize>,
    /// How many rows each side of a join had, and how many found a match.
    join: Option<Value>,
    /// How many records of each kind a diff found, before any filter.
    diff: Option<Value>,
}

impl Matches {
    /// Every row of the answer.
    pub fn into_rows(self) -> Vec<Value> {
        self.rows
    }

    /// Adds the source paths of the answer's rows, in their order.
    fn note_places(&mut self, rows: &[Row], budget: &mut Budget) -> Result<(), String> {
        let joined = budget.is_joined();
        let mut right_at = Vec::new();
        for row in rows {
            budget.charge_bytes(row.at.map_or(0, str::len))?;
            self.at.push(row.at.map(str::to_string));
            match row.right {
                Right::None => {}
                Right::Unmatched => right_at.push(None),
                Right::Match(at, _) => {
                    budget.charge_bytes(at.len())?;
                    right_at.push(Some(at.to_string()));
                }
            }
        }
        self.right_at = joined.then_some(right_at);
        Ok(())
    }

    /// The sizes that say what the answer leaves out.
    fn note_sizes(&self, out: &mut Map<String, Value>) {
        out.insert("total".into(), json!(self.rows.len()));
        if let Some(matched) = self.matched {
            out.insert("matched".into(), json!(matched));
        }
        if let Some(before) = self.before_top {
            out.insert("before_top".into(), json!(before));
        }
        if let Some(join) = &self.join {
            out.insert("join".into(), join.clone());
        }
        if let Some(diff) = &self.diff {
            out.insert("diff".into(), diff.clone());
        }
    }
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
        let join = Join::parse(&args["join"])?;
        let diff = Diff::parse(&args["diff"])?;
        if join.is_some() && diff.is_some() {
            return Err(
                "malformed diff: give join or diff, not both; save one and query it".into(),
            );
        }
        let sort = list(args, "sort", MAX_SORT)?
            .iter()
            .map(SortKey::parse)
            .collect::<Result<Vec<_>, _>>()?;
        let top = match &args["top"] {
            Value::Null => None,
            n => Some(
                n.as_u64()
                    .filter(|n| *n > 0)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("malformed top: give a whole number from 1")?,
            ),
        };
        let distinct = match &args["distinct"] {
            Value::Null => false,
            Value::Bool(distinct) => *distinct,
            _ => return Err("malformed distinct: give true or false".into()),
        };
        let group = match &args["group"] {
            Value::Null => None,
            Value::String(text) => Some(JsonPath::parse(text)?),
            _ => return Err("malformed group: give one path inside a row".into()),
        };
        if let Some(by) = &group {
            if by.has_wildcard() {
                return Err("malformed group: the path must name one value, without *".into());
            }
            if distinct || !select.is_empty() {
                return Err(
                    "malformed group: groups hold only key and count; leave out select and distinct"
                        .into(),
                );
            }
            if let Some(key) = sort
                .iter()
                .find(|s| !matches!(render(&s.path.0).as_str(), "key" | "count"))
            {
                return Err(format!(
                    "malformed sort: groups sort by key or count, not `{}`",
                    clip(&render(&key.path.0), 80)
                ));
            }
        } else if top.is_some() && sort.is_empty() {
            return Err("malformed top: it needs sort or group to say which rows are first".into());
        }
        type Check = fn(&str, &JsonPath) -> Result<(), String>;
        let check: Option<Check> = match (&join, &diff) {
            (Some(_), _) => Some(join::check_side),
            (_, Some(_)) => Some(diff::check_root),
            _ => None,
        };
        if let Some(check) = check {
            for (_, path) in &select {
                check("select", path)?;
            }
            match &group {
                Some(by) => check("group", by)?,
                None => {
                    for key in &sort {
                        check("sort", &key.path)?;
                    }
                }
            }
        }
        if diff.is_some() {
            for filter in &filters {
                diff::check_root("where", &filter.path)?;
            }
        }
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
            join,
            diff,
            sort,
            top,
            distinct,
            group,
            limit,
            offset: 0,
            tag: String::new(),
            save,
        };
        let mut identity = json!([handle, render(&query.path.0), query.described_filters()]);
        let mut shaping = query.described_shaping();
        if query.distinct {
            // The fields decide which rows are repeats.
            shaping.insert("select".into(), query.described_select());
        }
        if let Some(parts) = identity.as_array_mut().filter(|_| !shaping.is_empty()) {
            parts.push(Value::Object(shaping));
        }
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
                    return Err("malformed cursor: it belongs to another query; keep everything but `limit`, `save`, and plain `select` the same, or start without a cursor".into());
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

    /// The handle of the right side of a join or diff, which `run` then needs.
    pub fn right_handle(&self) -> Option<&str> {
        self.other().map(|other| other.handle.as_str())
    }

    fn other(&self) -> Option<&Other> {
        let joined = self.join.as_ref().map(|join| &join.other);
        joined.or(self.diff.as_ref().map(|diff| &diff.other))
    }

    fn described_filters(&self) -> Vec<Value> {
        self.filters.iter().map(Filter::describe).collect()
    }

    fn described_select(&self) -> Value {
        json!(self.select.iter().map(|(name, _)| name).collect::<Vec<_>>())
    }

    /// The operations past filtering, naming only those asked for.
    fn described_shaping(&self) -> Map<String, Value> {
        let mut out = Map::new();
        if let Some(join) = &self.join {
            out.insert("join".into(), join.describe());
        }
        if let Some(diff) = &self.diff {
            out.insert("diff".into(), diff.describe());
        }
        if !self.sort.is_empty() {
            let keys: Vec<Value> = self.sort.iter().map(SortKey::describe).collect();
            out.insert("sort".into(), json!(keys));
        }
        if let Some(top) = self.top {
            out.insert("top".into(), json!(top));
        }
        if self.distinct {
            out.insert("distinct".into(), json!(true));
        }
        if let Some(by) = &self.group {
            out.insert("group".into(), json!(render(&by.0)));
        }
        out
    }

    /// Filters, then joins, then sorts, then drops repeats or counts groups, then keeps the
    /// top rows. A diff is made before the filters, which then read its records. `right` is
    /// the source behind `right_handle`. Only a join or diff can fail: when it is too large,
    /// or a key repeats.
    pub fn run(&self, source: &Value, right: Option<&Value>) -> Result<Matches, String> {
        let mut left = self.path.rows(source);
        let scanned = left.len();
        if self.diff.is_none() {
            left.retain(|(_, row)| self.filters.iter().all(|f| f.passes(&f.path.values(row))));
        }
        let mut budget = Budget::new(self.other().map(|other| other.op));
        let right_rows = match self.other() {
            Some(other) => other.rows(right.ok_or("missing the right side")?)?,
            None => Vec::new(),
        };
        let deltas;
        let (mut joined, mut differing) = (None, None);
        let mut rows: Vec<Row> = if let Some(join) = &self.join {
            let (rows, sizes) = join.pairs(&left, &right_rows)?;
            joined = Some(sizes);
            rows
        } else if let Some(diff) = &self.diff {
            let (found, sizes) = diff.records(&left, &right_rows, &mut budget)?;
            differing = Some(sizes);
            deltas = found;
            let mut rows = Vec::with_capacity(deltas.len());
            for row in deltas.iter().map(|delta| delta.row()) {
                if self.keeps(&row, &mut budget)? {
                    rows.push(row);
                }
            }
            rows
        } else {
            let alone = left.iter().map(|(at, value)| Row {
                at: Some(at),
                value,
                right: Right::None,
                diff: None,
            });
            alone.collect()
        };
        let mut found = match &self.group {
            Some(by) => self.grouped(&rows, by, &mut budget)?,
            None => {
                self.put_in_order(&mut rows, &mut budget)?;
                if self.distinct {
                    self.without_repeats(&rows, &mut budget)?
                } else {
                    let before = rows.len();
                    rows.truncate(self.top.unwrap_or(before));
                    let mut found = Matches {
                        rows: self.project(&rows, &mut budget)?,
                        before_top: self.top.map(|_| before),
                        ..Matches::default()
                    };
                    found.note_places(&rows, &mut budget)?;
                    found
                }
            }
        };
        found.scanned = scanned;
        found.join = joined;
        found.diff = differing;
        Ok(found)
    }

    /// Whether a diff record passes every filter.
    fn keeps(&self, row: &Row, budget: &mut Budget) -> Result<bool, String> {
        for filter in &self.filters {
            if !filter.passes(&row.values(&filter.path, budget)?) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn project(&self, rows: &[Row], budget: &mut Budget) -> Result<Vec<Value>, String> {
        rows.iter()
            .map(|row| row.project(&self.select, budget))
            .collect()
    }

    /// Rows come in source order: array items by index, object values by key, and the
    /// matches of one left row by their own source. The sort is stable, so rows that tie
    /// stay in that order.
    fn put_in_order(&self, rows: &mut Vec<Row>, budget: &mut Budget) -> Result<(), String> {
        if self.sort.is_empty() {
            return Ok(());
        }
        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows.iter() {
            let places = self
                .sort
                .iter()
                .map(|s| place(&s.path, row, budget))
                .collect::<Result<Vec<_>, _>>()?;
            keyed.push((places, *row));
        }
        keyed.sort_by(|(a, _), (b, _)| {
            self.sort
                .iter()
                .zip(a.iter().zip(b))
                .map(|(key, (a, b))| key.order(a, b))
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        for (slot, (_, row)) in rows.iter_mut().zip(keyed) {
            *slot = row;
        }
        Ok(())
    }

    /// Each projected value once, where it first comes up, with how often it does.
    fn without_repeats(&self, rows: &[Row], budget: &mut Budget) -> Result<Matches, String> {
        let values = self.project(rows, budget)?;
        let mut known: BTreeMap<Place, usize> = BTreeMap::new();
        let mut first: Vec<usize> = Vec::new();
        let mut counts: Vec<usize> = Vec::new();
        for (i, value) in values.iter().enumerate() {
            let slot = *known.entry(Place(Some(value))).or_insert(first.len());
            if slot == first.len() {
                first.push(i);
                counts.push(0);
            }
            counts[slot] += 1;
        }
        let before = first.len();
        let keep = self.top.unwrap_or(before);
        first.truncate(keep);
        counts.truncate(keep);
        let mut found = Matches {
            rows: first.iter().map(|i| values[*i].clone()).collect(),
            counts: Some(counts),
            matched: Some(rows.len()),
            before_top: self.top.map(|_| before),
            ..Matches::default()
        };
        let first: Vec<Row> = first.into_iter().map(|i| rows[i]).collect();
        found.note_places(&first, budget)?;
        Ok(found)
    }

    /// One row per value of a field, the most common first unless `sort` says otherwise.
    /// Groups that tie are in the order of their keys.
    fn grouped(&self, rows: &[Row], by: &JsonPath, budget: &mut Budget) -> Result<Matches, String> {
        let mut groups: BTreeMap<Place, (usize, usize)> = BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            groups.entry(place(by, row, budget)?).or_insert((i, 0)).1 += 1;
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        if self.sort.is_empty() {
            groups.sort_by_key(|(_, (_, count))| std::cmp::Reverse(*count));
        }
        let by_count = |key: &SortKey| render(&key.path.0) == "count";
        let keys: Vec<(bool, &SortKey)> = self.sort.iter().map(|k| (by_count(k), k)).collect();
        groups.sort_by(|(a, (_, a_count)), (b, (_, b_count))| {
            keys.iter()
                .map(|(by_count, key)| match (by_count, key.descending) {
                    (true, false) => a_count.cmp(b_count),
                    (true, true) => b_count.cmp(a_count),
                    (false, _) => key.order(a, b),
                })
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        let before = groups.len();
        groups.truncate(self.top.unwrap_or(before));
        let first: Vec<Row> = groups.iter().map(|(_, (first, _))| rows[*first]).collect();
        let counted = groups.into_iter().map(|(key, (_, count))| match key.0 {
            Some(key) => json!({"key": key, "count": count}),
            None => json!({"missing": true, "count": count}),
        });
        let mut found = Matches {
            rows: counted.collect(),
            matched: Some(rows.len()),
            before_top: self.top.map(|_| before),
            ..Matches::default()
        };
        found.note_places(&first, budget)?;
        Ok(found)
    }

    /// The whole answer as a result of its own, with the query and source it came from.
    /// A join or diff too large to be queried again is refused.
    pub fn derived(&self, handle: &str, found: &Matches) -> Result<Value, String> {
        let mut from = self.described_shaping();
        from.insert("handle".into(), json!(handle));
        from.insert("path".into(), json!(self.path_text()));
        from.insert("select".into(), self.described_select());
        from.insert("where".into(), json!(self.described_filters()));
        let mut out = Map::new();
        out.insert("derived_from".into(), Value::Object(from));
        found.note_sizes(&mut out);
        out.insert("at".into(), json!(found.at));
        if let Some(right_at) = &found.right_at {
            out.insert("right_at".into(), json!(right_at));
        }
        out.insert("rows".into(), json!(found.rows));
        if let Some(counts) = &found.counts {
            out.insert("counts".into(), json!(counts));
        }
        let out = Value::Object(out);
        if let Some(other) = self.other() {
            join::check_saved(other.op, &out)?;
        }
        Ok(out)
    }

    /// One page that fits in `cap` bytes. `head` holds the source and any saved handle. At
    /// least one row is always shown, clipped when it is too large, so paging always ends.
    pub fn page(&self, head: Map<String, Value>, found: &Matches, cap: usize) -> Value {
        let mut out = head;
        found.note_sizes(&mut out);
        out.insert("scanned".into(), json!(found.scanned));
        let used = Value::Object(out.clone()).to_string().len() + PAGE_RESERVE;
        let mut room = cap.saturating_sub(used);
        let mut at: Vec<Value> = Vec::new();
        let mut right_at: Vec<Value> = Vec::new();
        let mut rows: Vec<Value> = Vec::new();
        let all = found.at.iter().zip(&found.rows).enumerate();
        for (i, (path, row)) in all.skip(self.offset).take(self.limit) {
            let place = json!(path);
            let count = found.counts.as_ref().map(|c| c[i].to_string().len() + 1);
            let right = found.right_at.as_ref().map(|r| &r[i]);
            let right_place = right.map(|r| json!(r));
            let width = |place: &Option<Value>| {
                place.as_ref().map_or(0, |p| p.to_string().len() + 1) + count.unwrap_or(0)
            };
            let size = place.to_string().len() + row.to_string().len() + 2 + width(&right_place);
            if size <= room {
                room -= size;
                at.push(place);
                right_at.extend(right_place);
                rows.push(row.clone());
                continue;
            }
            if rows.is_empty() {
                let place = json!(path.as_ref().map(|p| clip(p, 200)));
                let right_place = right.map(|r| json!(r.as_ref().map(|r| clip(r, 200))));
                let left = room.saturating_sub(place.to_string().len() + 2 + width(&right_place));
                rows.push(spill::shrink(row, left));
                at.push(place);
                right_at.extend(right_place);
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
        if found.right_at.is_some() {
            out.insert("right_at".into(), json!(right_at));
        }
        if let Some(counts) = &found.counts {
            let shown = counts.iter().skip(self.offset).take(rows.len());
            out.insert("counts".into(), json!(shown.collect::<Vec<_>>()));
        }
        if next < found.rows.len() {
            out.insert("next_cursor".into(), json!(format!("{next}-{}", self.tag)));
        }
        Value::Object(out)
    }
}

/// Where the one value a path names in a row stands in the order.
fn place<'a>(path: &JsonPath, row: &Row<'a>, budget: &mut Budget) -> Result<Place<'a>, String> {
    let value = row.values(path, budget)?.first().copied();
    if let Some(value) = value {
        budget.charge(value)?;
    }
    Ok(Place(value))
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
        q.page(
            Map::new(),
            &q.run(&frames(), None).unwrap(),
            MAX_INLINE_BYTES,
        )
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
            json!({"sort": "id"}),
            json!({"sort": ["id"]}),
            json!({"sort": [{"path": "id"}]}),
            json!({"sort": [{"path": "id", "order": "up"}]}),
            json!({"sort": [{"order": "asc"}]}),
            json!({"sort": [{"path": "id", "order": "asc", "by": 1}]}),
            json!({"sort": [{"path": "tags[*]", "order": "asc"}]}),
            json!({"sort": vec![json!({"path": "id", "order": "asc"}); 5]}),
            json!({"top": 3}),
            json!({"top": 0, "group": "id"}),
            json!({"top": "3", "group": "id"}),
            json!({"distinct": "yes"}),
            json!({"distinct": ["id"]}),
            json!({"group": ["id"]}),
            json!({"group": "tags[*]"}),
            json!({"group": "id", "select": ["id"]}),
            json!({"group": "id", "distinct": true}),
            json!({"group": "id", "sort": [{"path": "id", "order": "asc"}]}),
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
        let derived = q.derived("rs_0", &q.run(&frames(), None).unwrap()).unwrap();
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
            let page = q.page(Map::new(), &q.run(&source, None).unwrap(), MAX_INLINE_BYTES);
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

    fn ask(source: &Value, args: Value) -> Value {
        let q = Query::parse("rs_0", &args).unwrap();
        let page = q.page(Map::new(), &q.run(source, None).unwrap(), MAX_INLINE_BYTES);
        assert!(page.to_string().len() <= MAX_INLINE_BYTES, "{page}");
        page
    }

    /// Every page of an answer as `(at, row)`, checking that the total never changes.
    fn all_pages(source: &Value, mut args: Value) -> Vec<(Value, Value)> {
        let mut seen = Vec::new();
        loop {
            let page = ask(source, args.clone());
            let (at, rows) = (&page["at"], page["rows"].as_array().unwrap());
            seen.extend(
                rows.iter()
                    .enumerate()
                    .map(|(i, r)| (at[i].clone(), r.clone())),
            );
            match page.get("next_cursor") {
                Some(next) => args["cursor"] = next.clone(),
                None => {
                    assert_eq!(page["total"], json!(seen.len()));
                    return seen;
                }
            }
        }
    }

    /// One row for each kind of value, out of order, with the values that are easy to
    /// get wrong: near-equal addresses, floats among whole numbers, null, and absent.
    fn mixed() -> Value {
        json!({"rows": [
            {"n": 0}, {"n": 1, "v": null}, {"n": 2, "v": "b"}, {"n": 3, "v": u64::MAX},
            {"n": 4, "v": {"k": 1}}, {"n": 5, "v": 2.5}, {"n": 6, "v": "0x10"},
            {"n": 7, "v": true}, {"n": 8, "v": u64::MAX - 1}, {"n": 9, "v": [2]},
            {"n": 10, "v": 2}, {"n": 11, "v": "0x9"}, {"n": 12, "v": -1}, {"n": 13, "v": "a"},
            {"n": 14, "v": 2.0}, {"n": 15}, {"n": 16, "v": [1, 5]}, {"n": 17, "v": false},
        ]})
    }

    fn numbers(rows: &[(Value, Value)]) -> Vec<u64> {
        rows.iter().map(|(_, r)| r["n"].as_u64().unwrap()).collect()
    }

    #[test]
    fn mixed_and_missing_values_sort_in_one_fixed_order() {
        let by = |order: &str, limit: usize| {
            numbers(&all_pages(
                &mixed(),
                json!({"path": "rows[*]", "select": ["n"], "limit": limit,
                    "sort": [{"path": "v", "order": order}]}),
            ))
        };
        // The equal 2 and 2.0, and the two rows without the field, keep their source order
        // in both directions. Null and absent are last in both.
        let up = [12, 10, 14, 5, 8, 3, 11, 6, 13, 2, 17, 7, 16, 9, 4, 1, 0, 15];
        let down = [3, 8, 5, 10, 14, 12, 6, 11, 2, 13, 7, 17, 9, 16, 4, 1, 0, 15];
        for limit in [1, 5, 200] {
            assert_eq!(by("asc", limit), up);
            assert_eq!(by("desc", limit), down);
        }
    }

    #[test]
    fn the_order_is_total_over_every_pair_and_triple() {
        let extra = [
            json!(1.8446744073709552e19),
            json!(-0.0),
            json!(0),
            json!(-2.5),
            json!(-2),
            json!(1e300),
            json!("0xA"),
            json!("0xa"),
            json!("0x+1"),
            json!("0x"),
            json!("0x1ffffffffffffffff"),
            json!(""),
            json!({"k": 1, "l": 0}),
            json!({}),
            json!([]),
        ];
        let source = mixed();
        let values = JsonPath::parse("rows[*].v").unwrap().values(&source);
        let places: Vec<Place> = values
            .into_iter()
            .chain(&extra)
            .map(|v| Place(Some(v)))
            .chain([Place(None)])
            .collect();
        for a in &places {
            assert_eq!(a.cmp(a), Ordering::Equal);
            for b in &places {
                assert_eq!(a.cmp(b), b.cmp(a).reverse(), "{a:?} {b:?}");
                for c in &places {
                    if a <= b && b <= c {
                        assert!(a <= c, "{a:?} {b:?} {c:?}");
                    }
                }
            }
        }
        let order = |a: Value, b: Value| Place(Some(&a)).cmp(&Place(Some(&b)));
        // This float is 2^64, one more than the largest address.
        assert_eq!(order(json!(u64::MAX), extra[0].clone()), Ordering::Less);
        assert_eq!(order(json!(-2), json!(-2.5)), Ordering::Greater);
        assert_eq!(order(json!(0), json!(-0.0)), Ordering::Equal);
        assert_ne!(order(json!("0xa"), json!("0xA")), Ordering::Equal);
        // Not addresses, so they sort as text, after every address.
        assert_eq!(
            order(json!("0xffffffffffffffff"), json!("0x")),
            Ordering::Less
        );
        assert_eq!(
            order(json!("0xffffffffffffffff"), json!("0x+1")),
            Ordering::Less
        );
    }

    #[test]
    fn ties_fall_back_to_later_keys_and_then_the_source_path() {
        let rows: Vec<Value> = (0..12)
            .map(|n| json!({"n": n, "a": n % 2, "b": n % 3}))
            .collect();
        let source = json!({"rows": rows});
        let args = json!({"path": "rows[*]", "sort": [
            {"path": "a", "order": "desc"}, {"path": "b", "order": "asc"}]});
        let seen = all_pages(&source, args);
        assert_eq!(numbers(&seen), [3, 9, 1, 7, 5, 11, 0, 6, 4, 10, 2, 8]);
        // By index, not by text: rows[2] is before rows[10].
        let args = json!({"path": "rows[*]", "sort": [{"path": "none", "order": "desc"}]});
        let seen = all_pages(&source, args);
        assert_eq!(numbers(&seen), (0..12).collect::<Vec<_>>());
        assert_eq!(seen[10].0, "rows[10]");
        // Values of an object tie in the order of their keys.
        let source = json!({"z": {"n": 1}, "a": {"n": 2}});
        let args = json!({"path": "$[*]", "sort": [{"path": "none", "order": "asc"}]});
        assert_eq!(ask(&source, args)["at"], json!(["a", "z"]));
    }

    #[test]
    fn top_keeps_the_first_rows_and_is_still_paged() {
        let source = json!({"rows": (0..500).map(|n| json!({"n": n, "v": n * 7 % 500}))
            .collect::<Vec<_>>()});
        let args = json!({"path": "rows[*]", "select": ["v"], "top": 7, "limit": 3,
            "sort": [{"path": "v", "order": "desc"}]});
        let page = ask(&source, args.clone());
        assert_eq!(
            (
                &page["total"],
                &page["before_top"],
                &page["scanned"],
                &page["shown"]
            ),
            (&json!(7), &json!(500), &json!(500), &json!(3))
        );
        let seen = all_pages(&source, args);
        let values: Vec<u64> = seen.iter().map(|(_, r)| r["v"].as_u64().unwrap()).collect();
        assert_eq!(values, [499, 498, 497, 496, 495, 494, 493]);
        // A large top does not make a page any larger.
        let args = json!({"path": "rows[*]", "top": 400, "limit": 200,
            "sort": [{"path": "v", "order": "asc"}]});
        assert!(ask(&source, args.clone())["next_cursor"].is_string());
        assert_eq!(all_pages(&source, args).len(), 400);
    }

    #[test]
    fn distinct_counts_each_projected_value_once() {
        let out = ask(
            &frames(),
            json!({"path": "frames[*].actors[*]", "select": ["team", "owner"], "distinct": true}),
        );
        // An absent owner and a null one are different rows, as they are when projected.
        assert_eq!(
            out["rows"],
            json!([{"team": 1, "owner": null}, {"team": 2}, {"team": 2, "owner": "p1"}])
        );
        assert_eq!(out["counts"], json!([3, 3, 3]));
        assert_eq!((&out["total"], &out["matched"]), (&json!(3), &json!(9)));
        assert_eq!(out["at"][1], "frames[0].actors[1]");

        let values = json!([1, 1.0, "1", u64::MAX, u64::MAX - 1, u64::MAX, [1, {"a": 1}],
            [1.0, {"a": 1}], null, null, true]);
        let out = ask(&values, json!({"path": "$[*]", "distinct": true}));
        assert_eq!(
            out["rows"],
            json!([1, "1", u64::MAX, u64::MAX - 1, [1, {"a": 1}], null, true])
        );
        assert_eq!(out["counts"], json!([2, 1, 2, 1, 2, 2, 1]));
        // Sorting comes first, so it picks both the order and the row a value is named by.
        let out = ask(
            &frames(),
            json!({"path": "frames[*].actors[*]", "select": ["team"], "distinct": true, "top": 1,
                "sort": [{"path": "id", "order": "desc"}]}),
        );
        assert_eq!(out["rows"], json!([{"team": 2}]));
        assert_eq!(
            (&out["counts"], &out["before_top"]),
            (&json!([6]), &json!(2))
        );
        assert_eq!(out["at"], json!(["frames[2].actors[2]"]));
    }

    #[test]
    fn groups_are_counted_and_ordered() {
        let group = |more: Value| {
            let mut args = json!({"path": "frames[*].actors[*]", "group": "owner"});
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            ask(&frames(), args)
        };
        // All tie at three, so they are in the order of their keys.
        let out = group(json!({}));
        assert_eq!(
            out["rows"],
            json!([{"key": "p1", "count": 3}, {"key": null, "count": 3}, {"missing": true, "count": 3}])
        );
        assert_eq!((&out["total"], &out["matched"]), (&json!(3), &json!(9)));
        assert_eq!(
            out["at"],
            json!([
                "frames[0].actors[2]",
                "frames[0].actors[0]",
                "frames[0].actors[1]"
            ])
        );
        let out = group(json!({"group": "team"}));
        assert_eq!(
            out["rows"],
            json!([{"key": 2, "count": 6}, {"key": 1, "count": 3}])
        );
        let out = group(json!({"group": "team", "sort": [{"path": "count", "order": "asc"}]}));
        assert_eq!(out["rows"][0], json!({"key": 1, "count": 3}));
        let out =
            group(json!({"group": "id", "top": 2, "sort": [{"path": "key", "order": "desc"}]}));
        assert_eq!(
            out["rows"],
            json!([{"key": 22, "count": 1}, {"key": 21, "count": 1}])
        );
        assert_eq!((&out["total"], &out["before_top"]), (&json!(2), &json!(9)));
        // Neighbouring addresses are separate groups, and filters apply first.
        let source = json!([{"p": u64::MAX}, {"p": u64::MAX - 1}, {"p": u64::MAX}, {"p": "0x9"}, {"p": "0x10"}]);
        let out = ask(&source, json!({"path": "$[*]", "group": "p"}));
        assert_eq!(out["rows"][0], json!({"key": u64::MAX, "count": 2}));
        assert_eq!(out["rows"][1], json!({"key": u64::MAX - 1, "count": 1}));
        assert_eq!(out["rows"][2]["key"], "0x9");
        let out = ask(
            &source,
            json!({"path": "$[*]", "group": "p", "where": [{"path": "p", "eq": "0x9"}]}),
        );
        assert_eq!((&out["total"], &out["matched"]), (&json!(1), &json!(1)));
    }

    #[test]
    fn a_cursor_is_bound_to_every_operation_that_moves_rows() {
        let sort = json!([{"path": "id", "order": "asc"}]);
        let base = json!({"path": "frames[*].actors[*]", "limit": 1});
        let with = |more: Value| {
            let mut args = base.clone();
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            args
        };
        let queries = [
            with(json!({})),
            with(json!({"sort": sort})),
            with(json!({"sort": [{"path": "id", "order": "desc"}]})),
            with(json!({"sort": [{"path": "team", "order": "asc"}]})),
            with(json!({"sort": sort, "top": 4})),
            with(json!({"sort": sort, "top": 5})),
            with(json!({"distinct": true})),
            with(json!({"distinct": true, "select": ["team"]})),
            with(json!({"distinct": true, "select": ["owner"]})),
            with(json!({"group": "team"})),
            with(json!({"group": "owner"})),
            with(json!({"group": "team", "sort": [{"path": "key", "order": "asc"}]})),
        ];
        for (i, made) in queries.iter().enumerate() {
            let cursor = ask(&frames(), made.clone())["next_cursor"].clone();
            assert!(cursor.is_string(), "{made}");
            for (j, used) in queries.iter().enumerate() {
                let mut used = used.clone();
                used["cursor"] = cursor.clone();
                assert_eq!(Query::parse("rs_0", &used).is_ok(), i == j, "{made} {used}");
            }
        }
        // A projection alone still moves nothing, sorted or not.
        let mut args = queries[1].clone();
        args["cursor"] = ask(&frames(), args.clone())["next_cursor"].clone();
        args["select"] = json!(["id"]);
        assert_eq!(ask(&frames(), args)["rows"], json!([{"id": 1}]));
        // A plain query's cursor is the one it always had.
        let old = json!(["rs_0", "frames[*].actors[*]", []]).to_string();
        let tag: String = Sha256::digest(old.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            ask(&frames(), queries[0].clone())["next_cursor"],
            json!(format!("1-{tag}"))
        );
    }

    #[test]
    fn large_answers_stay_under_the_cap_for_every_operation() {
        let rows: Vec<Value> = (0..3000u64)
            .map(|i| {
                let long = if i % 1000 == 7 { 9000 } else { 20 };
                json!({"p": u64::MAX - i % 1500, "text": format!("{}{i}", "\"é".repeat(long)),
                    "deep": (0..i % 40).collect::<Vec<_>>()})
            })
            .collect();
        let source = json!({"rows": rows});
        for (args, total) in [
            (json!({"sort": [{"path": "text", "order": "desc"}]}), 3000),
            (
                json!({"sort": [{"path": "p", "order": "asc"}], "top": 900}),
                900,
            ),
            (json!({"distinct": true}), 3000),
            (json!({"distinct": true, "select": ["p"]}), 1500),
            (json!({"distinct": true, "select": ["deep"]}), 40),
            (json!({"group": "p"}), 1500),
            (json!({"group": "text"}), 3000),
            (
                json!({"group": "deep", "sort": [{"path": "key", "order": "desc"}]}),
                40,
            ),
        ] {
            let mut args = args;
            args["path"] = json!("rows[*]");
            args["limit"] = json!(200);
            // Parsed once for each page, but run once: only the paging is under test.
            let found = Query::parse("rs_0", &args)
                .unwrap()
                .run(&source, None)
                .unwrap();
            let (mut seen, mut counted) = (0, 0);
            loop {
                let q = Query::parse("rs_0", &args).unwrap();
                let page = q.page(Map::new(), &found, MAX_INLINE_BYTES);
                assert!(page.to_string().len() <= MAX_INLINE_BYTES, "{page}");
                assert_eq!(page["total"], total);
                seen += page["shown"].as_u64().unwrap();
                if let Some(counts) = page["counts"].as_array() {
                    assert_eq!(json!(counts.len()), page["shown"]);
                    counted += counts.iter().map(|c| c.as_u64().unwrap()).sum::<u64>();
                }
                // Even a clipped group says how large it is.
                if args["group"].is_string() {
                    for row in page["rows"].as_array().unwrap() {
                        counted += row["count"].as_u64().unwrap();
                    }
                }
                match page.get("next_cursor") {
                    Some(next) => args["cursor"] = next.clone(),
                    None => break,
                }
            }
            assert_eq!(seen, total, "{args}");
            let counts = args["distinct"] == true || args["group"].is_string();
            assert_eq!(counted, if counts { 3000 } else { 0 }, "{args}");
        }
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
