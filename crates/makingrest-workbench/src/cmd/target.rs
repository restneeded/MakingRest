//! `makingrest-wb target probe`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_wbcore::TypedFailure;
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
            let report = makingrest_target::probe_environment(pid, name.as_deref());
            common::print_json(&with_envelopes(json!(report)))?;
            Ok(ExitCode::SUCCESS)
        }
    }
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
