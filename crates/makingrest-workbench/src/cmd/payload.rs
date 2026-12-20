//! `makingrest-wb payload ...`

use crate::common;
use clap::Subcommand;
use makingrest_payload::Pins;
use makingrest_payload::manifest::Manifest;
use makingrest_wbcore::TypedFailure;
use serde_json::json;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum PayloadCmd {
    /// Resolve and lazily verify one payload id, printing its path.
    Path { id: String },
    /// Verify one payload id again (even if cached in this process).
    Verify { id: String },
    /// Verify every payload entry.
    VerifyAll,
    /// List all manifest entries.
    List,
    /// Generate manifest.json from pins.toml and a staged payload directory.
    Manifest {
        #[arg(long)]
        pins: PathBuf,
        #[arg(long)]
        stage: PathBuf,
        #[arg(long)]
        out: PathBuf,
        /// Package version written to payload_version (default: this build's version).
        #[arg(long)]
        version: Option<String>,
        /// Skip rows whose staged files are absent (development staging).
        #[arg(long)]
        allow_missing: bool,
    },
    /// Print pins.toml as JSON for build scripts.
    Pins {
        #[arg(long)]
        pins: PathBuf,
    },
}

pub fn run(cmd: PayloadCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        PayloadCmd::Path { id } => {
            let payload = common::payload()?;
            let resolved = payload.resolve(&id).map_err(common::payload_error)?;
            common::print_json(&resolved)?;
            Ok(ExitCode::SUCCESS)
        }
        PayloadCmd::Verify { id } => {
            let payload = common::payload()?;
            let resolved = payload.verify(&id).map_err(common::payload_error)?;
            common::print_json(&json!({"ok": true, "resolved": resolved}))?;
            Ok(ExitCode::SUCCESS)
        }
        PayloadCmd::VerifyAll => {
            let payload = common::payload()?;
            let mut results = serde_json::Map::new();
            let mut all_ok = true;
            for (id, result) in payload.verify_all() {
                match result {
                    Ok(resolved) => {
                        results.insert(
                            id,
                            json!({"ok": true, "version": resolved.version, "path": resolved.path}),
                        );
                    }
                    Err(e) => {
                        all_ok = false;
                        results.insert(id, json!({"ok": false, "error": common::payload_error(e)}));
                    }
                }
            }
            common::print_json(&json!({"ok": all_ok, "entries": results}))?;
            Ok(if all_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        PayloadCmd::List => {
            let payload = common::payload()?;
            let entries: Vec<_> = payload
                .manifest()
                .entries
                .iter()
                .map(|(id, entry)| {
                    json!({
                        "id": id,
                        "version": entry.version,
                        "kind": entry.kind,
                        "path": entry.path,
                        "entry": entry.entry,
                        "source": entry.source,
                        "bytes": entry.bytes,
                    })
                })
                .collect();
            common::print_json(&json!({
                "root": payload.install_root(),
                "payload_version": payload.manifest().payload_version,
                "entries": entries,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        PayloadCmd::Manifest {
            pins,
            stage,
            out,
            version,
            allow_missing,
        } => {
            let pins = Pins::load(&pins).map_err(|e| {
                TypedFailure::new(
                    "PinsInvalid",
                    e,
                    "fix payload/pins.toml (schema 1, known fields only)",
                )
            })?;
            let version = version.unwrap_or_else(common::workbench_version);
            let manifest = Manifest::from_pins(&pins, &stage, &version, allow_missing)
                .map_err(common::payload_error)?;
            manifest.write(&out).map_err(|e| {
                TypedFailure::new("ManifestWriteFailed", e, "check the output path")
            })?;
            common::print_json(&json!({
                "out": out,
                "schema": manifest.schema,
                "payload_version": manifest.payload_version,
                "entries": manifest.entries.len(),
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        PayloadCmd::Pins { pins } => {
            let pins = Pins::load(&pins).map_err(|e| {
                TypedFailure::new(
                    "PinsInvalid",
                    e,
                    "fix payload/pins.toml (schema 1, known fields only)",
                )
            })?;
            common::print_json(&pins)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
