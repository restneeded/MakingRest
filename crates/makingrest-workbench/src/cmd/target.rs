//! `makingrest-wb target probe`

use crate::common;
use clap::Subcommand;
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

pub fn run(cmd: TargetCmd) -> Result<ExitCode, makingrest_wbcore::TypedFailure> {
    match cmd {
        TargetCmd::Probe { pid, name, json: _ } => {
            let report = makingrest_target::probe_environment(pid, name.as_deref());
            common::print_json(&report)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
