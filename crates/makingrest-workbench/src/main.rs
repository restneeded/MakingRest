//! The `makingrest-wb` helper: the model-facing workbench CLI, invoked through `shell`.

mod build;
mod cmd;
mod common;
mod envelope;
#[cfg(test)]
#[path = "../tests/support/envelope_check.rs"]
mod envelope_check;
mod goal;
mod remote_target;

use clap::{Parser, Subcommand};
use envelope::ErrorEnvelope;
use makingrest_wbcore::TypedFailure;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "makingrest-wb",
    version,
    about = "Reading, analysis, building, launch, verification, and knowledge for the local visualization workbench"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Resolve, verify, list, and generate the bundled payload manifest.
    Payload {
        #[command(subcommand)]
        cmd: cmd::payload::PayloadCmd,
    },
    /// Read, write, scan, snapshot, and diff target memory.
    Mem {
        #[command(subcommand)]
        cmd: cmd::mem::MemCmd,
    },
    /// Show, check, configure, choose, and start the local memory providers.
    Backend {
        #[command(subcommand)]
        cmd: cmd::backend::BackendCmd,
    },
    /// Create, attach, and show the run's session.
    Session {
        #[command(subcommand)]
        cmd: cmd::session::SessionCmd,
    },
    /// Probe the target environment.
    Target {
        #[command(subcommand)]
        cmd: cmd::target::TargetCmd,
    },
    /// Import, apply, show, and run engine class dumps.
    Dump {
        #[command(subcommand)]
        cmd: cmd::dump::DumpCmd,
    },
    /// Keep engine dumps as immutable artifacts with a semantic graph, and inspect them. Not the
    /// RestMemory artifacts of `db artifacts`.
    Artifact {
        #[command(subcommand)]
        cmd: cmd::artifact::ArtifactCmd,
    },
    /// List what a saved RenderDoc capture of a frame draws, and describe a draw. Starts no game.
    Render {
        #[command(subcommand)]
        cmd: cmd::render::RenderCmd,
    },
    /// Plan and bind goal-relevant fields.
    Goal(goal::GoalArgs),
    /// Compile a cheat from a build spec with the bundled clang and sysroot.
    Build(build::BuildArgs),
    /// Check an overlay menu template, or compile it on its own.
    Menu {
        #[command(subcommand)]
        cmd: cmd::menu::MenuCmd,
    },
    /// Start a built cheat locally or on the paired agent.
    Launch(cmd::launch::LaunchArgs),
    /// Verify a number on screen with polling and revert on mismatch.
    Verify(cmd::verify::VerifyCmd),
    /// Pair, probe, copy, approve, and unpair the LAN agent.
    Agent {
        #[command(subcommand)]
        cmd: cmd::agent::AgentCmd,
    },
    /// PE inspection and signatures.
    Static {
        #[command(subcommand)]
        cmd: cmd::statics::StaticCmd,
    },
    /// Probe the DMA card and show DMA configuration.
    Dma {
        #[command(subcommand)]
        cmd: cmd::dma::DmaCmd,
    },
    /// Query and export the binary knowledge DB.
    Db {
        #[command(subcommand)]
        cmd: cmd::db::DbCmd,
    },
    /// Show the mode and its guidance.
    Mode {
        #[command(subcommand)]
        cmd: cmd::mode::ModeCmd,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // `--help` and `--version` are answers, not errors.
        Err(e) if !e.use_stderr() => e.exit(),
        Err(e) => {
            print_failure(envelope::usage_failure(&e));
            return ExitCode::from(2);
        }
    };
    let result = match cli.command {
        Command::Payload { cmd } => cmd::payload::run(cmd),
        Command::Mem { cmd } => cmd::mem::run(cmd),
        Command::Backend { cmd } => cmd::backend::run(cmd),
        Command::Session { cmd } => cmd::session::run(cmd),
        Command::Target { cmd } => cmd::target::run(cmd),
        Command::Dump { cmd } => cmd::dump::run(cmd),
        Command::Artifact { cmd } => cmd::artifact::run(cmd),
        Command::Render { cmd } => cmd::render::run(cmd),
        Command::Goal(args) => goal::run(args),
        Command::Build(args) => build::run(args),
        Command::Menu { cmd } => cmd::menu::run(cmd),
        Command::Launch(args) => cmd::launch::run(args),
        Command::Verify(cmd) => cmd::verify::run(cmd),
        Command::Agent { cmd } => cmd::agent::run(cmd),
        Command::Static { cmd } => cmd::statics::run(cmd),
        Command::Dma { cmd } => cmd::dma::run(cmd),
        Command::Db { cmd } => cmd::db::run(cmd),
        Command::Mode { cmd } => cmd::mode::run(cmd),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            print_failure(e);
            ExitCode::from(1)
        }
    }
}

fn print_failure(e: TypedFailure) {
    println!(
        "{}",
        serde_json::to_string_pretty(&ErrorEnvelope::from(e)).unwrap_or_default()
    );
}
