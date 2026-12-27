//! `makingrest-wb static inspect|disasm|xrefs|decompile|sig make|sig find`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_access::ModuleInfo;
use makingrest_access::roots::MemoryAccess;
use makingrest_bindb::{BinaryDb, FactWrite};
use makingrest_static::signature::{find_all, make_signature, signature_to_hex};
use makingrest_static::{
    PeFile, Signature, call_xrefs, disasm, inspect, make_signature_from_file, parse_export,
    parse_pattern, rip_relative_xrefs,
};
use makingrest_wbcore::ids::parse_u64_any;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{
    BinaryId, Confidence, FactStatus, Source, TypedFailure, WbResult, WorkbenchSession,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Subcommand)]
pub enum StaticCmd {
    /// PE headers, sections, imports, exports, hash, and optional Detect It Easy output.
    Inspect {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        die: bool,
    },
    /// Disassemble bytes at a module RVA with capstone.
    Disasm {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        rva: String,
        #[arg(long)]
        len: usize,
    },
    /// Find references to an RVA: direct calls/jumps and RIP-relative instructions.
    Xrefs {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        to: String,
        #[arg(long)]
        ghidra_export: Option<PathBuf>,
    },
    /// Decompile a function with bundled Ghidra headless (cached by binary hash).
    Decompile {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        module: Option<String>,
        #[arg(long)]
        rva: String,
        #[arg(long)]
        ghidra_export: Option<PathBuf>,
        #[arg(long)]
        timeout: Option<String>,
    },
    /// Make and find AOB signatures.
    Sig {
        #[command(subcommand)]
        action: SigCmd,
    },
}

#[derive(Subcommand)]
pub enum SigCmd {
    /// Make a signature at a file RVA and store it in the binary DB.
    Make {
        #[arg(long)]
        binary: PathBuf,
        #[arg(long)]
        module: Option<String>,
        #[arg(long, required_unless_present_any = ["batch", "batch_file"])]
        at: Option<String>,
        #[arg(long, required_unless_present_any = ["batch", "batch_file"])]
        len: Option<usize>,
        #[arg(long)]
        no_wildcard: bool,
        #[arg(long)]
        name: Option<String>,
        /// Several signatures of this binary at once: a JSON array such as
        /// `[{"at": "0x1000", "len": 16, "name": "health_writer"}]`. None is stored unless
        /// every entry is valid.
        #[arg(long, value_name = "JSON", conflicts_with_all = ["at", "len", "name"])]
        batch: Option<String>,
        /// The same array read from a file, for shells that change quotes in arguments.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["at", "len", "name", "batch"])]
        batch_file: Option<PathBuf>,
    },
    /// Find a signature in a live module.
    Find {
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Several stored signatures in one module at once: a JSON array of names such as
        /// `["health_writer", "ammo_writer"]`. A name that fails does not stop the others.
        #[arg(long, value_name = "JSON", conflicts_with_all = ["pattern", "name"])]
        batch: Option<String>,
        /// The same array read from a file, for shells that change quotes in arguments.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["pattern", "name", "batch"])]
        batch_file: Option<PathBuf>,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        session: bool,
        #[arg(long)]
        module: Option<String>,
        #[arg(long, default_value = "auto")]
        root: String,
        #[arg(long)]
        dma_root: Option<PathBuf>,
    },
}

const DISASM_REPLACEMENT: &str = "`re_decompile` with view `assembly`";
const XREFS_REPLACEMENT: &str = "`re_decompile` with view `callers`";
const SIGNATURE_REPLACEMENT: &str = "`re_search` with kind `bytes`";

fn drop_for(replacement: &str) -> String {
    format!("or drop this workbench call and use {replacement}")
}

fn name_replacement(mut failure: TypedFailure, replacement: &str) -> TypedFailure {
    failure.fix = format!("{}; {}", failure.fix, drop_for(replacement));
    failure
}

pub fn run(cmd: StaticCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        StaticCmd::Inspect { binary, die } => inspect_cmd(&binary, die),
        StaticCmd::Disasm {
            binary,
            module,
            rva,
            len,
        } => disasm_cmd(&binary, module.as_deref(), &rva, len)
            .map_err(|e| name_replacement(e, DISASM_REPLACEMENT)),
        StaticCmd::Xrefs {
            binary,
            module,
            to,
            ghidra_export,
        } => xrefs_cmd(&binary, module.as_deref(), &to, ghidra_export.as_deref())
            .map_err(|e| name_replacement(e, XREFS_REPLACEMENT)),
        StaticCmd::Decompile {
            binary,
            module,
            rva,
            ghidra_export,
            timeout,
        } => decompile_cmd(
            &binary,
            module.as_deref(),
            &rva,
            ghidra_export.as_deref(),
            timeout.as_deref(),
        ),
        StaticCmd::Sig { action } => {
            sig_cmd(action).map_err(|e| name_replacement(e, SIGNATURE_REPLACEMENT))
        }
    }
}

fn parse_num(text: &str) -> WbResult<u64> {
    parse_u64_any(text)
        .map_err(|e| TypedFailure::invalid_argument(e, "write numbers as 0xHEX or decimal"))
}

fn parse_rva_or_ref(text: &str) -> WbResult<u64> {
    if let Some((_, rva)) = text.rsplit_once('+') {
        parse_num(rva)
    } else {
        parse_num(text).map_err(|_| {
            TypedFailure::invalid_argument(
                format!("`{text}` is not an RVA"),
                "pass `<module>+0x<rva>` or `0x<rva>`",
            )
        })
    }
}

fn inspect_cmd(binary: &std::path::Path, want_die: bool) -> Result<ExitCode, TypedFailure> {
    let report = inspect(binary)?;
    let mut die = None;
    let mut die_error = None;
    if let Ok(payload) = common::payload()
        && let Ok(resolved) = payload.resolve("detect-it-easy")
    {
        match makingrest_static::run_die(&resolved.path, binary) {
            Ok(d) => die = Some(d),
            Err(e) => die_error = Some(e),
        }
    }
    if want_die && die.is_none() && die_error.is_none() {
        die_error = Some(TypedFailure::new(
            "StaticUnavailable",
            "Detect It Easy is not available in the payload",
            "run `makingrest-wb payload verify detect-it-easy` or reinstall MakingRest",
        ));
    }
    common::print_json(&json!({
        "ok": true,
        "inspect": report,
        "die": die,
        "die_error": die_error.map(ErrorEnvelope::from),
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn disasm_cmd(
    binary: &std::path::Path,
    module: Option<&str>,
    rva_text: &str,
    len: usize,
) -> Result<ExitCode, TypedFailure> {
    let rva = parse_num(rva_text)?;
    let bytes = std::fs::read(binary).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", binary.display()),
            "check the binary path",
        )
    })?;
    let pe = makingrest_static::PeFile::parse(bytes)?;
    let raw = pe.bytes_at_rva(rva, len).ok_or_else(|| {
        TypedFailure::new(
            "RvaNotInFile",
            format!("rva 0x{rva:x} of {len} bytes is not backed by the file"),
            "check the RVA against `static inspect` sections",
        )
    })?;
    let x64 = pe.arch == "x64";
    let mut report = disasm(raw, pe.image_base + rva, x64)?;
    report.module_rva = Some(rva);
    for insn in &mut report.instructions {
        insn.rva = insn.address.checked_sub(pe.image_base);
    }
    common::print_json(&json!({
        "ok": true,
        "module": module,
        "rva": format!("0x{rva:x}"),
        "report": report,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn xrefs_cmd(
    binary: &std::path::Path,
    module: Option<&str>,
    to: &str,
    ghidra_export: Option<&std::path::Path>,
) -> Result<ExitCode, TypedFailure> {
    let target_rva = parse_rva_or_ref(to)?;
    let mut xrefs: Vec<Value> = Vec::new();
    if let Some(export) = ghidra_export {
        let text = std::fs::read_to_string(export).map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", export.display()),
                "pass a Ghidra export written by the bundled script",
            )
        })?;
        let refs = makingrest_static::xref::xrefs_from_ghidra_json(
            &text,
            target_rva,
            module.unwrap_or(""),
        )?;
        for x in refs {
            xrefs.push(json!({
                "from_rva": x.from_rva,
                "kind": x.kind,
                "from": module.map(|m| format!("{m}+0x{:x}", x.from_rva)).unwrap_or_else(|| format!("0x{:x}", x.from_rva)),
            }));
        }
    } else {
        let bytes = std::fs::read(binary).map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", binary.display()),
                "check the binary path",
            )
        })?;
        let pe = makingrest_static::PeFile::parse(bytes)?;
        let mut all = call_xrefs(&pe, target_rva);
        all.extend(rip_relative_xrefs(&pe, target_rva));
        all.sort_by_key(|x| x.from_rva);
        all.dedup_by_key(|x| x.from_rva);
        for x in all {
            xrefs.push(json!({
                "from_rva": x.from_rva,
                "kind": x.kind,
                "from": module.map(|m| format!("{m}+0x{:x}", x.from_rva)).unwrap_or_else(|| format!("0x{:x}", x.from_rva)),
                "source": x.source,
            }));
        }
    }
    common::print_json(&json!({
        "ok": !xrefs.is_empty(),
        "empty": xrefs.is_empty(),
        "module": module,
        "to_rva": format!("0x{target_rva:x}"),
        "from": module.map(|m| format!("{m}+0x{target_rva:x}")).unwrap_or_else(|| format!("0x{target_rva:x}")),
        "count": xrefs.len(),
        "xrefs": xrefs,
        "hint": xrefs.is_empty().then(|| format!("no direct references found; the value may be written via a computed pointer (use trace-writer) or the binary is stripped; {}", drop_for(XREFS_REPLACEMENT))),
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn decompile_cmd(
    binary: &std::path::Path,
    module: Option<&str>,
    rva_text: &str,
    ghidra_export: Option<&std::path::Path>,
    timeout: Option<&str>,
) -> Result<ExitCode, TypedFailure> {
    let rva = parse_num(rva_text)?;
    let function = if let Some(export) = ghidra_export {
        let text = std::fs::read_to_string(export).map_err(|e| {
            TypedFailure::new(
                "FileReadFailed",
                format!("could not read {}: {e}", export.display()),
                "check the export path",
            )
        })?;
        parse_export(&text, rva)?
    } else {
        let payload = common::payload()?;
        let ghidra = payload.resolve("ghidra").map_err(common::payload_error)?;
        let payload_dir = payload.payload_dir();
        let java_home = payload_dir.join("tools").join("jdk");
        let script_dir = payload_dir.join("ghidra_scripts").join("makingrest");
        let tool = makingrest_static::GhidraTool {
            headless: ghidra.path.clone(),
            java_home: java_home.is_dir().then_some(java_home),
            script_dir,
        };
        let timeout = match timeout {
            Some(t) => common::parse_duration(t)
                .map_err(|e| TypedFailure::invalid_argument(e, "use a duration like 5m"))?,
            None => Duration::from_secs(600),
        };
        let cache_dir = makingrest_wbcore::state_dir().join("cache");
        makingrest_static::run_decompile(&tool, binary, &cache_dir, rva, timeout)?
    };
    common::print_json(&json!({
        "ok": true,
        "module": module,
        "rva": format!("0x{rva:x}"),
        "function": function,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// The JSON of `--batch` or `--batch-file`, when one was given.
fn batch_text(batch: Option<String>, file: Option<&Path>) -> WbResult<Option<String>> {
    let Some(file) = file else {
        return Ok(batch);
    };
    let text = std::fs::read_to_string(file).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", file.display()),
            "pass a UTF-8 file with a JSON array",
        )
    })?;
    // Windows PowerShell starts its UTF-8 files with a byte order mark.
    Ok(Some(text.trim_start_matches('\u{feff}').to_string()))
}

/// One signature of a `sig make` batch.
struct MakeEntry {
    rva: u64,
    len: usize,
    name: String,
}

/// Parses and checks the whole batch. Only the ranges are left to check against the file.
fn parse_make_batch(text: &str, module_hint: &str) -> WbResult<Vec<MakeEntry>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Raw {
        at: Value,
        len: usize,
        name: Option<String>,
    }

    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            "pass a JSON array like [{\"at\": \"0x1000\", \"len\": 16, \"name\": \"health_writer\"}] with a different name in each entry; use --batch-file if the shell changes the quotes",
        )
    };
    // Objects first: serde would also take an array for a struct.
    let raw: Vec<Map<String, Value>> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("the batch is not a JSON array of objects: {e}")))?;
    if raw.is_empty() {
        return Err(invalid("the batch has no entries".into()));
    }
    let mut named: HashMap<String, usize> = HashMap::new();
    let mut entries = Vec::with_capacity(raw.len());
    for (index, entry) in raw.into_iter().enumerate() {
        let wrong = |what: String| invalid(format!("batch entry {index}: {what}"));
        let Raw { at, len, name } =
            serde_json::from_value(Value::Object(entry)).map_err(|e| wrong(e.to_string()))?;
        let rva = match &at {
            Value::String(text) => parse_num(text).map_err(|e| wrong(e.message))?,
            at => at
                .as_u64()
                .ok_or_else(|| wrong(format!("`at` is {at}, not an RVA")))?,
        };
        if len == 0 {
            return Err(wrong("`len` is 0".into()));
        }
        let name = name.unwrap_or_else(|| default_name(module_hint, rva));
        if name.trim().is_empty() {
            return Err(wrong("`name` is empty".into()));
        }
        if let Some(first) = named.insert(name.clone(), index) {
            return Err(wrong(format!(
                "the name `{name}` is already used by entry {first}"
            )));
        }
        entries.push(MakeEntry { rva, len, name });
    }
    Ok(entries)
}

fn default_name(module_hint: &str, rva: u64) -> String {
    format!("{module_hint}@0x{rva:x}")
}

/// Makes every signature from one parsed file, or fails naming every range outside it.
fn make_signatures(pe: &PeFile, entries: &[MakeEntry], wildcard: bool) -> WbResult<Vec<Signature>> {
    let mut signatures = Vec::with_capacity(entries.len());
    let mut outside = Vec::new();
    for (index, MakeEntry { rva, len, name }) in entries.iter().enumerate() {
        match pe.bytes_at_rva(*rva, *len) {
            Some(raw) => signatures.push(make_signature(raw, wildcard)),
            None => outside.push(format!(
                "batch entry {index} (`{name}`): rva 0x{rva:x} of {len} bytes is not backed by the file"
            )),
        }
    }
    if outside.is_empty() {
        return Ok(signatures);
    }
    Err(TypedFailure::new(
        "RvaNotInFile",
        format!("no signature was stored; {}", outside.join("; ")),
        "check the RVA and length against `static inspect` sections",
    ))
}

/// The fact that stores `sig`.
fn signature_fact(
    binary: &Path,
    binary_id: &str,
    module_hint: &str,
    rva: u64,
    name: &str,
    sig: &Signature,
) -> FactWrite {
    let (bytes, mask) = signature_to_hex(sig);
    FactWrite {
        binary_id: binary_id.to_string(),
        kind: "signature".into(),
        key: name.to_string(),
        value: json!({
            "bytes": bytes,
            "mask": mask,
            "module_hint": module_hint,
            "anchor_rva": rva,
            "pattern": sig.pattern(),
        }),
        status: FactStatus::Observed,
        confidence: Confidence::High,
        source: Source::new(
            "static",
            common::workbench_version(),
            Provenance::StaticTool,
        )
        .with_command(common::command_line()),
        evidence: Some(format!(
            "static sig make at {} + 0x{rva:x}",
            binary.display()
        )),
        carried_from: None,
    }
}

/// Reads, hashes and parses the binary once, however many signatures are made.
fn make_batch(
    text: &str,
    binary: &Path,
    module_hint: &str,
    wildcard: bool,
) -> Result<ExitCode, TypedFailure> {
    let entries = parse_make_batch(text, module_hint)?;
    let bytes = std::fs::read(binary).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", binary.display()),
            "check the binary path",
        )
    })?;
    let binary_id = BinaryId::of_bytes(&bytes).0;
    let signatures = make_signatures(&PeFile::parse(bytes)?, &entries, wildcard)?;
    let writes: Vec<FactWrite> = entries
        .iter()
        .zip(&signatures)
        .map(|(entry, sig)| {
            signature_fact(binary, &binary_id, module_hint, entry.rva, &entry.name, sig)
        })
        .collect();
    let facts = common::open_db()?.record_facts(&writes)?;
    let results: Vec<Value> = entries
        .iter()
        .zip(&writes)
        .zip(&facts)
        .map(|((entry, write), fact)| {
            json!({
                "ok": true,
                "name": entry.name,
                "anchor_rva": format!("0x{:x}", entry.rva),
                "pattern": write.value["pattern"],
                "bytes": write.value["bytes"],
                "mask": write.value["mask"],
                "fact_id": fact.id,
            })
        })
        .collect();
    common::print_json(&json!({
        "ok": true,
        "binary_id": binary_id,
        "module_hint": module_hint,
        "count": results.len(),
        "results": results,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn no_binary_for_name() -> TypedFailure {
    TypedFailure::new(
        "SessionMissing",
        "no binary is selected to look up the signature by name",
        "pass --binary <hash|path> or use --pattern <aob>",
    )
}

/// A signature stored for `binary_id`, with its module hint.
fn stored_signature(
    db: &BinaryDb,
    binary_id: &str,
    name: &str,
) -> WbResult<(Signature, Option<String>)> {
    let fact = db.find_fact(binary_id, "signature", name)?.ok_or_else(|| {
        TypedFailure::new(
            "SignatureNotFound",
            format!("no signature `{name}` is stored for binary {binary_id}"),
            "see `makingrest-wb db find --kind signature`, or pass --pattern",
        )
    })?;
    let text = |key: &str| fact.value.get(key).and_then(Value::as_str);
    let unhex = |key: &str| {
        makingrest_wbcore::ids::unhex(text(key).unwrap_or(""))
            .map_err(|e| TypedFailure::new("SignatureInvalid", e, "re-make the signature"))
    };
    let sig = Signature {
        bytes: unhex("bytes")?,
        mask: unhex("mask")?,
    };
    Ok((sig, text("module_hint").map(str::to_string)))
}

/// The module to scan: the one asked for, the signature's own, or the session's binary.
fn target_module(
    module: Option<&str>,
    hint: Option<&str>,
    session: Option<&WorkbenchSession>,
) -> WbResult<String> {
    module
        .or(hint)
        .or_else(|| {
            session
                .and_then(|s| s.binary.as_ref())
                .and_then(|b| b.path.rsplit(['\\', '/']).next())
        })
        .map(str::to_string)
        .ok_or_else(|| {
            TypedFailure::invalid_argument(
                "no module was given",
                "pass --module <name> (or store a signature with a module hint)",
            )
        })
}

/// Every match of each signature, as `makingrest_static::signature::scan_module` finds them,
/// with each part of the module read once for all of them.
fn scan_together(
    root: &dyn MemoryAccess,
    module: &ModuleInfo,
    signatures: &[&Signature],
) -> Vec<Vec<u64>> {
    const CHUNK: usize = 1 << 20;
    let mut matches = vec![Vec::new(); signatures.len()];
    let widest = signatures.iter().map(|s| s.bytes.len()).max().unwrap_or(0);
    let mut offset = 0u64;
    while offset < module.size {
        // A match can start in this chunk and end in the next one.
        let want =
            |len: usize| ((module.size - offset) as usize).min(CHUNK + len.saturating_sub(1));
        let shared = root.read(module.base + offset, want(widest));
        for (sig, matches) in signatures.iter().zip(&mut matches) {
            let want_own = want(sig.bytes.len());
            let own;
            let bytes: &[u8] = match &shared {
                Ok(bytes) => &bytes[..bytes.len().min(want_own)],
                // Only the longer read may have run into memory that cannot be read.
                Err(_) if want_own < want(widest) => {
                    let Ok(bytes) = root.read(module.base + offset, want_own) else {
                        continue;
                    };
                    own = bytes;
                    &own
                }
                Err(_) => continue,
            };
            matches.extend(find_all(bytes, sig).iter().map(|at| offset + *at as u64));
        }
        offset += CHUNK as u64;
    }
    matches
}

/// The only match, or the same failures a single live scan gives.
fn unique_match(matches: &[u64], module: &ModuleInfo) -> WbResult<u64> {
    match matches {
        [rva] => Ok(*rva),
        [] => Err(TypedFailure::new(
            "SignatureNotFound",
            format!("signature not found in module {}", module.name),
            "check the module name and that the game has not updated",
        )),
        _ => Err(TypedFailure::new(
            "SignatureAmbiguous",
            format!(
                "signature matched {} places in {}: {matches:?}",
                matches.len(),
                module.name
            ),
            "make the pattern longer",
        )),
    }
}

/// Finds each signature that could be loaded in `module`. The results are in entry order.
fn find_entries(
    root: &dyn MemoryAccess,
    module: &ModuleInfo,
    entries: &[(String, WbResult<Signature>)],
) -> Vec<Value> {
    let loaded: Vec<&Signature> = entries
        .iter()
        .filter_map(|(_, sig)| sig.as_ref().ok())
        .collect();
    let mut scanned = scan_together(root, module, &loaded).into_iter();
    entries
        .iter()
        .map(|(name, sig)| {
            let sig = match sig {
                Ok(sig) => sig,
                Err(e) => return failed_entry(name, None, e.clone()),
            };
            match unique_match(&scanned.next().unwrap_or_default(), module) {
                Ok(rva) => json!({
                    "ok": true,
                    "name": name,
                    "rva": format!("0x{rva:x}"),
                    "address": format!("0x{:x}", module.base + rva),
                    "pattern": sig.pattern(),
                    "matches": 1,
                }),
                Err(e) => failed_entry(name, Some(sig), e),
            }
        })
        .collect()
}

fn failed_entry(name: &str, sig: Option<&Signature>, failure: TypedFailure) -> Value {
    let mut about = json!({"name": name});
    if let Some(sig) = sig {
        about["pattern"] = sig.pattern().into();
    }
    ErrorEnvelope::from(name_replacement(failure, SIGNATURE_REPLACEMENT)).with_result(about)
}

/// Where a `sig find` looks.
struct FindTarget {
    pid: Option<u32>,
    session: bool,
    module: Option<String>,
    root: String,
    dma_root: Option<PathBuf>,
}

/// Opens the target, lists its modules and reads the module once, however many names.
fn find_batch(
    text: &str,
    binary_id: Option<&str>,
    session: Option<&WorkbenchSession>,
    target: &FindTarget,
) -> Result<ExitCode, TypedFailure> {
    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            "pass a JSON array of stored names like [\"health_writer\", \"ammo_writer\"]; use --batch-file if the shell changes the quotes",
        )
    };
    let names: Vec<String> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("the batch is not a JSON array of names: {e}")))?;
    if names.is_empty() {
        return Err(invalid("the batch has no names".into()));
    }
    let binary_id = binary_id.ok_or_else(no_binary_for_name)?;
    let db = common::open_db()?;
    let mut modules: Vec<String> = Vec::new();
    let mut entries = Vec::with_capacity(names.len());
    for name in names {
        let sig = match stored_signature(&db, binary_id, &name) {
            Ok((sig, hint)) => {
                let module = target_module(target.module.as_deref(), hint.as_deref(), session)?;
                if !modules.iter().any(|m| m.eq_ignore_ascii_case(&module)) {
                    modules.push(module);
                }
                Ok(sig)
            }
            Err(e) => Err(e),
        };
        entries.push((name, sig));
    }

    let (module, results) = match modules.as_slice() {
        // Nothing to look for, so the target is not opened.
        [] => (None, {
            entries
                .into_iter()
                .filter_map(|(name, sig)| Some(failed_entry(&name, None, sig.err()?)))
                .collect()
        }),
        [module] => {
            let pid = common::resolve_pid(target.pid, target.session)?;
            let reader = common::open_root(&target.root, pid, target.dma_root.as_deref())?;
            let module = makingrest_access::find_module(&reader.modules()?, module)?;
            let results = find_entries(reader.as_ref(), &module, &entries);
            (Some(module.name), results)
        }
        _ => {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "the signatures are for different modules: {}",
                    modules.join(", ")
                ),
                "find the signatures of one module at a time, or pass --module <name> to look for all of them there",
            ));
        }
    };
    let found = results.iter().filter(|r: &&Value| r["ok"] == true).count();
    let report = json!({
        "ok": true,
        "module": module,
        "binary_id": binary_id,
        "count": results.len(),
        "found": found,
        "failed": results.len() - found,
        "results": results,
    });
    if found == 0 {
        let failure = TypedFailure::new(
            "BatchFindFailed",
            "no signature of the batch was found",
            "see `results` for what is wrong with each",
        );
        common::print_json(&ErrorEnvelope::from(failure).with_result(report))?;
        return Ok(ExitCode::from(1));
    }
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn sig_cmd(action: SigCmd) -> Result<ExitCode, TypedFailure> {
    match action {
        SigCmd::Make {
            binary,
            module,
            at,
            len,
            no_wildcard,
            name,
            batch,
            batch_file,
        } => {
            let module_hint = module.unwrap_or_else(|| {
                binary
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "module".into())
            });
            if let Some(text) = batch_text(batch, batch_file.as_deref())? {
                return make_batch(&text, &binary, &module_hint, !no_wildcard);
            }
            // The command line cannot leave these out without a batch.
            let (Some(at), Some(len)) = (at, len) else {
                return Err(TypedFailure::invalid_argument(
                    "no range was given",
                    "pass --at <rva> and --len <bytes>, or --batch",
                ));
            };
            let rva = parse_num(&at)?;
            let sig = make_signature_from_file(&binary, rva, len, !no_wildcard)?;
            let sig_name = name.unwrap_or_else(|| default_name(&module_hint, rva));
            let binary_id = BinaryId::of_file(&binary)
                .map_err(|e| {
                    TypedFailure::new(
                        "HashFailed",
                        format!("could not hash {}: {e}", binary.display()),
                        "check file permissions",
                    )
                })?
                .0;
            let write = signature_fact(&binary, &binary_id, &module_hint, rva, &sig_name, &sig);
            let fact = common::open_db()?.record_fact(&write)?;
            common::print_json(&json!({
                "ok": true,
                "name": sig_name,
                "binary_id": binary_id,
                "module_hint": module_hint,
                "anchor_rva": format!("0x{rva:x}"),
                "pattern": write.value["pattern"],
                "bytes": write.value["bytes"],
                "mask": write.value["mask"],
                "fact_id": fact.id,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        SigCmd::Find {
            pattern,
            name,
            batch,
            batch_file,
            binary,
            pid,
            session,
            module,
            root,
            dma_root,
        } => {
            let batch = batch_text(batch, batch_file.as_deref())?;
            let session_data = common::load_session().ok().flatten();
            let binary_id = common::binary_arg(binary.as_deref(), session_data.as_ref())?;
            if let Some(text) = batch {
                let target = FindTarget {
                    pid,
                    session,
                    module,
                    root,
                    dma_root,
                };
                return find_batch(&text, binary_id.as_deref(), session_data.as_ref(), &target);
            }
            let (sig, hint, sig_name) = if let Some(pattern) = &pattern {
                (parse_pattern(pattern)?, None, None)
            } else if let Some(name) = name {
                let id = binary_id.as_deref().ok_or_else(no_binary_for_name)?;
                let (sig, hint) = stored_signature(&common::open_db()?, id, &name)?;
                (sig, hint, Some(name))
            } else {
                return Err(TypedFailure::invalid_argument(
                    "no signature was given",
                    "pass --pattern '48 8B ?? 05' or --name <signature>",
                ));
            };
            let module_name =
                target_module(module.as_deref(), hint.as_deref(), session_data.as_ref())?;
            let pid = common::resolve_pid(pid, session)?;
            let reader = common::open_root(&root, pid, dma_root.as_deref())?;
            let rva = makingrest_static::scan_live(reader.as_ref(), &module_name, &sig)?;
            let modules = reader.modules()?;
            let m = makingrest_access::find_module(&modules, &module_name)?;
            common::print_json(&json!({
                "ok": true,
                "module": m.name,
                "rva": format!("0x{rva:x}"),
                "address": format!("0x{:x}", m.base + rva),
                "pattern": sig.pattern(),
                "name": sig_name,
                "binary_id": binary_id,
                "matches": 1,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope_check::assert_failed_result;
    use makingrest_access::roots::{Region, RootInfo};
    use makingrest_static::signature::scan_module;
    use std::cell::RefCell;

    fn failure(cmd: StaticCmd) -> TypedFailure {
        run(cmd).unwrap_err()
    }

    #[test]
    fn failures_name_the_analysis_tool_that_replaces_the_command() {
        let missing = PathBuf::from("no-such-binary.exe");
        let disasm = failure(StaticCmd::Disasm {
            binary: missing.clone(),
            module: None,
            rva: "0x1000".into(),
            len: 16,
        });
        let xrefs = failure(StaticCmd::Xrefs {
            binary: missing.clone(),
            module: None,
            to: "0x1000".into(),
            ghidra_export: None,
        });
        let signature = failure(StaticCmd::Sig {
            action: SigCmd::Make {
                binary: missing,
                module: None,
                at: Some("0x1000".into()),
                len: Some(16),
                no_wildcard: false,
                name: None,
                batch: None,
                batch_file: None,
            },
        });
        for (failure, replacement) in [
            (disasm, "`re_decompile` with view `assembly`"),
            (xrefs, "`re_decompile` with view `callers`"),
            (signature, "`re_search` with kind `bytes`"),
        ] {
            assert!(
                failure
                    .fix
                    .ends_with(&format!("drop this workbench call and use {replacement}")),
                "{failure:?}"
            );
        }
    }

    const BASE: u64 = 0x1_4000_0000;

    /// A module in memory that records its reads. Reads past `readable` fail whole.
    struct FakeRoot {
        memory: Vec<u8>,
        readable: usize,
        reads: RefCell<Vec<(u64, usize)>>,
    }

    impl FakeRoot {
        fn new(memory: Vec<u8>) -> Self {
            Self {
                readable: memory.len(),
                memory,
                reads: RefCell::default(),
            }
        }

        fn module(&self) -> ModuleInfo {
            ModuleInfo {
                name: "game.exe".into(),
                base: BASE,
                size: self.memory.len() as u64,
                path: String::new(),
            }
        }
    }

    impl MemoryAccess for FakeRoot {
        fn info(&self) -> RootInfo {
            unimplemented!()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            unimplemented!()
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok(vec![self.module()])
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            self.reads.borrow_mut().push((addr, len));
            let at = (addr - BASE) as usize;
            if at + len > self.readable {
                return Err(TypedFailure::new("ReadFailed", "not readable", "x"));
            }
            Ok(self.memory[at..at + len].to_vec())
        }

        fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
            unimplemented!()
        }
    }

    const CHUNK: usize = 1 << 20;

    #[test]
    fn a_batch_find_reads_the_module_once_and_reports_each_name() {
        let mut memory = vec![0u8; 2 * CHUNK + 0x100];
        let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
        put(0x40, &[0xAA, 0xBB, 0xCC]);
        // Across the end of the first chunk.
        put(CHUNK - 2, &[1, 2, 3, 4, 5, 6]);
        put(0x80, &[0xDD, 0xEE]);
        put(CHUNK + 0x80, &[0xDD, 0xEE]);
        let root = FakeRoot::new(memory);
        let missing = TypedFailure::new("SignatureNotFound", "not stored", "make it");
        let entries: Vec<(String, WbResult<Signature>)> = [
            ("near", Ok("AA ?? CC")),
            ("unstored", Err(missing)),
            ("twice", Ok("DD EE")),
            ("absent", Ok("77 88 99")),
            ("across", Ok("01 02 03 04 05 06")),
        ]
        .into_iter()
        .map(|(name, sig)| (name.to_string(), sig.map(|p| parse_pattern(p).unwrap())))
        .collect();

        let results = find_entries(&root, &root.module(), &entries);
        let reads = root.reads.take();
        let starts: Vec<u64> = reads.iter().map(|(at, _)| at - BASE).collect();
        assert_eq!(starts, [0, CHUNK as u64, 2 * CHUNK as u64]);

        let names: Vec<&str> = results
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["near", "unstored", "twice", "absent", "across"]);
        assert_eq!(results[0]["rva"], "0x40");
        assert_eq!(results[0]["address"], "0x140000040");
        assert_eq!(results[4]["rva"], "0xffffe");
        assert_failed_result(&results[1]);
        assert_eq!(results[1]["message"], "not stored");
        // The failures are the ones a single find gives, and none names an RVA.
        for (at, code) in [(2, "SignatureAmbiguous"), (3, "SignatureNotFound")] {
            assert_failed_result(&results[at]);
            let sig = entries[at].1.as_ref().unwrap();
            let single = makingrest_static::scan_live(&root, "game.exe", sig).unwrap_err();
            assert_eq!(results[at]["code"], code);
            assert_eq!(results[at]["message"], single.message);
            assert_eq!(
                results[at]["fix"],
                name_replacement(single, SIGNATURE_REPLACEMENT).fix
            );
            assert!(results[at].get("rva").is_none());
        }
    }

    #[test]
    fn a_batch_scan_matches_what_single_scans_find() {
        let mut memory = vec![0u8; CHUNK + 0x40];
        for at in [0, 0x10, CHUNK - 1, CHUNK, CHUNK + 0x3E] {
            memory[at..at + 2].copy_from_slice(&[0xAB, 0xAB]);
        }
        let mut root = FakeRoot::new(memory);
        let signatures = ["AB", "AB AB", "AB AB 00 00 00 00 00 00", "AB AB ?? ??"]
            .map(|p| parse_pattern(p).unwrap());
        // Then only the longest signature's read of the first chunk runs into bad memory.
        for readable in [root.memory.len(), CHUNK + 3] {
            root.readable = readable;
            let single: Vec<Vec<u64>> = signatures
                .iter()
                .map(|sig| scan_module(&root, &root.module(), sig))
                .collect();
            let together = scan_together(
                &root,
                &root.module(),
                &signatures.iter().collect::<Vec<_>>(),
            );
            assert_eq!(together, single, "{readable:#x}");
            assert!(!single[0].is_empty());
        }
    }
}
