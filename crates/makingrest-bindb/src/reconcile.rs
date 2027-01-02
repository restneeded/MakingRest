//! Brings what is known of one build of a binary to the next one, in a single transaction.
//!
//! [`plan`] only reads. It follows a fact with evidence of both builds: a signature with one
//! match, a function with one high-confidence match, a field with the same name and type in both
//! schemas, or an address with the same name in both artifacts. Anything else is quarantined with
//! the reason, and is not written. The visual roles follow the facts that locate them.
//! [`apply`] makes the same plan inside a write transaction and stores all of it or nothing.
//!
//! Facts of the old build stay as they are, because they are still true of that build. Facts the
//! new build already has are never replaced.

mod graphs;
mod joints;

pub use graphs::ArtifactGraph;
pub use joints::Joints;

use crate::facts::{
    BinaryRow, FactRecord, FactWrite, db_err, facts_for, insert_fact, require_source, upsert_binary,
};
use crate::projection;
use crate::survival::decode_hex;
use crate::visual::{
    Feature, PREFIX, ROBRUN_RIG, ROLES, Role, RoleBinding, Shape, Stored, evaluate, is_role,
    role_name, role_write, stores,
};
use graphs::{Found, Index, same_module};
use joints::{Miss, Wanted};
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure};
use rusqlite::{Connection, TransactionBehavior};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The least confidence, out of 1000, of a function match that an address follows.
pub const HIGH_CONFIDENCE: u64 = 900;

/// The roles that count on the places of bones. Each follows on its own joints.
const JOINT_ROLES: [&str; 3] = ["bone_links", "bone_visibility", "hitbox_bone"];

/// Every row of a complete native comparison, by view.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiffRows {
    pub identical: Vec<Value>,
    pub changed: Vec<Value>,
    pub added: Vec<Value>,
    pub removed: Vec<Value>,
    pub unmatched: Vec<Value>,
}

/// Both builds and what is known to compare them.
pub struct Input<'a> {
    /// The SHA-256 of each build.
    pub from: &'a str,
    pub to: &'a str,
    /// The file name of the binary, such as `client.dll`.
    pub module: &'a str,
    /// Where the new build is, and its size.
    pub to_path: &'a str,
    pub to_size: u64,
    /// `None` if the builds were not compared. Then no function address follows.
    pub diff: Option<&'a DiffRows>,
    pub old: &'a [ArtifactGraph],
    pub new: &'a [ArtifactGraph],
    /// Every match of bytes and mask in the new build.
    pub scan: &'a dyn Fn(&[u8], &[u8]) -> Vec<u64>,
    pub source: &'a Source,
}

/// One thing the two builds were compared on.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Item {
    pub kind: String,
    pub key: String,
    /// What was found, such as `identical`, `offset_moved`, or `type_changed`.
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<Value>,
    /// The new build has it already, so there is nothing to write.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub present: bool,
}

/// A visual role that needs a repair, and the smallest one that does.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Work {
    pub role: &'static str,
    pub code: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub action: String,
    pub command: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FunctionCounts {
    pub identical: usize,
    pub changed: usize,
    pub added: usize,
    pub removed: usize,
    pub unmatched: usize,
}

/// What follows, what does not, and why.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Plan {
    pub from: String,
    pub to: String,
    /// Facts and roles that hold on the new build.
    pub carried: Vec<Item>,
    /// What differs between the builds, also of things that are carried.
    pub changed: Vec<Item>,
    pub added: Vec<Item>,
    pub removed: Vec<Item>,
    /// Not written, since nothing proves where it is now.
    pub quarantined: Vec<Item>,
    /// Two sources disagree, one of which can be the new build's own fact. Not written.
    pub conflicts: Vec<Item>,
    pub worklist: Vec<Work>,
    pub joints: Joints,
    /// `None` if the builds were not compared natively.
    pub functions: Option<FunctionCounts>,
    /// How many old facts are of a kind that is not reconciled, by kind.
    pub not_reconciled: BTreeMap<String, usize>,
    #[serde(skip)]
    pub writes: Vec<FactWrite>,
}

/// What became of an old fact.
enum Fate {
    /// It holds on the new build, with the offset before and after if it has one.
    Holds(Option<(u64, u64)>),
    Not(String, String),
}

/// Why a fact does not follow.
enum Stop {
    Removed(&'static str, String),
    Quarantine(&'static str, String),
    Conflict(&'static str, String, Option<Value>),
}

/// The value a fact has on the new build.
struct Next {
    code: &'static str,
    detail: Option<String>,
    value: Value,
    confidence: Confidence,
    moved: bool,
    offsets: Option<(u64, u64)>,
}

fn quarantine<T>(code: &'static str, why: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::Quarantine(code, why.into()))
}

/// A number, or the text of a hexadecimal one.
fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let digits = value.as_str()?.strip_prefix("0x")?;
        u64::from_str_radix(digits, 16).ok()
    })
}

fn hex(value: u64) -> Value {
    json!(format!("{value:#x}"))
}

/// The address a fact holds, with the module if it names one.
fn place(fact: &FactRecord) -> Option<(u64, Option<&str>)> {
    let address = fact.value.get("address").filter(|a| a.is_object());
    let holder = address.unwrap_or(&fact.value);
    let rva = holder.get("rva").and_then(number)?;
    Some((rva, holder.get("module").and_then(Value::as_str)))
}

fn with_rva(value: &Value, rva: u64, changed: bool) -> Value {
    let mut value = value.clone();
    let put = |slot: &mut Value| {
        *slot = if slot.is_string() {
            hex(rva)
        } else {
            json!(rva)
        };
    };
    if value["address"].is_object() {
        put(&mut value["address"]["rva"]);
    } else {
        put(&mut value["rva"]);
    }
    if let Some(map) = value.as_object_mut() {
        // These are other forms of the old address, or were read from the old code.
        let of_address = ["va", "file_offset"];
        let of_code: &[&str] = if changed {
            &["size", "bytes", "code", "pseudocode"]
        } else {
            &[]
        };
        map.retain(|name, held| {
            !(of_address.contains(&name.as_str())
                || of_code.contains(&name.as_str())
                || (name == "address" && !held.is_object()))
        });
    }
    value
}

struct Match {
    /// `None` if the function has several candidates.
    new: Option<u64>,
    identical: bool,
    basis: String,
    confidence: u64,
}

/// The function matches by old address.
#[derive(Default)]
struct Native {
    matches: BTreeMap<u64, Vec<Match>>,
    taken: BTreeMap<u64, usize>,
    removed: BTreeMap<u64, String>,
}

fn functions(row: &Value, side: &str) -> Result<Vec<u64>, TypedFailure> {
    let held = &row[side];
    let list = match held {
        Value::Array(list) => list.as_slice(),
        one => std::slice::from_ref(one),
    };
    list.iter()
        .map(|f| {
            number(&f["rva"]).ok_or_else(|| {
                TypedFailure::new(
                    "BinaryDiffInvalid",
                    format!("a row of the binary diff has no RVA on the {side} side"),
                    "run it again; report this as a bug if it stays",
                )
            })
        })
        .collect()
}

impl Native {
    fn new(rows: &DiffRows) -> Result<Self, TypedFailure> {
        let mut out = Native::default();
        for (identical, row) in rows
            .identical
            .iter()
            .map(|r| (true, r))
            .chain(rows.changed.iter().map(|r| (false, r)))
        {
            let (old, new) = (functions(row, "old")?, functions(row, "new")?);
            for rva in &new {
                *out.taken.entry(*rva).or_default() += 1;
            }
            for rva in &old {
                out.matches.entry(*rva).or_default().push(Match {
                    new: (old.len() == 1 && new.len() == 1).then(|| new[0]),
                    identical,
                    basis: row["basis"].as_str().unwrap_or("unknown").into(),
                    confidence: row["confidence"].as_u64().unwrap_or(0),
                });
            }
        }
        for row in &rows.unmatched {
            for rva in functions(row, "old")? {
                out.matches.entry(rva).or_default().push(Match {
                    new: None,
                    identical: false,
                    basis: "unmatched".into(),
                    confidence: 0,
                });
            }
        }
        for row in &rows.removed {
            if let Some(rva) = number(&row["rva"]) {
                let name = row["name"].as_str().unwrap_or("?");
                out.removed.insert(rva, name.into());
            }
        }
        Ok(out)
    }

    /// The only match of the function at `rva`, if it is one to rely on.
    fn follow(&self, rva: u64) -> Option<Result<(u64, &Match), Stop>> {
        let Some(found) = self.matches.get(&rva) else {
            let name = self.removed.get(&rva)?;
            let why = format!("function `{name}` is not in the new build");
            return Some(Err(Stop::Removed("function_removed", why)));
        };
        let [only] = found.as_slice() else {
            return Some(quarantine(
                "ambiguous_match",
                "the function has several matches",
            ));
        };
        let Some(new) = only.new.filter(|new| self.taken.get(new) == Some(&1)) else {
            let why = "several functions are equal candidates";
            return Some(quarantine("ambiguous_match", why));
        };
        if only.confidence < HIGH_CONFIDENCE {
            let why = format!(
                "the match has confidence {} of 1000 by {}, below {HIGH_CONFIDENCE}",
                only.confidence, only.basis
            );
            return Some(quarantine("low_confidence", why));
        }
        Some(Ok((new, only)))
    }
}

struct Context<'a> {
    input: &'a Input<'a>,
    native: Option<Native>,
    old: Index,
    new: Index,
}

impl Context<'_> {
    fn signature(&self, fact: &FactRecord) -> Result<Next, Stop> {
        let part = |name: &str| {
            let text = fact.value.get(name).and_then(Value::as_str);
            decode_hex(text.unwrap_or_default())
        };
        let (bytes, mask) = (part("bytes"), part("mask"));
        if bytes.is_empty() || bytes.len() != mask.len() {
            return quarantine("signature_invalid", "its bytes and mask cannot be used");
        }
        let was = fact.value.get("anchor_rva").and_then(Value::as_u64);
        let is = match (self.input.scan)(&bytes, &mask).as_slice() {
            [one] => *one,
            [] => {
                let why = "it has no match in the new build";
                return Err(Stop::Removed("signature_missing", why.into()));
            }
            many => {
                let why = format!("it has {} matches in the new build", many.len());
                return quarantine("signature_ambiguous", why);
            }
        };
        // At the start of a function, both say where it went.
        if let Some(Ok((new, found))) =
            was.and_then(|rva| self.native.as_ref().and_then(|n| n.follow(rva)))
            && new != is
        {
            return Err(Stop::Conflict(
                "signature_and_diff_disagree",
                format!(
                    "the signature matches at {is:#x}, but {} leads to {new:#x}",
                    found.basis
                ),
                Some(hex(is)),
            ));
        }
        let get = |name: &str| fact.value.get(name).cloned().unwrap_or(Value::Null);
        Ok(Next {
            code: "signature",
            detail: None,
            value: json!({
                "bytes": get("bytes"),
                "mask": get("mask"),
                "module_hint": get("module_hint"),
                "anchor_rva": is,
                "carried_old_rva": was.unwrap_or(0),
            }),
            confidence: Confidence::Medium,
            moved: was != Some(is),
            offsets: None,
        })
    }

    fn native(&self, fact: &FactRecord, rva: u64, module: Option<&str>) -> Result<Next, Stop> {
        if module.is_some_and(|m| !same_module(m, self.input.module)) {
            return quarantine("other_module", "its address is in another module");
        }
        let named = self.old.moved(&self.new, rva);
        let matched = self.native.as_ref().and_then(|n| n.follow(rva));
        let by_name = match named.len() {
            0 => None,
            1 => named.first().copied(),
            n => {
                let why = format!("the artifacts have {n} new addresses for what was there");
                return quarantine("ambiguous_name", why);
            }
        };
        let (new, code, detail, changed) = match (matched, by_name) {
            (Some(Ok((new, _))), Some(named)) if new != named => {
                return Err(Stop::Conflict(
                    "artifact_and_diff_disagree",
                    format!("the artifacts lead to {named:#x}, but the code to {new:#x}"),
                    None,
                ));
            }
            (Some(Err(Stop::Removed(_, why))), Some(named)) => {
                let why = format!("{why}, but the artifacts name it at {named:#x}");
                return Err(Stop::Conflict("artifact_and_diff_disagree", why, None));
            }
            (Some(Ok((new, found))), _) => {
                let code = if found.identical {
                    "identical"
                } else {
                    "code_changed"
                };
                (new, code, Some(found.basis.clone()), !found.identical)
            }
            // The exact name decides where the code alone cannot.
            (_, Some(named)) => (named, "named_address", None, true),
            (Some(Err(stop)), None) => return Err(stop),
            (None, None) if self.native.is_none() => {
                return quarantine("not_compared", "the code of the builds was not compared");
            }
            (None, None) => {
                let why = "it is not the start of a compared function, and no artifact names it";
                return quarantine("no_evidence", why);
            }
        };
        Ok(Next {
            code,
            detail,
            value: with_rva(&fact.value, new, changed),
            confidence: Confidence::Medium,
            moved: new != rva,
            offsets: None,
        })
    }

    fn field(&self, fact: &FactRecord) -> Result<Next, Stop> {
        let text = |name: &str| fact.value.get(name).and_then(Value::as_str);
        let (class, name) = match (text("class"), text("field"), fact.key.rsplit_once("::")) {
            (Some(class), Some(field), _) | (_, _, Some((class, field))) => (class, field),
            _ => return quarantine("no_class", "its key does not say which class it is in"),
        };
        let was = match self.old.field(class, name, None) {
            Found::One(field) => field,
            Found::Several => {
                return quarantine("ambiguous_field", "the old schema has the name twice");
            }
            Found::Nothing => {
                return quarantine("no_evidence", "no schema of the old build has it");
            }
        };
        if !self.new.has_schema() {
            return quarantine("no_evidence", "the new build has no schema");
        }
        let known = fact.value.get("offset").and_then(number);
        if !was.is_static && known.is_some() && was.offset.is_some() && known != was.offset {
            return Err(Stop::Conflict(
                "fact_and_schema_disagree",
                "the old fact has another offset than the schema of the old build".into(),
                was.offset.map(|o| json!({ "offset": o })),
            ));
        }
        let is = match self.new.field(class, name, Some(&was.kind)) {
            Found::One(field) => field,
            Found::Several => {
                return quarantine("ambiguous_field", "the new schema has the name twice");
            }
            Found::Nothing => return Err(self.gone(class, name)),
        };
        // Two kinds of source write types in their own way.
        let same_kind = was.kind == is.kind;
        let differ = same_kind
            && ((was.ty.is_some() && is.ty.is_some() && was.ty != is.ty)
                || (was.size.is_some() && is.size.is_some() && was.size != is.size))
            || was.is_static != is.is_static;
        if differ {
            let show = |f: &graphs::Field| {
                let ty = f.ty.as_deref().unwrap_or("?");
                let size = f.size.map(|s| format!(" of {s} bytes")).unwrap_or_default();
                format!("{}{ty}{size}", if f.is_static { "static " } else { "" })
            };
            let why = format!("its type was {} and is {}", show(was), show(is));
            return quarantine("type_changed", why);
        }
        if was.ty.is_some() && (is.ty.is_none() || !same_kind) {
            let why = "the schemas of the two builds do not give comparable types";
            return quarantine("type_unknown", why);
        }
        let mut value = fact.value.clone();
        let Some(map) = value.as_object_mut() else {
            return quarantine("no_evidence", "the old fact has no offset");
        };
        let mut moved = false;
        if was.is_static || map.get("static_path").is_some_and(|p| !p.is_null()) {
            if is.static_address.is_none() && is.static_path.is_none() {
                let why = "the new schema does not say where the static field is";
                return quarantine("no_static_address", why);
            }
            for (name, new) in [
                ("static_address", &is.static_address),
                ("static_path", &is.static_path),
            ] {
                let old = map.remove(name).filter(|v| !v.is_null());
                moved |= old != *new;
                if let Some(new) = new {
                    map.insert(name.into(), new.clone());
                }
            }
        }
        let offsets = match (known, is.offset) {
            (Some(was), Some(is)) => Some((was, is)),
            _ if is.is_static => None,
            (None, _) => return quarantine("no_evidence", "the old fact has no offset"),
            (_, None) => {
                return quarantine(
                    "no_offset",
                    "the new schema does not say where the field is",
                );
            }
        };
        if let Some((was, is)) = offsets {
            map.insert("offset".into(), json!(is));
            moved |= was != is;
        }
        let old_bit = map.remove("bit").filter(|b| !b.is_null());
        moved |= old_bit != is.bit;
        if let Some(bit) = &is.bit {
            map.insert("bit".into(), bit.clone());
        }
        let typed = is.ty.is_some();
        Ok(Next {
            code: "exact_schema_field",
            detail: (!typed).then(|| "the schemas have no types, so the type is unchecked".into()),
            value,
            confidence: if typed {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            moved,
            offsets,
        })
    }

    /// Why the new schema has no such field.
    fn gone(&self, class: &str, name: &str) -> Stop {
        if matches!(self.new.class(class, None), Found::Nothing)
            && !self.new.fields.keys().any(|(c, _)| c == class)
        {
            let why = format!("class `{class}` is not in the new schema");
            return Stop::Removed("class_removed", why);
        }
        let heirs = self.new.ancestors(class);
        match heirs
            .iter()
            .find(|parent| !matches!(self.new.field(parent, name, None), Found::Nothing))
        {
            Some(parent) => Stop::Quarantine(
                "moved_to_parent",
                format!(
                    "`{class}` has no `{name}` of its own any more, but derives from `{parent}`, which has one"
                ),
            ),
            None => Stop::Removed(
                "field_removed",
                format!("class `{class}` has no field `{name}` any more"),
            ),
        }
    }
}

/// Whether the new build's own fact says the same. An absent value and a null are the same.
fn agrees(kind: &str, held: &Value, next: &Value) -> bool {
    let names: &[&str] = match kind {
        "signature" => &["bytes", "mask", "anchor_rva"],
        _ if next.get("offset").is_some() => &["offset", "bit", "static_address", "static_path"],
        _ => &["rva", "address", "static_address", "static_path"],
    };
    names.iter().all(|name| {
        let (held, next) = (&held[*name], &next[*name]);
        held == next || (held.is_object() && held["rva"] == next["rva"] && next.is_object())
            || (number(held).is_some() && number(held) == number(next))
            // A textual VA is only another form of the RVA.
            || (*name == "address" && !next.is_object() && !held.is_object())
    })
}

/// The part of a value that says where it is, for the report.
fn brief(value: &Value) -> Option<Value> {
    let names = [
        "offset",
        "bit",
        "rva",
        "address",
        "anchor_rva",
        "static_address",
        "static_path",
    ];
    let map: Map<String, Value> = names
        .iter()
        .filter_map(|name| Some((name.to_string(), value.get(name)?.clone())))
        .filter(|(_, v)| !v.is_null())
        .collect();
    (!map.is_empty()).then_some(Value::Object(map))
}

fn unusable(fact: &FactRecord) -> Option<(&'static str, String)> {
    if projection::is_withdrawn(fact) {
        let why = "RestMemory has withdrawn it, or has it expired or in conflict";
        Some(("withdrawn", why.into()))
    } else if fact.status == FactStatus::Refuted {
        Some(("refuted", "it was refuted".into()))
    } else if fact.stale {
        let why = fact.stale_reason.as_deref().unwrap_or("no reason given");
        Some(("stale", format!("it is stale: {why}")))
    } else {
        None
    }
}

/// Compares the builds and says what would be written. Writes nothing.
pub fn plan(conn: &Connection, input: &Input<'_>) -> Result<Plan, TypedFailure> {
    if input.from.eq_ignore_ascii_case(input.to) {
        return Err(TypedFailure::new(
            "TargetHashSame",
            "the old and new binary hashes are the same",
            "pass two different builds of the binary",
        ));
    }
    let old_facts = projection::facts(conn, input.from, None)?;
    let new_facts = projection::facts(conn, input.to, None)?;
    if old_facts.is_empty() && input.old.is_empty() {
        return Err(TypedFailure::new(
            "NoOldFacts",
            format!("nothing is stored for binary {}", input.from),
            "check the SHA-256 of the old build, or pass the artifacts of both builds",
        ));
    }
    let context = Context {
        input,
        native: input.diff.map(Native::new).transpose()?,
        old: Index::new("old", input.old, input.module)?,
        new: Index::new("new", input.new, input.module)?,
    };
    let mut plan = Plan {
        from: input.from.into(),
        to: input.to.into(),
        functions: input.diff.map(|rows| FunctionCounts {
            identical: rows.identical.len(),
            changed: rows.changed.len(),
            added: rows.added.len(),
            removed: rows.removed.len(),
            unmatched: rows.unmatched.len(),
        }),
        ..Plan::default()
    };
    let mut fates = BTreeMap::new();
    for fact in old_facts.iter().filter(|f| !is_role(f)) {
        let at = place(fact);
        let is_field = fact.kind == "field"
            || (fact.kind == "binding" && at.is_none() && fact.value.get("offset").is_some());
        if fact.kind != "signature" && !is_field && at.is_none() {
            *plan.not_reconciled.entry(fact.kind.clone()).or_default() += 1;
            continue;
        }
        let next = match unusable(fact) {
            // A signature is checked on the new build itself, unless it is known to be wrong.
            Some((code, _)) if code == "stale" && fact.kind == "signature" => {
                context.signature(fact)
            }
            Some((code, why)) => quarantine(code, why),
            None if fact.kind == "signature" => context.signature(fact),
            None if is_field => context.field(fact),
            None => {
                let (rva, module) = at.expect("it is not skipped");
                context.native(fact, rva, module)
            }
        };
        let fate = plan.settle(input, fact, next, &new_facts);
        fates.insert((fact.kind.clone(), fact.key.clone()), fate);
    }
    plan.compare(&context);
    plan.roles(conn, &context, &fates, &old_facts, new_facts)?;
    Ok(plan)
}

/// Makes the plan inside one write transaction and stores all of it. Any failure, also one of a
/// check after the writes, leaves the DB as it was.
pub fn apply(conn: &mut Connection, input: &Input<'_>) -> Result<Plan, TypedFailure> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err("begin"))?;
    let plan = plan(&tx, input)?;
    if plan.writes.is_empty() {
        return Ok(plan);
    }
    upsert_binary(
        &tx,
        &BinaryRow {
            binary_id: input.to.into(),
            path: input.to_path.into(),
            size: input.to_size,
            arch: None,
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: 0,
            updated_at: 0,
        },
    )?;
    for write in &plan.writes {
        require_source(write)?;
        insert_fact(&tx, write)?;
    }
    // What was stored must be what was planned, so that running it again changes nothing.
    let again = self::plan(&tx, input)?;
    if !again.writes.is_empty() || again.carried.len() != plan.carried.len() {
        return Err(TypedFailure::new(
            "ReconcileInvalid",
            "the stored facts do not read back as planned, so nothing was kept",
            "run it again without --apply and report the plan as a bug",
        ));
    }
    tx.commit().map_err(db_err("commit"))?;
    Ok(plan)
}

impl Plan {
    fn settle(
        &mut self,
        input: &Input<'_>,
        fact: &FactRecord,
        next: Result<Next, Stop>,
        held: &[FactRecord],
    ) -> Fate {
        let mut item = Item {
            kind: fact.kind.clone(),
            key: fact.key.clone(),
            old: brief(&fact.value),
            ..Item::default()
        };
        let held = held
            .iter()
            .find(|f| f.kind == fact.kind && f.key == fact.key);
        // What the new build has is not replaced, but it is compared.
        let next = next.and_then(|next| match held {
            Some(held) => match unusable(held) {
                Some((_, why)) => {
                    quarantine("new_fact_unusable", format!("on the new build, {why}"))
                }
                None if agrees(&fact.kind, &held.value, &next.value) => Ok(next),
                None => Err(Stop::Conflict(
                    "new_fact_differs",
                    format!(
                        "the new build has a {} fact that differs from what {} gives",
                        held.confidence_text(),
                        next.code
                    ),
                    brief(&next.value),
                )),
            },
            None => Ok(next),
        });
        let (list, code, why) = match next {
            Ok(next) => {
                item.code = next.code.into();
                item.detail = next.detail;
                item.new = brief(&next.value);
                item.present = held.is_some();
                if next.moved || next.code == "code_changed" {
                    self.changed.push(item.clone());
                }
                if held.is_none() {
                    self.writes.push(FactWrite {
                        binary_id: input.to.into(),
                        kind: fact.kind.clone(),
                        key: fact.key.clone(),
                        value: next.value,
                        status: FactStatus::Inferred,
                        confidence: next.confidence,
                        source: input.source.clone(),
                        evidence: Some(format!("carried_from:{}; {}", input.from, next.code)),
                        carried_from: Some(input.from.into()),
                    });
                }
                self.carried.push(item);
                return Fate::Holds(next.offsets);
            }
            Err(Stop::Removed(code, why)) => (&mut self.removed, code, why),
            Err(Stop::Quarantine(code, why)) => (&mut self.quarantined, code, why),
            Err(Stop::Conflict(code, why, new)) => {
                item.new = new;
                (&mut self.conflicts, code, why)
            }
        };
        item.code = code.into();
        item.detail = Some(why.clone());
        list.push(item);
        Fate::Not(code.into(), why)
    }

    /// What differs between the builds, whether or not a fact is about it.
    fn compare(&mut self, context: &Context<'_>) {
        for (rows, list, code) in [
            (
                context.input.diff.map(|d| &d.added),
                &mut self.added,
                "function_added",
            ),
            (
                context.input.diff.map(|d| &d.removed),
                &mut self.removed,
                "function_removed",
            ),
        ] {
            for row in rows.into_iter().flatten() {
                let item = Item {
                    kind: "native_function".into(),
                    key: row["name"]
                        .as_str()
                        .or(row["id"].as_str())
                        .unwrap_or("?")
                        .into(),
                    code: code.into(),
                    ..Item::default()
                };
                let at = Some(json!({"rva": row["rva"]}));
                list.push(if code == "function_added" {
                    Item { new: at, ..item }
                } else {
                    Item { old: at, ..item }
                });
            }
        }
        let (old, new) = (&context.old, &context.new);
        if !old.has_schema() || !new.has_schema() {
            return;
        }
        let item = |kind: &str, key: String, code: &str| Item {
            kind: kind.into(),
            key,
            code: code.into(),
            ..Item::default()
        };
        for name in old.classes.keys() {
            let Found::One(was) = old.class(name, None) else {
                continue;
            };
            match new.class(name, Some(&was.kind)) {
                Found::Nothing => {
                    self.removed
                        .push(item("schema_class", name.clone(), "class_removed"));
                }
                Found::One(is) if is.kind == was.kind => {
                    let show = |c: &graphs::Class| json!({"parents": c.parents, "size": c.size});
                    let code = match (is.parents != was.parents, is.size != was.size) {
                        (true, _) => "parent_changed",
                        (false, true) => "size_changed",
                        _ => continue,
                    };
                    self.changed.push(Item {
                        old: Some(show(was)),
                        new: Some(show(is)),
                        ..item("schema_class", name.clone(), code)
                    });
                }
                _ => {}
            }
        }
        for name in new.classes.keys().filter(|c| !old.classes.contains_key(*c)) {
            self.added
                .push(item("schema_class", name.clone(), "class_added"));
        }
        for (class, name) in old.fields.keys() {
            let key = format!("{class}::{name}");
            let Found::One(was) = old.field(class, name, None) else {
                continue;
            };
            match new.field(class, name, Some(&was.kind)) {
                // A removed class stands for its fields.
                Found::Nothing if new.classes.contains_key(class) => {
                    self.removed
                        .push(item("schema_field", key, "field_removed"));
                }
                Found::One(is) if is.kind == was.kind => {
                    let code = if was.ty != is.ty || was.size != is.size {
                        "type_changed"
                    } else if was.offset != is.offset || was.bit != is.bit {
                        "offset_moved"
                    } else {
                        continue;
                    };
                    let show = |f: &graphs::Field| json!({"offset": f.offset, "type": f.ty});
                    self.changed.push(Item {
                        old: Some(show(was)),
                        new: Some(show(is)),
                        ..item("schema_field", key, code)
                    });
                }
                _ => {}
            }
        }
        for (class, name) in new
            .fields
            .keys()
            .filter(|key| !old.fields.contains_key(*key) && old.classes.contains_key(&key.0))
        {
            let key = format!("{class}::{name}");
            self.added.push(item("schema_field", key, "field_added"));
        }
    }

    fn roles(
        &mut self,
        conn: &Connection,
        context: &Context<'_>,
        fates: &BTreeMap<(String, String), Fate>,
        old_facts: &[FactRecord],
        new_facts: Vec<FactRecord>,
    ) -> Result<(), TypedFailure> {
        let input = context.input;
        // A shared role is of the old build only, and must not hide the local one that can
        // follow. One that was withdrawn does not follow.
        let mut old = stores(&facts_for(conn, input.from)?);
        for fact in old_facts {
            if let Some(name) = role_name(fact)
                && let Some((_, why)) = unusable(fact)
                && let Some(stored) = old.get_mut(name)
            {
                stored.binding = Err(why);
            }
        }
        let joints = self.follow_joints(context, &old);

        let mut facts = new_facts;
        let own = stores(&facts);
        for (n, write) in self.writes.iter().enumerate() {
            facts.push(as_stored(write, i64::MAX - n as i64));
        }
        let mut merged = own.clone();
        let mut follows: BTreeMap<&str, RoleBinding> = BTreeMap::new();
        let mut stops: BTreeMap<&str, (String, String)> = BTreeMap::new();
        // The roles for which the new build has something else than what follows.
        let mut theirs: BTreeSet<&str> = BTreeSet::new();
        for role in &ROLES {
            let Some(stored) = old.get(role.name) else {
                continue;
            };
            let next = match &stored.binding {
                Err(why) => Err(("role_unusable".into(), why.clone())),
                Ok(binding) => self.follow(role, binding, &follows, fates, &joints),
            };
            if let Some(held) = own.get(role.name) {
                match (&held.binding, next) {
                    (Ok(held), Ok(next)) if same_place(held, &next) => {
                        follows.insert(role.name, next);
                    }
                    // The new build has its own, which is checked with the others below.
                    (Ok(held), next) => {
                        let joints = |b: &RoleBinding| (b.links.clone(), b.bone);
                        let was = next.as_ref().ok().or(stored.binding.as_ref().ok());
                        if was.is_none_or(|b| !same_source(b, held) || joints(b) != joints(held)) {
                            theirs.insert(role.name);
                        }
                        follows.insert(role.name, held.clone());
                    }
                    (Err(why), _) => {
                        let why = format!("on the new build, {why}");
                        stops.insert(role.name, ("new_role_unusable".into(), why));
                    }
                }
                continue;
            }
            match next {
                Ok(binding) => {
                    merged.insert(
                        role.name,
                        Stored {
                            binding: Ok(binding.clone()),
                            status: FactStatus::Inferred,
                            carried_from: Some(input.from.into()),
                        },
                    );
                    follows.insert(role.name, binding);
                }
                Err(stop) => {
                    stops.insert(role.name, stop);
                }
            }
        }
        let status = evaluate(&merged, &facts, Feature::Overlay);
        for role in &ROLES {
            let Some(was) = old.get(role.name) else {
                continue;
            };
            let key = format!("{PREFIX}{}", role.name);
            let source = was.binding.as_ref().ok().and_then(|b| b.source.as_ref());
            let item = Item {
                kind: "visual_role".into(),
                key: role.name.into(),
                ..Item::default()
            };
            if let Some(binding) = follows.get(role.name)
                && !stops.contains_key(role.name)
            {
                if let Some(ready) = status.roles.iter().find(|r| r.role == role.name) {
                    let present = own.contains_key(role.name);
                    if !present {
                        let mut write = role_write(
                            input.to,
                            role,
                            binding,
                            FactStatus::Inferred,
                            Confidence::Medium,
                            input.source,
                        )?;
                        debug_assert_eq!(write.key, key);
                        write.evidence = Some(format!("carried_from:{}", input.from));
                        write.carried_from = Some(input.from.into());
                        self.writes.push(write);
                    }
                    self.carried.push(Item {
                        code: if theirs.contains(role.name) {
                            "own_binding"
                        } else {
                            "role"
                        }
                        .into(),
                        new: Some(json!(ready.at)),
                        present,
                        ..item
                    });
                    continue;
                }
                let reason = status
                    .invalid
                    .iter()
                    .find(|r| r.role == role.name)
                    .map_or("it is not valid on the new build", |r| r.reason.as_str());
                stops.insert(role.name, ("role_invalid".into(), reason.into()));
            }
            let (code, reason) = stops
                .remove(role.name)
                .unwrap_or_else(|| ("role_invalid".into(), "it does not follow".into()));
            self.worklist
                .push(work(input, role, &code, &reason, source));
            self.quarantined.push(Item {
                code,
                detail: Some(reason),
                ..item
            });
        }
        Ok(())
    }

    /// Finds the joints of each joint role in the new models. One that is not found stops only
    /// the roles that use it.
    fn follow_joints<'a>(
        &mut self,
        context: &Context<'_>,
        old: &BTreeMap<&'a str, Stored>,
    ) -> BTreeMap<&'a str, Result<BTreeMap<u32, u32>, Miss>> {
        let usable = |name: &str| {
            let binding = old.get(name)?.binding.as_ref().ok()?;
            (!binding.absent).then_some(binding)
        };
        let places = |name: &str| -> BTreeSet<u32> {
            let of = |b: &RoleBinding| {
                let links = b.links.iter().flatten().flat_map(|(a, b)| [*a, *b]);
                links.chain(b.bone).collect()
            };
            usable(name).map(of).unwrap_or_default()
        };
        let names = usable("bone_links").map_or(&[][..], |b| &b.joint_names);
        let bound: Vec<String> = names.iter().flatten().cloned().collect();
        // The numbers of this one are of the joints in `joint_names`, and not of bones. So they
        // stay, and the names must lead to the same joints.
        let semantic = usable("skeleton_root").and_then(|b| b.ty.as_deref()) == Some(ROBRUN_RIG);
        let mut report = Joints::new(&context.old, &context.new, bound.clone());
        let mut out = BTreeMap::new();
        for name in JOINT_ROLES {
            let Some((&name, _)) = old.get_key_value(name).filter(|_| usable(name).is_some())
            else {
                continue;
            };
            let mut wanted = Wanted {
                places: places(name),
                ..Wanted::default()
            };
            if name == "bone_visibility" {
                wanted.places.extend(places("bone_links"));
                wanted.places.extend(places("hitbox_bone"));
            }
            if name == "bone_links" {
                wanted.names.extend(bound.iter().cloned());
            }
            if semantic {
                for place in std::mem::take(&mut wanted.places) {
                    match names.get(place as usize) {
                        Some(Some(joint)) => {
                            wanted.names.insert(joint.clone());
                        }
                        _ => wanted.whole = true,
                    }
                }
            }
            let found = joints::follow(&context.old, &context.new, &bound, &wanted);
            report.add(&found);
            out.insert(name, found);
        }
        if out.is_empty() {
            report.add(&joints::follow(
                &context.old,
                &context.new,
                &bound,
                &Wanted::default(),
            ));
        }
        self.joints = report;
        out
    }

    /// The role on the new build, or why it does not follow.
    fn follow(
        &self,
        role: &Role,
        binding: &RoleBinding,
        follows: &BTreeMap<&str, RoleBinding>,
        fates: &BTreeMap<(String, String), Fate>,
        joints: &BTreeMap<&str, Result<BTreeMap<u32, u32>, Miss>>,
    ) -> Result<RoleBinding, (String, String)> {
        let stop = |code: &str, why: String| Err((code.to_string(), why));
        if binding.absent {
            return Ok(binding.clone());
        }
        let parent = match role.name {
            "list_stride" => Some("entity_list"),
            "visibility_generation" => Some("visibility"),
            name if JOINT_ROLES.contains(&name) => Some("skeleton_root"),
            _ => None,
        };
        if let Some(parent) = parent
            && follows.get(parent).is_none_or(|b| b.absent)
        {
            return stop(
                "needs_role",
                format!("it needs {parent}, which does not follow"),
            );
        }
        if role.name == "list_stride" && follows["entity_list"].ty.as_deref() == Some("inline") {
            let why = "the entries of the list are the entities, whose size can have changed";
            return stop("stride_unverified", why.into());
        }
        let mut next = binding.clone();
        match joints.get(role.name) {
            Some(Err(miss)) => return stop(&format!("joints_{}", miss.status), miss.why.clone()),
            Some(Ok(map)) => {
                let bits = match binding.ty.as_deref() {
                    Some("u32" | "i32") => 32,
                    Some("u64" | "i64") => 64,
                    _ => u32::MAX,
                };
                // The game has this by place too, so only the places that are asked for change.
                if let Some((_, is)) = map.iter().find(|(was, is)| **was < bits && **is >= bits)
                    && role.name == "bone_visibility"
                {
                    let why = format!("bone {is} is not one of its {bits} bits any more");
                    return stop("joints_out_of_range", why);
                }
                let moved = |place: &mut u32| *place = map.get(place).copied().unwrap_or(*place);
                for (a, b) in next.links.iter_mut().flatten() {
                    moved(a);
                    moved(b);
                }
                next.bone.iter_mut().for_each(moved);
            }
            None => {}
        }
        if !matches!(role.shape, Shape::Global | Shape::Entity) {
            return Ok(next);
        }
        let Some(key) = &binding.source else {
            return stop("role_invalid", "it names no fact that locates it".into());
        };
        let named = format!("{} `{}`", key.kind, key.key);
        let offsets = match fates.get(&(key.kind.clone(), key.key.clone())) {
            Some(Fate::Holds(offsets)) => *offsets,
            Some(Fate::Not(code, why)) => return stop(code, format!("{named}: {why}")),
            None => {
                let why = format!("{named} is of a kind that no evidence can move");
                return stop("no_evidence", why);
            }
        };
        // The offsets before the last one are of pointers that nothing names.
        if next.path.len() > 1 {
            let why = format!("the pointers before {named} are not checked");
            return stop("path_unverified", why);
        }
        if let (Some(last), Some((was, is))) = (next.path.last_mut(), offsets) {
            if *last != was {
                let why = format!("its path does not end at the old offset of {named}");
                return stop("path_unverified", why);
            }
            *last = is;
        }
        Ok(next)
    }
}

impl FactRecord {
    fn confidence_text(&self) -> String {
        let text = |v: Value| v.as_str().unwrap_or_default().to_string();
        format!(
            "{} {}",
            text(json!(self.confidence)),
            text(json!(self.status))
        )
    }
}

/// Whether two bindings read the same, whoever wrote them.
fn same_place(a: &RoleBinding, b: &RoleBinding) -> bool {
    let bare = |binding: &RoleBinding| RoleBinding {
        evidence: Vec::new(),
        ..binding.clone()
    };
    bare(a) == bare(b)
}

/// Whether two bindings are the same but for where the data is in the build.
fn same_source(a: &RoleBinding, b: &RoleBinding) -> bool {
    let bare = |binding: &RoleBinding| RoleBinding {
        evidence: Vec::new(),
        path: Vec::new(),
        links: None,
        bone: None,
        ..binding.clone()
    };
    bare(a) == bare(b)
}

fn as_stored(write: &FactWrite, id: i64) -> FactRecord {
    FactRecord {
        id,
        binary_id: write.binary_id.clone(),
        kind: write.kind.clone(),
        key: write.key.clone(),
        value: write.value.clone(),
        status: write.status,
        confidence: write.confidence,
        revision: 1,
        created_at: 0,
        updated_at: 0,
        carried_from: write.carried_from.clone(),
        stale: false,
        stale_reason: None,
        sources: Vec::new(),
    }
}

/// The smallest repair of a role that does not follow.
fn work(
    input: &Input<'_>,
    role: &Role,
    code: &str,
    reason: &str,
    source: Option<&crate::visual::FactKey>,
) -> Work {
    let bind = format!(
        "makingrest-wb goal visual-bind --binary {} --batch JSON",
        input.to
    );
    let key = source.map_or("", |s| s.key.as_str());
    let (action, command) = match code {
        "needs_role" => (
            "repair the role it needs, then run this again".to_string(),
            "makingrest-wb db reconcile (same arguments)".to_string(),
        ),
        "signature_missing" | "signature_ambiguous" | "signature_invalid" => (
            format!("find the instruction again and make signature `{key}` on the new build"),
            format!(
                "makingrest-wb static sig make --binary {} --module {} --at RVA --len N --name {key}",
                quoted(input.to_path),
                input.module
            ),
        ),
        "joints_not_checked" | "joints_incomplete" => (
            "pass complete models of both builds, or read the bones of the new one and bind only this role again".into(),
            bind,
        ),
        "joints_changed" | "joints_ambiguous" | "joints_unproven" | "joints_out_of_range" => (
            "read the bones of the new model and bind only this role again".into(),
            bind,
        ),
        "stride_unverified" => ("measure the distance between two entities".into(), bind),
        "path_unverified" => (
            "read each pointer of the component path again and bind the role with it".into(),
            bind,
        ),
        "moved_to_parent" | "field_removed" | "class_removed" | "type_changed" | "type_unknown"
        | "ambiguous_field" | "no_class" | "no_offset" | "no_static_address" => (
            format!("choose the field that replaces `{key}` from the new dump and bind it"),
            format!(
                "makingrest-wb db find --kind field --query {}",
                quoted(key.rsplit("::").next().unwrap_or(key))
            ),
        ),
        "new_fact_differs"
        | "fact_and_schema_disagree"
        | "signature_and_diff_disagree"
        | "artifact_and_diff_disagree" => (
            format!("check which source is right about `{key}`, and record that one"),
            bind,
        ),
        _ => (
            "locate its data on the new build and bind only this role".into(),
            bind,
        ),
    };
    Work {
        role: role.name,
        code: code.into(),
        reason: reason.into(),
        source: source.map(|s| format!("{} `{}`", s.kind, s.key)),
        action,
        command,
    }
}

fn quoted(text: &str) -> String {
    if text.contains(' ') {
        format!("\"{text}\"")
    } else {
        text.into()
    }
}
