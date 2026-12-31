//! Stuck detection and the escalation ladder.
//!
//! Stuck is something the runtime measures, not something the model reports. Three
//! signals, all configurable:
//!
//! * The same failure fingerprint shows up `repeat_count` times within `repeat_window`
//!   steps while working on the same check.
//! * No progress: neither the working tree hash nor, when the run can see the screen, the
//!   screen hash of the approved window has changed for `no_progress_steps` steps while a
//!   check is still open, and no step took a successful action it had not taken before
//!   (so reading and surveying count as progress).
//! * Too many steps on one check: more than twice the median of the checks already
//!   passed in this run (once at least two have passed, and never under half of
//!   `criterion_step_cap`), or `criterion_step_cap`.
//!
//! When a signal fires the runtime climbs one rung. After each rung the signals wait
//! `cooldown_steps` steps and start counting again, so every rung gets a fair chance
//! before the next one.
//!
//! Beside the ladder, `VisualGuard` stops one loop the signals miss: guessing heap offset
//! after heap offset for the camera, a transform, a rig, or the entity list. Each guess is
//! a new action, so nothing repeats, and a guess that reads zeros counts as having worked.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StuckConfig {
    pub repeat_count: usize,
    pub repeat_window: u32,
    pub no_progress_steps: u32,
    pub criterion_step_cap: u32,
    pub cooldown_steps: u32,
}

impl Default for StuckConfig {
    fn default() -> Self {
        Self {
            repeat_count: 3,
            repeat_window: 10,
            no_progress_steps: 5,
            criterion_step_cap: 100,
            cooldown_steps: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StuckSignal {
    RepeatedFailure { fingerprint: String, count: usize },
    NoProgress { steps: u32 },
    TooManySteps { steps: u32, limit: u32 },
}

impl StuckSignal {
    /// The fingerprint behind the signal, when there is one.
    pub fn fingerprint(&self) -> Option<&str> {
        match self {
            StuckSignal::RepeatedFailure { fingerprint, .. } => Some(fingerprint),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            StuckSignal::RepeatedFailure { .. } => "repeated_failure",
            StuckSignal::NoProgress { .. } => "no_progress",
            StuckSignal::TooManySteps { .. } => "too_many_steps",
        }
    }
}

impl fmt::Display for StuckSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StuckSignal::RepeatedFailure { fingerprint, count } => {
                write!(
                    f,
                    "the same failure ({fingerprint}) happened {count} times in a short span"
                )
            }
            StuckSignal::NoProgress { steps } => {
                write!(
                    f,
                    "nothing in the working directory or on screen changed for {steps} steps"
                )
            }
            StuckSignal::TooManySteps { steps, limit } => {
                write!(
                    f,
                    "this check has taken {steps} steps, more than the limit of {limit}"
                )
            }
        }
    }
}

/// What the signals have seen. Saved with the run so a resume keeps counting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StuckState {
    /// (step, check id, fingerprint) for recent failures.
    failures: Vec<(u32, u32, String)>,
    unchanged_steps: u32,
    last_tree: Option<String>,
    #[serde(default)]
    last_screen: Option<String>,
    /// Steps spent since the last check passed.
    criterion_steps: u32,
    /// Steps each passed check took.
    verified_step_counts: Vec<u32>,
    /// No signal fires before this step.
    quiet_until: u32,
    /// Heap guesses for visual inputs. Neither a rung nor a passed check clears it.
    #[serde(default)]
    pub visual: VisualGuard,
}

impl StuckState {
    pub fn note_failure(&mut self, step: u32, criterion: u32, fingerprint: &str) {
        self.failures
            .push((step, criterion, fingerprint.to_string()));
        if self.failures.len() > 64 {
            self.failures.remove(0);
        }
    }

    /// An action the runtime refused because it had already been tried and had not
    /// worked. It did not run, so it produces no new failure, but it is a sign the run is
    /// going round in circles and it counts toward the repeated failure signal.
    pub fn note_repeat(&mut self, step: u32, criterion: u32) {
        let Some(last) = self.failures.last().map(|(_, _, fp)| fp.clone()) else {
            return;
        };
        self.note_failure(step, criterion, &last);
    }

    /// Called once per step with the current working tree hash, the screen hash when the
    /// run can see the screen, and whether the step took a successful action it had not
    /// taken before. A step counts as unchanged only when both hashes match the previous
    /// step and it learned nothing new.
    pub fn note_step(&mut self, tree_hash: &str, screen_hash: Option<&str>, learned: bool) {
        self.criterion_steps += 1;
        let tree_same = self.last_tree.as_deref() == Some(tree_hash);
        let screen_same = screen_hash.is_none_or(|s| self.last_screen.as_deref() == Some(s));
        if tree_same && screen_same && !learned {
            self.unchanged_steps += 1;
        } else {
            self.unchanged_steps = 0;
        }
        self.last_tree = Some(tree_hash.to_string());
        if let Some(s) = screen_hash {
            self.last_screen = Some(s.to_string());
        }
    }

    /// A check passed: its step count joins the median and the counters start over.
    pub fn criterion_verified(&mut self) {
        self.verified_step_counts.push(self.criterion_steps);
        self.criterion_steps = 0;
        self.failures.clear();
        self.unchanged_steps = 0;
    }

    /// After a rung acts: clear the windows and stay quiet for a few steps.
    pub fn cool_down(&mut self, step: u32, config: &StuckConfig) {
        self.failures.clear();
        self.unchanged_steps = 0;
        self.quiet_until = step + config.cooldown_steps;
    }

    /// Steps allowed on one check before the third signal fires.
    pub fn step_limit(&self, config: &StuckConfig) -> u32 {
        if self.verified_step_counts.len() >= 2 {
            let mut counts = self.verified_step_counts.clone();
            counts.sort_unstable();
            let median = counts[counts.len() / 2];
            // Quick early checks would otherwise leave a hard one a handful of steps.
            (median * 2)
                .max(config.criterion_step_cap / 2)
                .max(1)
                .min(config.criterion_step_cap)
        } else {
            config.criterion_step_cap
        }
    }

    /// Steps spent since the last check passed.
    pub fn criterion_steps(&self) -> u32 {
        self.criterion_steps
    }

    /// How long the working folder and the screen have both been the same.
    pub fn unchanged_steps(&self) -> u32 {
        self.unchanged_steps
    }

    pub fn check(&self, step: u32, criterion: u32, config: &StuckConfig) -> Option<StuckSignal> {
        if step < self.quiet_until {
            return None;
        }
        let window_start = step.saturating_sub(config.repeat_window.saturating_sub(1));
        let recent: Vec<&String> = self
            .failures
            .iter()
            .filter(|(s, c, _)| *s >= window_start && *c == criterion)
            .map(|(_, _, fp)| fp)
            .collect();
        for fingerprint in &recent {
            let count = recent.iter().filter(|other| *other == fingerprint).count();
            if count >= config.repeat_count {
                return Some(StuckSignal::RepeatedFailure {
                    fingerprint: fingerprint.to_string(),
                    count,
                });
            }
        }
        if self.unchanged_steps >= config.no_progress_steps {
            return Some(StuckSignal::NoProgress {
                steps: self.unchanged_steps,
            });
        }
        let limit = self.step_limit(config);
        if self.criterion_steps > limit {
            return Some(StuckSignal::TooManySteps {
                steps: self.criterion_steps,
                limit,
            });
        }
        None
    }
}

/// Distinct failed heap probes one area gets before the next one is refused.
pub const VISUAL_AREA_LIMIT: u32 = 3;
/// Failed heap probes the goal must have had, over all areas, before any is refused.
pub const VISUAL_FAILURE_FLOOR: u32 = 4;
/// Rejected probes kept for each area, newest last.
const VISUAL_REJECTED_MAX: usize = 32;
/// Rejected probes a refusal lists, and how much of each.
const VISUAL_SHOWN: usize = 5;
const VISUAL_SHOWN_CHARS: usize = 160;

/// What a visual probe is looking for. World positions belong to `Transform`, since an
/// engine reads them from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualArea {
    Camera,
    Transform,
    Rig,
    EntityList,
}

impl VisualArea {
    const ALL: [VisualArea; 4] = [
        VisualArea::Camera,
        VisualArea::Transform,
        VisualArea::Rig,
        VisualArea::EntityList,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VisualArea::Camera => "camera/view/projection",
            VisualArea::Transform => "transform/world position",
            VisualArea::Rig => "rig/skeleton",
            VisualArea::EntityList => "entity list",
        }
    }

    /// Phrases that name the area in text made by `words`.
    fn phrases(self) -> &'static [&'static str] {
        match self {
            VisualArea::Camera => &[
                " camera",
                " view matrix",
                " viewmatrix",
                " view proj",
                " viewproj",
                " projection",
            ],
            VisualArea::Transform => &[
                " transform ",
                " transforms ",
                " world pos",
                " worldpos",
                " local to world",
            ],
            VisualArea::Rig => &[" rig ", " rigs ", " skeleton", " bone ", " bones "],
            VisualArea::EntityList => &[" entity list", " entitylist"],
        }
    }

    fn named_in(text: &str) -> Vec<VisualArea> {
        let text = words(text);
        Self::ALL
            .into_iter()
            .filter(|area| area.phrases().iter().any(|p| text.contains(p)))
            .collect()
    }
}

/// Lowercase words with one space around each. A capital after a small letter starts a
/// word, so `mainCamera` and `main_camera` read alike.
fn words(text: &str) -> String {
    let mut out = String::from(" ");
    let mut small = false;
    for c in text.chars() {
        let starts_word = !c.is_alphanumeric() || (small && c.is_uppercase());
        if starts_word && !out.ends_with(' ') {
            out.push(' ');
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        }
        small = c.is_lowercase();
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

/// FNV-1a. The value is saved with the run, so it must not change between builds.
fn stable_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// A way to a visual input that is not another heap offset guess. Wordings of one way are
/// one strategy, so a plan that says it again in other words brings nothing new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Strategy {
    /// The live object, through what the engine itself keeps: Unity's metadata and static
    /// fields, Unreal's globals, Source's interfaces. A game has one engine, so these are
    /// one strategy.
    Engine,
    /// What the renderer is given.
    Graphics,
    /// The game's code that uses the value.
    Code,
    /// What a debugger sees touch the value.
    Debugger,
    /// How memory differs between known states.
    Snapshots,
}

impl Strategy {
    const ALL: [Strategy; 5] = [
        Strategy::Engine,
        Strategy::Graphics,
        Strategy::Code,
        Strategy::Debugger,
        Strategy::Snapshots,
    ];

    /// Phrases that name the strategy in text made by `words`.
    fn phrases(self) -> &'static [&'static str] {
        match self {
            Strategy::Engine => &[
                " il2cpp",
                " mono ",
                " metadata",
                " static field",
                " find object of type",
                " find objects of type",
                " find first object by type",
                " get main ",
                " camera main ",
                " gworld",
                " uworld",
                " gobjects",
                " guobject",
                " create interface",
                " schema system",
                " through the engine",
                " via the engine",
                " engine s own",
                " engine interface",
            ],
            Strategy::Graphics => &[
                " constant buffer",
                " cbuffer",
                " shader constant",
                " vertex shader",
                " draw call",
                " present hook",
                " hook present",
                " render hook",
                " renderdoc",
            ],
            Strategy::Code => &[
                " signature scan",
                " pattern scan",
                " aob ",
                " xref",
                " cross reference",
                " disassembl",
                " decompil",
            ],
            Strategy::Debugger => &[
                " breakpoint",
                " watchpoint",
                " access trace",
                " what writes",
                " what accesses",
            ],
            Strategy::Snapshots => &[
                " differential scan",
                " snapshot diff",
                " diff snapshots",
                " compare snapshots",
            ],
        }
    }

    /// Whether `text`, made by `words`, names the strategy and does not rule it out.
    fn named_in(self, text: &str) -> bool {
        const RULED_OUT: &[&str] = &[
            " not ",
            " don t ",
            " never ",
            " without ",
            " avoid ",
            " instead of ",
            " rather than ",
            " no ",
        ];
        self.phrases().iter().any(|phrase| {
            text.find(phrase).is_some_and(|at| {
                // The space before the phrase also ends the word before it.
                let before = &text[..=at];
                !RULED_OUT.iter().any(|r| before.contains(r))
            })
        })
    }
}

/// The areas a plan step proposes to reach, each with the way it names. Both must be in
/// the step's words. A way belongs to the areas named closest to it: in the same phrase,
/// else the same sentence, else the title.
fn proposals(title: &str, body: &str) -> Vec<(VisualArea, Strategy)> {
    // Work about the input, not work to reach it.
    const PAPERWORK: &[&str] = &[
        "comment",
        "describe",
        "document",
        "format",
        "log",
        "note",
        "rename",
        "report",
        "summarize",
    ];
    const REACHES: &[&str] = &[
        " resolve",
        " find",
        " locate",
        " read ",
        " get ",
        " walk ",
        " enumerate",
        " follow ",
        " trace ",
        " capture ",
        " hook ",
        " scan ",
        " watch ",
        " use ",
        " using ",
        " through ",
        " via ",
    ];
    let paperwork = |text: &str| {
        let first = words(text);
        let first = first.split_whitespace().next().unwrap_or_default();
        PAPERWORK.contains(&first)
    };
    let mut found = Vec::new();
    if paperwork(title) {
        return found;
    }
    let sentences = [title, body]
        .into_iter()
        .flat_map(|text| text.split(['\n', ';']))
        .flat_map(|text| text.split(". "))
        .flat_map(|text| text.split(" then "));
    for sentence in sentences.filter(|s| !paperwork(s)) {
        let phrases = sentence
            .split([',', ':', '('])
            .flat_map(|text| text.split(" but "))
            .flat_map(|text| text.split(" so "));
        for phrase in phrases {
            let around = [phrase, sentence, title];
            let text = words(phrase);
            let reaches = around.iter().any(|text| {
                let text = words(text);
                REACHES.iter().any(|r| text.contains(r))
            });
            if !reaches {
                continue;
            }
            let areas = around
                .iter()
                .map(|text| VisualArea::named_in(text))
                .find(|areas| !areas.is_empty())
                .unwrap_or_default();
            for strategy in Strategy::ALL.into_iter().filter(|s| s.named_in(&text)) {
                found.extend(areas.iter().map(|area| (*area, strategy)));
            }
        }
    }
    found
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeKind {
    /// Reads addresses its own command line gives, so the command identifies the guess.
    Command,
    /// Runs a script. Its guesses are in the file, so its output tells them apart.
    Script,
    /// Not a heap guess: any other tool, or a lookup through the engine's own objects.
    Other,
}

/// A `shell` or `workbench` call of a visual goal that names what it is looking for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualProbe {
    areas: Vec<VisualArea>,
    kind: ProbeKind,
    command: String,
}

impl VisualProbe {
    /// Reads a call. `said` is what the model wrote along with it, used when the command
    /// itself names no area: `mem read --addr 0x1f00` does not say what it is after.
    /// Ask only for a visual goal.
    pub fn of(tool: &str, args: &Value, said: &str) -> Option<Self> {
        if !matches!(tool, "shell" | "workbench") {
            return None;
        }
        let command = args.get("command").and_then(Value::as_str)?;
        let command = command.split_whitespace().collect::<Vec<_>>().join(" ");
        let kind = probe_kind(tool, args);
        let mut areas = VisualArea::named_in(&command);
        if areas.is_empty() && kind != ProbeKind::Other {
            areas = VisualArea::named_in(said);
        }
        (!areas.is_empty()).then_some(Self {
            areas,
            kind,
            command,
        })
    }
}

fn probe_kind(tool: &str, args: &Value) -> ProbeKind {
    // Ways to a live object through the engine. This is what a refusal asks for.
    const RESOLVERS: &[&str] = &[
        "il2cpp_",
        "mono_",
        "findobjectoftype",
        "findobjectsoftype",
        "findfirstobjectbytype",
        "get_main",
        "static_fields",
        "gworld",
        "guobjectarray",
        "createinterface",
    ];
    const READS: &[&str] = &[
        "readprocessmemory",
        "read_process_memory",
        "ntreadvirtualmemory",
        "pymem",
    ];
    // Programs that only look at, write, or build source that mentions a memory read.
    const NOT_PROBES: &[&str] = &[
        "select-string",
        "get-content",
        "set-content",
        "add-content",
        "rg",
        "grep",
        "findstr",
        "cat",
        "type",
        "git",
        "cargo",
    ];
    const INTERPRETERS: &[&str] = &["python", "python3", "py", "pwsh", "powershell", "node"];

    let command = args
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    if RESOLVERS.iter().any(|r| command.contains(r)) {
        return ProbeKind::Other;
    }
    if tool == "workbench" {
        return if reads_with_mem(&command) {
            ProbeKind::Command
        } else {
            ProbeKind::Other
        };
    }
    let mut kind = ProbeKind::Other;
    for part in command.split([';', '|', '&', '\n']) {
        let program = part.split_whitespace().next().unwrap_or_default();
        let program = program.trim_matches(['"', '\'']);
        let program = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let program = program.strip_suffix(".exe").unwrap_or(program);
        if NOT_PROBES.contains(&program) {
            continue;
        }
        let helper = part
            .find("makingrest-wb")
            .or_else(|| part.find("makingrest_wb"));
        if helper.is_some_and(|at| {
            let after = part[at..].split_once(char::is_whitespace);
            after.is_some_and(|(_, rest)| reads_with_mem(rest))
        }) || READS.iter().any(|r| part.contains(r))
        {
            return ProbeKind::Command;
        }
        let script = INTERPRETERS.contains(&program)
            || program.ends_with(".py")
            || program.ends_with(".ps1");
        if script
            && ["probe", "heap", "memscan"]
                .iter()
                .any(|w| part.contains(w))
        {
            kind = ProbeKind::Script;
        }
    }
    kind
}

/// Whether the helper's arguments are a `mem` command that reads the target.
fn reads_with_mem(arguments: &str) -> bool {
    let mut words = arguments.split_whitespace();
    words.next() == Some("mem") && matches!(words.next(), Some("read" | "ptr" | "struct" | "scan"))
}

/// What a probe's result says about the guess behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeResult {
    /// The guess was wrong: unreadable, empty, or nothing but zeros.
    Rejected,
    /// It read something. That neither counts against the area nor clears it.
    Evidence,
    /// The output says a live sample passed validation.
    Validated,
    /// It says nothing about the guess: the game was not running, or the call was wrong.
    Inconclusive,
}

fn probe_result(ok: bool, output: &str) -> ProbeResult {
    // A shell result has its exit code and headings around what the command printed.
    let report = output.find('{').and_then(|at| {
        serde_json::Deserializer::from_str(&output[at..])
            .into_iter::<Value>()
            .next()?
            .ok()
    });
    if let Some(report) = &report {
        if let Some(code) = report["code"].as_str() {
            let unreadable = [
                "ReadFailed",
                "PartialRead",
                "PointerUnreadable",
                "BatchReadFailed",
            ];
            return if unreadable.contains(&code) {
                ProbeResult::Rejected
            } else {
                ProbeResult::Inconclusive
            };
        }
        if ok && report["validated"] == true {
            return ProbeResult::Validated;
        }
        // An empty scan exits with 0 and `"ok": false`.
        if report["ok"] == false || report["validated"] == false {
            return ProbeResult::Rejected;
        }
        let mut values = Vec::new();
        collect_values(report, &mut values);
        if !values.is_empty() && values.iter().all(|v| is_blank(v)) {
            return ProbeResult::Rejected;
        }
    }
    if !ok {
        let slips = [
            "ParserError",
            "ParseException",
            "SyntaxError",
            "IndentationError",
            "ModuleNotFoundError",
            "ImportError",
            "CommandNotFoundException",
            "can't open file",
        ];
        return if slips.iter().any(|s| output.contains(s)) {
            ProbeResult::Inconclusive
        } else {
            ProbeResult::Rejected
        };
    }
    let said = words(output);
    let nothing = [
        " no candidate",
        " 0 candidates ",
        " no match",
        " 0 matches ",
        " no valid ",
        " all zero",
        " implausible ",
        " sample rejected ",
        " hypothesis rejected ",
        " data missing ",
    ];
    if report.is_none() && nothing.iter().any(|n| said.contains(n)) {
        ProbeResult::Rejected
    } else {
        ProbeResult::Evidence
    }
}

/// Every `value` in a report of the workbench, at any depth.
fn collect_values<'a>(report: &'a Value, out: &mut Vec<&'a Value>) {
    match report {
        Value::Object(fields) => {
            for (name, field) in fields {
                if name == "value" {
                    out.push(field);
                } else {
                    collect_values(field, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect_values(item, out)),
        _ => {}
    }
}

/// Zero, a null pointer, or a number that is not finite, which JSON writes as null.
fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            let digits = s.strip_prefix("0x").unwrap_or(&s);
            digits.chars().all(|c| c == '0') || s == "nan"
        }
        Value::Array(items) => items.iter().all(is_blank),
        Value::Object(fields) => fields.values().all(is_blank),
        Value::Bool(_) => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RejectedProbe {
    fingerprint: u64,
    step: u32,
    what: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct AreaRecord {
    /// Every failed probe, the same one again included.
    failures: u32,
    /// Distinct failed probes since the area was last opened by a new plan.
    distinct: u32,
    rejected: Vec<RejectedProbe>,
    /// The ways plans have proposed so far. Each opens the area once.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    proposed: BTreeSet<Strategy>,
}

/// Failed heap guesses by area. Part of `StuckState`, so it is saved with the run and
/// outlives a compaction, a fresh context, and a resume.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualGuard {
    /// The binary the guesses were made against: the run's target hash. An offset rejected
    /// for one build says nothing about another, so a guard keeps to one binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    areas: BTreeMap<VisualArea, AreaRecord>,
}

impl VisualGuard {
    /// The binary the guesses are kept for, if known.
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// Keys the guard to `target`, the run's current target hash. The same binary keeps
    /// everything. Another binary, or none after one was known, starts the guard over, so
    /// guesses rejected for one build never refuse probes of another. Guesses made before
    /// any binary was known, as in a guard saved before guards had one, are taken to be for
    /// the first binary that becomes known. Returns whether anything was dropped.
    pub fn bind_target(&mut self, target: Option<&str>) -> bool {
        match (self.target.as_deref(), target) {
            (now, next) if now == next => false,
            (None, Some(next)) => {
                self.target = Some(next.to_string());
                false
            }
            (_, next) => {
                let dropped = !self.areas.is_empty();
                *self = VisualGuard {
                    target: next.map(str::to_string),
                    ..VisualGuard::default()
                };
                dropped
            }
        }
    }

    /// Why `probe` must not run, or `None` when it may. It is refused only when every area
    /// it names is used up, so a probe that also looks somewhere new still runs.
    pub fn refusal(&self, probe: &VisualProbe) -> Option<String> {
        let failures: u32 = self.areas.values().map(|a| a.failures).sum();
        if probe.kind == ProbeKind::Other || failures < VISUAL_FAILURE_FLOOR {
            return None;
        }
        let mut records = Vec::new();
        for area in &probe.areas {
            let record = self.areas.get(area)?;
            if record.distinct < VISUAL_AREA_LIMIT {
                return None;
            }
            records.push((area.label(), record));
        }
        let names: Vec<&str> = records.iter().map(|(name, _)| *name).collect();
        let mut text = format!(
            "refused: DATA_MISSING for {}. Different heap probes for it keep failing, so another offset guess will not run. Resolve the live object through the engine instead: in Unity, through il2cpp or mono metadata and its static fields (`Camera.get_main`, `FindObjectsOfType`, the component's own `Transform`); in another engine, through its global object or interface (`GWorld`, `CreateInterface`). If that is not possible, report DATA_MISSING with this evidence so the planner can add a step that names another way to reach it. A sample that passes validation, reported as `\"validated\": true`, opens this area again.\nAlready rejected:",
            names.join(" and ")
        );
        for (_, record) in &records {
            for probe in record.rejected.iter().rev().take(VISUAL_SHOWN) {
                text.push_str(&format!("\n- step {}: {}", probe.step, probe.what));
            }
        }
        Some(text)
    }

    /// Takes in how `probe` went. `ok` and `output` are the tool's own.
    pub fn note(&mut self, step: u32, probe: &VisualProbe, ok: bool, output: &str) -> ProbeResult {
        let result = probe_result(ok, output);
        match result {
            ProbeResult::Validated => {
                for area in &probe.areas {
                    self.areas.remove(area);
                }
            }
            ProbeResult::Rejected if probe.kind != ProbeKind::Other => {
                let fingerprint = if probe.kind == ProbeKind::Script {
                    stable_hash(&format!("{}\n{output}", probe.command))
                } else {
                    stable_hash(&probe.command)
                };
                for area in &probe.areas {
                    let record = self.areas.entry(*area).or_default();
                    record.failures = record.failures.saturating_add(1);
                    if record.rejected.iter().any(|r| r.fingerprint == fingerprint) {
                        continue;
                    }
                    record.distinct = record.distinct.saturating_add(1);
                    record.rejected.push(RejectedProbe {
                        fingerprint,
                        step,
                        what: probe.command.chars().take(VISUAL_SHOWN_CHARS).collect(),
                    });
                    if record.rejected.len() > VISUAL_REJECTED_MAX {
                        record.rejected.remove(0);
                    }
                }
            }
            _ => {}
        }
        result
    }

    /// The planner added a step to its plan. An area gets a few new guesses when the step
    /// names it and a way to reach it that no step has named for it before. Every other area
    /// keeps its count, and what was rejected stays on record.
    pub fn replanned(&mut self, title: &str, body: &str) {
        for (area, strategy) in proposals(title, body) {
            // Kept also when nothing has failed yet: guesses made under a plan are no reason
            // to open the area for the same plan again.
            let record = self.areas.entry(area).or_default();
            if record.proposed.insert(strategy) {
                record.distinct = 0;
            }
        }
    }

    /// Takes in what an executor's run found. It started from `seed`, a copy of this guard
    /// at the handoff, and ended with `child`. Only what it added counts, so executors that
    /// ran side by side add up, and a plan changed meanwhile keeps its new guesses.
    /// What an executor found for another binary than this guard's is left out. The
    /// executor keeps its seed keyed with its own guard, so a seed for another binary than
    /// the child's means the record was begun again and is no baseline.
    pub fn absorb(&mut self, seed: &Self, child: &Self) {
        if self.target.is_none() {
            self.bind_target(child.target());
        }
        if child.target != self.target || seed.target != child.target {
            return;
        }
        let holds = |record: &AreaRecord, fingerprint: u64| {
            record.rejected.iter().any(|r| r.fingerprint == fingerprint)
        };
        for area in VisualArea::ALL {
            let mut before = seed.areas.get(&area);
            let after = child.areas.get(&area);
            // Only a validated sample removes an area's record. An executor has no planner's
            // steps to add, so a record begun again lacks the ways proposed before it.
            let kept = |b: &AreaRecord, a: &AreaRecord| {
                b.proposed.is_subset(&a.proposed)
                    && b.rejected.last().is_none_or(|l| holds(a, l.fingerprint))
            };
            if before.is_some_and(|b| !after.is_some_and(|a| kept(b, a))) {
                self.areas.remove(&area);
                before = None;
            }
            let Some(after) = after else { continue };
            let known = before.map_or(0, |b| b.failures);
            if after.failures <= known {
                continue;
            }
            let record = self.areas.entry(area).or_default();
            record.failures = record.failures.saturating_add(after.failures - known);
            for probe in &after.rejected {
                if before.is_some_and(|b| holds(b, probe.fingerprint))
                    || holds(record, probe.fingerprint)
                {
                    continue;
                }
                record.distinct = record.distinct.saturating_add(1);
                record.rejected.push(probe.clone());
            }
            let extra = record.rejected.len().saturating_sub(VISUAL_REJECTED_MAX);
            record.rejected.drain(..extra);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    /// Ask memory about the repeating failure and the goal, and show the answer.
    Consult,
    /// Refuse identical repeats of approaches memory is confident do not work.
    Forbid,
    /// Ask the model for a clearly different approach.
    TryAnother,
    /// Drop the transcript and start over from a short brief.
    FreshContext,
    /// Return to the last git checkpoint, then start over from a short brief.
    Rollback,
    /// Ask the planner model what to do. Only an executor's run has a planner.
    AskPlanner,
    /// Stop and report to a person.
    Stop,
}

impl Rung {
    pub fn label(self) -> &'static str {
        match self {
            Rung::Consult => "consult",
            Rung::Forbid => "forbid",
            Rung::TryAnother => "try_another",
            Rung::FreshContext => "fresh_context",
            Rung::Rollback => "rollback",
            Rung::AskPlanner => "ask_planner",
            Rung::Stop => "stop",
        }
    }
}

/// The ladder in order. "Try another way" gets two attempts.
pub const LADDER: [Rung; 7] = [
    Rung::Consult,
    Rung::Forbid,
    Rung::TryAnother,
    Rung::TryAnother,
    Rung::FreshContext,
    Rung::Rollback,
    Rung::Stop,
];

/// The ladder of an executor's run. An executor has few steps, so its first rung checks
/// memory and asks the planner together. The planner knows the whole goal and can
/// re-plan, so after that the executor hands the problem back instead of restarting or
/// rolling back on its own.
pub const EXECUTOR_LADDER: [Rung; 4] =
    [Rung::AskPlanner, Rung::Forbid, Rung::TryAnother, Rung::Stop];

/// Where a run is on the ladder for the check it is working on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ladder {
    /// How many rungs have been taken.
    pub taken: usize,
    /// A fresh context restart happened and no check has passed since.
    pub fresh_context_open: bool,
}

impl Ladder {
    /// Takes the next rung. Once at the top it keeps answering `Stop`.
    pub fn climb(&mut self) -> Rung {
        self.climb_on(&LADDER)
    }

    /// Takes the next rung of `ladder`, which ends with `Stop`.
    pub fn climb_on(&mut self, ladder: &[Rung]) -> Rung {
        let rung = ladder[self.taken.min(ladder.len() - 1)];
        self.taken = (self.taken + 1).min(ladder.len());
        rung
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn three_repeats_in_the_window_fire() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        state.note_failure(1, 1, "fp");
        state.note_failure(4, 1, "fp");
        assert_eq!(state.check(4, 1, &config), None);
        state.note_failure(15, 1, "fp");
        assert_eq!(
            state.check(15, 1, &config),
            None,
            "the first two are out of the window"
        );
        state.note_failure(16, 1, "fp");
        state.note_failure(17, 2, "fp");
        state.note_failure(18, 1, "fp");
        assert_eq!(
            state.check(18, 1, &config),
            Some(StuckSignal::RepeatedFailure {
                fingerprint: "fp".into(),
                count: 3
            })
        );
        state.cool_down(18, &config);
        assert_eq!(state.check(19, 1, &config), None);
    }

    #[test]
    fn no_progress_and_step_limits_fire() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        state.note_step("a", None, false);
        for _ in 0..5 {
            state.note_step("a", None, false);
        }
        assert_eq!(
            state.check(6, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );

        let mut state = StuckState::default();
        for (steps, tree) in [(4, "x"), (6, "y")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        // Twice the median is 12, but a check always gets half the cap.
        assert_eq!(state.step_limit(&config), 50);
        for n in 0..51 {
            state.note_step(&format!("z{n}"), None, false);
        }
        assert_eq!(
            state.check(70, 3, &config),
            Some(StuckSignal::TooManySteps {
                steps: 51,
                limit: 50
            })
        );

        // Checks that took longer raise the limit, up to the cap.
        let mut state = StuckState::default();
        for (steps, tree) in [(35, "x"), (40, "y")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        assert_eq!(state.step_limit(&config), 80);
        for (steps, tree) in [(70, "p"), (90, "q")] {
            for n in 0..steps {
                state.note_step(&format!("{tree}{n}"), None, false);
            }
            state.criterion_verified();
        }
        assert_eq!(state.step_limit(&config), 100);
    }

    #[test]
    fn a_changing_screen_counts_as_progress() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        for n in 0..8 {
            state.note_step("same tree", Some(&format!("screen {n}")), false);
        }
        assert_eq!(state.check(8, 1, &config), None);
        for _ in 0..6 {
            state.note_step("same tree", Some("still"), false);
        }
        assert_eq!(
            state.check(14, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );
    }

    #[test]
    fn reading_something_new_counts_as_progress() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        // A read-only survey: nothing changes, but every step learns something new.
        for _ in 0..10 {
            state.note_step("same tree", None, true);
        }
        assert_eq!(state.check(10, 1, &config), None);
        // Going over the same ground again is not progress.
        for _ in 0..5 {
            state.note_step("same tree", None, false);
        }
        assert_eq!(
            state.check(15, 1, &config),
            Some(StuckSignal::NoProgress { steps: 5 })
        );
    }

    #[test]
    fn the_ladder_climbs_in_order_and_stops_at_the_top() {
        let mut ladder = Ladder::default();
        let rungs: Vec<Rung> = (0..9).map(|_| ladder.climb()).collect();
        assert_eq!(&rungs[..7], &LADDER);
        assert_eq!(rungs[7], Rung::Stop);
        ladder.reset();
        assert_eq!(ladder.climb(), Rung::Consult);

        let mut ladder = Ladder::default();
        let rungs: Vec<Rung> = (0..5).map(|_| ladder.climb_on(&EXECUTOR_LADDER)).collect();
        assert_eq!(&rungs[..4], &EXECUTOR_LADDER);
        assert_eq!(rungs[4], Rung::Stop);
    }

    const READ_FAILED: &str = r#"{"ok": false, "code": "ReadFailed", "message": "could not read 0x1f00", "fix": "check it", "retryable": true}"#;

    fn mem_read(what: &str, addr: u32) -> VisualProbe {
        let args = json!({"command": format!("mem read --type f32 --addr {addr:#x}")});
        VisualProbe::of("workbench", &args, &format!("Reading the {what} here.")).unwrap()
    }

    fn fail(guard: &mut VisualGuard, what: &str, addrs: std::ops::Range<u32>) {
        for addr in addrs {
            let probe = mem_read(what, addr);
            assert_eq!(guard.refusal(&probe), None, "{what} {addr:#x}");
            assert_eq!(
                guard.note(addr, &probe, false, READ_FAILED),
                ProbeResult::Rejected
            );
        }
    }

    #[test]
    fn repeated_camera_and_transform_probes_are_refused() {
        let mut guard = VisualGuard::default();
        fail(&mut guard, "main camera", 0x10..0x13);
        // Three failures are under the floor of the whole goal. The fourth is another area.
        fail(&mut guard, "player Transform", 0x20..0x21);
        let refusal = guard.refusal(&mem_read("view matrix", 0x99)).unwrap();
        assert!(refusal.starts_with("refused: DATA_MISSING for camera/view/projection."));
        assert!(refusal.contains("FindObjectsOfType") && refusal.contains("planner"));
        assert!(refusal.contains("- step 18: mem read --type f32 --addr 0x12"));

        // The transform has guesses left, and then has none.
        fail(&mut guard, "worldPosition", 0x21..0x23);
        let refusal = guard.refusal(&mem_read("transform", 0x99)).unwrap();
        assert!(refusal.contains("DATA_MISSING for transform/world position."));
        // A probe that also looks for something not used up runs.
        assert_eq!(guard.refusal(&mem_read("camera and entity list", 1)), None);
    }

    #[test]
    fn the_same_failure_again_is_not_a_distinct_one() {
        let mut guard = VisualGuard::default();
        for step in 0..6 {
            guard.note(step, &mem_read("camera", 0x10), false, READ_FAILED);
        }
        assert_eq!(guard.refusal(&mem_read("camera", 0x11)), None);
    }

    #[test]
    fn a_probe_that_reads_something_does_not_count() {
        let mut guard = VisualGuard::default();
        for addr in 0..10 {
            let output = format!(r#"{{"ok": true, "value": 1.5, "address": "{addr:#x}"}}"#);
            let result = guard.note(addr, &mem_read("camera", addr), true, &output);
            assert_eq!(result, ProbeResult::Evidence);
        }
        assert_eq!(guard, VisualGuard::default());
        // Nor does it clear what failed before.
        fail(&mut guard, "camera", 0x10..0x14);
        guard.note(20, &mem_read("camera", 1), true, r#"{"value": 1.5}"#);
        assert!(guard.refusal(&mem_read("camera", 2)).is_some());
    }

    #[test]
    fn results_are_read_from_what_the_tools_print() {
        use ProbeResult::*;
        for (ok, output, expected) in [
            // An empty scan and zeros exit with 0.
            (
                true,
                r#"{"ok": false, "empty": true, "count": 0}"#,
                Rejected,
            ),
            (true, r#"{"ok": true, "value": [0.0, 0.0, null]}"#, Rejected),
            (
                true,
                r#"{"entries": [{"value": "0x0"}, {"value": 0}]}"#,
                Rejected,
            ),
            (
                true,
                r#"{"entries": [{"value": "0x0"}, {"value": 7}]}"#,
                Evidence,
            ),
            (true, "exit code 0\n\nstdout:\n0 candidates left", Rejected),
            (true, "exit code 0\n\nstdout:\n10 candidates left", Evidence),
            (false, "exit code 1\n\nstdout:\nbad matrix", Rejected),
            // These say nothing about the guess.
            (
                false,
                r#"{"ok": false, "code": "ProcessNotRunning"}"#,
                Inconclusive,
            ),
            (false, r#"{"ok": false, "code": "Timeout"}"#, Inconclusive),
            (
                false,
                "exit code 1\n\nstderr:\nSyntaxError: x",
                Inconclusive,
            ),
            (
                true,
                "exit code 0\n\nstdout:\n{\"validated\": true}",
                Validated,
            ),
            (false, r#"{"validated": true}"#, Rejected),
        ] {
            assert_eq!(probe_result(ok, output), expected, "{output}");
        }
    }

    #[test]
    fn the_guard_outlives_rungs_passed_checks_and_a_resume() {
        let config = StuckConfig::default();
        let mut state = StuckState::default();
        fail(&mut state.visual, "camera", 0x10..0x14);
        state.cool_down(9, &config);
        state.criterion_verified();
        let saved = serde_json::to_string(&state).unwrap();
        let mut resumed: StuckState = serde_json::from_str(&saved).unwrap();
        assert_eq!(resumed, state);
        let next = mem_read("camera", 0x50);
        assert!(resumed.visual.refusal(&next).unwrap().contains("0x13"));

        // A new way opens the area, but not for guesses already rejected.
        resumed.visual.replanned(UNITY_CAMERA, "");
        assert_eq!(resumed.visual.refusal(&next), None);
        resumed
            .visual
            .note(30, &mem_read("camera", 0x10), false, READ_FAILED);
        assert_eq!(resumed.visual.areas[&VisualArea::Camera].distinct, 0);
        fail(&mut resumed.visual, "camera", 0x50..0x53);
        let next = mem_read("camera", 0x60);
        assert!(resumed.visual.refusal(&next).is_some());

        // What was proposed is saved too, so the same way does not open it after a resume.
        let saved = serde_json::to_string(&resumed).unwrap();
        let mut resumed: StuckState = serde_json::from_str(&saved).unwrap();
        resumed
            .visual
            .replanned("Find the main camera from il2cpp metadata", "");
        assert!(resumed.visual.refusal(&next).is_some());

        // A guard saved before it kept that still loads, and has its ways to go.
        let mut old = serde_json::to_value(&resumed).unwrap();
        let camera = &mut old["visual"]["areas"]["camera"];
        assert!(camera.as_object_mut().unwrap().remove("proposed").is_some());
        let mut old: StuckState = serde_json::from_value(old).unwrap();
        assert!(old.visual.refusal(&next).is_some());
        old.visual.replanned(UNITY_CAMERA, "");
        assert_eq!(old.visual.refusal(&next), None);

        // A run saved before there was a guard still loads.
        let mut old = serde_json::to_value(StuckState::default()).unwrap();
        old.as_object_mut().unwrap().remove("visual");
        let old: StuckState = serde_json::from_value(old).unwrap();
        assert_eq!(old, StuckState::default());
    }

    #[test]
    fn what_executors_found_adds_up() {
        let mut planner = VisualGuard::default();
        fail(&mut planner, "camera", 0x10..0x12);
        let seed = planner.clone();
        let (mut one, mut two, mut three) = (seed.clone(), seed.clone(), seed.clone());
        fail(&mut one, "camera", 0x20..0x21);
        // The same guess as the other's, and one of its own.
        fail(&mut two, "camera", 0x20..0x22);
        planner.absorb(&seed, &one);
        assert_eq!(planner, one);
        planner.absorb(&seed, &two);
        let camera = &planner.areas[&VisualArea::Camera];
        assert_eq!((camera.failures, camera.distinct), (5, 4));
        assert_eq!(camera.rejected.len(), 4);
        assert!(planner.refusal(&mem_read("camera", 0x60)).is_some());

        // One that found nothing new changes nothing.
        let before = planner.clone();
        planner.absorb(&seed, &seed);
        assert_eq!(planner, before);

        // A plan changed while one works keeps its new guesses, less those that one used.
        planner.replanned(UNITY_CAMERA, "");
        fail(&mut three, "camera", 0x30..0x31);
        planner.absorb(&seed, &three);
        let camera = &planner.areas[&VisualArea::Camera];
        assert_eq!(camera.distinct, 1);
        // Nor does what an executor brings back forget the way that was proposed.
        assert_eq!(camera.proposed, BTreeSet::from([Strategy::Engine]));

        // A sample an executor validated opens the area for the whole goal.
        let seed = planner.clone();
        let mut child = seed.clone();
        child.note(50, &mem_read("camera", 1), true, r#"{"validated": true}"#);
        planner.absorb(&seed, &child);
        assert_eq!(planner, VisualGuard::default());

        // Also when nothing had failed yet and the executor went on to fail after it.
        planner.replanned(UNITY_CAMERA, "");
        let seed = planner.clone();
        let mut child = seed.clone();
        child.note(60, &mem_read("camera", 1), true, r#"{"validated": true}"#);
        fail(&mut child, "camera", 0x40..0x41);
        planner.absorb(&seed, &child);
        assert_eq!(planner, child);
    }

    const UNITY_CAMERA: &str = "Resolve the camera through il2cpp Camera.get_main";

    /// A guard with the camera, the transform, and the rig used up.
    fn used_up() -> VisualGuard {
        let mut guard = VisualGuard::default();
        fail(&mut guard, "camera", 0x10..0x13);
        fail(&mut guard, "transform", 0x20..0x23);
        fail(&mut guard, "skeleton", 0x30..0x33);
        guard
    }

    /// The areas a step opens in a guard with all of them used up.
    fn opened(title: &str, body: &str) -> Vec<VisualArea> {
        let mut guard = used_up();
        fail(&mut guard, "entity list", 0x40..0x43);
        guard.replanned(title, body);
        VisualArea::ALL
            .into_iter()
            .filter(|area| guard.areas[area].distinct == 0)
            .collect()
    }

    #[test]
    fn trivial_steps_open_no_area() {
        for (title, body) in [
            ("Update the README", ""),
            ("Build and run the tests", "cargo test"),
            // An area with no way to it, or only more of the same.
            ("Find the camera", ""),
            ("Fix the camera menu", "Move the slider."),
            (
                "Try more camera offsets on the heap",
                "Read 0x100 to 0x400.",
            ),
            // A way that is for no visual input.
            ("Read the health through il2cpp", ""),
            // Paperwork about both.
            ("Document the camera", "Say it is read through il2cpp."),
            (
                "Tidy up",
                "Rename the il2cpp camera file to use snake case.",
            ),
            ("Clean the il2cpp camera file", ""),
            // A way that is ruled out.
            ("Find the camera without il2cpp", ""),
            ("Find the camera", "Do not use metadata, guess offsets."),
            ("Read the camera from the heap instead of GWorld", ""),
        ] {
            assert_eq!(opened(title, body), [], "{title} / {body}");
        }
    }

    #[test]
    fn a_step_opens_only_the_area_it_names_a_new_way_to() {
        use VisualArea::*;
        for (title, body, areas) in [
            (UNITY_CAMERA, "", vec![Camera]),
            // Unity, Unreal, Source.
            (
                "Resolve player transforms with FindObjectsOfType",
                "",
                vec![Transform],
            ),
            ("Walk GWorld to the entity list", "", vec![EntityList]),
            (
                "Get the entity list from CreateInterface",
                "",
                vec![EntityList],
            ),
            // The way is in the detail, the area in the title.
            (
                "Find the bones",
                "The heap did not work. Use mono metadata.",
                vec![Rig],
            ),
            // Not the engine, but not offsets either.
            (
                "Capture the view matrix from the constant buffer",
                "",
                vec![Camera],
            ),
            (
                "Find the camera",
                "Trace it with a hardware breakpoint.",
                vec![Camera],
            ),
            // Areas that are only mentioned stay as they are.
            (
                "Resolve the camera through il2cpp, keep the transforms",
                "Then draw the skeleton; check the entity list.",
                vec![Camera],
            ),
            (
                "Fix the camera and the bones",
                "Do not guess offsets, resolve the camera through static fields.",
                vec![Camera],
            ),
            (
                "Resolve the camera and transforms through il2cpp",
                "",
                vec![Camera, Transform],
            ),
        ] {
            assert_eq!(opened(title, body), areas, "{title} / {body}");
        }
    }

    #[test]
    fn a_way_opens_an_area_once() {
        let mut guard = used_up();
        let refused = |guard: &VisualGuard, what: &str| {
            let probe = mem_read(what, 0x999);
            guard.refusal(&probe).is_some()
        };
        guard.replanned(UNITY_CAMERA, "");
        assert!(!refused(&guard, "camera"));
        assert!(refused(&guard, "transform") && refused(&guard, "bones"));
        fail(&mut guard, "camera", 0x50..0x53);
        for again in [
            UNITY_CAMERA,
            "Resolve the main camera from IL2CPP metadata",
            "Use FindObjectsOfType for the camera",
            "Read the camera through its static fields",
        ] {
            guard.replanned(again, "");
            assert!(refused(&guard, "camera"), "{again}");
        }
        // Nor does it give back guesses while some are left.
        guard.replanned("Find the camera by xrefs in the decompiled code", "");
        fail(&mut guard, "camera", 0x60..0x62);
        guard.replanned("Find the camera with a signature scan", "");
        assert_eq!(guard.areas[&VisualArea::Camera].distinct, 2);

        // The guesses made under a plan are no reason to open the area for it again.
        let mut guard = VisualGuard::default();
        guard.replanned(UNITY_CAMERA, "");
        fail(&mut guard, "camera", 0x10..0x14);
        guard.replanned("Resolve the camera through il2cpp once more", "");
        assert!(refused(&guard, "camera"));
        // A validated sample starts it over, ways included.
        guard.note(50, &mem_read("camera", 1), true, r#"{"validated": true}"#);
        assert_eq!(guard, VisualGuard::default());
    }

    const BINARY_A: &str = "aa";
    const BINARY_B: &str = "bb";

    #[test]
    fn rejected_guesses_keep_to_the_binary_they_were_made_against() {
        let refused = |guard: &VisualGuard| guard.refusal(&mem_read("camera", 0x999)).is_some();
        // Guesses made before the binary was known are taken to be for the first one known.
        let mut guard = used_up();
        assert_eq!(guard.target(), None);
        assert!(!guard.bind_target(Some(BINARY_A)));
        assert_eq!(guard.target(), Some(BINARY_A));
        assert!(refused(&guard));

        // The same binary keeps them, also through a save and a resume.
        assert!(!guard.bind_target(Some(BINARY_A)));
        let saved = serde_json::to_string(&StuckState {
            visual: guard.clone(),
            ..StuckState::default()
        })
        .unwrap();
        assert!(saved.contains(BINARY_A), "{saved}");
        let mut resumed: StuckState = serde_json::from_str(&saved).unwrap();
        assert_eq!(resumed.visual, guard);
        assert!(!resumed.visual.bind_target(Some(BINARY_A)));
        assert!(refused(&resumed.visual));

        // Another binary starts over, and is the guard's binary from then on.
        let mut other = guard.clone();
        assert!(other.bind_target(Some(BINARY_B)));
        assert_eq!(other.target(), Some(BINARY_B));
        assert!(!refused(&other));
        assert!(other.areas.is_empty());
        fail(&mut other, "camera", 0x10..0x14);
        assert!(refused(&other));
        // Going back is another change: what was rejected for B does not follow to A.
        assert!(other.bind_target(Some(BINARY_A)));
        assert!(!refused(&other));

        // Losing the binary, as when a resume switches to a game with none known, also
        // starts over, and a later binary is not handed the old guesses.
        let mut lost = guard.clone();
        assert!(lost.bind_target(None));
        assert_eq!(lost, VisualGuard::default());
        assert!(!lost.bind_target(Some(BINARY_B)));
        assert!(!refused(&lost));

        // A guard saved before guards had a binary loads, and goes to the first one known.
        let mut old = serde_json::to_value(&guard).unwrap();
        assert!(old.as_object_mut().unwrap().remove("target").is_some());
        let mut old: VisualGuard = serde_json::from_value(old).unwrap();
        assert_eq!(old.target(), None);
        assert!(!old.bind_target(Some(BINARY_B)));
        assert!(refused(&old));
    }

    #[test]
    fn an_executor_on_another_binary_adds_nothing_to_its_planner() {
        let mut planner = used_up();
        planner.bind_target(Some(BINARY_A));
        let before = planner.clone();

        // The executor moved to B, and keys its seed to B with its guard, as the
        // supervisor does. What it found there stays out of A's record.
        let mut seed = planner.clone();
        let mut child = seed.clone();
        child.bind_target(Some(BINARY_B));
        seed.bind_target(Some(BINARY_B));
        fail(&mut child, "transform", 0x70..0x74);
        planner.absorb(&seed, &child);
        assert_eq!(planner, before);
        // Nor does its record begun again read as a validated sample that clears A.
        let mut unkeyed = planner.clone();
        unkeyed.absorb(&before, &child);
        assert_eq!(unkeyed, before);

        // The planner moved to B while the executor stayed on A.
        let mut moved = planner.clone();
        moved.bind_target(Some(BINARY_B));
        let seed = before.clone();
        let mut child = seed.clone();
        fail(&mut child, "entity list", 0x40..0x43);
        moved.absorb(&seed, &child);
        assert_eq!(moved.target(), Some(BINARY_B));
        assert!(moved.areas.is_empty());

        // An executor that went to B and back to A brings back only what it found on A
        // since, and the planner's record for A stays.
        let mut seed = before.clone();
        let mut child = seed.clone();
        for target in [BINARY_B, BINARY_A] {
            child.bind_target(Some(target));
            seed.bind_target(Some(target));
        }
        assert!(seed.areas.is_empty());
        fail(&mut child, "entity list", 0x40..0x43);
        planner.absorb(&seed, &child);
        assert_eq!(planner.target(), Some(BINARY_A));
        for area in [
            VisualArea::Camera,
            VisualArea::Transform,
            VisualArea::EntityList,
        ] {
            assert_eq!(planner.areas[&area].distinct, 3, "{area:?}");
        }

        // The same binary on both sides adds up as before.
        let seed = before.clone();
        let mut child = seed.clone();
        fail(&mut child, "entity list", 0x40..0x42);
        let mut same = before.clone();
        same.absorb(&seed, &child);
        assert_eq!(same.areas[&VisualArea::EntityList].distinct, 2);
        assert_eq!(same.target(), Some(BINARY_A));

        // A planner that knew no binary takes the executor's, with what it found there.
        let mut unknown = VisualGuard::default();
        let mut seed = unknown.clone();
        let mut child = seed.clone();
        child.bind_target(Some(BINARY_B));
        seed.bind_target(Some(BINARY_B));
        fail(&mut child, "camera", 0x10..0x12);
        unknown.absorb(&seed, &child);
        assert_eq!(unknown.target(), Some(BINARY_B));
        assert_eq!(unknown.areas[&VisualArea::Camera].distinct, 2);
    }

    #[test]
    fn work_that_is_no_visual_heap_probe_is_left_alone() {
        let mut guard = VisualGuard::default();
        fail(&mut guard, "camera", 0x10..0x14);
        let command = |tool: &str, command: &str| {
            VisualProbe::of(tool, &json!({"command": command}), "For the camera.")
        };
        // Nothing here names an area and reads memory.
        let health = json!({"command": "mem read --addr 0x10"});
        assert_eq!(
            VisualProbe::of("workbench", &health, "Player health."),
            None
        );
        assert_eq!(command("shell", "cargo test"), None);
        assert_eq!(command("read_file", "camera"), None);
        // These name the camera, but are not heap guesses.
        for (tool, text) in [
            ("shell", "cargo test camera_probe"),
            ("shell", "rg ReadProcessMemory src/camera.rs"),
            ("shell", "python build_camera_menu.py"),
            ("workbench", "static sig find --name Camera"),
            (
                "shell",
                "python probe.py --via il2cpp_class_get --name Camera",
            ),
        ] {
            let probe = command(tool, text).unwrap();
            assert_eq!(guard.refusal(&probe), None, "{text}");
            let before = guard.clone();
            guard.note(9, &probe, false, "exit code 1");
            assert_eq!(guard, before, "{text}");
        }
        // These are heap guesses in the shell.
        for text in [
            "& $env:MAKINGREST_WB mem ptr --base 0x10",
            "cd tools; python heap_camera.py",
            "@'\nk.ReadProcessMemory(h, 0x10)\n'@ | python -",
        ] {
            let probe = command("shell", text).unwrap();
            assert!(guard.refusal(&probe).is_some(), "{text}");
        }
    }

    #[test]
    fn a_script_run_again_counts_by_what_it_printed() {
        let mut guard = VisualGuard::default();
        let args = json!({"command": "python probe_camera.py"});
        let probe = VisualProbe::of("shell", &args, "").unwrap();
        for step in 0..4 {
            let output = format!("exit code 1\n\nstdout:\nnothing at offset {step}");
            guard.note(step, &probe, false, &output);
        }
        assert!(guard.refusal(&probe).is_some());
    }

    #[test]
    fn a_validated_sample_opens_its_area_only() {
        let mut guard = VisualGuard::default();
        fail(&mut guard, "camera", 0x10..0x14);
        fail(&mut guard, "transform", 0x20..0x23);
        // It comes from the engine's own objects, which is never refused.
        let args = json!({"command": "python resolve.py il2cpp_ Camera get_main"});
        let resolved = VisualProbe::of("shell", &args, "").unwrap();
        assert_eq!(guard.refusal(&resolved), None);
        let result = guard.note(40, &resolved, true, r#"{"validated": true}"#);
        assert_eq!(result, ProbeResult::Validated);
        assert!(!guard.areas.contains_key(&VisualArea::Camera));
        assert_eq!(guard.refusal(&mem_read("camera", 0x50)), None);
        fail(&mut guard, "camera", 0x50..0x53);
        assert!(guard.refusal(&mem_read("camera", 0x60)).is_some());
        assert!(guard.refusal(&mem_read("transform", 0x60)).is_some());
    }
}
