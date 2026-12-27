//! `makingrest-agent.exe`: first-run installer, hidden background server, and uninstaller.

use clap::Parser;
use makingrest_remote::install::{InstallOptions, VERSION};
use makingrest_remote::installer_ui::{self, DesktopChoice, FlowOptions};
use makingrest_remote::protocol::DEFAULT_PORT;
use makingrest_remote::server::{AgentServer, AgentServerConfig, BindMode};
use makingrest_remote::uninstall::{self, UninstallOptions};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Parser, Debug)]
#[command(
    name = "makingrest-agent",
    version,
    about = "MakingRest LAN agent for paired game machines"
)]
struct Cli {
    /// Run the first-run installer (writes the installed copy, shortcuts, uninstall entry, and pairs).
    #[arg(long)]
    install: bool,
    /// Run the background LAN server until the control pipe asks it to stop.
    #[arg(long)]
    serve: bool,
    /// Remove the installed copy, shortcuts, firewall rule, uninstall entry, pairing, and logs.
    #[arg(long)]
    uninstall: bool,
    /// Override LocalAppData (tests).
    #[arg(long)]
    localappdata: Option<PathBuf>,
    /// Override the Startup folder (tests).
    #[arg(long)]
    startup: Option<PathBuf>,
    /// Override the Start Menu Programs folder (tests).
    #[arg(long)]
    start_menu: Option<PathBuf>,
    /// Do not add the firewall rule and do not prompt for elevation.
    #[arg(long)]
    no_elevate: bool,
    /// Do not offer or add the firewall rule.
    #[arg(long)]
    no_firewall: bool,
    /// Automatically confirm the pairing code on this side (headless installs and tests).
    #[arg(long)]
    yes: bool,
    /// Seconds to wait for the harness to pair.
    #[arg(long, default_value_t = 120)]
    pair_timeout: u64,
    /// Write the listening endpoint to this file when pairing starts (tests).
    #[arg(long)]
    endpoint_file: Option<PathBuf>,
    /// `lan` (private interfaces only) or `loopback` (tests only).
    #[arg(long, default_value = "lan")]
    bind: String,
    /// TCP port; 0 picks a free one.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
    /// `native` or `fake` (tests).
    #[arg(long, default_value = "native")]
    desktop: String,
    /// Print `LISTENING <endpoint>` when the server binds (tests).
    #[arg(long)]
    print_addr: bool,
    /// Pairing file path override (tests).
    #[arg(long)]
    pairing: Option<PathBuf>,
    /// HKCU uninstall key override (tests).
    #[arg(long)]
    uninstall_key: Option<String>,
    /// Print the result as JSON.
    #[arg(long)]
    json: bool,
}

fn bind_mode(text: &str) -> BindMode {
    match text.to_ascii_lowercase().as_str() {
        "loopback" | "local" => BindMode::Loopback,
        _ => BindMode::Lan,
    }
}

fn desktop_choice(text: &str) -> DesktopChoice {
    match text.to_ascii_lowercase().as_str() {
        "fake" => DesktopChoice::Fake,
        _ => DesktopChoice::Native,
    }
}

fn install_options(cli: &Cli) -> InstallOptions {
    let source_exe =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("makingrest-agent.exe"));
    let mut opts = InstallOptions::defaults(source_exe);
    if let Some(local) = &cli.localappdata {
        opts.local_app_data = local.clone();
        if cli.startup.is_none() {
            opts.startup_dir = local.join("Startup");
        }
        if cli.start_menu.is_none() {
            opts.start_menu_dir = Some(local.join("StartMenu"));
        }
    }
    if let Some(startup) = &cli.startup {
        opts.startup_dir = startup.clone();
    }
    if let Some(menu) = &cli.start_menu {
        opts.start_menu_dir = Some(menu.clone());
    }
    opts.no_elevate = cli.no_elevate;
    opts.firewall = !cli.no_firewall;
    opts.uninstall_key = cli.uninstall_key.clone();
    opts
}

fn main() {
    let cli = Cli::parse();
    let result = run(&cli);
    match result {
        Ok(()) => {}
        Err(e) => {
            eprintln!("{}", e);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&e).unwrap_or_default());
            }
            std::process::exit(1);
        }
    }
}

fn run(cli: &Cli) -> Result<(), makingrest_wbcore::TypedFailure> {
    if cli.uninstall {
        return run_uninstall(cli);
    }
    if cli.serve {
        return run_serve(cli);
    }
    let opts = install_options(cli);
    // An install whose pairing timed out is not finished: run it again so the code is shown.
    let pairing_path = cli.pairing.clone().unwrap_or_else(|| opts.pairing_path());
    if cli.install
        || !installer_ui::has_install_record(&opts)
        || installer_ui::needs_pairing(&pairing_path)
    {
        return run_install(cli, &opts);
    }
    run_serve(cli)
}

fn run_install(cli: &Cli, opts: &InstallOptions) -> Result<(), makingrest_wbcore::TypedFailure> {
    let flow = FlowOptions {
        bind: bind_mode(&cli.bind),
        port: cli.port,
        desktop: desktop_choice(&cli.desktop),
        auto_confirm: cli.yes,
        pair_timeout: Duration::from_secs(cli.pair_timeout.max(1)),
        endpoint_file: cli.endpoint_file.clone(),
        no_elevate: cli.no_elevate,
        no_firewall: cli.no_firewall,
    };
    let report = installer_ui::run_install_flow(opts, &flow)?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| {
                makingrest_wbcore::TypedFailure::new("EncodeFailed", e.to_string(), "report this")
            })?
        );
    } else {
        println!(
            "installed {} ({})",
            report.installer.installed_exe, report.installer.version
        );
        println!("paired device {} at {}", report.device_id, report.endpoint);
        println!(
            "firewall rule {}",
            if report.firewall_rule {
                "added (private profile)"
            } else {
                "not added (offered; allow MakingRest Agent on private networks)"
            }
        );
        if let Some(pid) = report.background_pid {
            println!("background agent pid {pid}");
        }
    }
    Ok(())
}

fn run_serve(cli: &Cli) -> Result<(), makingrest_wbcore::TypedFailure> {
    let opts = install_options(cli);
    let pairing_path = cli.pairing.clone().unwrap_or_else(|| opts.pairing_path());
    let identity = installer_ui::serve_identity(&pairing_path)?;
    let desktop = installer_ui::make_desktop(desktop_choice(&cli.desktop))?;
    let config = AgentServerConfig {
        bind: bind_mode(&cli.bind),
        port: cli.port,
        auto_confirm: cli.yes,
        staging_root: opts.staging_root(),
        pairing_path,
        log_path: opts.log_path(),
        agent_version: VERSION.to_string(),
        identity,
        pair_timeout_ms: 120_000,
    };
    let (mut server, addr) = AgentServer::bind(config, desktop)?;
    let endpoint = server.endpoint();
    let stop = Arc::new(AtomicBool::new(false));
    makingrest_remote::control_pipe::spawn_listener(stop.clone());
    if cli.print_addr || cli.json {
        println!("LISTENING {endpoint}");
        use std::io::Write;
        let _ = std::io::stdout().flush();
    } else {
        eprintln!("MakingRest agent listening on {endpoint}");
    }
    let _ = addr;
    if cli.yes {
        server.serve_until(&stop);
        return Ok(());
    }
    if !server.is_paired() {
        eprintln!(
            "Waiting to be paired. Enter {endpoint} in the MakingRest app (Settings, System); the code will appear here."
        );
    }
    let enter = enter_presses();
    let mut prompt = installer_ui::PairingPrompt::default();
    server.serve_with(&stop, |server| {
        let confirmed = enter.try_iter().count() > 0;
        for line in prompt.tick(server, confirmed) {
            println!("{line}");
        }
    });
    Ok(())
}

/// One message per Enter press on this console. Without a console there are none, so a
/// hidden agent cannot be confirmed by accident.
fn enter_presses() -> std::sync::mpsc::Receiver<()> {
    use std::io::{BufRead, IsTerminal};
    let (send, receive) = std::sync::mpsc::channel();
    if std::io::stdin().is_terminal() {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                if line.is_err() || send.send(()).is_err() {
                    break;
                }
            }
        });
    }
    receive
}

fn run_uninstall(cli: &Cli) -> Result<(), makingrest_wbcore::TypedFailure> {
    let opts = install_options(cli);
    let current_exe =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("makingrest-agent.exe"));
    let uopts = UninstallOptions::from_install(&opts, current_exe);
    let report = uninstall::uninstall(&uopts)?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| {
                makingrest_wbcore::TypedFailure::new("EncodeFailed", e.to_string(), "report this")
            })?
        );
    } else {
        println!("removed {} items", report.removed.len());
        if report.firewall_rule_removed {
            println!("firewall rule removed");
        }
        if report.scheduled_self_delete {
            println!("the installed executable will be removed after exit");
        }
    }
    Ok(())
}
