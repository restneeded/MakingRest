//! `makingrest-wb mode show`

use crate::common;
use clap::Subcommand;
use makingrest_wbcore::{Mode, TypedFailure, WorkbenchSettings, prompt};
use serde_json::json;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum ModeCmd {
    /// Show the selected mode and the guidance it adds to the system prompt.
    Show {
        #[arg(long)]
        mode: Option<String>,
    },
}

pub fn run(cmd: ModeCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        ModeCmd::Show { mode } => {
            let mode: Mode = match mode {
                Some(text) => text.parse().map_err(|e| {
                    TypedFailure::invalid_argument(e, "use external, internal, or dma")
                })?,
                None => std::env::var("MAKINGREST_MODE")
                    .ok()
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(Mode::External),
            };
            let settings = WorkbenchSettings {
                mode,
                ..WorkbenchSettings::default()
            };
            let guidance = prompt(&settings);
            common::print_json(&json!({
                "mode": mode,
                "guidance": guidance,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
