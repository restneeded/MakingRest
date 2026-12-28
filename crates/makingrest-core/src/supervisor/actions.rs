//! What a tool call is and how it went: its key, its description, its kind, and its failure.

use super::*;

/// What a check's open failure is kept under. Another command is another failure.
pub(super) fn check_key(task: u32, verifier: &Verifier) -> String {
    format!("verify #{task}: {}", verifier.describe())
}

/// How a refusal over a handoff's checks ends.
pub(super) const HAND_OUT_AGAIN: &str = "Then hand it out again.";

/// A check that passes when `command` exits with 0.
pub(super) fn exits_well(command: &str) -> Verifier {
    Verifier::Command {
        command: command.to_string(),
        expect_exit: 0,
    }
}

pub(super) fn flatten(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}...")
    }
}

/// The last `max` characters of `text`.
/// `text` on one line, cut to `max` characters.
pub(super) fn clip_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}

pub(super) fn tail(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        text.to_string()
    } else {
        let kept: String = text.chars().skip(count - max).collect();
        format!("[... earlier output left out ...]\n{kept}")
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a call starts a shell command as a background job instead of running it.
pub(crate) fn starts_job(name: &str, args: &Value) -> bool {
    name == "shell" && args["background"] == true
}

/// Identifies an exact action: the tool and its arguments, with shell commands
/// whitespace normalized and their timeout ignored. A command started in the background
/// is another action than the same command waited for.
pub(super) fn approach_key(name: &str, args: &Value) -> String {
    let canonical = if name == "shell" {
        let command = args.get("command").and_then(Value::as_str).unwrap_or("");
        let mut shell =
            json!({ "command": command.split_whitespace().collect::<Vec<_>>().join(" ") });
        if starts_job(name, args) {
            shell["background"] = json!(true);
        }
        shell
    } else {
        args.clone()
    };
    let digest = Sha256::digest(format!("{name}\n{canonical}").as_bytes());
    hex(&digest[..6])
}

pub(super) fn str_arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A short readable description of a tool call. It doubles as the memory context for
/// failures of that call, so it is kept stable for the same call.
pub(crate) fn describe_call(name: &str, args: &Value) -> String {
    match name {
        // Failures are matched by this text, so a job's start must not read like a run
        // of its command.
        "shell" if starts_job(name, args) => format!(
            "start background job: {}",
            flatten(str_arg(args, "command"), 200)
        ),
        "shell" => format!("shell: {}", flatten(str_arg(args, "command"), 200)),
        "write_file" => format!(
            "write_file {} ({} bytes)",
            str_arg(args, "path"),
            str_arg(args, "content").len()
        ),
        "edit_file" => format!(
            "edit_file {}: replace \"{}\" with \"{}\"",
            str_arg(args, "path"),
            flatten(str_arg(args, "old_text"), 40),
            flatten(str_arg(args, "new_text"), 40)
        ),
        "read_file" => format!("read_file {}", str_arg(args, "path")),
        other => format!("{other} {}", flatten(&args.to_string(), 120)),
    }
}

const TEST_COMMANDS: [&str; 15] = [
    "cargo test",
    "cargo nextest",
    "npm test",
    "npm run test",
    "pnpm test",
    "yarn test",
    "pytest",
    "python -m pytest",
    "python3 -m pytest",
    "go test",
    "dotnet test",
    "mvn test",
    "gradle test",
    "ctest",
    "make test",
];

pub(super) fn is_test_command(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    TEST_COMMANDS.iter().any(|t| lower.starts_with(t))
}

/// What kind of action a tool call is, for memory. None for read only tools.
/// Whether a "do not repeat" line is about this action. Such a line names a failed
/// approach, so it only helps before something like that approach: the same fingerprint,
/// or a description that shares enough words with it. A failure is held to the same test
/// unless it matched the action's fingerprint. Lessons, facts, and the like pass.
pub(super) fn bears_on(item: &BriefingItem, description: &str) -> bool {
    let body = &item.record.body;
    // A failure found by its words alone can share nothing with the action but the
    // tool: `shell: ls -la` failing in PowerShell was shown before `python check.py`.
    if item.exact || (item.stance != Stance::ForbidsApproach && body.kind != RecordKind::Failure) {
        return true;
    }
    let about = format!(
        "{} {} {}",
        body.context,
        body.note,
        body.attempted_fix.as_deref().unwrap_or("")
    );
    makingrest_memory::token_jaccard(&about, description) >= BEARS_ON_JACCARD
        || makingrest_memory::token_jaccard(&body.context, description) >= BEARS_ON_JACCARD
}

/// Whether a failed tool call's output shows the model's own slip in calling it, not
/// something about the project: an argument left out, or a command the shell could not
/// parse. One executor's syntax mistakes filled memory with nine records of them.
pub(super) fn own_slip(output: &str) -> bool {
    let said = what_failed(output);
    let said = said.trim_start();
    (said.starts_with("missing ") && said.contains(" argument `"))
        || said.contains("ParserError")
        || said.contains("ParseException")
        || said.contains("is not a valid statement separator")
}

/// The part of a failed call's result that says what went wrong. A tool's own error is
/// `{ok, code, message, fix, retryable}`, and only its `message` does, with its line
/// breaks back. Anything else, such as a command's output, is taken whole.
pub(super) fn what_failed(output: &str) -> std::borrow::Cow<'_, str> {
    match serde_json::from_str::<Value>(output) {
        Ok(Value::Object(mut e))
            if e.get("ok") == Some(&json!(false)) && e.contains_key("code") =>
        {
            match e.remove("message") {
                Some(Value::String(message)) => message.into(),
                _ => output.into(),
            }
        }
        _ => output.into(),
    }
}

/// Whether what `job_output` returned shows a job getting on: it still runs, or it printed
/// something since the last read. The first paragraph is the job's state, and the rest is
/// its new output or a note that there is none.
pub(super) fn job_moved(content: &str) -> bool {
    let (state, printed) = content.split_once("\n\n").unwrap_or((content, ""));
    state.contains(" is still running after ") || printed != "(no new output)"
}

/// The unchanged read of the same thing, counted from the first repeat, from which on it
/// gets only a note to move on rather than its text.
pub(super) const REREAD_NUDGE_AT: u32 = 3;

/// Vague handoffs refused in a row before the next one goes out as it is.
pub(super) const VAGUE_REFUSALS: u32 = 2;
/// Longest a working folder hash is used again without walking the folder.
pub(super) const TREE_KEPT: Duration = Duration::from_secs(30);
/// Tools whose calls only read and take long enough to be worth running side by side
/// when a reply asks for several. The shell is left out: a read-only command is quick
/// in the shell kept running, and several at once would each wait for a new one. So is
/// `job_output`, which can wait and hands out each piece of output only once.
pub(super) const PREFETCH_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "list_dir",
    "diff_since",
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "web_search",
    "web_fetch",
];

/// The share of words a failure and an action must have in common for the failure's
/// "do not repeat" line to be shown before the action.
const BEARS_ON_JACCARD: f64 = 0.3;

pub(super) fn classify(name: &str, args: &Value) -> Option<ActionKind> {
    match name {
        "shell" if is_test_command(str_arg(args, "command")) => Some(ActionKind::Test),
        "shell" => Some(ActionKind::Command),
        "write_file" | "edit_file" => Some(ActionKind::Edit),
        _ => None,
    }
}

/// The exit code at the start of a shell tool result (`exit code 2`). None when the
/// command timed out or ended without a code.
pub(super) fn exit_code_of(content: &str) -> Option<i32> {
    content
        .strip_prefix("exit code ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}
