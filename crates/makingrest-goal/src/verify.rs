//! Running a check.

use crate::Verifier;
use makingrest_tools::run_shell;
use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

/// Output kept from a check, per stream. Longer output keeps its start and its end.
const OUTPUT_CAP: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub passed: bool,
    /// None when the command was killed or ended without a code.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// Standard output followed by standard error.
    pub output: String,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    Unsupported(String),
    /// The command could not be started at all.
    Start(String),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifyError::Unsupported(m) => write!(f, "this check cannot run yet: {m}"),
            VerifyError::Start(m) => write!(f, "the check could not start: {m}"),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Why the shell cannot read a command check, found without running it. None for a check
/// that parses and for the other kinds.
pub fn syntax_problem(verifier: &Verifier) -> Option<String> {
    match verifier {
        Verifier::Command { command, .. } => makingrest_tools::syntax_error(command),
        Verifier::Visual { .. } | Verifier::Manual => None,
    }
}

/// Runs a check in `workdir`. A command check uses the same shell as the shell tool
/// (PowerShell on Windows, `sh` elsewhere), so a check written for one platform's
/// shell may need adjusting on the other.
pub fn run_verifier(
    verifier: &Verifier,
    workdir: &Path,
    timeout: Duration,
) -> Result<Verdict, VerifyError> {
    match verifier {
        Verifier::Command {
            command,
            expect_exit,
        } => {
            let start = Instant::now();
            let out = run_shell(command, workdir, timeout, OUTPUT_CAP)
                .map_err(|e| VerifyError::Start(e.to_string()))?;
            let mut output = out.stdout;
            if !out.stderr.is_empty() {
                if !output.is_empty() && !output.ends_with('\n') {
                    output.push('\n');
                }
                output.push_str(&out.stderr);
            }
            Ok(Verdict {
                passed: !out.timed_out && out.exit_code == Some(*expect_exit),
                exit_code: out.exit_code,
                timed_out: out.timed_out,
                output,
                elapsed: start.elapsed(),
            })
        }
        Verifier::Visual { .. } => Err(VerifyError::Unsupported(
            "visual checks need the screen or a judge, so the supervisor runs them itself".into(),
        )),
        Verifier::Manual => Err(VerifyError::Unsupported(
            "manual checks are not built yet".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(text: &str, expect_exit: i32) -> Verifier {
        Verifier::Command {
            command: text.into(),
            expect_exit,
        }
    }

    #[test]
    fn exit_codes_decide() {
        let dir = tempfile::tempdir().unwrap();
        let timeout = Duration::from_secs(60);
        let pass = run_verifier(&command("echo fine", 0), dir.path(), timeout).unwrap();
        assert!(pass.passed);
        assert!(pass.output.contains("fine"));
        let fail = run_verifier(&command("exit 3", 0), dir.path(), timeout).unwrap();
        assert!(!fail.passed);
        assert_eq!(fail.exit_code, Some(3));
        let expected = run_verifier(&command("exit 3", 3), dir.path(), timeout).unwrap();
        assert!(expected.passed);
    }

    #[test]
    fn a_command_the_shell_cannot_read_is_told_without_running_it() {
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("made.txt");
        let (good, bad) = if cfg!(windows) {
            (
                format!(
                    "Set-Content '{}' x; if ($true) {{ exit 1 }}",
                    made.display()
                ),
                "if (Test-Path a.txt { exit 0 }",
            )
        } else {
            (
                format!("echo x > '{}'; if true; then exit 1; fi", made.display()),
                "if [ -f a.txt ; then",
            )
        };
        assert_eq!(syntax_problem(&command(&good, 0)), None);
        assert!(!made.exists(), "the command was run");
        let why = syntax_problem(&command(bad, 0)).unwrap();
        assert!(!why.is_empty());
        // Quotes, line breaks, and letters outside ASCII reach the parser as written.
        assert_eq!(
            syntax_problem(&command("echo \"it's\"\necho 'ça && \"va\"'", 0)),
            None
        );
        assert_eq!(syntax_problem(&Verifier::Manual), None);
    }

    #[test]
    fn unbuilt_kinds_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            run_verifier(&Verifier::Manual, dir.path(), Duration::from_secs(1)),
            Err(VerifyError::Unsupported(_))
        ));
    }
}
