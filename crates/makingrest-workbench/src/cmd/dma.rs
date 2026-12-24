//! `makingrest-wb dma probe`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use serde_json::json;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum DmaCmd {
    /// Probe the DMA card. Exit 0 with `CardMissing { fix }` when no card is present.
    Probe {
        #[arg(long)]
        leechcore: Option<PathBuf>,
        #[arg(long)]
        fake_card: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

pub fn run(cmd: DmaCmd) -> Result<ExitCode, makingrest_wbcore::TypedFailure> {
    match cmd {
        DmaCmd::Probe {
            leechcore,
            fake_card,
            json: _,
        } => {
            let leechcore = leechcore.or_else(|| {
                common::payload()
                    .ok()
                    .and_then(|p| p.resolve("leechcore").ok())
                    .map(|r| r.path)
            });
            let report =
                match makingrest_dma::probe_card_with(leechcore.as_deref(), fake_card.as_deref()) {
                    Ok(card) => json!({
                        "ok": true,
                        "state": "ok",
                        "card": card,
                        "leechcore": leechcore,
                    }),
                    Err(e) => json!({
                        "ok": true,
                        "state": "unavailable",
                        "card": null,
                        "failure": ErrorEnvelope::from(e),
                        "leechcore": leechcore,
                    }),
                };
            common::print_json(&report)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
