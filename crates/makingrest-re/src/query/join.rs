//! Joins of two stored results on one stable key from each.
//!
//! The query's own rows are the left side. Every joined row is a pair, read by later steps
//! as `{"left": ..., "right": ...}`. Right rows are looked up in a hash index, so the work
//! grows with the rows read and the rows made, never with their product, and both are
//! capped. A join over a cap is an error and not a cut answer, since its counts would lie.
//!
//! Two keys are equal when they are:
//! * the same whole number, compared exactly over the whole 64-bit range. A float counts
//!   only when it is whole and below 2^53, where it cannot have been rounded;
//! * a `0x` string of up to 64 bits and that number, or another spelling of it, so
//!   `"0x7FF6"`, `"0x07ff6"` and 32758 are one address;
//! * the same text otherwise, case and all. Decimal text is text: `"42"` is not 42;
//! * the same boolean.
//!
//! Null, absent, and fractional keys, arrays, and objects equal nothing, each other
//! included.

use super::{JsonPath, MAX_SOURCE_BYTES, Step, address, render, values_at};
use crate::clip;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io;

/// Most left rows, right rows, and joined rows, each.
pub(super) const MAX_JOIN_ROWS: usize = 200_000;
/// Most bytes of values and paths a join copies or compares. One large right row can be
/// matched by many left ones, so the sizes of the sources alone bound nothing.
const MAX_JOIN_BYTES: usize = 32 * 1024 * 1024;
/// What visiting one item of a wildcard counts for.
const VISIT_BYTES: usize = 8;

static NULL: Value = Value::Null;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Join {
    pub(super) handle: String,
    path: JsonPath,
    left_key: JsonPath,
    right_key: JsonPath,
    /// A left join: left rows without a match stay, with a null right side.
    keep_unmatched: bool,
    /// Right keys may repeat, and a left row joins every match.
    many: bool,
}

impl Join {
    pub(super) fn parse(value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        let bad = |why: &str| {
            format!(
                "malformed join: {why}. Use {{\"handle\": \"rs_...\", \"path\": \"rows[*]\", \"on\": \"id\"}}, or left_key and right_key instead of on"
            )
        };
        let fields = value
            .as_object()
            .ok_or_else(|| bad("it is not an object"))?;
        if let Some(key) = fields.keys().find(|k| {
            !matches!(
                k.as_str(),
                "handle" | "path" | "on" | "left_key" | "right_key" | "kind" | "many"
            )
        }) {
            return Err(bad(&format!("unknown key `{}`", clip(key, 40))));
        }
        let text = |key: &str| match &value[key] {
            Value::Null => Ok(None),
            Value::String(text) => Ok(Some(text.as_str())),
            _ => Err(bad(&format!("`{key}` is not a string"))),
        };
        let key_path = |text: &str| {
            let path = JsonPath::parse(text)?;
            if path.has_wildcard() {
                return Err(bad("a key path must name one value, without *"));
            }
            Ok(path)
        };
        let handle = text("handle")?.ok_or_else(|| bad("`handle` is missing"))?;
        let path = text("path")?.ok_or_else(|| bad("`path`, the right rows, is missing"))?;
        let (left_key, right_key) = match (text("on")?, text("left_key")?, text("right_key")?) {
            (Some(on), None, None) => (key_path(on)?, key_path(on)?),
            (None, Some(left), Some(right)) => (key_path(left)?, key_path(right)?),
            _ => return Err(bad("give either `on`, or both `left_key` and `right_key`")),
        };
        let keep_unmatched = match text("kind")? {
            None | Some("inner") => false,
            Some("left") => true,
            Some(_) => return Err(bad("`kind` is inner or left")),
        };
        let many = match &value["many"] {
            Value::Null => false,
            Value::Bool(many) => *many,
            _ => return Err(bad("`many` is not a boolean")),
        };
        Ok(Some(Self {
            handle: handle.trim().to_string(),
            path: JsonPath::parse(path)?,
            left_key,
            right_key,
            keep_unmatched,
            many,
        }))
    }

    fn kind(&self) -> &'static str {
        if self.keep_unmatched { "left" } else { "inner" }
    }

    pub(super) fn describe(&self) -> Value {
        json!({
            "handle": self.handle,
            "path": render(&self.path.0),
            "left_key": render(&self.left_key.0),
            "right_key": render(&self.right_key.0),
            "kind": self.kind(),
            "many": self.many,
        })
    }

    pub(super) fn right_rows<'a>(
        &self,
        right: &'a Value,
    ) -> Result<Vec<(String, &'a Value)>, String> {
        let rows = self.path.rows(right);
        check_rows("right", rows.len())?;
        Ok(rows)
    }

    /// The pairs, by left row and then by right row, both in source order.
    pub(super) fn pairs<'a>(
        &self,
        left: &'a [(String, &'a Value)],
        right: &'a [(String, &'a Value)],
    ) -> Result<(Vec<Row<'a>>, Value), String> {
        check_rows("left", left.len())?;
        let mut index: HashMap<Key, Vec<usize>> = HashMap::new();
        let mut right_without_key = 0;
        for (i, (at, row)) in right.iter().enumerate() {
            let Some(key) = Key::of(&self.right_key, row) else {
                right_without_key += 1;
                continue;
            };
            let places = index.entry(key).or_default();
            if let Some(first) = places.first().filter(|_| !self.many) {
                return Err(format!(
                    "join found a duplicate right key: {} is at both {} and {}",
                    clip(&key.text(), 80),
                    clip(&right[*first].0, 120),
                    clip(at, 120)
                ));
            }
            places.push(i);
        }
        let mut rows = Vec::new();
        let (mut matched, mut left_without_key) = (0, 0);
        for (at, value) in left {
            let key = Key::of(&self.left_key, value);
            left_without_key += usize::from(key.is_none());
            let pair = |right| Row { at, value, right };
            match key.and_then(|key| index.get(&key)) {
                Some(places) => {
                    matched += 1;
                    // Checked first, so one popular key cannot overrun the cap.
                    check_rows("joined", rows.len() + places.len())?;
                    rows.extend(places.iter().map(|i| {
                        let (at, value) = &right[*i];
                        pair(Right::Match(at, value))
                    }));
                }
                None if self.keep_unmatched => {
                    check_rows("joined", rows.len() + 1)?;
                    rows.push(pair(Right::Unmatched));
                }
                None => {}
            }
        }
        let sizes = json!({
            "kind": self.kind(),
            "joined": rows.len(),
            "matched": matched,
            "unmatched": left.len() - matched,
            "left_without_key": left_without_key,
            "right_scanned": right.len(),
            "right_without_key": right_without_key,
        });
        Ok((rows, sizes))
    }
}

fn check_rows(side: &str, count: usize) -> Result<(), String> {
    if count > MAX_JOIN_ROWS {
        return Err(format!(
            "join is too large: over {MAX_JOIN_ROWS} {side} rows"
        ));
    }
    Ok(())
}

/// After a join a path starts at one of the two sides.
pub(super) fn check_side(what: &str, path: &JsonPath) -> Result<(), String> {
    match path.0.first() {
        Some(Step::Key(side)) if matches!(side.as_str(), "left" | "right") => Ok(()),
        _ => Err(format!(
            "malformed {what}: after a join, paths start with left or right, as in left.id, not `{}`",
            clip(&render(&path.0), 80)
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key<'a> {
    Whole(i128),
    Text(&'a str),
    Flag(bool),
}

impl<'a> Key<'a> {
    fn of(path: &JsonPath, row: &'a Value) -> Option<Self> {
        match path.values(row).first()? {
            Value::Number(n) => n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from))
                .or_else(|| {
                    let exact = |f: &f64| f.fract() == 0.0 && f.abs() < (1u64 << 53) as f64;
                    n.as_f64().filter(exact).map(|f| f as i128)
                })
                .map(Self::Whole),
            Value::String(text) => Some(match address(text) {
                Some(n) => Self::Whole(n.into()),
                None => Self::Text(text),
            }),
            Value::Bool(flag) => Some(Self::Flag(*flag)),
            Value::Null | Value::Array(_) | Value::Object(_) => None,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Whole(n) => format!("{n} ({n:#x})"),
            // Clipped first: a key may be megabytes long.
            Self::Text(text) => format!("{:?}", clip(text, 80)),
            Self::Flag(flag) => flag.to_string(),
        }
    }
}

/// A row on its way through a query: one source row, or a pair of them after a join.
#[derive(Debug, Clone, Copy)]
pub(super) struct Row<'a> {
    pub(super) at: &'a str,
    pub(super) value: &'a Value,
    pub(super) right: Right<'a>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Right<'a> {
    /// The query has no join.
    None,
    Unmatched,
    Match(&'a str, &'a Value),
}

impl<'a> Row<'a> {
    pub(super) fn values(
        &self,
        path: &JsonPath,
        budget: &mut Budget,
    ) -> Result<Vec<&'a Value>, String> {
        let right = match self.right {
            Right::None => return Ok(path.values(self.value)),
            Right::Unmatched => &NULL,
            Right::Match(_, value) => value,
        };
        let (side, rest) = match path.0.split_first() {
            Some((Step::Key(side), rest)) if side == "left" => (self.value, rest),
            Some((Step::Key(side), rest)) if side == "right" => (right, rest),
            // `check_side` refuses these.
            _ => return Ok(Vec::new()),
        };
        budget.charge_walk(side, rest)?;
        Ok(values_at(side, rest))
    }

    /// The fields asked for, under the paths they were asked by. An absent field is left
    /// out, so it cannot be taken for a null the source really holds. Where right fields
    /// are asked of an unmatched row, `right` is null.
    pub(super) fn project(
        &self,
        select: &[(String, JsonPath)],
        budget: &mut Budget,
    ) -> Result<Value, String> {
        let mut out = Map::new();
        if select.is_empty() {
            budget.charge(self.value)?;
            let right = match self.right {
                Right::None => return Ok(self.value.clone()),
                Right::Unmatched => &NULL,
                Right::Match(_, value) => value,
            };
            budget.charge(right)?;
            out.insert("left".into(), self.value.clone());
            out.insert("right".into(), right.clone());
            return Ok(Value::Object(out));
        }
        for (name, path) in select {
            budget.charge_bytes(name.len())?;
            let values = self.values(path, budget)?;
            for value in &values {
                budget.charge(value)?;
            }
            if path.has_wildcard() {
                out.insert(name.clone(), json!(values));
            } else if let Some(value) = values.first() {
                out.insert(name.clone(), (*value).clone());
            }
            let of_right = || path.0.first() == Some(&Step::Key("right".into()));
            if matches!(self.right, Right::Unmatched) && of_right() {
                out.insert("right".into(), Value::Null);
            }
        }
        Ok(Value::Object(out))
    }
}

/// What a join may still copy or compare. Without a join there is no limit: each row is
/// used once, so its source bounds it.
pub(super) struct Budget(Option<usize>);

impl Budget {
    pub(super) fn new(joined: bool) -> Self {
        Self(joined.then_some(MAX_JOIN_BYTES))
    }

    pub(super) fn is_joined(&self) -> bool {
        self.0.is_some()
    }

    /// Charges each item a wildcard visits, since most of them may hold no value to charge
    /// for, and a large row may be walked once for every match.
    fn charge_walk(&mut self, value: &Value, steps: &[Step]) -> Result<(), String> {
        if self.0.is_none() || !steps.contains(&Step::All) {
            return Ok(());
        }
        let rest = &steps[1..];
        let child = match (&steps[0], value) {
            (Step::Key(key), Value::Object(map)) => map.get(key),
            (Step::Index(i), Value::Array(items)) => items.get(*i),
            (Step::All, Value::Array(items)) => {
                self.charge_bytes(items.len().saturating_mul(VISIT_BYTES))?;
                return items.iter().try_for_each(|v| self.charge_walk(v, rest));
            }
            (Step::All, Value::Object(map)) => {
                self.charge_bytes(map.len().saturating_mul(VISIT_BYTES))?;
                return map.values().try_for_each(|v| self.charge_walk(v, rest));
            }
            _ => None,
        };
        child.map_or(Ok(()), |child| self.charge_walk(child, rest))
    }

    pub(super) fn charge_bytes(&mut self, bytes: usize) -> Result<(), String> {
        if let Some(left) = &mut self.0 {
            *left = left.checked_sub(bytes).ok_or_else(|| {
                format!("join is too large: over {MAX_JOIN_BYTES} bytes of joined values")
            })?;
        }
        Ok(())
    }

    /// Stops measuring as soon as the value is known not to fit.
    pub(super) fn charge(&mut self, value: &Value) -> Result<(), String> {
        let Some(left) = self.0 else {
            return Ok(());
        };
        let mut meter = Meter {
            used: 0,
            most: left,
        };
        let fits = serde_json::to_writer(&mut meter, value).is_ok();
        self.charge_bytes(if fits { meter.used } else { usize::MAX })
    }
}

/// Counts what is written to it, and fails past a limit.
struct Meter {
    used: usize,
    most: usize,
}

impl io::Write for Meter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.used += bytes.len();
        if self.used > self.most {
            return Err(io::Error::other("over the limit"));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Refuses to save a join that would be too large to query again.
pub(super) fn check_saved(derived: &Value) -> Result<(), String> {
    let mut meter = Meter {
        used: 0,
        most: MAX_SOURCE_BYTES as usize,
    };
    serde_json::to_writer_pretty(&mut meter, derived)
        .map_err(|_| format!("join is too large to save: over {MAX_SOURCE_BYTES} bytes"))
}

#[cfg(test)]
mod tests {
    use super::super::{MAX_INLINE_BYTES, Query};
    use super::*;

    fn try_join(left: &Value, right: &Value, args: &Value) -> Result<Value, String> {
        let q = Query::parse("rs_left", args)?;
        let found = q.run(left, Some(right))?;
        let page = q.page(Map::new(), &found, MAX_INLINE_BYTES);
        assert!(page.to_string().len() <= MAX_INLINE_BYTES, "{page}");
        Ok(page)
    }

    fn join(left: &Value, right: &Value, args: Value) -> Value {
        try_join(left, right, &args).unwrap()
    }

    /// Joins `[{"k": key}]` lists on `k` and gives the index pairs.
    fn pairs(left: &[Value], right: &[Value]) -> Vec<(String, String)> {
        let list = |keys: &[Value]| json!(keys.iter().map(|k| json!({"k": k})).collect::<Vec<_>>());
        let out = join(
            &list(left),
            &list(right),
            json!({"path": "$[*]", "limit": 200,
                "join": {"handle": "rs_r", "path": "$[*]", "on": "k", "many": true}}),
        );
        let texts =
            |key: &str| -> Vec<String> { serde_json::from_value(out[key].clone()).unwrap() };
        texts("at").into_iter().zip(texts("right_at")).collect()
    }

    fn pair(left: usize, right: usize) -> (String, String) {
        (format!("[{left}]"), format!("[{right}]"))
    }

    fn entities() -> Value {
        json!({"rows": [
            {"id": 7, "name": "door", "fn": "0x7FF600001000"},
            {"id": 3, "name": "lamp", "fn": "0x7ff600002000"},
            {"id": null, "name": "null"},
            {"name": "absent"},
            {"id": 9, "name": "lost", "fn": "0x1"},
            {"id": 7, "name": "door 2", "fn": "0x7ff600001000"},
        ]})
    }

    fn symbols() -> Value {
        json!({"symbols": [
            {"address": 0x7ff6_0000_2000u64, "symbol": "Lamp::Tick", "entity": 3},
            {"address": 0x7ff6_0000_1000u64, "symbol": "Door::Tick", "entity": 7},
            {"address": null, "symbol": "?", "entity": null},
            {"symbol": "none"},
        ]})
    }

    #[test]
    fn entities_join_symbols_by_id_or_address() {
        let inner = json!({"path": "rows[*]", "select": ["left.name", "right.symbol"],
            "join": {"handle": "rs_r", "path": "symbols[*]", "left_key": "id", "right_key": "entity"}});
        let out = join(&entities(), &symbols(), inner.clone());
        // In left order. Null and absent keys match neither each other nor themselves.
        assert_eq!(
            out["rows"],
            json!([
                {"left.name": "door", "right.symbol": "Door::Tick"},
                {"left.name": "lamp", "right.symbol": "Lamp::Tick"},
                {"left.name": "door 2", "right.symbol": "Door::Tick"},
            ])
        );
        assert_eq!(out["at"], json!(["rows[0]", "rows[1]", "rows[5]"]));
        assert_eq!(
            out["right_at"],
            json!(["symbols[1]", "symbols[0]", "symbols[1]"])
        );
        assert_eq!((&out["total"], &out["scanned"]), (&json!(3), &json!(6)));
        assert_eq!(
            out["join"],
            json!({"kind": "inner", "joined": 3, "matched": 3, "unmatched": 3,
                "left_without_key": 2, "right_scanned": 4, "right_without_key": 2})
        );
        let mut by_address = inner;
        by_address["join"]["left_key"] = json!("fn");
        by_address["join"]["right_key"] = json!("address");
        assert_eq!(
            join(&entities(), &symbols(), by_address)["rows"],
            out["rows"]
        );
    }

    #[test]
    fn a_left_join_keeps_unmatched_rows_with_a_null_right() {
        let args = json!({"path": "rows[*]", "where": [{"path": "name", "eq": "lost"}],
            "join": {"handle": "rs_r", "path": "symbols[*]", "left_key": "id",
                "right_key": "entity", "kind": "left"}});
        let out = join(&entities(), &symbols(), args.clone());
        assert_eq!(
            out["rows"],
            json!([{"left": {"id": 9, "name": "lost", "fn": "0x1"}, "right": null}])
        );
        assert_eq!(out["right_at"], json!([null]));
        assert_eq!(
            (&out["join"]["matched"], &out["join"]["unmatched"]),
            (&json!(0), &json!(1))
        );
        let mut all = args;
        all["where"] = json!([]);
        all["select"] = json!(["left.name", "right.symbol"]);
        let out = join(&entities(), &symbols(), all.clone());
        assert_eq!(out["total"], 6);
        assert_eq!(out["rows"][2], json!({"left.name": "null", "right": null}));
        // Unmatched rows group and sort as rows without the field.
        all["select"] = json!([]);
        all["group"] = json!("right.symbol");
        let out = join(&entities(), &symbols(), all);
        assert_eq!(
            out["rows"],
            json!([{"missing": true, "count": 3}, {"key": "Door::Tick", "count": 2},
                {"key": "Lamp::Tick", "count": 1}])
        );
        assert_eq!(out["right_at"], json!([null, "symbols[1]", "symbols[0]"]));
    }

    #[test]
    fn only_a_join_has_right_paths_even_when_nothing_is_found() {
        let mut args = json!({"path": "rows[*]", "where": [{"path": "name", "eq": "nobody"}]});
        let alone = join(&entities(), &symbols(), args.clone());
        assert_eq!(alone["total"], 0);
        assert!(alone.get("right_at").is_none() && alone.get("join").is_none());
        args["join"] = json!({"handle": "rs_r", "path": "symbols[*]", "left_key": "id",
            "right_key": "entity", "kind": "left"});
        let out = join(&entities(), &symbols(), args);
        assert_eq!(
            (&out["right_at"], &out["join"]["joined"]),
            (&json!([]), &json!(0))
        );
    }

    #[test]
    fn keys_are_equal_only_by_the_documented_rule() {
        let keys = [
            json!(u64::MAX),
            json!(u64::MAX - 1),
            json!("0xFFFFFFFFFFFFFFFF"),
            json!("42"),
            json!(42),
            json!(42.0),
            json!("0x2A"),
            json!("0x002a"),
            json!("cand_A"),
            json!("cand_a"),
            json!(true),
            json!("true"),
            json!(1),
            json!(-1),
        ];
        let same: [&[usize]; 9] = [
            &[0, 2],
            &[1],
            &[3],
            &[4, 5, 6, 7],
            &[8],
            &[9],
            &[10],
            &[11],
            &[12],
        ];
        let mut wanted: Vec<(usize, usize)> = same
            .iter()
            .flat_map(|set| set.iter().flat_map(|a| set.iter().map(|b| (*a, *b))))
            .chain([(13, 13)])
            .collect();
        wanted.sort();
        let wanted: Vec<_> = wanted.into_iter().map(|(a, b)| pair(a, b)).collect();
        assert_eq!(pairs(&keys, &keys), wanted);

        let never = [
            json!(null),
            json!([1]),
            json!({"a": 1}),
            json!(1.5),
            json!(1.8446744073709552e19),
            json!(9007199254740992.0),
        ];
        assert_eq!(pairs(&never, &never), []);
        // Too wide for an address, so it is text.
        let wide = [json!("0x1ffffffffffffffff"), json!("0x1FFFFFFFFFFFFFFFF")];
        assert_eq!(pairs(&wide, &wide), [pair(0, 0), pair(1, 1)]);
    }

    #[test]
    fn repeated_right_keys_need_many_and_then_come_in_source_order() {
        let left = json!([{"id": 2, "l": 0}, {"id": 1, "l": 1}, {"id": 2, "l": 2}]);
        let right = json!([{"id": 1, "r": 0}, {"id": 2, "r": 1}, {"id": "0x2", "r": 2}]);
        let mut args = json!({"path": "$[*]", "select": ["left.l", "right.r"],
            "join": {"handle": "rs_r", "path": "$[*]", "on": "id"}});
        let err = try_join(&left, &right, &args).unwrap_err();
        assert_eq!(
            err,
            "join found a duplicate right key: 2 (0x2) is at both [1] and [2]"
        );
        args["join"]["many"] = json!(true);
        let out = join(&left, &right, args.clone());
        let row = |l: u8, r: u8| json!({"left.l": l, "right.r": r});
        assert_eq!(
            out["rows"],
            json!([row(0, 1), row(0, 2), row(1, 0), row(2, 1), row(2, 2)])
        );
        assert_eq!(
            (&out["join"]["joined"], &out["join"]["matched"]),
            (&json!(5), &json!(3))
        );
        // Sorting, top, and distinct work on the pairs.
        args["sort"] = json!([{"path": "right.r", "order": "desc"}]);
        args["top"] = json!(3);
        let out = join(&left, &right, args.clone());
        assert_eq!(out["rows"], json!([row(0, 2), row(2, 2), row(0, 1)]));
        assert_eq!(out["before_top"], 5);
        args["select"] = json!(["left.id"]);
        args["distinct"] = json!(true);
        let out = join(&left, &right, args);
        assert_eq!(out["rows"], json!([{"left.id": 2}, {"left.id": 1}]));
        assert_eq!(
            (&out["counts"], &out["matched"]),
            (&json!([4, 1]), &json!(5))
        );
        assert_eq!(out["right_at"], json!(["[2]", "[0]"]));
    }

    #[test]
    fn pages_of_a_join_visit_every_pair_and_stay_under_the_cap() {
        let left = json!(
            (0..150)
                .map(|i| json!({"id": i, "text": "é\"".repeat(if i == 5 { 9000 } else { 30 })}))
                .collect::<Vec<_>>()
        );
        let right = json!((0..300)
            .map(|i| json!({"id": i / 2, "r": i, "blob": "x".repeat(if i == 20 { 9000 } else { 9 })}))
            .collect::<Vec<_>>());
        let mut args = json!({"path": "$[*]", "limit": 200,
            "join": {"handle": "rs_r", "path": "$[*]", "on": "id", "many": true}});
        let (mut seen, mut clipped) = (0u64, 0);
        loop {
            let page = join(&left, &right, args.clone());
            assert_eq!(page["total"], 300);
            assert_eq!(page["right_at"][0], format!("[{seen}]"));
            assert_eq!(
                page["right_at"].as_array().unwrap().len(),
                page["rows"].as_array().unwrap().len()
            );
            seen += page["shown"].as_u64().unwrap();
            clipped += usize::from(page.get("clipped").is_some());
            match page.get("next_cursor") {
                Some(next) => args["cursor"] = next.clone(),
                None => break,
            }
        }
        assert_eq!((seen, clipped), (300, 3));
    }

    #[test]
    fn a_cursor_is_bound_to_the_join() {
        let keys = json!([{"a": 1, "b": 1}, {"a": 2, "b": 2}]);
        let base = json!({"path": "$[*]", "limit": 1,
            "join": {"handle": "rs_r", "path": "$[*]", "on": "a"}});
        let mut queries = vec![base.clone()];
        for (key, value) in [
            ("handle", json!("rs_s")),
            ("path", json!("$.*")),
            ("kind", json!("left")),
            ("many", json!(true)),
            ("on", json!("b")),
        ] {
            let mut other = base.clone();
            other["join"][key] = value;
            queries.push(other);
        }
        queries.push(json!({"path": "$[*]", "limit": 1}));
        let cursor = join(&keys, &keys, base)["next_cursor"].clone();
        assert!(cursor.is_string());
        // `$.*` and `$[*]` are one path, so only that change keeps the cursor good.
        for (i, query) in queries.iter_mut().enumerate() {
            query["cursor"] = cursor.clone();
            assert_eq!(
                Query::parse("rs_left", query).is_ok(),
                i == 0 || i == 2,
                "{query}"
            );
        }
        // A shared key and the same key named twice are one join.
        let mut spelled = json!({"path": "$[*]", "cursor": cursor,
            "join": {"handle": "rs_r", "path": "$[*]", "left_key": "a", "right_key": "a"}});
        assert_eq!(join(&keys, &keys, spelled.clone())["at"], json!(["[1]"]));
        spelled["select"] = json!(["left.a"]);
        assert!(Query::parse("rs_left", &spelled).is_ok());
    }

    #[test]
    fn malformed_joins_say_what_is_wrong() {
        let good = json!({"handle": "rs_r", "path": "$[*]", "on": "id"});
        let with = |key: &str, value: Value| {
            let mut join = good.clone();
            join[key] = value;
            json!({"path": "$[*]", "join": join})
        };
        for args in [
            json!({"join": "rs_r"}),
            json!({"join": {}}),
            with("handle", json!(null)),
            with("handle", json!(5)),
            with("path", json!(null)),
            with("path", json!("a[")),
            with("on", json!(null)),
            with("on", json!("ids[*]")),
            with("on", json!(["id"])),
            with("left_key", json!("id")),
            with("kind", json!("outer")),
            with("many", json!("yes")),
            with("where", json!([])),
            json!({"join": {"handle": "rs_r", "path": "$[*]", "left_key": "id"}}),
            json!({"join": good, "select": ["id"]}),
            json!({"join": good, "select": ["$"]}),
            json!({"join": good, "select": ["[*]"]}),
            json!({"join": good, "group": "id"}),
            json!({"join": good, "sort": [{"path": "id", "order": "asc"}]}),
        ] {
            let err = Query::parse("rs_left", &args).unwrap_err();
            assert!(err.starts_with("malformed "), "{args}: {err}");
        }
        assert!(Query::parse("rs_left", &with("on", json!("id"))).is_ok());
    }

    #[test]
    fn work_is_capped_whatever_the_sources_hold() {
        let args = |more: Value| {
            let mut args = json!({"path": "$[*]",
                "join": {"handle": "rs_r", "path": "$[*]", "on": "k", "many": true}});
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            args
        };
        let refused = |left: &Value, right: &Value, more: Value, wanted: &str| {
            let err = try_join(left, right, &args(more)).unwrap_err();
            assert!(err.starts_with("join is too large"), "{err}");
            assert!(err.contains(wanted), "{err}");
        };
        // Every left row matches every right one: 25 million pairs, never made.
        let hot = json!(vec![json!({"k": 1}); 5000]);
        refused(&hot, &hot, json!({}), "joined rows");
        let long = json!(vec![1; MAX_JOIN_ROWS + 1]);
        let one = json!([{"k": 1}]);
        refused(&one, &long, json!({}), "right rows");
        refused(&long, &one, json!({}), "left rows");
        // One large right row under many left ones, when copied and when only compared.
        let large = json!([{"k": 1, "blob": "x".repeat(1 << 20)}]);
        refused(&hot, &large, json!({}), "bytes");
        refused(&hot, &large, json!({"select": ["right.blob"]}), "bytes");
        refused(&hot, &large, json!({"group": "right.blob"}), "bytes");
        refused(
            &hot,
            &large,
            json!({"sort": [{"path": "right", "order": "asc"}], "top": 1}),
            "bytes",
        );
        // Nothing is found, yet each pair would walk the whole list.
        let list = json!([{"k": 1, "items": vec![0; 100_000]}]);
        refused(
            &hot,
            &list,
            json!({"select": ["right.items[*].x"]}),
            "bytes",
        );
        let out = join(&hot, &large, args(json!({"select": ["left.k", "right.k"]})));
        assert_eq!(out["total"], 5000);
    }
}
