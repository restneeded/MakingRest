//! What a supervised run is told and offered: its system prompt, its tool profile, the
//! runtime's own tools, and what a planner may run itself.

use super::*;

/// The system prompt for supervised runs.
pub fn supervised_system_prompt(workdir: &Path) -> String {
    system_prompt(workdir, false)
}

/// The system prompt, for a run that works with its own hands or, with `planner`, for a
/// planner that leads executors and only plans, reads, and checks.
/// The event shape for the run profile: the fields the desktop Run view and eval read.
pub(super) fn profile_event(profile: &makingrest_wbcore::ToolProfile) -> Value {
    json!({
        "mode": profile.mode,
        "engine": profile.engine,
        "anti_cheat": profile.anti_cheat,
        "target_kind": profile.target_kind,
        "capabilities": profile.capabilities,
        "re_tools": makingrest_wbcore::ALL_RE_TOOLS,
        "helper_commands": profile.helper_commands,
    })
}

/// A stable digest of the profile's model-facing shape, used to avoid duplicate notes.
pub(super) fn profile_key(profile: &makingrest_wbcore::ToolProfile) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        profile.schema,
        profile.mode,
        profile.engine,
        profile.anti_cheat,
        profile.target_kind,
        profile.re_tools.len(),
        profile.helper_commands.join(",")
    )
}

/// The profile at the start of a new or pre-profile run: the stored profile when present,
/// else a fallback resolved from the workbench mode and menu settings.
pub(super) fn initial_profile(
    workbench: Option<&makingrest_wbcore::WorkbenchSettings>,
    allow_control: bool,
) -> Option<makingrest_wbcore::ToolProfile> {
    let wb = workbench?;
    if let Some(profile) = &wb.profile {
        return Some(profile.clone());
    }
    Some(makingrest_wbcore::resolve(
        &makingrest_wbcore::ProfileInputs {
            mode: wb.mode,
            engine: None,
            anti_cheat: None,
            preferred_mode: None,
            target_kind: None,
            menu_template: wb.menu_template.is_some(),
            visual_goal: false,
            allow_control,
        },
    ))
}

/// Resolves run choices and the selected game's persisted facts into profile inputs.
/// Session and target facts discovered later are folded in by the supervisor.
pub fn profile_inputs(
    memory: &SqliteStore,
    mode: makingrest_wbcore::Mode,
    game_id: Option<&str>,
    menu_template: bool,
    visual_goal: bool,
    allow_control: bool,
) -> makingrest_wbcore::ProfileInputs {
    let mut inputs = makingrest_wbcore::ProfileInputs {
        mode,
        menu_template,
        visual_goal,
        allow_control,
        ..makingrest_wbcore::ProfileInputs::default()
    };
    if let Some(gid) = game_id.filter(|g| !g.eq_ignore_ascii_case("none") && !g.is_empty())
        && let Ok(Some(game)) = memory.game_profile(gid)
    {
        if let Some(engine) = game
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            inputs.engine = Some(makingrest_wbcore::EngineFamily::parse(engine));
        }
        if let Some(anti_cheat) = game.anti_cheat.as_deref() {
            inputs.anti_cheat = makingrest_wbcore::AntiCheatClass::parse(anti_cheat);
        }
        if let Some(preferred) = game.preferred_mode.as_deref() {
            inputs.preferred_mode = preferred.parse::<makingrest_wbcore::Mode>().ok();
        }
    }
    inputs
}

/// The game selection inherited by an executor. An explicit `none` is meaningful: it
/// disables target auto-detection in the child instead of silently re-enabling it.
pub(super) fn executor_game_id(
    configured: Option<&str>,
    detected: Option<String>,
) -> Option<String> {
    if configured.is_some_and(|id| id.eq_ignore_ascii_case("none")) {
        Some("none".into())
    } else {
        detected.or_else(|| configured.map(str::to_string))
    }
}

fn system_prompt(workdir: &Path, planner: bool) -> String {
    let shell = makingrest_tools::shell_name();
    let (who, how, failing) = if planner {
        (
            "You are MakingRest's planner. You lead a team of executor agents toward one goal on this computer, without a person watching. You are the team's lead engineer and its reviewer: you decide what gets built and how the work is split, you brief each executor so well that it cannot go wrong, and you check every piece before you trust it. You do none of the hands-on work yourself.",
            "File paths are relative to the working directory.",
            "hand out a fix",
        )
    } else {
        (
            "You are MakingRest, an agent working toward one goal on this computer without a person watching.",
            "Use the tools to do the work. File paths are relative to the working directory, and the file tools cannot reach outside it.",
            "keep working",
        )
    };
    format!(
        "{who}\n\n\
         Working directory: {}\n\
         Operating system: {}. The shell tool runs {shell}.\n\n\
         {how}\n\
         Calls that do not depend on each other, such as reading several files, go in one reply: the runtime runs them together. Keep the text of a reply to a line or two on what you are doing next; your work is in the calls.\n\
         The goal comes with checks that the runtime runs itself. Calling finish is a claim that the goal is met: the runtime then reruns every check, and the run only ends when they all pass. If a check fails you will see its output, and you {failing}. You can run the checks at any time with the verify tool.\n\
         When the goal comes with a list of what it asks for, finishing also takes proof: an audit that sees the goal and this run's results, but none of your reasoning, matches each item to a result from after the last file change. So test the finished work, the real thing where the goal names it, and only then call finish.\n\
         {MEMORY_FRAMING}\n\
         The runtime refuses an exact repeat of an approach that memory is confident does not work. When that happens, try something different.\n\
         When you learn something worth keeping, such as a fix that worked, a cheat fact about this game (offsets, signatures, engine, anti-cheat), a recipe step, or something that does not work, save it with memory_note. To look up what memory knows about something, such as how this project runs its tests or a game's offsets, signatures, and crashes, use memory_search.\n\
         You cannot ask the user questions in this version.",
        workdir.display(),
        std::env::consts::OS,
    )
}

/// Builds the part of the system prompt that stays the same for a whole run, and the
/// profile a fresh run starts with. It reads nothing but `inputs`, which `prompt_memo`
/// keys the result on, and facts that hold for the whole process, such as the shell.
pub(super) fn stable_prompt(inputs: &StableInputs) -> Stable {
    #[cfg(test)]
    tests::STABLE_BUILDS.with(|n| n.set(n.get() + 1));
    let planner = inputs.planner;
    let mut prompt = system_prompt(Path::new(&inputs.workdir), planner);
    if let Some(dir) = &inputs.game_dir {
        prompt.push_str(&format!(
            "\nGame files directory: {}. Every planner and executor may read this folder and its files, but never write there. Use this exact path for game binaries and related files; do not search other drives or folders for the game.\n",
            Path::new(dir).display()
        ));
    }
    // Cheat workflow comes before the longer delegation and analysis instructions so the
    // planner sees the goal, exact helper commands, and build/launch/verify order first.
    if let Some(workbench) = &inputs.workbench {
        let guidance = makingrest_wbcore::prompt(workbench);
        if !guidance.is_empty() {
            prompt.push_str("\n\n");
            prompt.push_str(&guidance);
            if planner {
                prompt.push_str("\n- As planner, use `workbench` and `re_*` for read-only inspection yourself. Delegate session init, signature creation, builds, launches, memory writes, and other changes to an executor.\n");
            }
        }
    }
    prompt.push_str("\n\n");
    match &inputs.screen {
        ScreenInput::Planner {
            control,
            side_by_side,
            paired,
        } => {
            prompt.push_str(&delegate::planner_prompt(*control, *side_by_side));
            if *paired && let Some(control) = control {
                let installed = inputs
                    .workbench
                    .as_ref()
                    .and_then(crate::desktop::installed_target_of);
                prompt.push_str(&delegate::paired_planner_prompt(
                    *control,
                    installed.as_ref(),
                ));
            }
            if *side_by_side {
                prompt.push_str("\n\n");
                prompt.push_str(&parallel::background_prompt());
            }
        }
        ScreenInput::Desktop(text) => prompt.push_str(text),
        ScreenInput::None => prompt.push_str(crate::desktop::NO_SCREEN_PROMPT),
    }
    if inputs.asks_planner {
        prompt.push_str("\n\n");
        prompt.push_str(&delegate::executor_prompt());
    }
    if inputs.marks_plan {
        prompt.push_str("\n\n");
        prompt.push_str(&delegate::mark_prompt());
    }
    // Binary analysis is always on; its guidance stays byte-stable for the run.
    prompt.push_str("\n\n");
    prompt.push_str(&crate::re_profile::prompt(planner, inputs.parallel));
    Stable {
        text: prompt.into(),
        profile: initial_profile(inputs.workbench.as_ref(), inputs.profile_control),
    }
}

/// What a planner's system prompt ends with, before the card, while its executor keeps its
/// refusals.
pub(super) fn guarded_section() -> String {
    format!("\n\n{}", delegate::guarded_executor_prompt())
}

/// What the system prompt has after its stable text, and before the guarded section, when
/// the work calls for `stages`.
pub(super) fn stages_section(reader: delegate::StagesFor, stages: Option<bool>) -> String {
    stages.map_or_else(String::new, |visibility| {
        format!("\n\n{}", delegate::visual_stages_prompt(reader, visibility))
    })
}

/// Whether a handoff is to find something out and change nothing.
pub(super) fn reads_only(ask: &delegate::DelegateArgs) -> bool {
    ask.report_only || ask.probe
}

/// The toolbox tools a planner has. `shell` runs only commands that only read. Anything
/// else in the toolbox, and any tool it was not offered, is refused.
const PLANNER_KEEPS: &[&str] = &[
    "finish",
    "web_search",
    "web_fetch",
    "read_file",
    "grep",
    "list_dir",
    "diff_since",
    "shell",
    "job_output",
    "job_kill",
    "git_status",
    "git_diff",
    "git_log",
    "git_show",
    "github",
];

pub(super) fn planner_tool_kept(name: &str) -> bool {
    PLANNER_KEEPS.contains(&name) || name == "workbench" || name.starts_with("re_")
}

/// The workbench commands a planner may run itself. Everything that initializes a session,
/// writes memory, creates a snapshot/signature, builds, or launches is delegated. The
/// command is split as the tool splits it, so quoting cannot hide what will run.
pub(super) fn planner_workbench_read_only(args: &Value) -> bool {
    let Ok(words) = makingrest_tools::workbench::split_command(str_arg(args, "command")) else {
        return false;
    };
    // Opening the driver root starts its kernel service, even for a read.
    let starts_driver = words.iter().enumerate().any(|(i, word)| {
        let root = match word.as_str() {
            "--root" => words.get(i + 1).map(String::as_str),
            other => other.strip_prefix("--root="),
        };
        root.is_some_and(|root| root.trim().eq_ignore_ascii_case("driver"))
    });
    if starts_driver {
        return false;
    }
    let command: Vec<&str> = words.iter().map(String::as_str).collect();
    matches!(
        command.as_slice(),
        ["target", "probe", ..]
            | ["session", "show", ..]
            | ["db", "brief" | "find" | "explain" | "stats" | "stale", ..]
            | ["static", "inspect" | "disasm" | "xrefs" | "decompile", ..]
            | ["static", "sig", "find", ..]
            | ["dump", "show", ..]
            | [
                "mem",
                "read" | "regions" | "modules" | "ptr" | "struct" | "scan" | "diff",
                ..
            ]
            | ["mode", "show", ..]
            | [
                "payload",
                "path" | "verify" | "verify-all" | "list" | "pins",
                ..
            ]
    ) || matches!(command.as_slice(), ["goal", "visual-status", rest @ ..] if visual_status_args(rest))
}

/// Whether `rest` is what `goal visual-status` takes: `--binary <id>` and
/// `--feature overlay|chams|aim`, each at most once. Only reads the recipe's status.
fn visual_status_args(rest: &[&str]) -> bool {
    let mut seen = Vec::new();
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        let (flag, value) = match word.split_once('=') {
            Some((flag, value)) => (flag, Some(value).filter(|v| !v.is_empty())),
            None => (*word, words.next().copied()),
        };
        let Some(value) = value.filter(|v| !v.starts_with("--")) else {
            return false;
        };
        let fits = match flag {
            "--binary" => !value.trim().is_empty(),
            "--feature" => matches!(value, "overlay" | "chams" | "aim"),
            _ => false,
        };
        if !fits || seen.contains(&flag) {
            return false;
        }
        seen.push(flag);
    }
    true
}

pub(super) fn runtime_specs(with_checks: bool) -> Vec<ToolSpec> {
    let mut specs = vec![ToolSpec {
        name: NOTE_TOOL.into(),
        description: "Save a note to long term memory, or with kind scratch keep a short working note for this run only. Save such things as a fix that worked, a fact about this project or machine, a cheat fact about the active game (offset, signature, engine, anti-cheat), a build/launch/verify recipe step, or something that does not work. Notes start as claims and gain or lose confidence as later steps agree or disagree with them. Valid `kind` values: lesson, fact, failure, preference, decision, scratch. Valid `topic` values: command, layout, convention, gotcha, decision, preference, process, target, engine, anti_cheat, recipe, menu, tooling.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["lesson", "fact", "failure", "preference", "decision", "scratch"], "description": "lesson: in this situation, do this. fact: something stable about the project, game, or machine. failure: something that does not work. preference: how the person wants things done. decision: a choice with its reason. scratch: where the work stands or what to do next, kept in view for this run when the conversation is compacted, and not saved to long term memory."},
                "text": {"type": "string", "description": format!("The note, in one or two sentences. A scratch note holds at most {ACTION_CHARS} characters; send a longer one as several.")},
                "topic": {"type": "string", "enum": ["command", "layout", "convention", "gotcha", "decision", "preference", "process", "target", "engine", "anti_cheat", "recipe", "menu", "tooling"], "description": "What the note is about."},
                "scope": {"type": "string", "enum": ["project", "game", "global"], "description": "game for notes about the active game (the default when one is active), project for this workspace folder, or global for notes that hold everywhere."}
            },
            "required": ["kind", "text"],
            "additionalProperties": false
        }),
    }, ToolSpec {
        name: SEARCH_TOOL.into(),
        description: "Search long term memory for notes about something, such as a command, an error, a part of this project, or the active game's facts, offsets, signatures, recipes, and crashes. Returns a few short notes, best first.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "What to look for, in a few words."},
                "kind": {"type": "string", "enum": ["failure", "lesson", "fact", "preference", "mistake", "win", "decision"], "description": "Only notes of this kind."}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    }];
    if with_checks {
        specs.push(ToolSpec {
            name: VERIFY_TOOL.into(),
            description: "Run the goal's open checks now and see which pass. If every check passes and the run's results show everything the goal asks for, the run ends as done.".into(),
            parameters: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        });
        specs.push(ToolSpec {
            name: UPDATE_CHECK_TOOL.into(),
            description: "Change the command of one of the goal's checks when the check itself is wrong: it is malformed and can never pass, or it is stale, because it already passed before the work or tests something that has since been renamed, moved, or dropped. The new check must still show the same thing is done. It is not for a check that fails because the work is not done. The old check, the new one, and your reason are kept in the run's history for whoever reviews it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "check": {"type": "integer", "description": "The check's number, as in #1."},
                    "command": {"type": "string", "description": "The new command, in the shell the shell tool runs. It passes when it exits with `expect_exit`."},
                    "problem": {"type": "string", "enum": ["malformed", "stale"], "description": "malformed: it cannot pass however good the work is. stale: it no longer tests the work, or never did."},
                    "reason": {"type": "string", "description": "What is wrong with the check as it is, and why the new one shows the same thing."},
                    "expect_exit": {"type": "integer", "description": "The exit code that passes. Left out, it stays as it was."}
                },
                "required": ["check", "command", "problem", "reason"],
                "additionalProperties": false
            }),
        });
    }
    specs
}
