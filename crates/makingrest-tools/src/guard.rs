//! Checks and file errors the tools share, as `ToolFailure`s: where a path may point, who
//! owns it, and what an input or output error means for the next call.

use crate::failure::ToolFailure;
use crate::paths::as_given;
use crate::state::{self, StateGuard};
use crate::{ToolContext, resolve_in_workdir, string_arg};
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};

/// The text argument a call cannot do without. See `string_arg`.
pub(crate) fn needed_text<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolFailure> {
    string_arg(args, key).map_err(|message| {
        ToolFailure::invalid_argument(message, format!("set `{key}` to a string"))
    })
}

/// A path a tool may write to, or hand to git. See `resolve_in_workdir`.
pub(crate) fn in_workdir(ctx: &ToolContext, requested: &str) -> Result<PathBuf, ToolFailure> {
    resolve_in_workdir(&ctx.workdir, requested).map_err(|message| {
        misplaced(
            requested,
            message,
            "use a path inside the working directory, such as one relative to it",
        )
    })
}

/// A path a tool may change: one in the working directory, and not in MakingRest's own
/// state folder. The path is judged as it was given too, so one that names the state
/// folder is refused rather than rewritten to a copy of it in the run's worktree.
pub(crate) fn writable(ctx: &ToolContext, requested: &str) -> Result<PathBuf, ToolFailure> {
    let path = in_workdir(ctx, requested);
    if !requested.trim().is_empty()
        && let Some(guard) = StateGuard::of(ctx)
        && (guard.protects(&as_given(&ctx.workdir, requested))
            || path.as_ref().is_ok_and(|path| guard.protects(path)))
    {
        return Err(state_failure(&guard, &format!("`{requested}` is inside")));
    }
    path
}

/// Refuses a shell command that could change MakingRest's state folder.
pub(crate) fn command(ctx: &ToolContext, command: &str) -> Result<(), ToolFailure> {
    ctx.check_command(command)
        .map_err(|message| ToolFailure::new("StateProtected", message, state::FIX))
}

pub(crate) fn state_failure(guard: &StateGuard, what: &str) -> ToolFailure {
    ToolFailure::new("StateProtected", guard.refusal(what), state::FIX)
}

/// A path a tool may read.
pub(crate) fn readable(ctx: &ToolContext, requested: &str) -> Result<PathBuf, ToolFailure> {
    in_workdir(ctx, requested)
}

fn misplaced(requested: &str, message: String, fix: &str) -> ToolFailure {
    if requested.trim().is_empty() {
        ToolFailure::invalid_argument(message, fix)
    } else {
        ToolFailure::new("PathOutsideWorkdir", message, fix)
    }
}

/// Refuses a change to a file another executor owns. See `ToolContext::check_keep_out`.
pub(crate) fn owned(ctx: &ToolContext, path: &Path, requested: &str) -> Result<(), ToolFailure> {
    ctx.check_keep_out(path, requested).map_err(|message| {
        ToolFailure::new(
            "PathNotOwned",
            message,
            "leave the file as it is, and say in your report what it needs",
        )
    })
}

/// An input or output error as a failure. `code` and `fix` are for the kinds of error that
/// have no better ones of their own.
pub(crate) fn io_failure(
    code: &'static str,
    message: String,
    error: &io::Error,
    fix: &str,
) -> ToolFailure {
    // A sharing or lock violation, which Windows gives while another program has the file.
    let shared = cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33));
    match error.kind() {
        io::ErrorKind::NotFound => ToolFailure::new(
            "NotFound",
            message,
            "check the path; list_dir shows what a folder holds",
        ),
        kind if shared || kind == io::ErrorKind::ResourceBusy => ToolFailure::new(
            "FileBusy",
            message,
            "another program has the file open; try again once it lets go",
        )
        .retryable(true),
        io::ErrorKind::PermissionDenied => ToolFailure::new(
            "AccessDenied",
            message,
            "the path is protected, read-only, or a folder; use another path, or ask the person to allow it",
        ),
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            ToolFailure::new(code, message, "try again").retryable(true)
        }
        _ => ToolFailure::new(code, message, fix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure::check;

    #[test]
    fn only_passing_file_errors_are_retryable() {
        let given = |error: io::Error, code, retryable| {
            let failure = io_failure("ReadFailed", format!("no: {error}"), &error, "look at it");
            check::error(&failure.into(), code, retryable);
        };
        for (kind, code, retryable) in [
            (io::ErrorKind::NotFound, "NotFound", false),
            (io::ErrorKind::PermissionDenied, "AccessDenied", false),
            (io::ErrorKind::ResourceBusy, "FileBusy", true),
            (io::ErrorKind::TimedOut, "ReadFailed", true),
            (io::ErrorKind::InvalidData, "ReadFailed", false),
        ] {
            given(kind.into(), code, retryable);
        }
        #[cfg(windows)]
        for shared in [32, 33] {
            given(io::Error::from_raw_os_error(shared), "FileBusy", true);
        }
    }
}
