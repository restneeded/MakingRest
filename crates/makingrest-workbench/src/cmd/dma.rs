//! `makingrest-wb dma probe`

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use serde_json::json;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum DmaCmd {
    /// Probe the DMA card. Exit 0 with `failure { code, fix }` when no card can be confirmed.
    ///
    /// `CardMissing`: no LeechCore library was found, or the fake card could not be read.
    ///
    /// `LeechCoreLoadFailed`: `leechcore.dll` was found but could not be loaded, for example
    /// because a DLL it depends on was not found, or it has no `LcCreate` export.
    ///
    /// `Unsupported`: `leechcore.dll` loaded, but hardware probing is not implemented. This
    /// does not say whether a card is present. Use `--fake-card` or capture-card mode.
    ///
    /// The probe does not load `vmm.dll` or open a device, so it cannot tell whether
    /// `vmm.dll` or LeechCore would initialize.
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
                    Err(mut e) => {
                        if e.code == "LeechCoreLoadFailed" {
                            e.fix.push_str(
                                "; also check that the DLLs it depends on are on the Windows DLL \
                                 search path (the folder holding leechcore.dll is not searched)",
                            );
                        }
                        json!({
                            "ok": true,
                            "state": "unavailable",
                            "card": null,
                            "failure": ErrorEnvelope::from(e),
                            "leechcore": leechcore,
                        })
                    }
                };
            common::print_json(&report)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
