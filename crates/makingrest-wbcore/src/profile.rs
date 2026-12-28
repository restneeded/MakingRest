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
    AnalysisCallGraph,
    AnalysisCrash,
    DumpEngine,
    StaticTools,
    MemoryLocal,
    MemoryCeBridge,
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
        let re_tools = without(stored.re_tools, RETIRED_RE_TOOL, &current.re_tools);
        let helper_commands = without(
            stored.helper_commands,
            RETIRED_HELPER,
            &current.helper_commands,
        );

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
pub const ALL_RE_TOOLS: [&str; 9] = [
    "re_probe",
    "re_inspect",
    "re_search",
    "re_decompile",
    "re_trace",
    "re_evidence",
    "re_crash_analyze",
    "re_crash_logs",
    "re_crash_correlate",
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
            capabilities.insert(Capability::AnalysisCallGraph);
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
            capabilities.insert(Capability::AnalysisCallGraph);
        }
    }

    let mut helper: Vec<&str> = vec![
        "payload", "target", "session", "db", "static", "dump", "menu", "build", "launch",
        "verify", "mode",
    ];
    match inputs.mode {
        Mode::External => {
            capabilities.insert(Capability::MemoryLocal);
            capabilities.insert(Capability::MemoryCeBridge);
            capabilities.insert(Capability::BuildExternal);
            capabilities.insert(Capability::LaunchLocal);
            helper.extend(["mem", "ce", "goal"]);
        }
        Mode::Internal => {
            capabilities.insert(Capability::MemoryLocal);
            capabilities.insert(Capability::MemoryCeBridge);
            capabilities.insert(Capability::BuildInternal);
            capabilities.insert(Capability::LaunchLocal);
            helper.extend(["mem", "ce", "goal"]);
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
            "Analyze phase: look in the database first (`db brief`, `db find`), then use `re_inspect`, `re_search`, `re_decompile`, and `static` for what it lacks. Keep findings with `re_evidence`, and say which are confirmed and which are inferred. Do not build or launch."
        }
        TaskPhase::Build => {
            "Build phase: make the change, then run `build` for this run's mode and fix what it reports until it succeeds. Report the artifact's path. Do not launch it: live verification is a task of its own."
        }
        TaskPhase::LiveVerify => {
            "Live verification phase: `launch` the existing build the way this run's mode says, then compare real values with `verify number`. Report what was measured, failures included; a successful build or launch is not proof. Do not change the source or rebuild unless the task says so."
        }
    }
}

fn engine_recipe(kind: TargetKindHint) -> &'static str {
    match kind {
        TargetKindHint::Unknown => {
            "Target engine is not known yet. Use `re_probe` and `target probe`, then `session init`; `dump` works best once the engine is known."
        }
        TargetKindHint::NativePe | TargetKindHint::Source => {
            "Native target. Use `re_inspect` PE views, `re_search`, `re_decompile` (Ghidra C + capstone assembly), `re_trace` call graph/path/feature, `static`, and `dump import` for engine dumps."
        }
        TargetKindHint::DotNet => {
            "Managed .NET target. Use `re_inspect` views `types`/`native`, `re_decompile` C#/IL, `re_search` symbols, and optional `dump import`."
        }
        TargetKindHint::UnityMono => {
            "Unity Mono target. Inspect `Assembly-CSharp.dll` through dnSpyEx (`types`/`native`/C#), use `re_probe` for the Unity note, and `dump import --file <game>_Data/Managed/Assembly-CSharp.dll` to store its classes and field offsets."
        }
        TargetKindHint::UnityIl2Cpp => {
            "Unity IL2CPP target. `re_probe` `GameAssembly.dll`; `dump run ... --engine unity_il2cpp` (Zircon) or import Il2CppDumper output with `dump import --engine unity_il2cpp`."
        }
        TargetKindHint::Unreal => {
            "Unreal target. Use `re_probe`/`re_trace`, then `dump run ... --engine unreal` (Zircon) or import Dumper-7/UE4SS output with `dump import --engine unreal`."
        }
    }
}

fn build_notes(
    inputs: &ProfileInputs,
    _engine: &EngineFamily,
    anti_cheat: AntiCheatClass,
    kind: TargetKindHint,
) -> Vec<String> {
    let mut notes = vec![engine_recipe(kind).to_string()];
    match inputs.mode {
        Mode::External => notes.push(
            "External build: `build` -> EXE, then `launch`; prefer rendering through a third-party ImGui host, with the standalone click-through overlay as the fallback. Reads use `mem --root auto|process|ce|driver`; CE bridge commands: `ce status|start|script|stop`, `mem trace-writer`."
                .into(),
        ),
        Mode::Internal => notes.push(
            "Internal build: `build` -> DLL plus loader; `launch` starts the loader. Rendering belongs in the game's frame callback. Reads use `mem --root auto|process|ce|driver`; CE bridge commands: `ce status|start|script|stop`, `mem trace-writer`."
                .into(),
        ),
        Mode::Dma => notes.push(
            "DMA build: `build` -> DMA EXE; `launch --remote` and `verify number --remote` use the paired agent (capture/HID fallback when remote verify is unavailable). Reads use `mem --root dma --dma-root <MemProcFS>`; `dma probe` and `agent status|probe|pair|copy|approve|unpair`. The overlay may render independently on this machine."
                .into(),
        ),
    }
    match anti_cheat {
        AntiCheatClass::Kernel => {
            notes.push("Anti-cheat is kernel: prefer driver/CE short-lived reads or DMA.".into())
        }
        AntiCheatClass::DmaAware => {
            notes.push("Anti-cheat is DMA-aware: DMA mode is recommended.".into())
        }
        AntiCheatClass::UserMode => {
            notes.push("Anti-cheat is user-mode: process or CE reads are acceptable.".into())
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
            label: "Ghidra native".into(),
            detail: "Function index, decompile, xrefs, capstone assembly".into(),
        });
    }
    if c.contains(&Capability::AnalysisDotnet) {
        analysis.push(ProfileItem {
            id: "analysis_dotnet".into(),
            label: "dnSpyEx .NET".into(),
            detail: "Types, member signatures, C# and IL".into(),
        });
    }
    if c.contains(&Capability::AnalysisCallGraph) {
        analysis.push(ProfileItem {
            id: "analysis_call_graph".into(),
            label: "Call graph".into(),
            detail: "re_trace call graph, path, and feature search".into(),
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
            detail: "mem roots auto, process, ce, driver".into(),
        });
    }
    if c.contains(&Capability::MemoryCeBridge) {
        memory.push(ProfileItem {
            id: "memory_ce_bridge".into(),
            label: "CE bridge".into(),
            detail: "ce status/start/script/stop and mem trace-writer".into(),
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
const PROVIDER_WORKFLOW: &str = "- Memory providers: `backend status` shows saved state and `backend probe` tests a read; a planner runs only these and delegates `backend select` (saves a choice, proves nothing) and `backend start` (opens and tests it) to an executor. A failed provider is reported, never silently replaced. `configured_bridge` exists only if the user configured it; never assume a driver. Use a configured provider that works before suggesting DMA, whatever the anti-cheat. If none works, say so and continue static work.\n";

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
        TargetKindHint::NativePe | TargetKindHint::Source => {
            "Use re_inspect PE views, re_search, re_decompile (Ghidra C + capstone assembly), and re_trace call graph/path/feature."
        }
        TargetKindHint::DotNet => {
            "For this managed target, prefer re_inspect view=types|native and re_decompile C#/IL by Type.Method; native analysis remains available for accompanying binaries."
        }
        TargetKindHint::UnityMono => {
            "Inspect Assembly-CSharp.dll through dnSpyEx (view=types|native, re_decompile C#/IL by Type.Method); use dump import --file <game>_Data/Managed/Assembly-CSharp.dll to store its classes and field offsets."
        }
        TargetKindHint::UnityIl2Cpp => {
            "Probe GameAssembly.dll; use re_trace for call graphs and dump run --engine unity_il2cpp (Zircon) or import Il2CppDumper output."
        }
        TargetKindHint::Unreal => {
            "Use re_trace for call graphs and dump run --engine unreal (Zircon) or import Dumper-7/UE4SS output."
        }
    };
    let extra = match profile.anti_cheat {
        AntiCheatClass::Kernel => {
            " Anti-cheat is kernel: prefer driver/CE short-lived or DMA reads."
        }
        AntiCheatClass::DmaAware => " Anti-cheat is DMA-aware: DMA mode is recommended.",
        AntiCheatClass::UserMode => " Anti-cheat is user-mode: process/CE reads are acceptable.",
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
        "Game-cheat workbench. The goal is a working cheat, not research: inspect the target, find offsets/layouts on local game binaries, build, launch, and verify. The harness never injects, hooks, or runs inside the game.\n",
    );
    text.push_str("- Follow this sequence: `target probe --json`, `session init`, `db brief` -> discover offsets with `re_search` kind `bytes`, `static` signatures, or `mem` on local game files -> `build` -> `launch` -> `verify number`. Do not stop at planning or research.\n");
    text.push_str("- Use the helper through the `workbench` tool or `$env:MAKINGREST_WB` (never look for tools on PATH). Its commands are listed here and in its schema; no `makingrest-wb --help` detour is needed.\n");
    text.push_str("- Do not use web_search or web_fetch for MakingRest itself, its CLI, or current offsets. Use the local game binaries and saved knowledge first; external offset databases are only a fallback when local discovery fails.\n");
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
    text.push_str("- Save every address, signature, struct, and field with its source through the helper; a fact without a source is not knowledge.\n");
    text.push_str("- Read by module+RVA where possible so ASLR and relaunches resolve the same place. Use `mem ptr` for pointer chains and `mem struct` for a layout instead of guessing offsets.\n");
    text.push_str("- Verify numeric results with `makingrest-wb verify number` (it polls the screen), and revert through the configured action if the check fails.\n");
    text.push_str(
        "- Native and managed analysis tools remain available throughout the run; target detection narrows guidance, not the offered schema.\n",
    );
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
            assert!(p.capabilities.contains(&Capability::MemoryCeBridge));
            assert!(p.helper_commands.contains(&"ce".to_string()));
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
        assert!(!dma.capabilities.contains(&Capability::MemoryCeBridge));
        assert!(!dma.helper_commands.contains(&"ce".to_string()));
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
    fn engines_select_analysis_capabilities_and_tool_counts() {
        let cases: [(Option<EngineFamily>, usize, bool, bool); 8] = [
            (None, 9, true, true),
            (Some(EngineFamily::Unknown), 9, true, true),
            (Some(EngineFamily::Custom("native".into())), 9, true, true),
            (Some(EngineFamily::DotNet), 9, false, false),
            (Some(EngineFamily::UnityMono), 9, true, false),
            (Some(EngineFamily::UnityIl2Cpp), 9, true, true),
            (Some(EngineFamily::Unreal), 9, true, true),
            (Some(EngineFamily::Source), 9, true, true),
        ];
        for (engine, count, native, callgraph) in cases {
            let p = resolve(&inputs(Mode::External, engine.clone()));
            assert_eq!(
                p.re_tools.len(),
                count,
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
            assert_eq!(
                p.capabilities.contains(&Capability::AnalysisCallGraph),
                callgraph,
                "callgraph for {:?}",
                engine
            );
            assert!(
                p.re_tools.contains(&"re_trace".to_string()),
                "stable schema for {:?}",
                engine
            );
            for base in [
                "re_probe",
                "re_inspect",
                "re_search",
                "re_decompile",
                "re_evidence",
                "re_crash_analyze",
                "re_crash_logs",
                "re_crash_correlate",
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
        assert_eq!(p.re_tools.len(), 9);

        // A named engine wins over the target kind.
        let mut i = inputs(Mode::External, Some(EngineFamily::UnityIl2Cpp));
        i.target_kind = Some(TargetKindHint::DotNet);
        let p = resolve(&i);
        assert_eq!(p.target_kind, TargetKindHint::UnityIl2Cpp);
        assert_eq!(p.re_tools.len(), 9);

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
        assert_eq!(v.tool_count, 9);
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
            assert!(text.len() < 3_200, "prompt too long: {}", text.len());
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
        assert_eq!(v.tool_count, 9);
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

    /// The analysis tools every run is offered, whatever is known about its target.
    const STABLE_RE_TOOLS: [&str; 8] = [
        "re_probe",
        "re_inspect",
        "re_search",
        "re_decompile",
        "re_evidence",
        "re_crash_analyze",
        "re_crash_logs",
        "re_crash_correlate",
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
            "verify", "mode", "mem",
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
