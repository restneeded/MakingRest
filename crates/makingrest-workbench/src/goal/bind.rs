//! Binds class fields to addresses, one at a time or as an all-or-nothing batch.

use crate::common;
use clap::Args;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::session::WorkbenchSession;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure, WbResult};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const BATCH: [&str; 2] = ["batch", "batch_file"];
const SINGLE: [&str; 5] = ["struct_name", "field", "address", "evidence", "confirm"];

#[derive(Args)]
pub struct BindArgs {
    #[arg(long = "struct", required_unless_present_any = BATCH)]
    struct_name: Option<String>,
    #[arg(long, required_unless_present_any = BATCH)]
    field: Option<String>,
    #[arg(long, required_unless_present_any = BATCH)]
    address: Option<String>,
    #[arg(long, required_unless_present_any = BATCH)]
    evidence: Option<String>,
    #[arg(long)]
    binary: Option<String>,
    #[arg(long)]
    confirm: bool,
    /// Several bindings of one binary, stored together or not at all: a JSON array such as
    /// `[{"struct": "Player", "field": "health", "address": "game.exe+0x10", "evidence": "before,after"}]`.
    /// An entry can also have `"confirm": true`.
    #[arg(long, value_name = "JSON", conflicts_with_all = SINGLE)]
    batch: Option<String>,
    /// The same array read from a file, for shells that change quotes in arguments.
    #[arg(long, value_name = "FILE", conflicts_with_all = SINGLE, conflicts_with = "batch")]
    batch_file: Option<PathBuf>,
}

/// One binding as it was asked for. The fields mean the same as the options.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    #[serde(rename = "struct")]
    struct_name: String,
    field: String,
    address: String,
    evidence: String,
    #[serde(default)]
    confirm: bool,
}

/// A request whose address and evidence were checked.
struct Binding {
    struct_name: String,
    field: String,
    address: AddressRef,
    evidence: Vec<String>,
    confirm: bool,
}

pub fn run(args: BindArgs, session: Option<&WorkbenchSession>) -> WbResult<ExitCode> {
    if let Some(text) = batch_text(args.batch, args.batch_file.as_deref())? {
        return bind_batch(&text, args.binary.as_deref(), session);
    }
    let binary_id = target_binary(args.binary.as_deref(), session)?;
    let binding = check(Request {
        // Clap requires these four without a batch.
        struct_name: args.struct_name.unwrap_or_default(),
        field: args.field.unwrap_or_default(),
        address: args.address.unwrap_or_default(),
        evidence: args.evidence.unwrap_or_default(),
        confirm: args.confirm,
    })?;
    let mut db = common::open_db()?;
    let write = fact_write(&db, &binary_id, binding)?;
    let fact = db.record_fact(&write)?;
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "fact": fact,
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn batch_text(batch: Option<String>, file: Option<&Path>) -> WbResult<Option<String>> {
    let Some(file) = file else {
        return Ok(batch);
    };
    std::fs::read_to_string(file).map(Some).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", file.display()),
            "pass a UTF-8 file with a JSON array of bindings",
        )
    })
}

/// Checks the whole batch before opening the DB, then stores it in one transaction.
fn bind_batch(
    text: &str,
    binary: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<ExitCode> {
    let bindings = parse_batch(text)?;
    let binary_id = target_binary(binary, session)?;
    let mut db = common::open_db()?;
    let writes = bindings
        .into_iter()
        .map(|binding| fact_write(&db, &binary_id, binding))
        .collect::<WbResult<Vec<_>>>()?;
    let results: Vec<Value> = db
        .record_facts(&writes)?
        .into_iter()
        .map(|fact| json!({"key": fact.key, "fact": fact}))
        .collect();
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "count": results.len(),
        "results": results,
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub(super) fn target_binary(
    arg: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<String> {
    common::binary_arg(arg, session)?.ok_or_else(|| {
        TypedFailure::new(
            "SessionMissing",
            "no target binary is selected for the binding",
            "pass --binary <hash|path> or run `session init` first",
        )
    })
}

/// The entries of a batch, which cannot be empty. `example` is one of them as JSON.
pub(super) fn batch_entries<T: DeserializeOwned>(text: &str, example: &str) -> WbResult<Vec<T>> {
    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            format!(
                "pass a JSON array like [{example}]; use --batch-file if the shell changes the quotes"
            ),
        )
    };
    // Windows PowerShell starts its UTF-8 files with a byte order mark.
    let text = text.trim_start_matches('\u{feff}');
    // Objects first: serde would also take an array for a struct.
    let entries: Vec<Map<String, Value>> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("the batch is not a JSON array of objects: {e}")))?;
    if entries.is_empty() {
        return Err(invalid("the batch has no bindings".into()));
    }
    entries
        .into_iter()
        .enumerate()
        .map(|(at, entry)| {
            serde_json::from_value(Value::Object(entry))
                .map_err(|e| invalid(format!("batch entry {at} is not a binding: {e}")))
        })
        .collect()
}

fn parse_batch(text: &str) -> WbResult<Vec<Binding>> {
    let requests: Vec<Request> = batch_entries(
        text,
        r#"{"struct": "Player", "field": "health", "address": "game.exe+0x10", "evidence": "before,after"}"#,
    )?;
    let mut bindings = Vec::with_capacity(requests.len());
    let mut seen = HashMap::new();
    for (at, request) in requests.into_iter().enumerate() {
        let binding = check(request).map_err(|e| TypedFailure {
            message: format!("batch entry {at}: {}", e.message),
            ..e
        })?;
        let key = binding.key();
        if let Some(first) = seen.insert(key.clone(), at) {
            return Err(TypedFailure::invalid_argument(
                format!("batch entries {first} and {at} both bind {key}"),
                "keep one binding for each struct and field",
            ));
        }
        bindings.push(binding);
    }
    Ok(bindings)
}

fn check(request: Request) -> WbResult<Binding> {
    let address = AddressRef::parse_loose(&request.address, None).map_err(|e| {
        TypedFailure::invalid_argument(e, "write the address as module+0xRVA or 0xADDRESS")
    })?;
    let evidence = evidence_items(&request.evidence)?;
    Ok(Binding {
        struct_name: request.struct_name,
        field: request.field,
        address,
        evidence,
        confirm: request.confirm,
    })
}

pub(super) fn evidence_items(text: &str) -> WbResult<Vec<String>> {
    let evidence: Vec<String> = text
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if evidence.is_empty() {
        return Err(TypedFailure::invalid_argument(
            "evidence is empty",
            "pass --evidence before,after (snapshot tags or read ids)",
        ));
    }
    Ok(evidence)
}

impl Binding {
    fn key(&self) -> String {
        format!("{}::{}", self.struct_name, self.field)
    }
}

/// The fact for a binding, with the offset and type of the field when a dump has it.
fn fact_write(db: &BinaryDb, binary_id: &str, binding: Binding) -> WbResult<FactWrite> {
    let key = binding.key();
    let field_fact = db.find_fact(binary_id, "field", &key)?;
    let known = |name: &str| field_fact.as_ref().and_then(|f| f.value.get(name).cloned());
    let (status, confidence) = if binding.confirm || binding.evidence.len() >= 2 {
        (FactStatus::Confirmed, Confidence::High)
    } else {
        (FactStatus::Observed, Confidence::Medium)
    };
    Ok(FactWrite {
        binary_id: binary_id.to_string(),
        kind: "binding".into(),
        value: json!({
            "struct": binding.struct_name,
            "field": binding.field,
            "address": binding.address,
            "offset": known("offset"),
            "ty": known("ty"),
            "evidence": binding.evidence,
        }),
        key,
        status,
        confidence,
        source: Source::new(
            "goal-snapshot-diff + runtime-read",
            common::workbench_version(),
            Provenance::Derived,
        )
        .with_command(common::command_line()),
        evidence: Some(binding.evidence.join(", ")),
        carried_from: None,
    })
}
