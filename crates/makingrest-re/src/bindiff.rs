//! Comparing two builds of a native binary with Zword's `diff_binaries`.
//!
//! Zword does the matching. This module checks the arguments, ties each answer to the exact
//! bytes of both files, adds RVAs and stable function IDs, and turns refusals into errors
//! whose kind can be told. What Zword says about how sure it is stays as it was given.

use crate::clip;
use makingrest_static::PeFile;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub(crate) const VIEWS: [&str; 7] = [
    "summary",
    "changed",
    "identical",
    "added",
    "removed",
    "unmatched",
    "pair",
];
const DEFAULT_LIMIT: u64 = 32;
const MAX_LIMIT: u64 = 256;
/// Hex digits of a SHA-256 in a function ID, and in the short hash `re_probe` shows.
const ID_DIGITS: usize = 16;
/// Fewest hex digits taken as the hash a build is expected to have.
const MIN_HASH_DIGITS: usize = 8;

/// One of the two files compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffBuild {
    pub path: PathBuf,
    /// The SHA-256 of the file's bytes, in lower case. Zword's binary ID is the same hash.
    pub sha256: String,
    /// The preferred image base of a PE file, or 0.
    pub image_base: u64,
}

impl DiffBuild {
    pub(crate) fn new(path: PathBuf, sha256: &str) -> Self {
        let image_base = PeFile::open(&path).map_or(0, |pe| pe.image_base);
        Self {
            path,
            sha256: sha256.to_ascii_lowercase(),
            image_base,
        }
    }

    fn short(&self) -> &str {
        &self.sha256[..self.sha256.len().min(ID_DIGITS)]
    }

    /// The VA of an address given as a VA or an RVA.
    fn va(&self, address: u64) -> u64 {
        if address >= self.image_base {
            address
        } else {
            address.saturating_add(self.image_base)
        }
    }

    /// Adds the RVA and the stable ID to a function given by its VA.
    fn locate(&self, function: &mut Value) {
        let Some(va) = function["address"].as_str().and_then(hex_number) else {
            return;
        };
        let rva = va.saturating_sub(self.image_base);
        function["rva"] = json!(format!("{rva:#x}"));
        function["id"] = json!(format!("{}:{rva:#x}", self.short()));
    }
}

/// A comparison after the router has parsed its arguments.
#[derive(Debug, Clone)]
pub struct BinaryDiffRequest {
    pub old: DiffBuild,
    pub new: DiffBuild,
    pub view: String,
    /// The arguments for `diff_binaries`.
    pub args: Value,
}

fn hex_number(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// The hash and RVA in a function ID this module made.
fn function_id(text: &str) -> Option<(&str, u64)> {
    let (hash, rva) = text.split_once(':')?;
    let is_hash = hash.len() == ID_DIGITS && hash.bytes().all(|b| b.is_ascii_hexdigit());
    is_hash.then_some((hash, hex_number(rva)?))
}

fn bad(what: impl std::fmt::Display) -> String {
    format!("malformed diff argument: {what}")
}

fn text<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match &args[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.trim()).filter(|s| !s.is_empty())),
        _ => Err(bad(format!("`{key}` must be text"))),
    }
}

fn count(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match &args[key] {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| bad(format!("`{key}` must be a whole number from 0"))),
    }
}

fn one_of<'a>(args: &'a Value, key: &str, known: &[&str]) -> Result<Option<&'a str>, String> {
    let value = text(args, key)?;
    if let Some(value) = value
        && !known.contains(&value)
    {
        return Err(bad(format!(
            "`{key}` must be one of {}, not `{}`",
            known.join(", "),
            clip(value, 40)
        )));
    }
    Ok(value)
}

/// Checks the arguments that need neither file, so that a mistake costs no analysis.
pub(crate) fn check(args: &Value) -> Result<(), String> {
    for key in ["old_path", "new_path"] {
        if text(args, key)?.is_none() {
            return Err(bad(format!("`{key}` is missing")));
        }
    }
    for key in ["old_sha256", "new_sha256"] {
        if let Some(hash) = text(args, key)?
            && !((MIN_HASH_DIGITS..=64).contains(&hash.len())
                && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(bad(format!(
                "`{key}` must be a SHA-256, or at least its first {MIN_HASH_DIGITS} hex digits"
            )));
        }
    }
    let view = one_of(args, "view", &VIEWS)?.unwrap_or("summary");
    one_of(args, "side", &["old", "new"])?;
    one_of(args, "detail", &["brief", "full"])?;
    let function = text(args, "function")?;
    if view == "pair" && function.is_none() {
        return Err(bad("view `pair` needs `function`"));
    }
    if view != "pair" && function.is_some() {
        return Err(bad(
            "`function` goes with view `pair`; filter the others with `name_contains`, `from`, and `to`",
        ));
    }
    text(args, "name_contains")?;
    for key in ["from", "to"] {
        if let Some(address) = text(args, key)?
            && hex_number(address).is_none()
        {
            return Err(bad(format!("`{key}` must be an address such as 0x1500")));
        }
    }
    count(args, "offset")?;
    if count(args, "limit")?.is_some_and(|n| !(1..=MAX_LIMIT).contains(&n)) {
        return Err(bad(format!("`limit` must be from 1 to {MAX_LIMIT}")));
    }
    Ok(())
}

/// Checks that a file is the build the caller means.
fn expect(side: &str, build: &DiffBuild, expected: Option<&str>) -> Result<(), String> {
    match expected {
        Some(hash) if !build.sha256.starts_with(&hash.to_ascii_lowercase()) => Err(format!(
            "binary diff wrong binary: `{side}_path` has SHA-256 {}, not the expected {hash}",
            build.sha256
        )),
        _ => Ok(()),
    }
}

/// The request for arguments that passed `check`.
pub(crate) fn request(
    args: &Value,
    old: DiffBuild,
    new: DiffBuild,
) -> Result<BinaryDiffRequest, String> {
    expect("old", &old, text(args, "old_sha256")?)?;
    expect("new", &new, text(args, "new_sha256")?)?;
    let view = text(args, "view")?.unwrap_or("summary");
    let mut side = text(args, "side")?;
    let mut out = json!({
        "old_path": old.path,
        "new_path": new.path,
        "view": view,
    });
    let on = |side: Option<&str>| match side.unwrap_or(if view == "added" { "new" } else { "old" })
    {
        "new" => &new,
        _ => &old,
    };
    if let Some(function) = text(args, "function")? {
        let address = match function_id(function) {
            Some((hash, rva)) => {
                let fits = |build: &DiffBuild| build.short().eq_ignore_ascii_case(hash);
                let held = match side {
                    Some(given) => fits(on(Some(given))).then_some(given),
                    None if fits(&old) => Some("old"),
                    None => fits(&new).then_some("new"),
                };
                let Some(held) = held else {
                    return Err(format!(
                        "binary diff wrong binary: function ID `{function}` is of another build; old is {} and new is {}",
                        old.short(),
                        new.short()
                    ));
                };
                side = Some(held);
                // An ID always holds an RVA, even one above a low image base.
                Some(rva.saturating_add(on(side).image_base))
            }
            None => hex_number(function).map(|address| on(side).va(address)),
        };
        out["function"] = address.map_or_else(|| json!(function), |va| json!(format!("{va:#x}")));
    }
    for key in ["from", "to"] {
        if let Some(address) = text(args, key)?.and_then(hex_number) {
            out[key] = json!(format!("{:#x}", on(side).va(address)));
        }
    }
    if let Some(side) = side {
        out["side"] = json!(side);
    }
    for key in ["name_contains", "detail"] {
        if let Some(value) = text(args, key)? {
            out[key] = json!(value);
        }
    }
    if view != "summary" {
        let limit = count(args, "limit")?;
        // The pair view counts lines of its pseudocode diff, and has its own default.
        if let Some(limit) = limit.or((view != "pair").then_some(DEFAULT_LIMIT)) {
            out["limit"] = json!(limit);
        }
        out["offset"] = json!(count(args, "offset")?.unwrap_or(0));
    }
    let view = view.to_string();
    Ok(BinaryDiffRequest {
        old,
        new,
        view,
        args: out,
    })
}

/// Why the headers of a PE file do not fit the file, if they do not.
fn damage(path: &Path) -> Option<String> {
    let bytes = std::fs::metadata(path).ok()?.len();
    let mut magic = [0u8; 2];
    std::io::Read::read_exact(&mut std::fs::File::open(path).ok()?, &mut magic).ok()?;
    if &magic != b"MZ" {
        return None;
    }
    let pe = match PeFile::open(path) {
        Ok(pe) => pe,
        Err(e) => return Some(e.to_string()),
    };
    pe.sections
        .iter()
        .find(|s| s.raw_offset.saturating_add(s.raw_size) > bytes)
        .map(|s| format!("section {} ends past the end of the file", s.name))
}

/// The error for a comparison Zword could not make.
fn failure(req: &BinaryDiffRequest, message: &str) -> String {
    for (side, build) in [("old", &req.old), ("new", &req.new)] {
        if let Some(why) = damage(&build.path) {
            return format!(
                "binary diff corrupt target: {side} {}: {why} (Zword: {message})",
                build.path.display()
            );
        }
    }
    if message.contains("beyond the file") {
        return format!("binary diff corrupt target: {message}");
    }
    format!("binary diff failed: {message}")
}

/// The error for a call Zword refused. `content` is that of the MCP result.
pub(crate) fn refused(req: &BinaryDiffRequest, content: &Value) -> String {
    let raw = content[0]["text"].as_str().unwrap_or_default();
    let parsed = serde_json::from_str::<Value>(raw).unwrap_or_default();
    let message = parsed["message"].as_str().unwrap_or(raw);
    if message.contains("tool not found") || message.contains("unknown tool") {
        return unavailable("this Zword has no diff_binaries");
    }
    failure(req, message)
}

pub(crate) fn unavailable(why: &str) -> String {
    format!("binary diff is not available in the payload: {why}; reinstall MakingRest")
}

/// Turns Zword's answer into the tool's result: the answer as it came, with the identity of
/// both files checked and an RVA and ID on every function of a row.
pub(crate) fn shape(req: &BinaryDiffRequest, mut answer: Value) -> Result<Value, String> {
    let status = answer["status"].as_str().unwrap_or_default().to_string();
    let message = answer["message"]
        .as_str()
        .unwrap_or("no reason was given")
        .to_string();
    match status.as_str() {
        "unsupported" if message.contains("differ in format or architecture") => {
            return Err(format!("binary diff wrong binary: {message}"));
        }
        "unsupported" => return Err(format!("binary diff unsupported target: {message}")),
        "failed" | "unavailable" => return Err(failure(req, &message)),
        _ => {}
    }

    // Before anything is said about a function, both files must be the ones that were hashed.
    for (side, build) in [("old", &req.old), ("new", &req.new)] {
        match answer[side]["binary_id"].as_str() {
            Some(id) if id.eq_ignore_ascii_case(&build.sha256) => {}
            Some(id) => {
                return Err(format!(
                    "binary diff wrong binary: {side} {} was analysed as SHA-256 {id}, but the file is {}; it changed during the call",
                    build.path.display(),
                    build.sha256
                ));
            }
            None => {
                return Err(format!(
                    "binary diff failed: Zword did not say which {side} binary it compared"
                ));
            }
        }
        answer[side]["path"] = json!(build.path.display().to_string());
        answer[side]["image_base"] = json!(format!("{:#x}", build.image_base));
    }

    if matches!(status.as_str(), "not_found" | "ambiguous") {
        let place = answer["where"].as_str().unwrap_or_default().to_string();
        let mut function = answer["function"].take();
        // An added function is the new build's, a removed one the old build's.
        let asked = req.args["side"].as_str();
        let build = match (place.as_str(), asked) {
            ("added", _) => &req.new,
            ("removed", _) => &req.old,
            (_, Some("new")) => &req.new,
            _ => &req.old,
        };
        build.locate(&mut function);
        let about = match function["id"].as_str() {
            Some(id) => format!(
                "`{}` ({id})",
                function["name"]
                    .as_str()
                    .or(function["address"].as_str())
                    .unwrap_or("?")
            ),
            None => format!("`{}`", req.args["function"].as_str().unwrap_or("?")),
        };
        return Err(if status == "ambiguous" {
            format!("binary diff ambiguous function {about}: {message}")
        } else if place.is_empty() {
            format!("binary diff found no function {about}: {message}")
        } else {
            format!("binary diff found no pair for {about}, which is {place}: {message}")
        });
    }

    for key in ["rows", "most_changed"] {
        for row in answer[key].as_array_mut().into_iter().flatten() {
            match req.view.as_str() {
                "added" => req.new.locate(row),
                "removed" => req.old.locate(row),
                _ => locate_both(req, row),
            }
        }
    }
    if req.view == "pair" {
        locate_both(req, &mut answer["pair"]);
        for key in ["total", "offset", "next_offset"] {
            if answer[key].is_null() {
                answer[key] = answer["pseudocode_diff"][key].clone();
            }
        }
    }
    answer["source"] = json!("zword diff_binaries");
    answer["analysis"] = json!("static");
    answer["scale"] = json!("similarity and confidence are out of 1000");
    Ok(answer)
}

/// Locates the functions under `old` and `new`, each one function or, in a group, a list.
fn locate_both(req: &BinaryDiffRequest, row: &mut Value) {
    for (side, build) in [("old", &req.old), ("new", &req.new)] {
        match row.get_mut(side) {
            Some(Value::Array(functions)) => functions.iter_mut().for_each(|f| build.locate(f)),
            Some(function) => build.locate(function),
            None => {}
        }
    }
}

/// Where a result is in its pages, kept in view when the result itself is stored.
pub(crate) fn page(value: &Value) -> Value {
    json!({
        "status": value["status"],
        "total": value["total"],
        "offset": value["offset"],
        "next_offset": value["next_offset"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify;

    fn build(name: &str, digit: &str, image_base: u64) -> DiffBuild {
        DiffBuild {
            path: PathBuf::from(name),
            sha256: digit.repeat(64),
            image_base,
        }
    }

    fn ask(extra: Value) -> Result<BinaryDiffRequest, String> {
        let mut args = json!({"old_path": "old.dll", "new_path": "new.dll"});
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        check(&args)?;
        request(
            &args,
            build("old.dll", "a", 0x1_4000_0000),
            build("new.dll", "b", 0x1_8000_0000),
        )
    }

    fn answer(extra: Value) -> Value {
        let mut out = json!({
            "status": "partial",
            "partial": ["old_function_index_partial: bounded"],
            "observed": "code bytes",
            "inferred": ["every match"],
            "old": {"binary_id": "a".repeat(64)},
            "new": {"binary_id": "b".repeat(64)},
        });
        for (key, value) in extra.as_object().unwrap() {
            out[key] = value.clone();
        }
        out
    }

    fn code(message: &str) -> &'static str {
        classify(message).code
    }

    #[test]
    fn addresses_and_ids_become_the_va_of_their_own_build() {
        let at = |extra: Value| {
            let req = ask(extra).unwrap();
            (req.args["function"].clone(), req.args["side"].clone())
        };
        let pair = |f: &str| json!({"view": "pair", "function": f});
        assert_eq!(at(pair("Damage")), (json!("Damage"), Value::Null));
        assert_eq!(at(pair("0x1504")).0, "0x140001504");
        assert_eq!(at(pair("0x140001504")).0, "0x140001504");
        assert_eq!(
            at(json!({"view": "pair", "function": "0x1504", "side": "new"})),
            (json!("0x180001504"), json!("new"))
        );
        // A C++ name is not an ID.
        assert_eq!(at(pair("Game::Tick")).0, "Game::Tick");
        for (digit, va, side) in [("a", "0x140001500", "old"), ("b", "0x180001500", "new")] {
            let id = format!("{}:0x1500", digit.repeat(16));
            assert_eq!(at(pair(&id)), (json!(va), json!(side)));
        }
        let stranger = ask(pair(&format!("{}:0x1500", "c".repeat(16)))).unwrap_err();
        assert_eq!(code(&stranger), "WrongBinary");

        // A range is read on the side whose rows it filters.
        let range = |view: &str| {
            ask(json!({"view": view, "from": "0x1000", "to": "0x2000"}))
                .unwrap()
                .args
        };
        assert_eq!(range("changed")["from"], "0x140001000");
        assert_eq!(range("added")["to"], "0x180002000");
        assert_eq!(range("changed")["limit"], 32);
    }

    #[test]
    fn bad_arguments_are_told_apart_from_bad_files() {
        for extra in [
            json!({"old_path": ""}),
            json!({"new_path": 3}),
            json!({"view": "all"}),
            json!({"view": "pair"}),
            json!({"view": "changed", "function": "Damage"}),
            json!({"side": "both"}),
            json!({"from": "start"}),
            json!({"limit": 0}),
            json!({"limit": 257}),
            json!({"offset": -1}),
            json!({"old_sha256": "xyz"}),
        ] {
            let error = ask(extra.clone()).unwrap_err();
            assert_eq!(code(&error), "InvalidArgument", "{extra}: {error}");
        }
        assert!(ask(json!({"old_sha256": "A".repeat(16)})).is_ok());
        let error = ask(json!({"new_sha256": "a".repeat(64)})).unwrap_err();
        assert_eq!(code(&error), "WrongBinary", "{error}");
    }

    #[test]
    fn rows_of_every_view_get_rvas_and_ids_and_keep_their_provenance() {
        let pair = json!({"basis": "exact_code", "class": "identical", "confidence": 950,
            "similarity": 1000, "old": {"address": "0x140001520", "name": "OldTick"},
            "new": {"address": "0x180001530", "name": "NewTick"}});
        let old_id = format!("{}:0x1520", "a".repeat(16));
        let new_id = format!("{}:0x1530", "b".repeat(16));
        for view in ["changed", "identical"] {
            let req = ask(json!({"view": view})).unwrap();
            let out = shape(&req, answer(json!({"rows": [pair], "next_offset": null}))).unwrap();
            let row = &out["rows"][0];
            assert_eq!(row["old"]["id"], old_id);
            assert_eq!(row["new"]["id"], new_id);
            assert_eq!(row["new"]["rva"], "0x1530");
            assert_eq!(row["new"]["address"], "0x180001530");
            assert_eq!(row["confidence"], 950);
            assert_eq!(out["status"], "partial");
            assert_eq!(out["partial"][0], "old_function_index_partial: bounded");
            assert_eq!(out["observed"], "code bytes");
            assert_eq!(out["inferred"][0], "every match");
            assert_eq!(out["analysis"], "static");
            assert_eq!(out["old"]["image_base"], "0x140000000");
        }
        for (view, address, id) in [
            ("removed", "0x140001520", &old_id),
            ("added", "0x180001530", &new_id),
        ] {
            let req = ask(json!({"view": view})).unwrap();
            let rows = json!({"rows": [{"address": address, "name": "X"}]});
            assert_eq!(shape(&req, answer(rows)).unwrap()["rows"][0]["id"], **id);
        }
        let req = ask(json!({"view": "unmatched"})).unwrap();
        let rows = json!({"rows": [{"old": [{"address": "0x140001520"}],
            "new": [{"address": "0x180001530"}, {"address": "0x180001540"}]}]});
        let out = shape(&req, answer(rows)).unwrap();
        assert_eq!(out["rows"][0]["old"][0]["id"], old_id);
        assert_eq!(out["rows"][0]["new"][1]["rva"], "0x1540");

        let req = ask(json!({"view": "pair", "function": "OldTick"})).unwrap();
        let found = json!({"pair": pair,
            "pseudocode_diff": {"total": 90, "offset": 0, "next_offset": 64}});
        let out = shape(&req, answer(found)).unwrap();
        assert_eq!(out["pair"]["new"]["id"], new_id);
        assert_eq!(page(&out)["next_offset"], 64);
    }

    #[test]
    fn refusals_say_what_kind_they_are() {
        let req = ask(json!({"view": "pair", "function": "Damage"})).unwrap();
        let kind = |extra: Value| {
            let error = shape(&req, answer(extra)).unwrap_err();
            (code(&error), error)
        };
        let (found, error) = kind(json!({"status": "not_found", "message": "No function"}));
        assert_eq!(found, "NotFound", "{error}");
        let (found, error) = kind(json!({"status": "not_found", "message": "no counterpart",
            "where": "added", "function": {"address": "0x180001550", "name": "Added"}}));
        assert_eq!(found, "NotFound");
        assert!(
            error.contains(&format!("{}:0x1550", "b".repeat(16))),
            "{error}"
        );
        let (found, error) = kind(json!({"status": "ambiguous", "message": "several",
            "where": "ambiguous", "function": {"address": "0x140001560"}}));
        assert_eq!(found, "Ambiguous");
        assert!(error.contains(":0x1560"), "{error}");
        assert_eq!(
            kind(json!({"status": "unsupported", "old": null, "new": null,
                "message": "the two builds differ in format or architecture: old is pe x86_64, new is pe aarch64"}))
            .0,
            "WrongBinary"
        );
        assert_eq!(
            kind(json!({"status": "unsupported", "message": "needs an ELF, PE, or Mach-O image"}))
                .0,
            "UnsupportedTarget"
        );
        // Bytes other than those that were hashed are never described.
        let other = json!({"old": {"binary_id": "c".repeat(64)}});
        assert_eq!(kind(other).0, "WrongBinary");
        assert_eq!(kind(json!({"new": null})).0, "AnalysisFailed");

        let text = |message: &str| json!([{"type": "text", "text": message}]);
        let refusal = |message: &str| code(&refused(&req, &text(message)));
        assert_eq!(
            refusal(r#"{"status":"failed","message":"image segment extends beyond the file"}"#),
            "CorruptTarget"
        );
        assert_eq!(
            refusal(r#"{"status":"failed","message":"something else"}"#),
            "AnalysisFailed"
        );
        assert_eq!(refusal("tool not found"), "AnalyzerUnavailable");
    }
}
