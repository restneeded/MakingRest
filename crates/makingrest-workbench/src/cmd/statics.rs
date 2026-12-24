//! `makingrest-wb static inspect|disasm|xrefs|decompile|sig make|sig find`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_bindb::FactWrite;
use makingrest_static::{
    call_xrefs, disasm, inspect, make_signature_from_file, parse_export, parse_pattern,
    rip_relative_xrefs,
};
use makingrest_wbcore::ids::parse_u64_any;
use makingrest_wbcore::source::Provenance;
use makingrest_wbcore::{Confidence, FactStatus, Source, TypedFailure, WbResult};
use serde_json::{Value, json};
use std::path::PathBuf;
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
        #[arg(long)]
        at: String,
        #[arg(long)]
        len: usize,
        #[arg(long)]
        no_wildcard: bool,
        #[arg(long)]
        name: Option<String>,
    },
    /// Find a signature in a live module.
    Find {
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long)]
        name: Option<String>,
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
        insn.rva = Some(rva + (insn.address - pe.image_base));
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

fn sig_cmd(action: SigCmd) -> Result<ExitCode, TypedFailure> {
    match action {
        SigCmd::Make {
            binary,
            module,
            at,
            len,
            no_wildcard,
            name,
        } => {
            let rva = parse_num(&at)?;
            let sig = make_signature_from_file(&binary, rva, len, !no_wildcard)?;
            let module_hint = module.clone().unwrap_or_else(|| {
                binary
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "module".into())
            });
            let sig_name = name.unwrap_or_else(|| format!("{module_hint}@0x{rva:x}"));
            let binary_id = makingrest_wbcore::BinaryId::of_file(&binary)
                .map_err(|e| {
                    TypedFailure::new(
                        "HashFailed",
                        format!("could not hash {}: {e}", binary.display()),
                        "check file permissions",
                    )
                })?
                .0;
            let (bytes_hex, mask_hex) = makingrest_static::signature::signature_to_hex(&sig);
            let pattern = sig.pattern();
            let mut db = common::open_db()?;
            let fact = db.record_fact(&FactWrite {
                binary_id: binary_id.clone(),
                kind: "signature".into(),
                key: sig_name.clone(),
                value: json!({
                    "bytes": bytes_hex,
                    "mask": mask_hex,
                    "module_hint": module_hint,
                    "anchor_rva": rva,
                    "pattern": pattern,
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
            })?;
            common::print_json(&json!({
                "ok": true,
                "name": sig_name,
                "binary_id": binary_id,
                "module_hint": module_hint,
                "anchor_rva": format!("0x{rva:x}"),
                "pattern": pattern,
                "bytes": bytes_hex,
                "mask": mask_hex,
                "fact_id": fact.id,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        SigCmd::Find {
            pattern,
            name,
            binary,
            pid,
            session,
            module,
            root,
            dma_root,
        } => {
            let session_data = common::load_session().ok().flatten();
            let binary_id = common::binary_arg(binary.as_deref(), session_data.as_ref())?;
            let (sig, sig_module_hint, sig_name) = if let Some(pattern) = &pattern {
                (parse_pattern(pattern)?, None, None)
            } else if let Some(name) = &name {
                let id = binary_id.as_deref().ok_or_else(|| {
                    TypedFailure::new(
                        "SessionMissing",
                        "no binary is selected to look up the signature by name",
                        "pass --binary <hash|path> or use --pattern <aob>",
                    )
                })?;
                let db = common::open_db()?;
                let fact = db.find_fact(id, "signature", name)?.ok_or_else(|| {
                    TypedFailure::new(
                        "SignatureNotFound",
                        format!("no signature `{name}` is stored for binary {id}"),
                        "see `makingrest-wb db find --kind signature`, or pass --pattern",
                    )
                })?;
                let bytes = makingrest_wbcore::ids::unhex(
                    fact.value
                        .get("bytes")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .map_err(|e| TypedFailure::new("SignatureInvalid", e, "re-make the signature"))?;
                let mask = makingrest_wbcore::ids::unhex(
                    fact.value.get("mask").and_then(Value::as_str).unwrap_or(""),
                )
                .map_err(|e| TypedFailure::new("SignatureInvalid", e, "re-make the signature"))?;
                (
                    makingrest_static::Signature { bytes, mask },
                    fact.value
                        .get("module_hint")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    Some(name.clone()),
                )
            } else {
                return Err(TypedFailure::invalid_argument(
                    "no signature was given",
                    "pass --pattern '48 8B ?? 05' or --name <signature>",
                ));
            };
            let module_name = module
                .or(sig_module_hint)
                .or_else(|| {
                    session_data
                        .as_ref()
                        .and_then(|s| s.binary.as_ref())
                        .and_then(|b| b.path.rsplit(['\\', '/']).next().map(str::to_string))
                })
                .ok_or_else(|| {
                    TypedFailure::invalid_argument(
                        "no module was given",
                        "pass --module <name> (or store a signature with a module hint)",
                    )
                })?;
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
                at: "0x1000".into(),
                len: 16,
                no_wildcard: false,
                name: None,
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
}
