//! Deterministic tool profile: what the run's cheat mode, game, target, menu, and goal
//! choices mean for the model-facing tools and guidance.
//!
//! `resolve` is pure: the same inputs always give the same profile. The desktop app and
//! the run both use it, so the tools shown before starting a run match the tools the
//! model gets.

use crate::mode::Mode;
use crate::taxonomy::{AntiCheatClass, EngineFamily};
use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Version of the profile shape stored in runs.
pub const PROFILE_SCHEMA: u32 = 1;

/// One thing the run can do, used to select tools, guide text, and UI chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    AnalysisNative,
    AnalysisDotnet,
    AnalysisCrash,
    DumpEngine,
    StaticTools,
    MemoryLocal,
    MemoryDma,
    AgentRemote,
    BuildExternal,
    BuildInternal,
    BuildDma,
    LaunchLocal,
    LaunchRemote,
    VerifyNumber,
    OverlayMenu,
    OverlayOptional,
    DesktopCapture,
    DesktopControl,
}

/// What kind of binary the target is expected to be, from a game profile or a probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKindHint {
    #[default]
    Unknown,
    NativePe,
    #[serde(rename = "dotnet", alias = "dot_net")]
    DotNet,
    UnityMono,
    UnityIl2Cpp,
    Unreal,
    Source,
}

impl TargetKindHint {
    pub fn as_str(&self) -> &'static str {
        match self {
            TargetKindHint::Unknown => "unknown",
            TargetKindHint::NativePe => "native_pe",
            TargetKindHint::DotNet => "dotnet",
            TargetKindHint::UnityMono => "unity_mono",
            TargetKindHint::UnityIl2Cpp => "unity_il2cpp",
            TargetKindHint::Unreal => "unreal",
            TargetKindHint::Source => "source",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "unknown" => Some(TargetKindHint::Unknown),
            "pe" | "native" | "native_pe" | "native-pe" | "exe" | "dll" => {
                Some(TargetKindHint::NativePe)
            }
            "dotnet" | ".net" | "clr" | "dotnet_assembly" | "dotnetassembly" => {
                Some(TargetKindHint::DotNet)
            }
            "unity_mono" | "unity-mono" | "mono" | "unity" => Some(TargetKindHint::UnityMono),
            "unity_il2cpp" | "unity-il2cpp" | "il2cpp" => Some(TargetKindHint::UnityIl2Cpp),
            "unreal" | "ue" | "ue4" | "ue5" => Some(TargetKindHint::Unreal),
            "source" => Some(TargetKindHint::Source),
            _ => None,
        }
    }

    fn from_engine(engine: EngineFamily) -> Self {
        match engine {
            EngineFamily::Unknown => TargetKindHint::Unknown,
            EngineFamily::Unreal => TargetKindHint::Unreal,
            EngineFamily::UnityIl2Cpp => TargetKindHint::UnityIl2Cpp,
            EngineFamily::UnityMono => TargetKindHint::UnityMono,
            EngineFamily::DotNet => TargetKindHint::DotNet,
            EngineFamily::Source => TargetKindHint::Source,
            EngineFamily::Custom(_) => TargetKindHint::Unknown,
        }
    }
}

impl std::fmt::Display for TargetKindHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Everything that can change the profile. Not all of it is known when a run starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInputs {
    pub mode: Mode,
    pub engine: Option<EngineFamily>,
    pub anti_cheat: Option<AntiCheatClass>,
    pub preferred_mode: Option<Mode>,
    pub target_kind: Option<TargetKindHint>,
    pub menu_template: bool,
    pub visual_goal: bool,
    pub allow_control: bool,
}

impl Default for ProfileInputs {
    fn default() -> Self {
        Self {
            mode: Mode::External,
            engine: None,
            anti_cheat: None,
            preferred_mode: None,
            target_kind: None,
            menu_template: false,
            visual_goal: false,
            allow_control: false,
        }
    }
}

/// The resolved profile. Persisted with run settings and emitted in run events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredProfile")]
pub struct ToolProfile {
    pub schema: u32,
    pub mode: Mode,
    pub engine: EngineFamily,
    pub anti_cheat: AntiCheatClass,
    pub target_kind: TargetKindHint,
    pub capabilities: BTreeSet<Capability>,
    pub re_tools: Vec<String>,
    pub helper_commands: Vec<String>,
    pub notes: Vec<String>,
}

/// Names an older version stored in profiles. One this version no longer has is dropped
/// when a profile is read; any other unknown capability is still an error.
const RETIRED_CAPABILITIES: [&str; 2] = ["analysis_call_graph", "memory_ce_bridge"];
const RETIRED_RE_TOOL: &str = "re_trace";
const RETIRED_HELPER: &str = "ce";
/// The tools added since profiles were first stored.
const ADDED_RE_TOOLS: [&str; 7] = [
    "re_evidence_query",
    "re_analysis_case",
    "re_analysis_schema",
    "re_analysis_compose",
    "re_analysis_start",
    "re_analysis_collect",
    "re_binary_diff",
];
/// The helper families added since profiles were first stored.
const ADDED_HELPERS: [&str; 2] = ["artifact", "render"];

/// A profile as stored, before retired names are dropped.
#[derive(Deserialize)]
struct StoredProfile {
    schema: u32,
    mode: Mode,
    engine: EngineFamily,
    anti_cheat: AntiCheatClass,
    target_kind: TargetKindHint,
    capabilities: Vec<String>,
    re_tools: Vec<String>,
    helper_commands: Vec<String>,
    notes: Vec<String>,
}

impl TryFrom<StoredProfile> for ToolProfile {
    type Error = serde::de::value::Error;

    fn try_from(stored: StoredProfile) -> Result<Self, Self::Error> {
        let current = resolve(&ProfileInputs {
            mode: stored.mode,
            engine: Some(stored.engine.clone()),
            anti_cheat: Some(stored.anti_cheat),
            target_kind: Some(stored.target_kind),
            ..ProfileInputs::default()
        });
        let mut dropped = false;

        let mut capabilities = BTreeSet::new();
        for name in &stored.capabilities {
            match Capability::deserialize(name.as_str().into_deserializer()) {
                Ok(capability) => {
                    capabilities.insert(capability);
                }
                Err(_) if RETIRED_CAPABILITIES.contains(&name.as_str()) => dropped = true,
                Err(e) => return Err(e),
            }
        }
        let mut without = |mut names: Vec<String>, retired: &str, now: &[String]| {
            if !now.iter().any(|name| name == retired) {
                let before = names.len();
                names.retain(|name| name != retired);
                dropped |= names.len() != before;
            }
            names
        };
        let mut re_tools = without(stored.re_tools, RETIRED_RE_TOOL, &current.re_tools);
        // A profile that held every tool of its time still holds every tool.
        let held_all = ALL_RE_TOOLS
            .iter()
            .all(|name| ADDED_RE_TOOLS.contains(name) || re_tools.iter().any(|held| held == name));
        if held_all {
            re_tools = current.re_tools.clone();
        }
        let mut helper_commands = without(
            stored.helper_commands,
            RETIRED_HELPER,
            &current.helper_commands,
        );
        // Likewise for the helper families of its mode.
        let held_all = current
            .helper_commands
            .iter()
            .all(|name| ADDED_HELPERS.contains(&name.as_str()) || helper_commands.contains(name));
        if held_all {
            helper_commands = current.helper_commands.clone();
        }

        // The notes of such a profile tell the model to use what was dropped. Each one is
        // replaced with what this version says on the same subject.
        let mut notes = stored.notes;
        if dropped {
            for note in &mut notes {
                let same = |now: &&String| note_subject(now) == note_subject(note);
                if let Some(now) = current.notes.iter().find(same) {
                    *note = now.clone();
                }
            }
            // A full profile, known by its engine note, also gets the geometry note that
            // did not exist then, where `build_notes` puts it. A cut-down one stays as it is.
            let geometry = note_subject(GEOMETRY_NOTE);
            if !notes.iter().any(|note| note_subject(note) == geometry)
                && let Some(engine) = notes.iter().position(|note| *note == current.notes[0])
            {
                notes.insert(engine + 1, GEOMETRY_NOTE.to_string());
            }
        }

        Ok(ToolProfile {
            schema: stored.schema,
            mode: stored.mode,
            engine: stored.engine,
            anti_cheat: stored.anti_cheat,
            target_kind: stored.target_kind,
            capabilities,
            re_tools,
            helper_commands,
            notes,
        })
    }
}

/// What a note is about: its text up to the first colon or full stop.
fn note_subject(note: &str) -> &str {
    let end = [": ", ". "].iter().filter_map(|mark| note.find(mark)).min();
    &note[..end.unwrap_or(note.len())]
}

/// UI shape: groups of capabilities and short hints. Labels live in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileView {
    pub mode: Mode,
    pub engine: EngineFamily,
    pub anti_cheat: AntiCheatClass,
    pub target_kind: TargetKindHint,
    pub tool_count: usize,
    pub groups: Vec<ProfileGroup>,
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileGroup {
    pub id: String,
    pub title: String,
    pub items: Vec<ProfileItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileItem {
    pub id: String,
    pub label: String,
    pub detail: String,
}

/// All analysis tools, in display order.
pub const ALL_RE_TOOLS: [&str; 15] = [
    "re_probe",
    "re_inspect",
    "re_search",
    "re_decompile",
    "re_binary_diff",
    "re_evidence",
    "re_evidence_query",
    "re_crash_analyze",
    "re_crash_logs",
    "re_crash_correlate",
    "re_analysis_case",
    "re_analysis_schema",
    "re_analysis_compose",
    "re_analysis_start",
    "re_analysis_collect",
];

/// The mode a game profile suggests when its preferred mode is set.
pub fn suggested_mode(inputs: &ProfileInputs) -> Option<Mode> {
    inputs.preferred_mode
}

/// Resolves the tool profile from run choices. Pure and deterministic.
pub fn resolve(inputs: &ProfileInputs) -> ToolProfile {
    let engine = inputs.engine.clone().unwrap_or(EngineFamily::Unknown);
    let target_kind = effective_kind(&engine, inputs.target_kind);
    let anti_cheat = inputs.anti_cheat.unwrap_or(AntiCheatClass::Unknown);

    let mut capabilities = BTreeSet::new();
    capabilities.insert(Capability::AnalysisCrash);
    capabilities.insert(Capability::DumpEngine);
    capabilities.insert(Capability::StaticTools);
    capabilities.insert(Capability::VerifyNumber);

    match target_kind {
        TargetKindHint::Unknown | TargetKindHint::NativePe | TargetKindHint::Source => {
            capabilities.insert(Capability::AnalysisNative);
        }
        TargetKindHint::DotNet => {
            capabilities.insert(Capability::AnalysisDotnet);
        }
        TargetKindHint::UnityMono => {
            capabilities.insert(Capability::AnalysisDotnet);
            capabilities.insert(Capability::AnalysisNative);
        }
        TargetKindHint::UnityIl2Cpp | TargetKindHint::Unreal => {
            capabilities.insert(Capability::AnalysisNative);
        }
    }

    let mut helper: Vec<&str> = vec![
        "payload", "target", "session", "db", "static", "dump", "menu", "build", "launch",
        "verify", "mode", "artifact", "render",
    ];
    match inputs.mode {
        Mode::External => {
            capabilities.insert(Capability::MemoryLocal);
            capabilities.insert(Capability::BuildExternal);
            capabilities.insert(Capability::LaunchLocal);
            helper.extend(["mem", "goal"]);
        }
        Mode::Internal => {
            capabilities.insert(Capability::MemoryLocal);
            capabilities.insert(Capability::BuildInternal);
            capabilities.insert(Capability::LaunchLocal);
            helper.extend(["mem", "goal"]);
        }
        Mode::Dma => {
            capabilities.insert(Capability::MemoryDma);
            capabilities.insert(Capability::AgentRemote);
            capabilities.insert(Capability::BuildDma);
            capabilities.insert(Capability::LaunchRemote);
            helper.extend(["mem", "dma", "agent", "goal"]);
        }
    }
    if inputs.menu_template {
        capabilities.insert(Capability::OverlayMenu);
    } else {
        capabilities.insert(Capability::OverlayOptional);
    }
    if inputs.visual_goal {
        capabilities.insert(Capability::DesktopCapture);
    }
    if inputs.allow_control {
        capabilities.insert(Capability::DesktopControl);
    }

    // The model-facing analysis schema is stable across target discovery and resume.
    // Capabilities still describe the preferred target-specific guidance.
    let re_tools = ALL_RE_TOOLS
        .iter()
        .map(|name| (*name).to_string())
        .collect();

    let helper_commands = helper.into_iter().map(str::to_string).collect();
    let notes = build_notes(inputs, &engine, anti_cheat, target_kind);

    ToolProfile {
        schema: PROFILE_SCHEMA,
        mode: inputs.mode,
        engine,
        anti_cheat,
        target_kind,
        capabilities,
        re_tools,
        helper_commands,
        notes,
    }
}

fn effective_kind(engine: &EngineFamily, hint: Option<TargetKindHint>) -> TargetKindHint {
    let from_engine = TargetKindHint::from_engine(engine.clone());
    if from_engine != TargetKindHint::Unknown {
        return from_engine;
    }
    let from_hint = hint.unwrap_or_default();
    match from_hint {
        TargetKindHint::Unknown | TargetKindHint::NativePe => from_hint,
        other => {
            // A hint that names a managed or engine runtime fills in an unknown engine.
            if matches!(
                engine,
                EngineFamily::Custom(name) if !name.trim().is_empty()
            ) {
                TargetKindHint::NativePe
            } else {
                other
            }
        }
    }
}

/// The kind of workbench work one handed-out task does. It selects guidance for that task's
/// executor only: tools, mode, and engine stay as the profile has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    Probe,
    Import,
    Analyze,
    Build,
    LiveVerify,
}

impl TaskPhase {
    pub const ALL: [Self; 5] = [
        Self::Probe,
        Self::Import,
        Self::Analyze,
        Self::Build,
        Self::LiveVerify,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Import => "import",
            Self::Analyze => "analyze",
            Self::Build => "build",
            Self::LiveVerify => "live_verify",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|phase| phase.as_str() == name)
    }
}

/// What an executor is told about the phase its task is in. The engine and mode notes say
/// which commands fit the target, so this does not repeat them.
pub fn phase_recipe(phase: TaskPhase) -> &'static str {
    match phase {
        TaskPhase::Probe => {
            "Probe phase: establish the facts later work needs with `target probe`, `re_probe`, and `session show`; run `session init` only when the task asks for it. Report the engine, the architecture, and what is missing. Do not dump, build, or launch."
        }
        TaskPhase::Import => {
            "Import phase: bring the engine's types and offsets into the workbench database with the `dump run` or `dump import` that fits the target, then confirm them with `db stats` and `db find`. Report what was stored and what is missing. Do not build or launch."
        }
        TaskPhase::Analyze => {
            "Analyze phase: query first (`db brief`, `db find`), then `re_inspect`, `re_search`, `re_decompile`, and `static` for gaps. Unreal: exact build/session layout -> semantic roles: `mem unreal list` name/class/package/outer -> `mem unreal object|refs` on returned addresses; batch `unreal_list` -> `unreal_object` `[*]`. Keep findings with `re_evidence`, as confirmed or inferred. Do not build or launch."
        }
        TaskPhase::Build => {
            "Build phase: make the change, then run `build` for this run's mode and fix what it reports until it succeeds. Report the artifact's path. Do not launch it: live verification is a task of its own."
        }
        TaskPhase::LiveVerify => {
            "Live verification phase: `launch` the existing build the way this run's mode says, then compare real values with `verify number`. Report what was measured, failures included; a successful build or launch is not proof. Do not change the source or rebuild unless the task says so."
        }
    }
}

macro_rules! native_recipe {
    () => {
        "Native target. Use `re_inspect` PE views, `re_search`, `re_decompile` (`pseudocode` when `re_probe` lists Zword as ready; `assembly`, `callers`, and `callees` always), `static`, and `dump import` for engine dumps."
    };
}

macro_rules! native_update {
    () => {
        "Use re_inspect PE views, re_search, re_decompile view=assembly|callers|callees; view=pseudocode if re_probe lists Zword."
    };
}

/// How both Unity runtimes acquire a rig: they share the native Transform hierarchy.
macro_rules! unity_rigs {
    () => {
        " Live: `mem unity-gameobjects --help`, `mem unity-objects`, `mem unity-object|unity-managed --addr <object>`, `mem unity-transform --addr <transform>`. Rigs: parent hierarchy + all ancestor TRS; cached named bones; coherent samples; active camera separately; typed metadata; discover layouts."
    };
}

/// How Source and Unreal rigs are sampled once their bone array is found.
macro_rules! bone_array_sampling {
    () => {
        "; cached bone topology/links; coherent current root/bone bulk snapshot; camera separate; no draw-time bone walks; discover layouts."
    };
}

macro_rules! unreal_rigs {
    () => {
        concat!(
            " Rigs: actor -> mesh -> active ComponentSpaceTransforms + ComponentToWorld -> world bones",
            bone_array_sampling!()
        )
    };
}

macro_rules! source_rigs {
    () => {
        concat!(
            " Rigs: controller -> pawn scene node -> model state -> world bone array",
            bone_array_sampling!()
        )
    };
}

fn engine_recipe(kind: TargetKindHint) -> &'static str {
    match kind {
        TargetKindHint::Unknown => {
            "Target engine is not known yet. Use `re_probe` and `target probe`, then `session init`; `dump` works best once the engine is known."
        }
        TargetKindHint::NativePe => native_recipe!(),
        TargetKindHint::Source => concat!(native_recipe!(), source_rigs!()),
        TargetKindHint::DotNet => {
            "Managed .NET target. Use `re_inspect` views `types`/`native`, `re_decompile` C#/IL, `re_search` symbols, and optional `dump import`."
        }
        TargetKindHint::UnityMono => concat!(
            "Unity Mono target. `re_probe`, dnSpyEx (`types`/`native`/C#), and `dump import --file` on `Assembly-CSharp.dll` in `<game>_Data/Managed`.",
            unity_rigs!()
        ),
        TargetKindHint::UnityIl2Cpp => concat!(
            "Unity IL2CPP target. `re_probe` `GameAssembly.dll`; `dump run ... --engine unity_il2cpp` (Zircon) or `dump import` with that engine (Il2CppDumper).",
            unity_rigs!()
        ),
        TargetKindHint::Unreal => concat!(
            "Unreal target. `re_probe`, then exact build/session-pinned layout: `dump run ... --engine unreal` (Zircon) or same-engine `dump import` (Dumper-7/UE4SS). Semantic roles: `mem unreal list` by name/class/package/outer -> `mem unreal object|refs` on returned addresses. One target: batch `unreal_list` -> `unreal_object` at `$<id>.objects[*].address`.",
            unreal_rigs!()
        ),
    }
}

/// How world-space figures are read, transformed, and drawn, whatever the engine or mode.
const GEOMETRY_NOTE: &str = "World geometry: typed objects -> one coherent entity/root/bone snapshot -> validate raw root/bone agreement -> full hierarchy transforms -> current camera -> existing shared figure/bone-link helpers. Never use fixed height/span, unrelated renderer roots, fake bones over a real rig, mixed root/bone frames, or per-bone draw-time reads.";

fn build_notes(
    inputs: &ProfileInputs,
    _engine: &EngineFamily,
    anti_cheat: AntiCheatClass,
    kind: TargetKindHint,
) -> Vec<String> {
    let mut notes = vec![engine_recipe(kind).to_string(), GEOMETRY_NOTE.to_string()];
    match inputs.mode {
        Mode::External => notes.push(
            "External build: `build` -> EXE, then `launch`; render through the run's selected trusted third-party ImGui host; the standalone click-through overlay is not an External fallback. Reads use `mem --root auto|process`; `mem trace-writer` lists static code references to a module address."
                .into(),
        ),
        Mode::Internal => notes.push(
            "Internal build: `build` -> DLL plus loader; `launch` starts the loader. Rendering belongs in the game's frame callback. Reads use `mem --root auto|process`; `mem trace-writer` lists static code references to a module address."
                .into(),
        ),
        Mode::Dma => notes.push(
            "DMA build: `build` -> DMA EXE; `launch --remote` and `verify number --remote` use the paired agent (capture/HID fallback when remote verify is unavailable). Reads use `mem --root dma --dma-root <MemProcFS>`; `dma probe` and `agent status|probe|pair|copy|approve|unpair`. The overlay may render independently on this machine."
                .into(),
        ),
    }
    match anti_cheat {
        AntiCheatClass::Kernel => {
            notes.push("Anti-cheat is kernel: DMA mode is recommended.".into())
        }
        AntiCheatClass::DmaAware => {
            notes.push("Anti-cheat is DMA-aware: DMA mode is recommended.".into())
        }
        AntiCheatClass::UserMode => {
            notes.push("Anti-cheat is user-mode: process reads are acceptable.".into())
        }
        AntiCheatClass::None | AntiCheatClass::Unknown => {}
    }
    if let Some(preferred) = inputs.preferred_mode
        && preferred != inputs.mode
    {
        notes.push(format!(
            "Game profile prefers {} mode; the run is using {} mode.",
            preferred, inputs.mode
        ));
    }
    if inputs.menu_template {
        notes.push("A menu template is pinned (`menu.json` in the workbench folder); `build` uses it automatically. `menu check` lists its problems and `menu generate` compiles it without a cheat.".into());
    }
    if inputs.visual_goal {
        notes.push("Visual goal/checks: use screen capture, OCR, and `verify number` to confirm visible results.".into());
    }
    if inputs.allow_control {
        notes.push(
            "Desktop control is allowed: click, type, key, and batch actions are available.".into(),
        );
    }
    notes
}

/// Serializes a profile into UI groups, chips, and hints.
pub fn view(profile: &ToolProfile) -> ProfileView {
    let c = &profile.capabilities;
    let mut groups = Vec::new();

    let mut analysis = Vec::new();
    if c.contains(&Capability::AnalysisNative) {
        analysis.push(ProfileItem {
            id: "analysis_native".into(),
            label: "Native code".into(),
            detail: "PE views, assembly, callers, callees; pseudocode with Zword".into(),
        });
    }
    if c.contains(&Capability::AnalysisDotnet) {
        analysis.push(ProfileItem {
            id: "analysis_dotnet".into(),
            label: "dnSpyEx .NET".into(),
            detail: "Types, member signatures, C# and IL".into(),
        });
    }
    if c.contains(&Capability::AnalysisCrash) {
        analysis.push(ProfileItem {
            id: "analysis_crash".into(),
            label: "Crash analysis".into(),
            detail: "Minidumps, event logs, WER, and crash correlation".into(),
        });
    }
    if c.contains(&Capability::StaticTools) {
        analysis.push(ProfileItem {
            id: "static_tools".into(),
            label: "PE & static".into(),
            detail: "Local PE views, Detect It Easy, static helper commands".into(),
        });
    }
    if !analysis.is_empty() {
        groups.push(ProfileGroup {
            id: "analysis".into(),
            title: "Analysis".into(),
            items: analysis,
        });
    }

    let mut memory = Vec::new();
    if c.contains(&Capability::MemoryLocal) {
        memory.push(ProfileItem {
            id: "memory_local".into(),
            label: "Local memory".into(),
            detail: "mem roots auto, process".into(),
        });
    }
    if c.contains(&Capability::MemoryDma) {
        memory.push(ProfileItem {
            id: "memory_dma".into(),
            label: "DMA reads".into(),
            detail: "mem --root dma --dma-root <MemProcFS>".into(),
        });
    }
    if c.contains(&Capability::AgentRemote) {
        memory.push(ProfileItem {
            id: "agent_remote".into(),
            label: "Paired agent".into(),
            detail: "dma probe and agent status/probe/pair/copy/approve/unpair".into(),
        });
    }
    if !memory.is_empty() {
        groups.push(ProfileGroup {
            id: "memory".into(),
            title: "Memory".into(),
            items: memory,
        });
    }

    let mut build = Vec::new();
    let build_item = if c.contains(&Capability::BuildExternal) {
        Some(("build_external", "External EXE", "build -> EXE"))
    } else if c.contains(&Capability::BuildInternal) {
        Some(("build_internal", "Internal DLL", "build -> DLL plus loader"))
    } else if c.contains(&Capability::BuildDma) {
        Some(("build_dma", "DMA EXE", "build -> DMA EXE"))
    } else {
        None
    };
    if let Some((id, label, detail)) = build_item {
        build.push(ProfileItem {
            id: id.into(),
            label: label.into(),
            detail: detail.into(),
        });
    }
    if c.contains(&Capability::LaunchLocal) {
        build.push(ProfileItem {
            id: "launch_local".into(),
            label: "Local launch".into(),
            detail: "launch --spec".into(),
        });
    }
    if c.contains(&Capability::LaunchRemote) {
        build.push(ProfileItem {
            id: "launch_remote".into(),
            label: "Remote launch".into(),
            detail: "launch --spec --remote".into(),
        });
    }
    if c.contains(&Capability::VerifyNumber) {
        build.push(ProfileItem {
            id: "verify_number".into(),
            label: "Numeric verify".into(),
            detail: "verify number polls the screen".into(),
        });
    }
    if !build.is_empty() {
        groups.push(ProfileGroup {
            id: "build".into(),
            title: "Build & verify".into(),
            items: build,
        });
    }

    let mut extras = Vec::new();
    if c.contains(&Capability::OverlayMenu) {
        extras.push(ProfileItem {
            id: "overlay_menu".into(),
            label: "Pinned menu".into(),
            detail: "menu.json template used by build".into(),
        });
    }
    if c.contains(&Capability::OverlayOptional) {
        extras.push(ProfileItem {
            id: "overlay_optional".into(),
            label: "Overlay optional".into(),
            detail: "overlay = true remains available in cheat.toml".into(),
        });
    }
    if c.contains(&Capability::DesktopCapture) {
        extras.push(ProfileItem {
            id: "desktop_capture".into(),
            label: "Screen capture".into(),
            detail: "Screenshots and OCR for visual goals".into(),
        });
    }
    if c.contains(&Capability::DesktopControl) {
        extras.push(ProfileItem {
            id: "desktop_control".into(),
            label: "Desktop control".into(),
            detail: "Click, type, key, and batch input".into(),
        });
    }
    if !extras.is_empty() {
        groups.push(ProfileGroup {
            id: "extras".into(),
            title: "Extras".into(),
            items: extras,
        });
    }

    ProfileView {
        mode: profile.mode,
        engine: profile.engine.clone(),
        anti_cheat: profile.anti_cheat,
        target_kind: profile.target_kind,
        tool_count: profile.re_tools.len(),
        groups,
        hints: profile.notes.clone(),
    }
}

/// How an external run finds and sets up its local memory provider. Planners and executors
/// read the same text, so it says which commands are whose.
const PROVIDER_WORKFLOW: &str = "- Memory providers: `backend status` shows saved state and `backend probe` tests a read; a planner runs only these and delegates `backend select` (saves a choice, proves nothing), `backend configure --executable <path> [--arg <arg>]...` (saves the bridge command for this run) and `backend start` (opens and tests it) to an executor. A failed provider is reported, never silently replaced. `configured_bridge` exists only if the user configured it or named the bridge program to configure; never assume a driver. Use a configured provider that works before suggesting DMA, whatever the anti-cheat. If none works, say so and continue static work.\n";

/// The order of work in every mode, from the probe that identifies the target on.
const ACQUISITION_STEPS: &str = "`target probe --json`, `session init`) -> query/import evidence (`db brief`, `dump`) -> discover semantic objects/roles -> acquire coherent raw root/bone/camera -> validate -> `build` -> `launch` -> `verify number` and the user's live check.\n";

/// What to do with the facts of an earlier build. Planners may run all but `--apply`.
const GAME_UPDATE_WORKFLOW: &str = "- Game updated: `re_binary_diff` -> dry-run `db reconcile` -> an executor runs `db reconcile --apply` -> redo the changed roles in its worklist. Never blindly reuse old offsets.\n";

/// The helper families to name in guidance. The workbench tool adds `backend` in external
/// mode, also for profiles stored before it existed, so the guidance does too.
fn offered_families(profile: &ToolProfile) -> Vec<&str> {
    let mut families: Vec<&str> = profile.helper_commands.iter().map(String::as_str).collect();
    if profile.mode == Mode::External && !families.contains(&"backend") {
        families.push("backend");
    }
    families
}

/// A short deterministic note injected when auto-detection or a game profile changes the
/// tool profile mid-run. Kept under 160 tokens so it fits the pending-note budget.
pub fn update_note(profile: &ToolProfile) -> String {
    let recipe = match profile.target_kind {
        TargetKindHint::Unknown => {
            "Probe the target and initialize the session when the engine becomes known."
        }
        TargetKindHint::NativePe => native_update!(),
        TargetKindHint::Source => concat!(native_update!(), source_rigs!()),
        TargetKindHint::DotNet => {
            "For this managed target, prefer re_inspect view=types|native and re_decompile C#/IL by Type.Method; native analysis remains available for accompanying binaries."
        }
        // Unity's import text is short so that its rigs and the commands both fit the cap.
        TargetKindHint::UnityMono => concat!(
            "Use dnSpyEx (C#/IL) and dump import --file on Assembly-CSharp.dll.",
            unity_rigs!()
        ),
        TargetKindHint::UnityIl2Cpp => concat!(
            "GameAssembly.dll: dump run --engine unity_il2cpp or dump import.",
            unity_rigs!()
        ),
        TargetKindHint::Unreal => {
            concat!(
                "Exact build/session layout -> roles: mem unreal list name/class/package/outer -> mem unreal object|refs on results; batch unreal_list -> unreal_object [*].",
                unreal_rigs!()
            )
        }
    };
    // The note names the anti-cheat before this, so this says only what follows from it.
    let extra = match profile.anti_cheat {
        AntiCheatClass::Kernel => " DMA mode is recommended.",
        AntiCheatClass::DmaAware => " DMA mode is recommended.",
        AntiCheatClass::UserMode => " Process reads are acceptable.",
        AntiCheatClass::None | AntiCheatClass::Unknown => "",
    };
    let mut note = format!(
        "Tool profile update: {} mode, {} engine, {} anti-cheat, target {}. {} Commands: {}.{}",
        profile.mode,
        profile.engine,
        profile.anti_cheat,
        profile.target_kind.as_str(),
        recipe,
        offered_families(profile).join(", "),
        extra
    );
    if note.len() > 620 {
        let mut cut: String = note.chars().take(617).collect();
        cut.push_str("...");
        note = cut;
    }
    note
}

/// System-prompt block for this profile: stable, compact, and free of vendor names.
pub fn prompt_block(profile: &ToolProfile) -> String {
    let mut text = String::from(
        "Local visualization workbench. Implement the authorized technical task. The harness never injects, hooks, or runs inside it.\n",
    );
    text.push_str("- Sequence: identify exact build/session (");
    // A DMA target runs on another machine, so it is not started from here.
    if profile.mode != Mode::Dma {
        text.push_str("`target start`; ");
    }
    text.push_str(ACQUISITION_STEPS);
    text.push_str(GAME_UPDATE_WORKFLOW);
    text.push_str("- Use the helper through the `workbench` tool or `$env:MAKINGREST_WB` (never PATH). Skip `--help`: commands are here and in the schema.\n");
    text.push_str("- Do not use web_search or web_fetch for MakingRest, its CLI, or current offsets. Use local game binaries and saved knowledge first; external offset databases last.\n");
    text.push_str("- Helper commands for this profile: ");
    text.push_str(&offered_families(profile).join(", "));
    text.push_str(".\n- ");
    text.push_str(profile.mode.guidance());
    text.push('\n');
    if profile.mode == Mode::External {
        text.push_str(PROVIDER_WORKFLOW);
    }
    for note in &profile.notes {
        text.push_str("- ");
        text.push_str(note);
        text.push('\n');
    }
    // Runs that stored Unity guidance before live inspection was added still discover it.
    if matches!(
        profile.target_kind,
        TargetKindHint::UnityMono | TargetKindHint::UnityIl2Cpp
    ) && !profile
        .notes
        .iter()
        .any(|note| note.contains("mem unity-gameobjects"))
    {
        text.push_str("- Live Unity inspection: ");
        text.push_str(unity_rigs!());
        text.push('\n');
    }
    // Profiles stored before this note existed get it here; their own notes stay as stored.
    let geometry = note_subject(GEOMETRY_NOTE);
    if !profile.notes.iter().any(|n| note_subject(n) == geometry) {
        text.push_str("- ");
        text.push_str(GEOMETRY_NOTE);
        text.push('\n');
    }
    text.push_str("- Save every address, signature, struct, and field with its source.\n");
    text.push_str("- Read by module+RVA where possible. Use `mem ptr` for pointer chains, `mem struct` for layouts; never guess offsets.\n");
    text.push_str("- If `verify number` fails, revert through the configured action.\n");
    text.push_str("- Native and managed analysis tools remain available.\n");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs(mode: Mode, engine: Option<EngineFamily>) -> ProfileInputs {
        ProfileInputs {
            mode,
            engine,
            ..ProfileInputs::default()
        }
    }

    #[test]
    fn modes_select_memory_build_and_helper_commands() {
        let external = resolve(&inputs(Mode::External, None));
        let internal = resolve(&inputs(Mode::Internal, None));
        let dma = resolve(&inputs(Mode::Dma, None));

        for p in [&external, &internal] {
            assert!(p.capabilities.contains(&Capability::MemoryLocal));
            assert!(p.helper_commands.contains(&"mem".to_string()));
            assert!(!p.helper_commands.contains(&"dma".to_string()));
            assert!(!p.helper_commands.contains(&"agent".to_string()));
            assert!(!p.capabilities.contains(&Capability::MemoryDma));
        }
        assert!(external.capabilities.contains(&Capability::BuildExternal));
        assert!(internal.capabilities.contains(&Capability::BuildInternal));
        assert!(external.capabilities.contains(&Capability::LaunchLocal));
        assert!(internal.capabilities.contains(&Capability::LaunchLocal));

        assert!(dma.capabilities.contains(&Capability::MemoryDma));
        assert!(dma.capabilities.contains(&Capability::AgentRemote));
        assert!(dma.capabilities.contains(&Capability::BuildDma));
        assert!(dma.capabilities.contains(&Capability::LaunchRemote));
        assert!(dma.helper_commands.contains(&"dma".to_string()));
        assert!(dma.helper_commands.contains(&"agent".to_string()));
        assert!(dma.helper_commands.contains(&"mem".to_string()));
    }

    #[test]
    fn external_is_the_default_and_continues_without_a_memory_provider() {
        let external = resolve(&ProfileInputs::default());
        assert_eq!(external.mode, Mode::External);
        for capability in [
            Capability::AnalysisNative,
            Capability::DumpEngine,
            Capability::StaticTools,
            Capability::MemoryLocal,
            Capability::BuildExternal,
        ] {
            assert!(
                external.capabilities.contains(&capability),
                "{capability:?}"
            );
        }
        for family in ["db", "static", "dump", "menu", "build"] {
            assert!(
                external.helper_commands.contains(&family.to_string()),
                "{family}"
            );
        }
        let text = prompt_block(&external);
        for part in [
            "separate EXE on this machine",
            "selected local memory provider, by default the process handle",
            "only once it has read the target",
            "make no live-memory claims",
            "continue static, source, analysis, build, and menu work",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn dma_shares_no_memory_build_or_launch_with_external() {
        let external = resolve(&inputs(Mode::External, None)).capabilities;
        let dma = resolve(&inputs(Mode::Dma, None));
        for capability in [
            Capability::MemoryLocal,
            Capability::BuildExternal,
            Capability::LaunchLocal,
        ] {
            assert!(external.contains(&capability), "{capability:?}");
            assert!(!dma.capabilities.contains(&capability), "{capability:?}");
        }
        for capability in [
            Capability::MemoryDma,
            Capability::AgentRemote,
            Capability::BuildDma,
            Capability::LaunchRemote,
        ] {
            assert!(!external.contains(&capability), "{capability:?}");
            assert!(dma.capabilities.contains(&capability), "{capability:?}");
        }
        assert!(!prompt_block(&dma).contains("local memory provider"));
    }

    #[test]
    fn only_external_guidance_describes_the_provider_workflow() {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            for engine in [None, Some(EngineFamily::UnityIl2Cpp)] {
                let p = resolve(&inputs(mode, engine));
                let (text, note) = (prompt_block(&p), update_note(&p));
                let mut families = p.helper_commands.join(", ");
                if mode == Mode::External {
                    families.push_str(", backend");
                    assert_eq!(text.matches(PROVIDER_WORKFLOW).count(), 1, "{text}");
                } else {
                    assert!(!text.contains("backend"), "{text}");
                    assert!(!text.contains("configured_bridge"), "{text}");
                    assert!(!note.contains("backend"), "{note}");
                }
                let listed = format!("Helper commands for this profile: {families}.\n");
                assert!(text.contains(&listed), "{text}");
                assert!(note.contains(&format!("Commands: {families}.")), "{note}");
                // The rest of the guidance is still there.
                assert!(text.contains(mode.guidance()), "{text}");
                for kept in &p.notes {
                    assert!(text.contains(kept), "{text}");
                }
            }
        }
    }

    #[test]
    fn the_provider_workflow_promises_no_fallback_and_no_driver() {
        for part in [
            "a planner runs only these and delegates `backend select`",
            "`backend start` (opens and tests it) to an executor",
            "`backend configure --executable <path> [--arg <arg>]...` (saves the bridge command for this run",
            "never silently replaced",
            "`configured_bridge` exists only if the user configured it",
            "never assume a driver",
            "a configured provider that works before suggesting DMA",
            "If none works, say so and continue static work",
        ] {
            assert!(PROVIDER_WORKFLOW.contains(part), "{part}");
        }
    }

    #[test]
    fn every_mode_allows_menu_checks() {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            for menu_template in [false, true] {
                let p = resolve(&ProfileInputs {
                    menu_template,
                    ..inputs(mode, None)
                });
                assert!(p.helper_commands.contains(&"menu".to_string()), "{mode}");
                let guided = p.notes.iter().any(|n| n.contains("`menu check`"));
                assert_eq!(guided, menu_template, "{mode}");
            }
        }
    }

    #[test]
    fn engines_select_analysis_capabilities_and_keep_every_tool() {
        let cases: [(Option<EngineFamily>, bool); 8] = [
            (None, true),
            (Some(EngineFamily::Unknown), true),
            (Some(EngineFamily::Custom("native".into())), true),
            (Some(EngineFamily::DotNet), false),
            (Some(EngineFamily::UnityMono), true),
            (Some(EngineFamily::UnityIl2Cpp), true),
            (Some(EngineFamily::Unreal), true),
            (Some(EngineFamily::Source), true),
        ];
        for (engine, native) in cases {
            let p = resolve(&inputs(Mode::External, engine.clone()));
            assert_eq!(
                p.re_tools.len(),
                15,
                "engine {:?}: {:?}",
                engine,
                p.re_tools
            );
            assert_eq!(
                p.capabilities.contains(&Capability::AnalysisNative),
                native,
                "native for {:?}",
                engine
            );
            for base in [
                "re_probe",
                "re_inspect",
                "re_search",
                "re_decompile",
                "re_binary_diff",
                "re_evidence",
                "re_evidence_query",
                "re_crash_analyze",
                "re_crash_logs",
                "re_crash_correlate",
                "re_analysis_case",
                "re_analysis_schema",
                "re_analysis_compose",
                "re_analysis_start",
                "re_analysis_collect",
            ] {
                assert!(p.re_tools.contains(&base.to_string()), "{base}");
            }
        }
        assert!(
            resolve(&inputs(Mode::External, Some(EngineFamily::DotNet)))
                .capabilities
                .contains(&Capability::AnalysisDotnet)
        );
        let mono = resolve(&inputs(Mode::External, Some(EngineFamily::UnityMono)));
        assert!(mono.capabilities.contains(&Capability::AnalysisDotnet));
        assert!(mono.capabilities.contains(&Capability::AnalysisNative));
    }

    #[test]
    fn target_kind_hints_fill_in_an_unknown_engine() {
        let mut i = inputs(Mode::External, None);
        i.target_kind = Some(TargetKindHint::DotNet);
        let p = resolve(&i);
        assert_eq!(p.target_kind, TargetKindHint::DotNet);
        assert_eq!(p.re_tools.len(), 15);

        // A named engine wins over the target kind.
        let mut i = inputs(Mode::External, Some(EngineFamily::UnityIl2Cpp));
        i.target_kind = Some(TargetKindHint::DotNet);
        let p = resolve(&i);
        assert_eq!(p.target_kind, TargetKindHint::UnityIl2Cpp);
        assert_eq!(p.re_tools.len(), 15);

        assert_eq!(TargetKindHint::parse("pe"), Some(TargetKindHint::NativePe));
        assert_eq!(
            TargetKindHint::parse("unity_il2cpp"),
            Some(TargetKindHint::UnityIl2Cpp)
        );
        assert_eq!(TargetKindHint::parse("bogus"), None);
    }

    #[test]
    fn menu_visual_and_control_add_capabilities() {
        let plain = resolve(&inputs(Mode::External, None));
        assert!(plain.capabilities.contains(&Capability::OverlayOptional));
        assert!(!plain.capabilities.contains(&Capability::OverlayMenu));
        assert!(!plain.capabilities.contains(&Capability::DesktopCapture));
        assert!(!plain.capabilities.contains(&Capability::DesktopControl));

        let rich = resolve(&ProfileInputs {
            mode: Mode::External,
            engine: None,
            anti_cheat: None,
            preferred_mode: None,
            target_kind: None,
            menu_template: true,
            visual_goal: true,
            allow_control: true,
        });
        assert!(rich.capabilities.contains(&Capability::OverlayMenu));
        assert!(!rich.capabilities.contains(&Capability::OverlayOptional));
        assert!(rich.capabilities.contains(&Capability::DesktopCapture));
        assert!(rich.capabilities.contains(&Capability::DesktopControl));
        let v = view(&rich);
        let ids: Vec<&str> = v
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| i.id.as_str()))
            .collect();
        assert!(ids.contains(&"overlay_menu"));
        assert!(ids.contains(&"desktop_capture"));
        assert!(ids.contains(&"desktop_control"));
        assert_eq!(v.tool_count, 15);
    }

    #[test]
    fn preferred_mode_and_anti_cheat_produce_hints() {
        let mut i = inputs(Mode::External, None);
        i.preferred_mode = Some(Mode::Dma);
        i.anti_cheat = Some(AntiCheatClass::Kernel);
        assert_eq!(suggested_mode(&i), Some(Mode::Dma));
        let p = resolve(&i);
        assert_eq!(p.anti_cheat, AntiCheatClass::Kernel);
        assert!(p.notes.iter().any(|n| n.contains("kernel")));
        assert!(p.notes.iter().any(|n| n.contains("prefers dma mode")));

        let aware = resolve(&ProfileInputs {
            anti_cheat: Some(AntiCheatClass::DmaAware),
            ..ProfileInputs::default()
        });
        assert!(
            aware
                .notes
                .iter()
                .any(|n| n.contains("DMA mode is recommended"))
        );
        let user = resolve(&ProfileInputs {
            anti_cheat: Some(AntiCheatClass::UserMode),
            ..ProfileInputs::default()
        });
        assert!(user.notes.iter().any(|n| n.contains("user-mode")));
    }

    #[test]
    fn prompt_block_is_mode_and_engine_specific_without_vendor_names() {
        let external = resolve(&inputs(Mode::External, Some(EngineFamily::UnityIl2Cpp)));
        let dma = resolve(&inputs(Mode::Dma, Some(EngineFamily::DotNet)));
        let pe = prompt_block(&external);
        let pd = prompt_block(&dma);
        assert!(pe.contains("External mode"));
        assert!(pd.contains("DMA mode"));
        assert!(pe.contains("Unity IL2CPP"));
        assert!(pd.contains("Managed .NET"));
        assert!(pe.contains("Native and managed analysis tools remain available"));
        assert!(pd.contains("Native and managed analysis tools remain available"));
        for text in [&pe, &pd] {
            assert!(!text.contains("REA"), "{text}");
            assert!(text.contains("workbench"));
            assert!(
                text.len() < PROMPT_BUDGET,
                "prompt too long: {}",
                text.len()
            );
        }
        assert_eq!(pe, prompt_block(&external));
        assert_eq!(pd, prompt_block(&dma));
    }

    #[test]
    fn view_groups_carry_labels_and_details() {
        let p = resolve(&inputs(Mode::Dma, Some(EngineFamily::Unreal)));
        let v = view(&p);
        assert_eq!(v.mode, Mode::Dma);
        assert_eq!(v.engine, EngineFamily::Unreal);
        assert_eq!(v.tool_count, 15);
        let group_ids: Vec<&str> = v.groups.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(group_ids, ["analysis", "memory", "build", "extras"]);
        assert!(v.groups[0].items.iter().any(|i| i.id == "analysis_native"));
        assert!(v.groups[1].items.iter().any(|i| i.id == "memory_dma"));
        assert!(v.groups[2].items.iter().any(|i| i.id == "build_dma"));
        assert!(v.hints.iter().any(|h| h.contains("Unreal")));
    }

    #[test]
    fn update_note_is_short_and_names_the_engine_and_anticheat() {
        for engine in [
            EngineFamily::Unknown,
            EngineFamily::DotNet,
            EngineFamily::UnityMono,
            EngineFamily::UnityIl2Cpp,
            EngineFamily::Unreal,
            EngineFamily::Source,
        ] {
            let p = resolve(&ProfileInputs {
                mode: Mode::Dma,
                engine: Some(engine.clone()),
                anti_cheat: Some(AntiCheatClass::Kernel),
                ..ProfileInputs::default()
            });
            let note = update_note(&p);
            assert!(note.starts_with("Tool profile update:"), "{note}");
            assert!(note.contains("dma mode"), "{note}");
            assert!(note.contains(&engine.to_string()), "{note}");
            assert!(note.contains("kernel"), "{note}");
            assert!(note.len() <= 620, "note too long: {}", note.len());
        }
    }

    #[test]
    fn a_mid_run_update_carries_the_engines_rig_acquisition_uncut() {
        use {AntiCheatClass as A, EngineFamily as E};
        let all = [unity_rigs!(), unreal_rigs!(), source_rigs!()];
        let parts = || BONE_ARRAY_SAMPLING.iter().chain([&UNREAL_RIG, &SOURCE_RIG]);
        let cases = [
            (E::Unknown, None),
            (E::DotNet, None),
            (E::Custom("inhouse".into()), None),
            (E::UnityMono, Some(unity_rigs!())),
            (E::UnityIl2Cpp, Some(unity_rigs!())),
            (E::Unreal, Some(unreal_rigs!())),
            (E::Source, Some(source_rigs!())),
        ];
        for mode in MODES {
            for anti_cheat in [A::Unknown, A::None, A::UserMode, A::Kernel, A::DmaAware] {
                for (engine, rigs) in cases.clone() {
                    let p = resolve(&ProfileInputs {
                        anti_cheat: Some(anti_cheat),
                        ..inputs(mode, Some(engine.clone()))
                    });
                    let note = update_note(&p);
                    // The short sampling parts may occur in other engines' wording.
                    let other_rig = match engine {
                        E::Unreal => Some(SOURCE_RIG),
                        E::Source => Some(UNREAL_RIG),
                        _ => None,
                    };
                    if let Some(other_rig) = other_rig {
                        for part in parts() {
                            let expected = *part != other_rig;
                            assert_eq!(note.contains(part), expected, "{part}: {note}");
                        }
                    }
                    assert!(note.len() <= 620, "{}: {note}", note.len());
                    assert!(!note.ends_with("..."), "cut: {note}");
                    let commands = note.find(" Commands: ").unwrap();
                    for text in all {
                        let at = note.find(text);
                        assert_eq!(at.is_some(), rigs == Some(text), "{note}");
                        assert!(at.is_none_or(|at| at < commands), "{note}");
                    }
                }
            }
        }
    }

    #[test]
    fn each_task_phase_has_a_name_and_a_recipe_of_its_own() {
        let mut recipes = BTreeSet::new();
        for phase in TaskPhase::ALL {
            let name = phase.as_str();
            assert_eq!(TaskPhase::parse(name), Some(phase));
            assert_eq!(serde_json::to_value(phase).unwrap(), name);
            let recipe = phase_recipe(phase);
            assert!(recipe.len() <= 400, "{name}: {}", recipe.len());
            assert!(recipes.insert(recipe), "{name}");
            // Only build and live verification tell an executor to build or launch.
            let holds_back = recipe.contains("Do not build or launch")
                || recipe.contains("Do not dump, build, or launch");
            let acts = matches!(phase, TaskPhase::Build | TaskPhase::LiveVerify);
            assert_eq!(holds_back, !acts, "{name}");
        }
        for other in ["", "Build", "verify", "live-verify", "1"] {
            assert_eq!(TaskPhase::parse(other), None, "{other}");
        }
    }

    /// Each part is in `text`, after the one before it.
    fn assert_in_order(text: &str, parts: &[&str]) {
        let mut rest = text;
        for part in parts {
            let at = rest
                .find(part)
                .unwrap_or_else(|| panic!("{part} is missing or out of order: {text}"));
            rest = &rest[at + part.len()..];
        }
    }

    #[test]
    fn every_mode_orders_acquisition_and_game_updates() {
        use EngineFamily as E;
        for mode in MODES {
            for engine in [
                None,
                Some(E::DotNet),
                Some(E::UnityMono),
                Some(E::UnityIl2Cpp),
                Some(E::Unreal),
                Some(E::Source),
            ] {
                let text = prompt_block(&resolve(&inputs(mode, engine)));
                let line = |start: &str| {
                    let mut found = text.lines().filter(|line| line.starts_with(start));
                    let line = found.next().unwrap_or_else(|| panic!("{start}: {text}"));
                    assert!(found.next().is_none(), "{start}: {text}");
                    line
                };
                let sequence = line("- Sequence: ");
                assert_in_order(
                    sequence,
                    &[
                        "identify exact build/session",
                        "`target probe --json`",
                        "`session init`",
                        "-> query/import evidence",
                        "-> discover semantic objects/roles",
                        "-> acquire coherent raw root/bone/camera",
                        "-> validate",
                        "-> `build`",
                        "-> `launch`",
                        "-> `verify number`",
                        "user's live check",
                    ],
                );
                if mode == Mode::Dma {
                    assert!(!sequence.contains("`target start`"), "{sequence}");
                } else {
                    assert_in_order(sequence, &["(`target start`;", "`target probe --json`"]);
                }
                assert_in_order(
                    line("- Game updated: "),
                    &[
                        "`re_binary_diff`",
                        "-> dry-run `db reconcile`",
                        "-> an executor runs `db reconcile --apply`",
                        "-> redo the changed roles in its worklist",
                        "Never blindly reuse",
                    ],
                );
            }
        }
    }

    #[test]
    fn unreal_guidance_orders_pinned_layout_list_then_returned_addresses() {
        let analyze = phase_recipe(TaskPhase::Analyze);
        for mode in MODES {
            let p = resolve(&inputs(mode, Some(EngineFamily::Unreal)));
            let note = update_note(&p);
            for text in [p.notes[0].as_str(), note.as_str(), analyze] {
                assert_in_order(
                    text,
                    &[
                        "build/session",
                        "roles",
                        "mem unreal list",
                        "name",
                        "class",
                        "package",
                        "outer",
                        "mem unreal object|refs",
                        "batch",
                        "unreal_list",
                        "unreal_object",
                    ],
                );
            }
            assert!(p.notes[0].contains("`$<id>.objects[*].address`"));
            assert!(note.contains("batch unreal_list -> unreal_object [*]"));
            assert!(analyze.contains("batch `unreal_list` -> `unreal_object` `[*]`"));
            for text in [p.notes[0].as_str(), analyze] {
                assert!(text.contains("emantic roles: `mem unreal list`"), "{text}");
                assert!(text.contains("on returned addresses"), "{text}");
            }
            // Only commands that exist are named.
            for text in [prompt_block(&p).as_str(), note.as_str(), analyze] {
                assert_eq!(
                    text.matches("mem unreal").count(),
                    text.matches("mem unreal list").count()
                        + text.matches("mem unreal object|refs").count(),
                    "{text}"
                );
            }
            for engine in [None, Some(EngineFamily::Source)] {
                let other = resolve(&inputs(mode, engine));
                for text in [prompt_block(&other), update_note(&other)] {
                    assert!(!text.contains("mem unreal"), "{text}");
                    assert!(!text.contains("unreal_list"), "{text}");
                }
            }
        }
    }

    #[test]
    fn a_profile_never_carries_a_task_phase() {
        for mode in MODES {
            let profile = resolve(&ProfileInputs {
                mode,
                ..ProfileInputs::default()
            });
            let text = prompt_block(&profile);
            for phase in TaskPhase::ALL {
                assert!(!text.contains(phase_recipe(phase)), "{mode}");
            }
        }
    }

    const MODES: [Mode; 3] = [Mode::External, Mode::Internal, Mode::Dma];

    /// The most a prompt block may take with the guidance of a known engine.
    const PROMPT_BUDGET: usize = 3_600;

    const UNREAL_RIG: &str =
        "actor -> mesh -> active ComponentSpaceTransforms + ComponentToWorld -> world bones";
    const SOURCE_RIG: &str = "controller -> pawn scene node -> model state -> world bone array";
    /// What Source and Unreal both require of a rig's samples.
    const BONE_ARRAY_SAMPLING: [&str; 5] = [
        "cached bone topology/links",
        "coherent current root/bone bulk snapshot",
        "camera separate",
        "no draw-time bone walks",
        "discover layouts.",
    ];

    /// The analysis tools every run is offered, whatever is known about its target.
    const STABLE_RE_TOOLS: [&str; 15] = [
        "re_probe",
        "re_inspect",
        "re_search",
        "re_decompile",
        "re_binary_diff",
        "re_evidence",
        "re_evidence_query",
        "re_crash_analyze",
        "re_crash_logs",
        "re_crash_correlate",
        "re_analysis_case",
        "re_analysis_schema",
        "re_analysis_compose",
        "re_analysis_start",
        "re_analysis_collect",
    ];

    fn assert_every_re_tool(p: &ToolProfile) {
        let stable: Vec<&str> = p
            .re_tools
            .iter()
            .map(String::as_str)
            .filter(|name| STABLE_RE_TOOLS.contains(name))
            .collect();
        assert_eq!(stable, STABLE_RE_TOOLS, "{p:?}");
        assert_eq!(p.re_tools, ALL_RE_TOOLS, "{p:?}");
    }

    /// The helper families of a mode. `ce` is left out: it is there only while Cheat Engine
    /// is supported.
    fn assert_helper_families(p: &ToolProfile) {
        let mut expected = vec![
            "payload", "target", "session", "db", "static", "dump", "menu", "build", "launch",
            "verify", "mode", "artifact", "render", "mem",
        ];
        if p.mode == Mode::Dma {
            expected.extend(["dma", "agent"]);
        }
        expected.push("goal");
        let families: Vec<&str> = p
            .helper_commands
            .iter()
            .map(String::as_str)
            .filter(|family| *family != "ce")
            .collect();
        assert_eq!(families, expected, "{p:?}");
    }

    /// What a profile can do apart from the analysis its target prefers.
    fn beyond_analysis(p: &ToolProfile) -> Vec<String> {
        p.capabilities
            .iter()
            .map(|c| serde_json::to_value(c).unwrap().as_str().unwrap().into())
            .filter(|name: &String| !name.starts_with("analysis_"))
            .collect()
    }

    #[test]
    fn stored_unity_guidance_gains_live_inspection() {
        let mut profile = resolve(&inputs(Mode::External, Some(EngineFamily::UnityIl2Cpp)));
        profile.notes = vec!["Unity IL2CPP target. Previously stored guidance.".into()];
        let text = prompt_block(&profile);
        assert!(text.contains("mem unity-gameobjects"), "{text}");
        assert!(text.contains("mem unity-objects"), "{text}");
        assert!(text.contains("mem unity-transform"), "{text}");
    }

    #[test]
    fn a_hinted_engine_changes_only_guidance_in_every_mode() {
        use EngineFamily as E;
        use TargetKindHint as K;
        let unknown = ["Target engine is not known yet.", "`target probe`"];
        let native = ["Native target.", "`re_inspect` PE views"];
        let dotnet = ["Managed .NET target.", "`re_decompile` C#/IL"];
        let mono = ["Unity Mono target.", "`Assembly-CSharp.dll`"];
        let il2cpp = [
            "Unity IL2CPP target.",
            "`dump run ... --engine unity_il2cpp`",
        ];
        let unreal = ["Unreal target.", "`dump run ... --engine unreal`"];
        let custom = || Some(E::Custom("inhouse".into()));
        // The engine, the target kind, the kind they resolve to, and its recipe.
        let cases = [
            (None, None, K::Unknown, unknown),
            (Some(E::Unknown), None, K::Unknown, unknown),
            (custom(), None, K::Unknown, unknown),
            (custom(), Some(K::Unreal), K::NativePe, native),
            (None, Some(K::NativePe), K::NativePe, native),
            (Some(E::Source), None, K::Source, native),
            (None, Some(K::Source), K::Source, native),
            (Some(E::DotNet), None, K::DotNet, dotnet),
            (None, Some(K::DotNet), K::DotNet, dotnet),
            (Some(E::UnityMono), None, K::UnityMono, mono),
            (None, Some(K::UnityMono), K::UnityMono, mono),
            (Some(E::UnityIl2Cpp), None, K::UnityIl2Cpp, il2cpp),
            (None, Some(K::UnityIl2Cpp), K::UnityIl2Cpp, il2cpp),
            (Some(E::Unreal), None, K::Unreal, unreal),
            (None, Some(K::Unreal), K::Unreal, unreal),
        ];
        for mode in MODES {
            for choices in [false, true] {
                let base = ProfileInputs {
                    mode,
                    anti_cheat: choices.then_some(AntiCheatClass::Kernel),
                    preferred_mode: choices.then_some(Mode::Dma),
                    menu_template: choices,
                    visual_goal: choices,
                    allow_control: choices,
                    ..ProfileInputs::default()
                };
                let plain = resolve(&base);
                for (engine, target_kind, kind, recipe) in cases.clone() {
                    let p = resolve(&ProfileInputs {
                        engine: engine.clone(),
                        target_kind,
                        ..base.clone()
                    });
                    assert_every_re_tool(&p);
                    assert_helper_families(&p);
                    assert_eq!(p.engine, engine.unwrap_or_default());
                    assert_eq!(p.target_kind, kind);
                    assert_eq!(p.notes[0], engine_recipe(kind));
                    for part in recipe {
                        assert!(p.notes[0].contains(part), "{part}: {}", p.notes[0]);
                    }
                    assert!(prompt_block(&p).contains(&p.notes[0]));

                    assert_eq!(p.schema, plain.schema);
                    assert_eq!(p.mode, mode);
                    assert_eq!(p.anti_cheat, plain.anti_cheat);
                    assert_eq!(p.helper_commands, plain.helper_commands);
                    assert_eq!(p.notes[1..], plain.notes[1..]);
                    assert_eq!(beyond_analysis(&p), beyond_analysis(&plain));

                    let text = serde_json::to_string(&p).unwrap();
                    assert_eq!(serde_json::from_str::<ToolProfile>(&text).unwrap(), p);
                }
            }
        }
    }

    #[test]
    fn every_profile_gets_the_geometry_note_and_no_new_tools() {
        let steps = [
            "typed objects",
            "one coherent entity/root/bone snapshot",
            "validate raw root/bone agreement",
            "full hierarchy transforms",
            "current camera",
            "existing shared figure/bone-link helpers",
            "Never use fixed height/span",
            "unrelated renderer roots",
            "fake bones over a real rig",
            "mixed root/bone frames",
            "per-bone draw-time reads",
        ];
        let mut rest = GEOMETRY_NOTE;
        for step in steps {
            // Each part is there, in pipeline order.
            let at = rest.find(step).unwrap_or_else(|| panic!("{step}"));
            rest = &rest[at + step.len()..];
        }

        for mode in MODES {
            for engine in [
                None,
                Some(EngineFamily::Custom("inhouse".into())),
                Some(EngineFamily::DotNet),
                Some(EngineFamily::UnityMono),
                Some(EngineFamily::UnityIl2Cpp),
                Some(EngineFamily::Unreal),
                Some(EngineFamily::Source),
            ] {
                for visual_goal in [false, true] {
                    let p = resolve(&ProfileInputs {
                        visual_goal,
                        ..inputs(mode, engine.clone())
                    });
                    let given = p.notes.iter().filter(|n| *n == GEOMETRY_NOTE).count();
                    assert_eq!(given, 1, "{mode} {engine:?} {visual_goal}");
                    assert_eq!(prompt_block(&p).matches(GEOMETRY_NOTE).count(), 1);

                    assert_every_re_tool(&p);
                    assert_helper_families(&p);
                    let mut expected = match mode {
                        Mode::External => vec!["memory_local", "build_external", "launch_local"],
                        Mode::Internal => vec!["memory_local", "build_internal", "launch_local"],
                        Mode::Dma => {
                            vec!["memory_dma", "agent_remote", "build_dma", "launch_remote"]
                        }
                    };
                    expected.extend([
                        "dump_engine",
                        "static_tools",
                        "verify_number",
                        "overlay_optional",
                    ]);
                    if visual_goal {
                        expected.push("desktop_capture");
                    }
                    let mut capabilities = beyond_analysis(&p);
                    capabilities.sort();
                    expected.sort();
                    assert_eq!(capabilities, expected, "{mode} {engine:?} {visual_goal}");
                }
            }
        }
    }

    #[test]
    fn engines_direct_their_own_rig_acquisition_within_the_prompt_budget() {
        use EngineFamily as E;
        let unity = [
            "`mem unity-gameobjects --help`",
            "`mem unity-object|unity-managed --addr <object>`",
            "`mem unity-objects`",
            "`mem unity-transform --addr <transform>`",
            "all ancestor TRS",
            "cached named bones",
            "coherent samples",
            "active camera separately",
            "typed metadata",
            "discover layouts",
        ];
        let [a, b, c, d, e] = BONE_ARRAY_SAMPLING;
        let unreal = [UNREAL_RIG, a, b, c, d, e];
        let source = [SOURCE_RIG, a, b, c, d, e];
        let cases: [(Option<E>, &[&str]); 8] = [
            (None, &[]),
            (Some(E::Unknown), &[]),
            (Some(E::Custom("inhouse".into())), &[]),
            (Some(E::DotNet), &[]),
            (Some(E::UnityMono), &unity),
            (Some(E::UnityIl2Cpp), &unity),
            (Some(E::Unreal), &unreal),
            (Some(E::Source), &source),
        ];
        for mode in MODES {
            for (engine, expected) in cases.clone() {
                let text = prompt_block(&resolve(&inputs(mode, engine.clone())));
                for part in expected {
                    assert!(text.contains(part), "{mode} {engine:?} {part}: {text}");
                }
                // The short sampling parts may occur in other engines' wording.
                for rig in [UNREAL_RIG, SOURCE_RIG] {
                    assert_eq!(
                        text.contains(rig),
                        expected.contains(&rig),
                        "{mode} {engine:?} {rig}: {text}"
                    );
                }
                assert_eq!(text.matches(GEOMETRY_NOTE).count(), 1);
                assert!(
                    text.len() < PROMPT_BUDGET,
                    "{mode} {engine:?}: {}",
                    text.len()
                );
            }
        }
        // A native target of no known engine gets no engine's rig instructions.
        let native = resolve(&ProfileInputs {
            target_kind: Some(TargetKindHint::NativePe),
            ..ProfileInputs::default()
        });
        for text in [prompt_block(&native), update_note(&native)] {
            assert!(!text.contains("Rigs:"), "{text}");
            for part in unreal.iter().chain(&source) {
                assert!(!text.contains(part), "{part}: {text}");
            }
        }
    }

    /// A current profile of `mode`, read back with `helpers` stored as its helper list.
    fn read_with_helpers(mode: Mode, helpers: &[String]) -> ToolProfile {
        let mut stored = serde_json::to_value(resolve(&inputs(mode, None))).unwrap();
        stored["helper_commands"] = serde_json::json!(helpers);
        serde_json::from_value(stored).unwrap()
    }

    #[test]
    fn every_mode_resolves_the_artifact_and_render_helpers() {
        for mode in MODES {
            let p = resolve(&inputs(mode, None));
            for family in ["artifact", "render"] {
                let given = p.helper_commands.iter().filter(|f| *f == family).count();
                assert_eq!(given, 1, "{mode} {family}");
            }
        }
    }

    #[test]
    fn a_complete_stored_helper_list_gains_the_added_helpers() {
        for mode in MODES {
            let current = resolve(&inputs(mode, None));
            let mut helpers = current.helper_commands.clone();
            helpers.retain(|f| f != "artifact" && f != "render");
            assert_eq!(helpers.len(), current.helper_commands.len() - 2, "{mode}");
            assert_eq!(read_with_helpers(mode, &helpers), current, "{mode}");

            // Also when it still holds the retired family.
            helpers.push("ce".into());
            let read = read_with_helpers(mode, &helpers);
            assert_eq!(read.helper_commands, current.helper_commands, "{mode}");

            // One family short of complete is a choice, and is kept as stored.
            helpers.retain(|f| f != "ce" && f != "menu");
            let read = read_with_helpers(mode, &helpers);
            assert_eq!(read.helper_commands, helpers, "{mode}");
        }
    }

    #[test]
    fn a_reduced_stored_helper_list_only_loses_the_retired_helper() {
        for mode in MODES {
            let helpers = ["target", "ce", "build"].map(String::from);
            let read = read_with_helpers(mode, &helpers);
            assert_eq!(read.helper_commands, ["target", "build"], "{mode}");
        }
    }

    #[test]
    fn a_profile_stored_with_fewer_tools_still_reads_and_resolves_to_all_of_them() {
        // The engine and target kind as stored, with the older spelling of .NET.
        for (engine, kind, parsed) in [
            ("unknown", "unknown", EngineFamily::Unknown),
            ("dot_net", "dot_net", EngineFamily::DotNet),
            ("dotnet", "dotnet", EngineFamily::DotNet),
            ("unity_mono", "unity_mono", EngineFamily::UnityMono),
            ("unity_il2cpp", "unity_il2_cpp", EngineFamily::UnityIl2Cpp),
            ("unreal", "unreal", EngineFamily::Unreal),
            ("source", "source", EngineFamily::Source),
        ] {
            for mode in MODES {
                let stored = serde_json::json!({
                    "schema": 1,
                    "mode": mode.to_string(),
                    "engine": engine,
                    "anti_cheat": "user_mode",
                    "target_kind": kind,
                    "capabilities": ["analysis_crash", "static_tools", "verify_number"],
                    "re_tools": ["re_probe", "re_inspect", "re_evidence"],
                    "helper_commands": ["target", "session", "build"],
                    "notes": ["A stored note."],
                });
                let old: ToolProfile = serde_json::from_value(stored).unwrap();
                assert_eq!(old.mode, mode);
                assert_eq!(old.engine, parsed);
                assert_eq!(old.target_kind, TargetKindHint::from_engine(parsed.clone()));
                assert_eq!(old.re_tools, ["re_probe", "re_inspect", "re_evidence"]);
                assert_eq!(old.helper_commands, ["target", "session", "build"]);
                assert_eq!(old.notes, ["A stored note."]);
                assert_eq!(prompt_block(&old).matches(GEOMETRY_NOTE).count(), 1);
                let text = serde_json::to_string(&old).unwrap();
                assert_eq!(serde_json::from_str::<ToolProfile>(&text).unwrap(), old);

                let now = resolve(&ProfileInputs {
                    mode: old.mode,
                    engine: Some(old.engine.clone()),
                    anti_cheat: Some(old.anti_cheat),
                    target_kind: Some(old.target_kind),
                    ..ProfileInputs::default()
                });
                assert_every_re_tool(&now);
                assert_helper_families(&now);
                assert_eq!(now.engine, old.engine);
                assert_eq!(now.target_kind, old.target_kind);
                assert_eq!(now.notes[0], engine_recipe(old.target_kind));
            }
        }
    }
}
