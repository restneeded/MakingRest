//! `makingrest-helper`: a small window for testing desktop control.
//!
//! It shows a text box and a Done button. When the window closes, by the button, by
//! Alt+F4, or by a close request, it writes what the text box held to the report file as
//! JSON (`{"received": "..."}`) and prints the same line. `makingrest drive --demo` starts
//! it, types into it through the guard, closes it, and compares the report with what it
//! typed.
//!
//! Usage: `makingrest-helper --report <file> [--title <text>]`. Windows only.

#[cfg(windows)]
mod app;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut report = None;
    let mut title = "MakingRest Helper".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--report" if i + 1 < args.len() => {
                report = Some(std::path::PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--title" if i + 1 < args.len() => {
                title = args[i + 1].clone();
                i += 2;
            }
            "--help" | "-h" => {
                println!("usage: makingrest-helper --report <file> [--title <text>]");
                return std::process::ExitCode::SUCCESS;
            }
            other => {
                eprintln!("makingrest-helper: unknown argument `{other}`");
                return std::process::ExitCode::from(2);
            }
        }
    }
    run(report, &title)
}

#[cfg(windows)]
fn run(report: Option<std::path::PathBuf>, title: &str) -> std::process::ExitCode {
    match app::run(report, title) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("makingrest-helper: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn run(_report: Option<std::path::PathBuf>, _title: &str) -> std::process::ExitCode {
    eprintln!("makingrest-helper only runs on Windows so far");
    std::process::ExitCode::FAILURE
}
