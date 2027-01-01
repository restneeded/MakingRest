//! Differences between two stored results, by one stable key from each.
//!
//! The query's own rows are the left side, the state before; the other result's rows are
//! the right side, the state after. Keys are equal by the rule of joins. A key names one row
//! on each side, so a repeat on either is an error: there would be no telling which row
//! became which.
//!
//! Every row ends up in exactly one record: `removed` has only a left row, `added` only a
//! right one, and a pair is `changed` or `unchanged`. A row without a usable key has no
//! partner, so it is removed or added, has no `key` in its record, and is counted apart.
//!
//! Values are equal when they hold the same thing: 1 is 1.0, whole numbers are compared
//! exactly, and text is compared as it is, so another spelling of an address is a change.
//! Null and absent differ, and a change leaves out the side that is absent. Objects are
//! compared field by field and arrays item by item; arrays of two lengths are one change.

use super::join::{Budget, Key, Other, Right, Row, check_rows};
use super::{JsonPath, MAX_SELECT, Place, Step, list, render};
use crate::clip;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Most changes one record lists. The rest are counted under `OMITTED`.
const MAX_CHANGES: usize = 32;
pub(super) const OMITTED: &str = "changes_omitted";

static NULL: Value = Value::Null;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Added,
    Removed,
    Changed,
    Unchanged,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Added, Self::Removed, Self::Changed, Self::Unchanged];

    fn name(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Changed => "changed",
            Self::Unchanged => "unchanged",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Diff {
    pub(super) other: Other,
    /// Only these fields are compared, or the whole row when there are none.
    compare: Vec<JsonPath>,
    ignore: Vec<JsonPath>,
    /// The records to return, in the order of `Kind::ALL`.
    kinds: Vec<Kind>,
}

/// One record: a key, and the row it names on each side.
#[derive(Debug)]
pub(super) struct Delta<'a> {
    kind: Kind,
    label: Value,
    key: Option<&'a Value>,
    before: Option<(&'a str, &'a Value)>,
    after: Option<(&'a str, &'a Value)>,
    /// Only for a changed record.
    changes: Option<Value>,
    omitted: Option<Value>,
}

impl<'a> Delta<'a> {
    pub(super) fn row(&'a self) -> Row<'a> {
        Row {
            at: self.before.map(|(at, _)| at),
            value: self.before.map_or(&NULL, |(_, value)| value),
            right: match self.after {
                Some((at, value)) => Right::Match(at, value),
                None => Right::Unmatched,
            },
            diff: Some(self),
        }
    }

    /// A field of the record other than its two rows.
    pub(super) fn field(&self, name: &str) -> Option<&Value> {
        match name {
            "diff" => Some(&self.label),
            "key" => self.key,
            "changes" => self.changes.as_ref(),
            OMITTED => self.omitted.as_ref(),
            _ => None,
        }
    }

    /// What a record shows when nothing is selected: what is new to the reader, and no more.
    pub(super) fn default_fields(&self) -> &'static [&'static str] {
        match self.kind {
            Kind::Added => &["diff", "key", "after"],
            Kind::Removed => &["diff", "key", "before"],
            Kind::Changed => &["diff", "key", "changes", OMITTED],
            Kind::Unchanged => &["diff", "key"],
        }
    }
}

/// In a diff a path starts at a field of the record.
pub(super) fn check_root(what: &str, path: &JsonPath) -> Result<(), String> {
    match path.0.first() {
        Some(Step::Key(root))
            if matches!(
                root.as_str(),
                "diff" | "key" | "changes" | OMITTED | "before" | "after"
            ) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "malformed {what}: in a diff, paths start with diff, key, changes, before, or after, as in after.id, not `{}`",
            clip(&render(&path.0), 80)
        )),
    }
}

impl Diff {
    pub(super) fn parse(value: &Value) -> Result<Option<Self>, String> {
        if value.is_null() {
            return Ok(None);
        }
        let bad = |why: &str| {
            format!(
                "malformed diff: {why}. Use {{\"handle\": \"rs_...\", \"path\": \"rows[*]\", \"on\": \"id\"}}, or left_key and right_key instead of on"
            )
        };
        let fields = value
            .as_object()
            .ok_or_else(|| bad("it is not an object"))?;
        if let Some(key) = fields.keys().find(|k| {
            !matches!(
                k.as_str(),
                "handle"
                    | "path"
                    | "on"
                    | "left_key"
                    | "right_key"
                    | "compare"
                    | "ignore"
                    | "kinds"
            )
        }) {
            return Err(bad(&format!("unknown key `{}`", clip(key, 40))));
        }
        let other = Other::parse("diff", value, &bad)?;
        let paths = |key: &str| {
            list(value, key, MAX_SELECT)?
                .iter()
                .map(|item| match item.as_str() {
                    Some(text) => JsonPath::parse(text),
                    None => Err(bad(&format!("`{key}` holds something other than paths"))),
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let named = paths("compare")?;
        let ignore = paths("ignore")?;
        if !named.is_empty() && !ignore.is_empty() {
            return Err(bad("give `compare` or `ignore`, not both"));
        }
        if named.iter().any(JsonPath::has_wildcard) {
            return Err(bad(
                "a `compare` path must name one value, without *; a list is compared item by item",
            ));
        }
        if ignore.iter().any(|path| path.0.is_empty()) {
            return Err(bad("`ignore` leaves nothing to compare"));
        }
        // A field inside another one, or named twice, would be reported twice.
        let mut compare: Vec<JsonPath> = Vec::new();
        for (i, path) in named.iter().enumerate() {
            let covered = named.iter().enumerate().any(|(j, wider)| {
                path.0.starts_with(&wider.0) && (wider.0.len() < path.0.len() || j < i)
            });
            if !covered {
                compare.push(path.clone());
            }
        }
        let wanted = list(value, "kinds", Kind::ALL.len())?;
        for kind in wanted {
            if !Kind::ALL.iter().any(|k| kind == k.name()) {
                return Err(bad("`kinds` holds added, removed, changed, and unchanged"));
            }
        }
        let asked = |kind: &Kind| wanted.is_empty() || wanted.iter().any(|w| w == kind.name());
        Ok(Some(Self {
            other,
            compare,
            ignore,
            kinds: Kind::ALL.into_iter().filter(asked).collect(),
        }))
    }

    pub(super) fn describe(&self) -> Value {
        let paths =
            |paths: &[JsonPath]| json!(paths.iter().map(|p| render(&p.0)).collect::<Vec<_>>());
        let mut out = self.other.describe();
        out["compare"] = paths(&self.compare);
        out["ignore"] = paths(&self.ignore);
        out["kinds"] = json!(self.kinds.iter().map(|k| k.name()).collect::<Vec<_>>());
        out
    }

    /// The records of the kinds asked for, and how many there are of every kind. Those with
    /// a left row come first, in its order, and then the added ones in theirs.
    pub(super) fn records<'a>(
        &self,
        left: &'a [(String, &'a Value)],
        right: &'a [(String, &'a Value)],
        budget: &mut Budget,
    ) -> Result<(Vec<Delta<'a>>, Value), String> {
        check_rows("diff", "left", left.len())?;
        let (left_keys, _) = self.keys("left", &self.other.left_key, left)?;
        let (right_keys, index) = self.keys("right", &self.other.right_key, right)?;
        let mut paired = vec![false; right.len()];
        let mut counts = [0usize; 4];
        let mut out = Vec::new();
        let mut add = |delta: Delta<'a>| {
            counts[delta.kind as usize] += 1;
            if self.kinds.contains(&delta.kind) {
                check_rows("diff", "diff", out.len() + 1)?;
                out.push(delta);
            }
            Ok::<_, String>(())
        };
        for ((at, before), key) in left.iter().zip(&left_keys) {
            let mut delta = Delta {
                kind: Kind::Removed,
                label: Value::Null,
                key: key.and_then(|_| self.other.left_key.values(before).first().copied()),
                before: Some((at, before)),
                after: None,
                changes: None,
                omitted: None,
            };
            if let Some(i) = key.and_then(|key| index.get(&key)) {
                let (at, after) = &right[*i];
                paired[*i] = true;
                delta.after = Some((at, after));
                let patch = self.patch(before, after, budget)?;
                delta.kind = if patch.count == 0 {
                    Kind::Unchanged
                } else {
                    Kind::Changed
                };
                let omitted = patch.count - patch.changes.len();
                if patch.count > 0 {
                    delta.changes = Some(Value::Array(patch.changes));
                    delta.omitted = (omitted > 0).then(|| json!(omitted));
                }
            }
            delta.label = json!(delta.kind.name());
            add(delta)?;
        }
        for (i, (at, after)) in right.iter().enumerate() {
            if !paired[i] {
                add(Delta {
                    kind: Kind::Added,
                    label: json!(Kind::Added.name()),
                    key: right_keys[i]
                        .and_then(|_| self.other.right_key.values(after).first().copied()),
                    before: None,
                    after: Some((at, after)),
                    changes: None,
                    omitted: None,
                })?;
            }
        }
        let mut sizes = Map::new();
        for kind in Kind::ALL {
            sizes.insert(kind.name().into(), json!(counts[kind as usize]));
        }
        let without = |keys: &[Option<Key>]| json!(keys.iter().filter(|k| k.is_none()).count());
        sizes.insert("right_scanned".into(), json!(right.len()));
        sizes.insert("left_without_key".into(), without(&left_keys));
        sizes.insert("right_without_key".into(), without(&right_keys));
        Ok((out, Value::Object(sizes)))
    }

    /// The key of every row of one side, and the row each key names.
    #[allow(clippy::type_complexity)]
    fn keys<'a>(
        &self,
        side: &str,
        path: &JsonPath,
        rows: &'a [(String, &'a Value)],
    ) -> Result<(Vec<Option<Key<'a>>>, HashMap<Key<'a>, usize>), String> {
        let mut keys = Vec::with_capacity(rows.len());
        let mut index = HashMap::with_capacity(rows.len());
        for (i, (at, row)) in rows.iter().enumerate() {
            let key = Key::of(path, row);
            keys.push(key);
            if let Some(key) = key
                && let Some(first) = index.insert(key, i)
            {
                return Err(self.other.duplicate(side, &key, &rows[first].0, at));
            }
        }
        Ok((keys, index))
    }

    fn patch(
        &self,
        before: &Value,
        after: &Value,
        budget: &mut Budget,
    ) -> Result<Patch<'_>, String> {
        let keep = self.kinds.contains(&Kind::Changed);
        let mut patch = Patch {
            ignore: &self.ignore,
            most: if keep { MAX_CHANGES } else { 0 },
            changes: Vec::new(),
            count: 0,
        };
        let whole = [JsonPath(Vec::new())];
        let fields = if self.compare.is_empty() {
            &whole[..]
        } else {
            &self.compare
        };
        for path in fields {
            let before = path.values(before).first().copied();
            let after = path.values(after).first().copied();
            for value in [before, after].into_iter().flatten() {
                budget.charge(value)?;
            }
            // Most pairs are equal, and those need no walk.
            if Place(before) != Place(after) {
                patch.walk(&mut path.0.clone(), before, after, budget)?;
            }
        }
        Ok(patch)
    }
}

/// The differences between two rows.
struct Patch<'p> {
    ignore: &'p [JsonPath],
    /// How many changes to keep. All are counted.
    most: usize,
    changes: Vec<Value>,
    count: usize,
}

impl Patch<'_> {
    fn ignores(&self, at: &[Step]) -> bool {
        self.ignore.iter().any(|path| {
            path.0.len() == at.len()
                && path
                    .0
                    .iter()
                    .zip(at)
                    .all(|(wanted, step)| *wanted == Step::All || wanted == step)
        })
    }

    fn step(
        &mut self,
        at: &mut Vec<Step>,
        step: Step,
        before: Option<&Value>,
        after: Option<&Value>,
        budget: &mut Budget,
    ) -> Result<(), String> {
        at.push(step);
        if !self.ignores(at) {
            self.walk(at, before, after, budget)?;
        }
        at.pop();
        Ok(())
    }

    fn walk(
        &mut self,
        at: &mut Vec<Step>,
        before: Option<&Value>,
        after: Option<&Value>,
        budget: &mut Budget,
    ) -> Result<(), String> {
        match (before, after) {
            (Some(Value::Object(a)), Some(Value::Object(b))) => {
                for (key, value) in a {
                    self.step(at, Step::Key(key.clone()), Some(value), b.get(key), budget)?;
                }
                for (key, value) in b.iter().filter(|(key, _)| !a.contains_key(*key)) {
                    self.step(at, Step::Key(key.clone()), None, Some(value), budget)?;
                }
                return Ok(());
            }
            (Some(Value::Array(a)), Some(Value::Array(b))) => {
                let shared = a.len().min(b.len());
                let same_length = (shared..a.len().max(b.len())).all(|i| {
                    at.push(Step::Index(i));
                    let ignored = self.ignores(at);
                    at.pop();
                    ignored
                });
                if same_length {
                    for (i, (a, b)) in a.iter().zip(b).enumerate() {
                        self.step(at, Step::Index(i), Some(a), Some(b), budget)?;
                    }
                    return Ok(());
                }
            }
            _ if Place(before) == Place(after) => return Ok(()),
            _ => {}
        }
        self.count += 1;
        if self.changes.len() < self.most {
            let path = render(at);
            budget.charge_bytes(path.len())?;
            let mut change = Map::new();
            change.insert("path".into(), json!(path));
            for (name, value) in [("before", before), ("after", after)] {
                if let Some(value) = value {
                    budget.charge(value)?;
                    change.insert(name.into(), value.clone());
                }
            }
            self.changes.push(Value::Object(change));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::join::MAX_JOIN_ROWS;
    use super::super::{MAX_INLINE_BYTES, Query};
    use super::*;

    fn try_diff(left: &Value, right: &Value, args: &Value) -> Result<Value, String> {
        let q = Query::parse("rs_left", args)?;
        let found = q.run(left, Some(right))?;
        let page = q.page(Map::new(), &found, MAX_INLINE_BYTES);
        assert!(page.to_string().len() <= MAX_INLINE_BYTES, "{page}");
        Ok(page)
    }

    /// Query arguments for two lists compared on `id`, with more keys inside `diff`.
    fn on_id(more: Value) -> Value {
        let mut diff = json!({"handle": "rs_r", "path": "$[*]", "on": "id"});
        let fields = diff.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        json!({"path": "$[*]", "limit": 200, "diff": diff})
    }

    fn diff(left: &Value, right: &Value, args: Value) -> Value {
        try_diff(left, right, &args).unwrap()
    }

    /// The changes of one row that became another.
    fn changes(before: Value, after: Value, more: Value) -> Value {
        let (mut before, mut after) = (before, after);
        before["id"] = json!(1);
        after["id"] = json!(1);
        let out = diff(&json!([before]), &json!([after]), on_id(more));
        assert_eq!(out["total"], 1);
        match out["rows"][0]["diff"].as_str().unwrap() {
            "unchanged" => json!([]),
            _ => out["rows"][0]["changes"].clone(),
        }
    }

    fn before() -> Value {
        json!([
            {"id": 1, "hp": 10, "pos": {"x": 1, "y": 2}},
            {"id": 2, "hp": 20, "pos": {"x": 1, "y": 2}},
            {"id": 3, "hp": 30},
        ])
    }

    fn after() -> Value {
        json!([
            {"id": 4, "hp": 40},
            {"id": 3, "hp": 30.0},
            {"id": "0x1", "hp": 10, "pos": {"x": 1, "y": 5}},
        ])
    }

    #[test]
    fn every_row_is_added_removed_changed_or_unchanged() {
        let args = on_id(json!({"ignore": ["id"]}));
        let out = diff(&before(), &after(), args.clone());
        assert_eq!(
            out["rows"],
            json!([
                {"diff": "changed", "key": 1, "changes": [{"path": "pos.y", "before": 2, "after": 5}]},
                {"diff": "removed", "key": 2, "before": {"id": 2, "hp": 20, "pos": {"x": 1, "y": 2}}},
                {"diff": "unchanged", "key": 3},
                {"diff": "added", "key": 4, "after": {"id": 4, "hp": 40}},
            ])
        );
        assert_eq!(out["at"], json!(["[0]", "[1]", "[2]", null]));
        assert_eq!(out["right_at"], json!(["[2]", null, "[1]", "[0]"]));
        let counts = json!({"added": 1, "removed": 1, "changed": 1, "unchanged": 1,
            "right_scanned": 3, "left_without_key": 0, "right_without_key": 0});
        assert_eq!(out["diff"], counts);
        assert_eq!((&out["total"], &out["scanned"]), (&json!(4), &json!(3)));

        // Whole rows can be asked for. A side the record does not have is null.
        let mut some = args;
        some["select"] = json!(["diff", "before.hp", "after.hp"]);
        some["diff"]["kinds"] = json!(["removed", "added"]);
        let out = diff(&before(), &after(), some);
        assert_eq!(
            out["rows"],
            json!([{"diff": "removed", "before.hp": 20, "after": null},
                {"diff": "added", "before": null, "after.hp": 40}])
        );
        // A filter never changes the counts.
        assert_eq!((&out["diff"], &out["total"]), (&counts, &json!(2)));
    }

    #[test]
    fn records_are_filtered_sorted_cut_and_grouped() {
        let ids = |more: Value| {
            let mut args = on_id(json!({}));
            let fields = args.as_object_mut().unwrap();
            fields.extend(more.as_object().unwrap().clone());
            let out = diff(&before(), &after(), args);
            let rows = out["rows"].as_array().unwrap();
            json!(rows.iter().map(|r| r["key"].clone()).collect::<Vec<_>>())
        };
        assert_eq!(
            ids(json!({"where": [{"path": "diff", "eq": "added"}]})),
            json!([4])
        );
        assert_eq!(
            ids(json!({"where": [{"path": "after", "null": true}]})),
            json!([2])
        );
        assert_eq!(
            ids(json!({"where": [{"path": "changes[*].path", "eq": "pos.y"}]})),
            json!([1])
        );
        assert_eq!(
            ids(json!({"sort": [{"path": "before.hp", "order": "desc"}], "top": 2})),
            json!([3, 2])
        );
        let mut args = on_id(json!({"ignore": ["id"]}));
        args["group"] = json!("diff");
        let out = diff(&before(), &after(), args);
        assert_eq!(out["total"], 4);
        assert_eq!(out["rows"][0], json!({"key": "added", "count": 1}));
        assert_eq!(out["at"][0], json!(null));
    }

    #[test]
    fn only_the_fields_asked_for_are_compared() {
        let (a, b) = (
            json!({"hp": 1, "tick": 5, "pos": {"x": 1, "tick": 7}, "parts": [{"n": 1, "t": 1}, {"n": 2, "t": 1}]}),
            json!({"hp": 2, "tick": 6, "pos": {"x": 1, "tick": 8}, "parts": [{"n": 1, "t": 2}, {"n": 3, "t": 2}]}),
        );
        let paths = |more: Value| {
            let found = changes(a.clone(), b.clone(), more);
            let found = found.as_array().unwrap();
            json!(found.iter().map(|c| c["path"].clone()).collect::<Vec<_>>())
        };
        assert_eq!(
            paths(json!({})),
            json!([
                "hp",
                "parts[0].t",
                "parts[1].n",
                "parts[1].t",
                "pos.tick",
                "tick"
            ])
        );
        assert_eq!(
            paths(json!({"ignore": ["tick", "pos.tick", "parts[*].t"]})),
            json!(["hp", "parts[1].n"])
        );
        assert_eq!(
            paths(json!({"ignore": ["hp", "tick", "pos", "parts"]})),
            json!([])
        );
        assert_eq!(paths(json!({"compare": ["pos.x"]})), json!([]));
        assert_eq!(
            paths(json!({"compare": ["pos", "hp"]})),
            json!(["pos.tick", "hp"])
        );
        // A field inside another that is compared is reported once.
        assert_eq!(
            paths(json!({"compare": ["pos.tick", "pos", "pos"]})),
            json!(["pos.tick"])
        );
    }

    #[test]
    fn values_are_compared_exactly_and_absent_is_not_null() {
        let found = |a: Value, b: Value| changes(json!({"v": a}), json!({"v": b}), json!({}));
        for (a, b) in [
            (json!(1), json!(1.0)),
            (json!([1, {"a": 2}]), json!([1.0, {"a": 2.0}])),
            (json!(null), json!(null)),
            (json!(u64::MAX), json!(u64::MAX)),
        ] {
            assert_eq!(found(a, b), json!([]));
        }
        for (a, b) in [
            (json!(u64::MAX), json!(u64::MAX - 1)),
            (json!(9007199254740993u64), json!(9007199254740992.0)),
            (json!("0xa"), json!("0xA")),
            (json!("0xa"), json!(10)),
            (json!("1"), json!(1)),
            (json!(null), json!(0)),
            (json!({"a": 1}), json!([1])),
            (json!({}), json!(null)),
            // Arrays of two lengths are one change, not one for each item after it.
            (json!([1, 2, 3]), json!([2, 3])),
        ] {
            assert_eq!(
                found(a.clone(), b.clone()),
                json!([{"path": "v", "before": a, "after": b}])
            );
        }
        assert_eq!(
            changes(
                json!({"v": null, "a.b": {"c": 1}}),
                json!({"n": null, "a.b": {"c": 1, "d": 2}}),
                json!({})
            ),
            json!([{"path": "[\"a.b\"].d", "after": 2}, {"path": "v", "before": null},
                {"path": "n", "after": null}])
        );
        assert_eq!(
            changes(
                json!({"v": [1]}),
                json!({"v": [1, 2]}),
                json!({"ignore": ["v[*]"]})
            ),
            json!([])
        );
    }

    #[test]
    fn a_long_list_of_changes_says_how_many_it_leaves_out() {
        let row = |n: usize| json!([{"id": 1, "v": vec![n; 40]}]);
        let out = diff(&row(1), &row(2), on_id(json!({})));
        assert_eq!(out["rows"][0]["changes"].as_array().unwrap().len(), 32);
        assert_eq!(out["rows"][0][OMITTED], 8);
        let mut args = on_id(json!({}));
        args["select"] = json!(["changes[0].path"]);
        assert_eq!(
            diff(&row(1), &row(2), args)["rows"],
            json!([{"changes[0].path": "v[0]", "changes_omitted": 8}])
        );
        // What is not returned is still counted.
        let out = diff(&row(1), &row(2), on_id(json!({"kinds": ["added"]})));
        assert_eq!(
            (&out["total"], &out["diff"]["changed"]),
            (&json!(0), &json!(1))
        );
    }

    #[test]
    fn rows_without_a_key_have_no_partner() {
        let rows = json!([{"id": null}, {"v": 1}, {"id": {"a": 1}}, {"id": [1]}, {"id": 1.5},
            {"id": "42"}, {"id": 42}, {"id": u64::MAX}]);
        let other = json!([{"id": null}, {"v": 1}, {"id": {"a": 1}}, {"id": [1]}, {"id": 1.5},
            {"id": "42"}, {"id": "0x2A"}, {"id": "0xFFFFFFFFFFFFFFFF"}]);
        let mut args = on_id(json!({"compare": ["v"]}));
        let out = diff(&rows, &other, args.clone());
        assert_eq!(
            out["diff"],
            json!({"added": 5, "removed": 5, "changed": 0, "unchanged": 3,
                "right_scanned": 8, "left_without_key": 5, "right_without_key": 5})
        );
        assert_eq!(
            out["rows"][0],
            json!({"diff": "removed", "before": {"id": null}})
        );
        assert_eq!(
            out["rows"][7],
            json!({"diff": "unchanged", "key": u64::MAX})
        );
        args["where"] = json!([{"path": "key", "null": true}]);
        assert_eq!(diff(&rows, &other, args)["total"], 10);
    }

    #[test]
    fn a_repeated_key_on_either_side_is_an_error() {
        let once = json!([{"id": 2}]);
        let twice = json!([{"id": 2}, {"id": 1}, {"id": "0x2"}]);
        // Even where the key has no partner, or its records are not asked for.
        let args = on_id(json!({"kinds": ["added"]}));
        for (left, right, side) in [
            (&once, &twice, "right"),
            (&twice, &once, "left"),
            (&twice, &json!([]), "left"),
        ] {
            assert_eq!(
                try_diff(left, right, &args).unwrap_err(),
                format!("diff found a duplicate {side} key: 2 (0x2) is at both [0] and [2]")
            );
        }
    }

    #[test]
    fn keys_may_have_two_names_and_sides_may_be_empty() {
        let left = json!([{"fn": "0x7FF600001000", "v": 1}]);
        let right = json!([{"address": 0x7ff6_0000_1000u64, "v": 2}]);
        let args = json!({"path": "$[*]", "diff": {"handle": "rs_r", "path": "$[*]",
            "left_key": "fn", "right_key": "address", "compare": ["v"]}});
        let out = diff(&left, &right, args.clone());
        assert_eq!(out["rows"][0]["key"], "0x7FF600001000");
        assert_eq!(out["diff"]["changed"], 1);
        let out = diff(&json!([]), &right, args.clone());
        assert_eq!((&out["total"], &out["at"]), (&json!(1), &json!([null])));
        let out = diff(&json!([]), &json!([]), args);
        assert_eq!((&out["total"], &out["right_at"]), (&json!(0), &json!([])));
    }

    #[test]
    fn pages_visit_every_record_and_stay_under_the_cap() {
        let list = |from: usize, text: &str| {
            json!(
                (from..from + 200)
                    .map(|i| json!({"id": i, "text": text.repeat(if i % 90 == 5 { 9000 } else { 20 })}))
                    .collect::<Vec<_>>()
            )
        };
        let (left, right) = (list(0, "é\""), list(50, "\\x"));
        let mut args = on_id(json!({}));
        let mut keys = Vec::new();
        loop {
            let page = diff(&left, &right, args.clone());
            assert_eq!(page["total"], 250);
            let rows = page["rows"].as_array().unwrap();
            for list in ["at", "right_at"] {
                assert_eq!(page[list].as_array().unwrap().len(), rows.len());
            }
            let places = page["at"].as_array().unwrap().iter();
            let others = page["right_at"].as_array().unwrap();
            keys.extend(places.zip(others).map(|(l, r)| (l.clone(), r.clone())));
            match page.get("next_cursor") {
                Some(next) => args["cursor"] = next.clone(),
                None => break,
            }
        }
        let place = |known: bool, i: usize| {
            if known {
                json!(format!("[{i}]"))
            } else {
                json!(null)
            }
        };
        let wanted: Vec<_> = (0..250)
            .map(|i| (place(i < 200, i), place(i >= 50, i.wrapping_sub(50))))
            .collect();
        assert_eq!(keys, wanted);
    }

    #[test]
    fn a_cursor_is_bound_to_the_diff() {
        let base = on_id(json!({"compare": ["a"], "kinds": ["added", "changed"]}));
        let mut small = base.clone();
        small["limit"] = json!(1);
        let rows = json!([{"id": 1}, {"id": 2}]);
        let cursor = diff(&json!([]), &rows, small)["next_cursor"].clone();
        assert!(cursor.is_string());
        let good = |mut query: Value| {
            query["cursor"] = cursor.clone();
            Query::parse("rs_left", &query).is_ok()
        };
        assert!(good(base.clone()));
        for (key, value, same) in [
            ("handle", json!("rs_s"), false),
            ("path", json!("$"), false),
            ("on", json!("b"), false),
            ("compare", json!(["b"]), false),
            ("compare", json!([]), false),
            ("kinds", json!(["added"]), false),
            ("kinds", json!([]), false),
            // The same kinds in another order are the same query.
            ("kinds", json!(["changed", "added"]), true),
        ] {
            let mut other = base.clone();
            other["diff"][key] = value;
            assert_eq!(good(other.clone()), same, "{other}");
        }
        assert!(!good(on_id(
            json!({"ignore": ["a"], "kinds": ["added", "changed"]})
        )));
        let mut joined = json!({"path": "$[*]"});
        assert!(!good(joined.clone()));
        joined["join"] = json!({"handle": "rs_r", "path": "$[*]", "on": "id"});
        assert!(!good(joined));
        let mut filtered = base;
        filtered["where"] = json!([{"path": "key", "eq": 1}]);
        assert!(!good(filtered));
    }

    #[test]
    fn malformed_diffs_say_what_is_wrong() {
        let with = |more: Value| on_id(more);
        let beside = |key: &str, value: Value| {
            let mut args = on_id(json!({}));
            args[key] = value;
            args
        };
        for args in [
            json!({"diff": "rs_r"}),
            json!({"diff": {}}),
            with(json!({"handle": null})),
            with(json!({"path": null})),
            with(json!({"path": "a["})),
            with(json!({"on": null})),
            with(json!({"on": "ids[*]"})),
            with(json!({"left_key": "id"})),
            with(json!({"many": true})),
            with(json!({"compare": "hp"})),
            with(json!({"compare": [1]})),
            with(json!({"compare": ["a[*]"]})),
            with(json!({"compare": vec!["a"; 25]})),
            with(json!({"compare": ["a"], "ignore": ["b"]})),
            with(json!({"ignore": ["$"]})),
            with(json!({"ignore": ["a["]})),
            with(json!({"kinds": ["moved"]})),
            with(json!({"kinds": "added"})),
            beside("select", json!(["id"])),
            beside("select", json!(["left.id"])),
            beside("select", json!(["$"])),
            beside("group", json!("id")),
            beside("sort", json!([{"path": "id", "order": "asc"}])),
            beside("where", json!([{"path": "id", "eq": 1}])),
            beside(
                "join",
                json!({"handle": "rs_r", "path": "$[*]", "on": "id"}),
            ),
        ] {
            let err = Query::parse("rs_left", &args).unwrap_err();
            assert!(err.starts_with("malformed "), "{args}: {err}");
        }
    }

    #[test]
    fn work_and_saved_size_are_capped() {
        let refused = |left: &Value, right: &Value, args: Value, wanted: &str| {
            let err = try_diff(left, right, &args).unwrap_err();
            assert!(err.starts_with("diff is too large"), "{err}");
            assert!(err.contains(wanted), "{err}");
        };
        let long = json!(vec![1; MAX_JOIN_ROWS + 1]);
        refused(&long, &json!([]), on_id(json!({})), "left rows");
        refused(&json!([]), &long, on_id(json!({})), "right rows");
        let half = json!(vec![1; MAX_JOIN_ROWS / 2 + 1]);
        refused(&half, &half, on_id(json!({})), "diff rows");
        let large = json!([{"id": 1, "blob": "x".repeat(17 << 20)}]);
        refused(&large, &large, on_id(json!({})), "bytes");
        let out = diff(&large, &large, on_id(json!({"compare": ["id"]})));
        assert_eq!(out["diff"]["unchanged"], 1);
        let mut copied = on_id(json!({"compare": ["id"]}));
        copied["select"] = json!(["before.blob", "after.blob"]);
        refused(&large, &large, copied, "bytes");

        let saved = json!({"rows": ["x".repeat(crate::query::MAX_SOURCE_BYTES as usize)]});
        let err = crate::query::join::check_saved("diff", &saved).unwrap_err();
        assert!(err.starts_with("diff is too large to save"), "{err}");

        let q = Query::parse("rs_left", &on_id(json!({}))).unwrap();
        let found = q.run(&before(), Some(&after())).unwrap();
        let saved = q.derived("rs_left", &found).unwrap();
        assert_eq!(saved["rows"].as_array().unwrap().len(), 4);
        assert_eq!(saved["derived_from"]["diff"]["handle"], "rs_r");
    }
}
