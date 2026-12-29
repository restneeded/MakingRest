//! `makingrest-wb target probe`

use crate::cmd::backend;
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_target::ProbeField;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum TargetCmd {
    /// Run every target probe and return a report (exit 0 even with unknowns/failures).
    Probe {
        #[arg(long)]
        pid: Option<u32>,
        #[arg(long)]
        name: Option<String>,
        /// Accepted for compatibility; the report is always JSON.
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cmd: TargetCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        TargetCmd::Probe { pid, name, json: _ } => {
            let report = if (pid.is_some() || name.is_some()) && common::is_dma_run()? {
                dma_report(pid)
            } else {
                json!(makingrest_target::probe_environment(pid, name.as_deref()))
            };
            common::print_json(&with_envelopes(report))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The report for a process of the DMA target. The other probes are about this machine, and
/// the ones that open the process are left out.
fn dma_report(pid: Option<u32>) -> Value {
    let skipped = ProbeField::<()>::skipped("not available for a process of the DMA target");
    let mut report = json!(makingrest_target::probe_environment(None, None));
    report["target"] = json!(ProbeField::from_result(dma_target(pid)));
    report["arch"] = json!(skipped);
    report["anti_cheat"] = json!(skipped);
    report
}

fn dma_target(pid: Option<u32>) -> WbResult<Value> {
    let pid = pid.ok_or_else(backend::dma_needs_pid)?;
    let program = backend::dma_program(pid)?;
    Ok(json!({
        "pid": pid,
        "provider": "dma",
        "name": program.as_ref().map(|m| &m.name),
        "image_path": program.as_ref().map(|m| &m.path),
        "image_base": program.as_ref().map(|m| m.base),
    }))
}

/// Puts each probe's `failure` in the error envelope.
fn with_envelopes(mut report: Value) -> Value {
    for probe in report
        .as_object_mut()
        .into_iter()
        .flat_map(|r| r.values_mut())
    {
        if let Some(failure) = probe.get_mut("failure")
            && let Ok(typed) = serde_json::from_value::<TypedFailure>(failure.clone())
        {
            *failure = json!(ErrorEnvelope::from(typed));
        }
    }
    report
}
