//! `makingrest-wb ce status|script|start|stop`

use crate::common;
use clap::Subcommand;
use makingrest_access::CeClient;
use makingrest_wbcore::TypedFailure;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Subcommand)]
pub enum CeCmd {
    /// Ping the hidden stealth Cheat Engine bridge.
    Status,
    /// Run a Lua script through the bridge.
    Script {
        #[arg(long)]
        lua: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Ask the bridge process to exit.
    Stop,
    /// Start the bundled stealth CE with `--bridge` (hidden).
    Start {
        #[arg(long, default_value_t = 300)]
        wait_ms: u64,
    },
}

pub fn run(cmd: CeCmd) -> Result<ExitCode, TypedFailure> {
    let client = CeClient::from_env();
    match cmd {
        CeCmd::Status => {
            let reply = client.ping()?;
            common::print_json(&json!({
                "ok": true,
                "running": true,
                "pipe": client.pipe_name(),
                "reply": reply,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        CeCmd::Script { lua, file } => {
            let text = match (lua, file) {
                (Some(text), _) => text,
                (None, Some(path)) => std::fs::read_to_string(&path).map_err(|e| {
                    TypedFailure::new(
                        "FileReadFailed",
                        format!("could not read {}: {e}", path.display()),
                        "check the Lua script path",
                    )
                })?,
                (None, None) => {
                    return Err(TypedFailure::invalid_argument(
                        "no Lua script was given",
                        "pass --lua '<script>' or --file <script.lua>",
                    ));
                }
            };
            let reply = client.script(&text)?;
            common::print_json(&json!({
                "ok": true,
                "result": reply.get("result").cloned().unwrap_or(Value::Null),
                "reply": reply,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
        CeCmd::Stop => {
            client.stop()?;
            common::print_json(&json!({"ok": true, "stopped": true}))?;
            Ok(ExitCode::SUCCESS)
        }
        CeCmd::Start { wait_ms } => {
            let payload = common::payload()?;
            let resolved = payload
                .resolve("cheat-engine")
                .map_err(common::payload_error)?;
            let exe = resolved.path;
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("--bridge")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let child = cmd.spawn().map_err(|e| {
                TypedFailure::new(
                    "CeStartFailed",
                    format!("could not start {}: {e}", exe.display()),
                    "run `makingrest-wb payload verify cheat-engine`; the stealth CE fork must be built and signed",
                )
            })?;
            std::thread::sleep(Duration::from_millis(wait_ms.min(10_000)));
            let reachable = client.ping().is_ok();
            common::print_json(&json!({
                "ok": true,
                "pid": child.id(),
                "exe": exe,
                "pipe": client.pipe_name(),
                "bridge_reachable": reachable,
            }))?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
