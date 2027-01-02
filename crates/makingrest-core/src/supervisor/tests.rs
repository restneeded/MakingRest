use super::*;
use crate::eventlog::InMemoryEventLog;
use makingrest_models::{FakeModel, FakeStep};
use std::cell::Cell;
use std::path::PathBuf;

mod child_facts;
mod diagnostics_events;
mod restmemory_diagnostics;
mod restmemory_reuse;
mod restmemory_share;
mod signature_carry;

thread_local! {
    /// How often this test's thread built the stable prompt text.
    pub(super) static STABLE_BUILDS: Cell<usize> = const { Cell::new(0) };
    /// How often it read a game and rendered its brief.
    pub(super) static BRIEF_RENDERS: Cell<usize> = const { Cell::new(0) };
}

/// What `f` returns, and how much it added to `counter`.
fn counted<T>(
    counter: &'static std::thread::LocalKey<Cell<usize>>,
    f: impl FnOnce() -> T,
) -> (T, usize) {
    let before = counter.get();
    let out = f();
    (out, counter.get() - before)
}

/// The choices of a run that is only constructed, never started.
struct Setup {
    workdir: PathBuf,
    goal: String,
    settings: SupervisorSettings,
    planner: bool,
    /// The planner's executor, or the executor's own model, keeps its refusals.
    guarded: bool,
    launcher: bool,
    asks_planner: bool,
    desktop: Option<DesktopSession>,
    /// The state it starts from, as a resume or an executor's seed gives it.
    state: RunState,
    resumed: bool,
}

impl Setup {
    fn new(workdir: &Path) -> Self {
        Self {
            workdir: workdir.to_path_buf(),
            goal: "say hello".into(),
            settings: settings(),
            planner: false,
            guarded: false,
            launcher: false,
            asks_planner: false,
            desktop: None,
            state: RunState::default(),
            resumed: false,
        }
    }

    /// Constructs the run on `h`'s stores and hands it to `f`.
    fn with<T>(mut self, h: &mut Harness, f: impl FnOnce(&mut Supervisor) -> T) -> T {
        let ctx = ToolContext::new(self.workdir);
        let launcher = FakeLauncher {
            writes: Vec::new(),
            logs: PathBuf::new(),
            launched: Default::default(),
        };
        let (mut model, mut executor, mut planner) =
            (script(json!([])), script(json!([])), script(json!([])));
        if self.guarded {
            // A guarded planner is no reason for the guidance, only its executor is.
            (model, executor) = if self.planner {
                (model, executor.guarded())
            } else {
                (model.guarded(), executor)
            };
        }
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: self.desktop.as_mut(),
            judge: None,
            reflector: None,
            stop: None,
            executor: if self.planner {
                Some(&mut executor)
            } else {
                None
            },
            planner: if self.asks_planner {
                Some(&mut planner)
            } else {
                None
            },
            launcher: if self.launcher { Some(&launcher) } else { None },
        };
        f(&mut Supervisor::new(
            services,
            "run-1",
            GoalContract::new(self.goal, 5, 60),
            self.settings,
            self.state,
            self.resumed,
        ))
    }

    /// The system prompt, and how often its stable part was built for it.
    fn prompt(self, h: &mut Harness) -> (String, usize) {
        counted(&STABLE_BUILDS, || self.with(h, |sup| sup.system.text()))
    }
}

fn desktop_of(dir: &Path, change: impl FnOnce(&mut DesktopSettings)) -> DesktopSession {
    let mut settings = desktop_settings();
    change(&mut settings);
    DesktopSession::new(
        Box::new(makingrest_control::FakeDesktop::new(Vec::new())),
        settings,
        StopSignal::new(),
        dir.join("screens"),
        dir,
        true,
    )
}

/// A stored game with one confirmed fact. Returns its id and target hash.
fn game_with_a_fact(h: &mut Harness) -> (String, String) {
    let hash = "ab".repeat(32);
    let id = h
        .memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    note_offset(h, &hash, "Player.hp", "+0x10 f32");
    (id, hash)
}

fn note_offset(h: &mut Harness, hash: &str, key: &str, value: &str) {
    h.memory
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: hash,
            kind: makingrest_memory::ReFactKind::Offset,
            key,
            value,
            status: makingrest_memory::ReStatus::Confirmed,
            evidence_id: Some("ev_1"),
            run_id: None,
        })
        .unwrap();
}

#[test]
fn constructing_the_same_run_again_reuses_its_stable_prompt_and_profile() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    for planner in [true, false] {
        let setup = |workbench_dir: &str, goal: &str| {
            let mut setup = Setup::new(&dir);
            setup.planner = planner;
            setup.launcher = planner;
            setup.asks_planner = !planner;
            setup.desktop = Some(desktop_of(&dir, |_| {}));
            setup.goal = goal.into();
            setup.settings.workbench = Some(makingrest_wbcore::WorkbenchSettings {
                workbench_dir: Some(workbench_dir.into()),
                ..Default::default()
            });
            setup
        };
        let read = |sup: &mut Supervisor| (sup.system.text(), sup.state.tool_profile.clone());
        let (first, built) = counted(&STABLE_BUILDS, || setup("run-a", "one").with(&mut h, read));
        assert_eq!(built, 1);
        assert!(first.1.is_some(), "a fresh run starts with a profile");
        // Another run has its own workbench folder and its own task, and neither is in
        // the stable text.
        let (again, built) = counted(&STABLE_BUILDS, || setup("run-b", "two").with(&mut h, read));
        assert_eq!(built, 0, "nothing was built or resolved again");
        assert_eq!(again, first);
    }
}

#[test]
fn a_plainly_declared_engine_fills_an_unknown_profile() {
    use makingrest_wbcore::{EngineFamily, ProfileInputs, TargetKindHint, resolve};
    let unknown = resolve(&ProfileInputs::default());
    let il2cpp = (EngineFamily::UnityIl2Cpp, TargetKindHint::UnityIl2Cpp);
    let mono = (EngineFamily::UnityMono, TargetKindHint::UnityMono);
    let unreal = (EngineFamily::Unreal, TargetKindHint::Unreal);
    let dotnet = (EngineFamily::DotNet, TargetKindHint::DotNet);
    let source = (EngineFamily::Source, TargetKindHint::Source);
    for (text, (engine, target_kind)) in [
        ("engine: unity_il2cpp", &il2cpp),
        ("Engine = IL2CPP", &il2cpp),
        ("**Engine:** Unity IL2CPP", &il2cpp),
        ("- Game engine: `unity-il2cpp`, anti-cheat: EAC", &il2cpp),
        ("{\"engine\": \"unity_il2cpp\", \"mode\": \"dma\"}", &il2cpp),
        (
            "mode: not dma\nengine: unity_il2cpp\nanti-cheat: none",
            &il2cpp,
        ),
        ("engine: unity_mono", &mono),
        ("engine: mono", &mono),
        ("target engine: Unreal Engine 5.3", &unreal),
        ("engine: ue5", &unreal),
        ("engine: UE4.27", &unreal),
        ("engine: .NET", &dotnet),
        ("engine: dotnet", &dotnet),
        ("engine: Source Engine", &source),
        ("Unity IL2CPP game", &il2cpp),
        (
            "Repair the ESP for this Unity IL2CPP game with EAC.",
            &il2cpp,
        ),
        ("Show other players in the Unity IL2CPP game Demo.", &il2cpp),
        ("Unity 2021.3 IL2CPP game. Do not inject.", &il2cpp),
        ("IL2CPP game", &il2cpp),
        ("Unity Mono game", &mono),
        ("Unreal Engine game", &unreal),
        ("An Unreal game, protected by EAC", &unreal),
        ("UE5 game", &unreal),
        (".NET game", &dotnet),
        // Declarations that agree, a less exact one, and a denial of another engine.
        ("Unity IL2CPP game.\nengine: unity_il2cpp", &il2cpp),
        ("Unity game. engine: il2cpp", &il2cpp),
        ("engine: unknown\nUnity IL2CPP game", &il2cpp),
        ("This is not an Unreal Engine game. Engine: il2cpp", &il2cpp),
    ] {
        let merged = prompting::with_declared_engine(&unknown, text)
            .unwrap_or_else(|| panic!("nothing declared: {text}"));
        assert_eq!(&merged.engine, engine, "{text}");
        assert_eq!(&merged.target_kind, target_kind, "{text}");
    }
}

#[test]
fn text_that_does_not_plainly_declare_one_engine_changes_nothing() {
    let unknown = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs::default());
    for text in [
        "",
        "say hello",
        // File names, paths, and bare mentions.
        "GameAssembly.dll",
        "Inspect GameAssembly.dll and global-metadata.dat",
        "engine: GameAssembly.dll",
        "engine: unity_il2cpp.dll",
        "UnrealEngine.dll",
        "Unreal Engine game.exe",
        "D:\\work\\unity_il2cpp\\game",
        "my-unity-il2cpp-game",
        "Unity IL2CPP",
        "dump run --engine unity_il2cpp",
        "Read the Unreal Engine game docs",
        "Unreal Engine games",
        "an open source engine game",
        "a mono game",
        "search engine: unreal",
        // Unity alone does not say which backend.
        "engine: unity",
        "Unity game",
        "engine: unknown",
        "engine: godot",
        "engine:",
        // Denials.
        "not a Unity IL2CPP game",
        "This isn't an Unreal Engine game",
        "This isn’t an Unreal Engine game",
        "This is not\na Unity IL2CPP game",
        "a non-Unity IL2CPP game",
        "engine: not unreal",
        "engine: unreal, not confirmed",
        "The Unity IL2CPP game is not the target",
        "engine: il2cpp. This is not a Unity IL2CPP game.",
        // Comparisons, guesses, and questions.
        "like a Unity IL2CPP game",
        "Works better than an Unreal Engine game",
        "Compare it with the Unreal Engine game",
        "Unity IL2CPP vs. Unreal Engine game",
        "engine == unreal",
        "engine != unreal",
        "If it is a Unity IL2CPP game, dump it",
        "probably an Unreal Engine game",
        "engine: unreal (maybe)",
        "engine: unreal?",
        "Is this an Unreal Engine game?",
        "e.g. an Unreal Engine game",
        "another Unity IL2CPP game",
        // Declarations that disagree.
        "engine: unity_il2cpp\nengine: unreal",
        "engine: unity_il2cpp or unreal",
        "engine: unreal, unity_il2cpp",
        "engine: godot\nUnreal Engine game",
        "Unity IL2CPP game. Unreal Engine game.",
        "Unity Mono game. engine: il2cpp",
        "Unity game. engine: unreal",
        "Unity IL2CPP and Unreal Engine game",
        "Port the Unreal Engine game to Unity",
    ] {
        assert_eq!(
            prompting::with_declared_engine(&unknown, text),
            None,
            "{text}"
        );
    }
}

#[test]
fn a_declared_engine_never_replaces_a_known_engine_or_target() {
    use makingrest_wbcore::{EngineFamily, ProfileInputs, TargetKindHint, resolve};
    for (engine, target_kind) in [
        (Some(EngineFamily::DotNet), None),
        (Some(EngineFamily::UnityIl2Cpp), None),
        (Some(EngineFamily::Custom("godot".into())), None),
        (None, Some(TargetKindHint::NativePe)),
        (None, Some(TargetKindHint::DotNet)),
    ] {
        let known = resolve(&ProfileInputs {
            engine,
            target_kind,
            ..ProfileInputs::default()
        });
        for text in ["engine: unreal", "Unity IL2CPP game"] {
            assert_eq!(
                prompting::with_declared_engine(&known, text),
                None,
                "{known:?}"
            );
        }
    }
}

#[test]
fn a_declared_engine_keeps_every_other_choice_of_the_profile() {
    use makingrest_wbcore::{AntiCheatClass, EngineFamily, Mode, ProfileInputs, resolve};
    let modes = [Mode::External, Mode::Internal, Mode::Dma];
    for mode in modes {
        for preferred_mode in [None, Some(Mode::External), Some(Mode::Dma)] {
            for anti_cheat in [
                None,
                Some(AntiCheatClass::None),
                Some(AntiCheatClass::UserMode),
                Some(AntiCheatClass::Kernel),
                Some(AntiCheatClass::DmaAware),
            ] {
                for flags in 0..8 {
                    let inputs = ProfileInputs {
                        mode,
                        engine: None,
                        anti_cheat,
                        preferred_mode,
                        target_kind: None,
                        menu_template: flags & 1 != 0,
                        visual_goal: flags & 2 != 0,
                        allow_control: flags & 4 != 0,
                    };
                    let before = resolve(&inputs);
                    let merged =
                        prompting::with_declared_engine(&before, "engine: unity_il2cpp").unwrap();
                    // Just as if the engine had been known from the start.
                    let known = resolve(&ProfileInputs {
                        engine: Some(EngineFamily::UnityIl2Cpp),
                        ..inputs.clone()
                    });
                    assert_eq!(merged, known, "{inputs:?}");
                    assert_eq!(merged.mode, before.mode);
                    assert_eq!(merged.anti_cheat, before.anti_cheat);
                    assert_eq!(merged.capabilities, before.capabilities);
                    assert_eq!(merged.helper_commands, before.helper_commands);
                    assert_eq!(merged.re_tools, before.re_tools);
                    for tool in [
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
                        assert!(merged.re_tools.iter().any(|t| t == tool), "{tool}");
                    }
                }
            }
        }
    }
}

/// Fresh runs whose goal may declare an engine: alone or a planner, without a stored
/// profile or with one that knows everything but the engine.
fn startup_profiles() -> [Option<makingrest_wbcore::ToolProfile>; 2] {
    use makingrest_wbcore::{AntiCheatClass, Mode, ProfileInputs, resolve};
    [
        None,
        Some(resolve(&ProfileInputs {
            mode: Mode::Dma,
            anti_cheat: Some(AntiCheatClass::Kernel),
            preferred_mode: Some(Mode::External),
            menu_template: true,
            visual_goal: true,
            allow_control: true,
            ..ProfileInputs::default()
        })),
    ]
}

fn workbench_with(
    profile: Option<makingrest_wbcore::ToolProfile>,
) -> makingrest_wbcore::WorkbenchSettings {
    makingrest_wbcore::WorkbenchSettings {
        mode: profile.as_ref().map(|p| p.mode).unwrap_or_default(),
        profile,
        ..Default::default()
    }
}

#[test]
fn a_declared_engine_guides_a_fresh_run_from_its_first_request() {
    use makingrest_wbcore::{EngineFamily, TargetKindHint};
    // The first request's system prompt and tools, and the profile the run started with.
    let first = |planner: bool, stored: Option<makingrest_wbcore::ToolProfile>, goal: &str| {
        let mut h = Harness::new();
        h.tools = h
            .tools
            .with_workbench(&makingrest_wbcore::resolve(&Default::default()));
        let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
        let mut executor = script(json!([]));
        let mut s = settings();
        s.workbench = Some(workbench_with(stored));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: if planner { Some(&mut executor) } else { None },
            planner: None,
            launcher: None,
        };
        start_run(
            services,
            "run-1",
            GoalContract::new(goal, 5, 60),
            &[],
            s.clone(),
        )
        .unwrap();
        let started = h.events(EventKind::RunStarted)[0].clone();
        assert_eq!(
            started["settings"]["workbench"],
            serde_json::to_value(&s.workbench).unwrap(),
            "the hint is not stored as a setting"
        );
        assert!(
            !user_texts(&model, 0)
                .join("\n")
                .contains("Tool profile update")
        );
        let request = model.requests()[0].clone();
        (
            request.messages[0].text(),
            request.tools,
            started["profile"].clone(),
        )
    };
    for planner in [false, true] {
        for stored in startup_profiles() {
            let (plain, tools, before) = first(planner, stored.clone(), "Update the cheat.");
            assert!(plain.contains("Target engine is not known yet"), "{plain}");
            assert_eq!(before["engine"], "unknown");
            for (goal, engine, target_kind, recipe) in [
                (
                    "Update the cheat for this Unity IL2CPP game.",
                    EngineFamily::UnityIl2Cpp,
                    TargetKindHint::UnityIl2Cpp,
                    "Unity IL2CPP target.",
                ),
                (
                    "Update the cheat.\nengine: unreal",
                    EngineFamily::Unreal,
                    TargetKindHint::Unreal,
                    "Unreal target.",
                ),
            ] {
                let (system, hinted_tools, profile) = first(planner, stored.clone(), goal);
                assert!(system.contains(recipe), "{system}");
                assert!(
                    !system.contains("Target engine is not known yet"),
                    "{system}"
                );
                assert_eq!(profile["engine"], json!(engine), "{goal}");
                assert_eq!(profile["target_kind"], json!(target_kind), "{goal}");
                assert_eq!(hinted_tools, tools, "the tools do not depend on the hint");
                for kept in [
                    "mode",
                    "anti_cheat",
                    "capabilities",
                    "helper_commands",
                    "re_tools",
                ] {
                    assert_eq!(profile[kept], before[kept], "{kept}");
                }
            }
        }
    }
}

#[test]
fn the_prompt_and_profile_of_a_hinted_run_are_built_from_one_profile() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    for planner in [false, true] {
        for stored in startup_profiles() {
            let mut setup = Setup::new(&dir);
            setup.planner = planner;
            setup.goal = "engine: unity_il2cpp".into();
            setup.settings.workbench = Some(workbench_with(stored));
            let (system, profile, key) = setup.with(&mut h, |sup| {
                (
                    sup.system.text(),
                    sup.state.tool_profile.clone().unwrap(),
                    sup.state.tool_profile_key.clone(),
                )
            });
            let block = makingrest_wbcore::prompt(&workbench_with(Some(profile.clone())));
            assert!(system.contains(&block), "{system}");
            assert_eq!(key, Some(profile_key(&profile)));
        }
    }
}

#[test]
fn a_goal_that_may_not_set_the_engine_leaves_the_start_unchanged() {
    use makingrest_wbcore::{EngineFamily, ProfileInputs, resolve};
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut start = |goal: &str, change: &dyn Fn(&mut Setup)| {
        let mut setup = Setup::new(&dir);
        setup.goal = goal.into();
        setup.settings.workbench = Some(Default::default());
        change(&mut setup);
        setup.with(&mut h, |sup| {
            (
                sup.system.text(),
                sup.state.tool_profile.clone(),
                sup.state.tool_profile_key.clone(),
            )
        })
    };
    let declared = "Update this Unity IL2CPP game.";
    let plain = start("say hello", &|_| {});
    assert_ne!(start(declared, &|_| {}), plain);
    for goal in [
        "Inspect GameAssembly.dll",
        "Unity IL2CPP",
        "This is not a Unity IL2CPP game.",
        "engine: not unreal",
    ] {
        assert_eq!(start(goal, &|_| {}), plain, "{goal}");
    }

    let known = resolve(&ProfileInputs {
        engine: Some(EngineFamily::DotNet),
        ..ProfileInputs::default()
    });
    let carried = known.clone();
    type Change = Box<dyn Fn(&mut Setup)>;
    let changes: Vec<(&str, Change)> = vec![
        (
            "a stored engine",
            Box::new(move |s| s.settings.workbench = Some(workbench_with(Some(known.clone())))),
        ),
        (
            "the workbench is off",
            Box::new(|s| s.settings.workbench.as_mut().unwrap().enabled = false),
        ),
        ("no workbench", Box::new(|s| s.settings.workbench = None)),
        (
            "an executor in its own process",
            Box::new(|s| {
                s.settings.executor_of = Some(ExecutorOf {
                    areas: None,
                    run: "planner".into(),
                    number: 1,
                    planner: None,
                })
            }),
        ),
        ("an executor's planner", Box::new(|s| s.asks_planner = true)),
        (
            "a resume from before profiles",
            Box::new(|s| s.resumed = true),
        ),
        (
            "a resume with a profile",
            Box::new(move |s| {
                s.resumed = true;
                s.state.tool_profile = Some(carried.clone());
            }),
        ),
    ];
    for (name, change) in &changes {
        assert_eq!(
            start(declared, change),
            start("say hello", change),
            "{name}"
        );
    }
}

#[test]
fn resuming_a_run_does_not_read_its_goal_for_an_engine() {
    let mut h = Harness::new();
    let mut s = settings();
    s.workbench = Some(Default::default());
    let mut model = script(writes(1));
    h.start(
        &mut model,
        GoalContract::new("Update this Unreal Engine game.", 1, 600),
        s.clone(),
    );
    assert!(
        model.requests()[0].messages[0]
            .text()
            .contains("Unreal target.")
    );
    // A run from before profiles has only its goal to go by.
    let mut state = h.tasks.run("run-1").unwrap().unwrap().state;
    let fields = state.as_object_mut().unwrap();
    fields.remove("tool_profile").unwrap();
    fields.remove("tool_profile_key").unwrap();
    h.tasks.save_state("run-1", &state).unwrap();
    let system = resumed_system(&mut h, s, writes(1));
    assert!(
        system.contains("Target engine is not known yet"),
        "{system}"
    );
    assert!(!system.contains("Unreal target."), "{system}");
}

/// Resumes the run for the steps in `replies` and returns its system prompt, which has to
/// be the same on every request.
fn resumed_system(h: &mut Harness, settings: SupervisorSettings, replies: Value) -> String {
    let model = resumed_model(h, settings, replies);
    model.requests()[0].messages[0].text()
}

/// `resumed_system`, but returns the model with every request it got.
fn resumed_model(h: &mut Harness, settings: SupervisorSettings, replies: Value) -> FakeModel {
    let steps = replies.as_array().unwrap().len();
    let events = h.log.events().to_vec();
    let mut model = script(replies);
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    resume_run(services, "run-1", &events, settings, Some(10), None).unwrap();
    let requests = model.requests();
    assert!(requests.len() >= steps, "{} requests", requests.len());
    for request in requests {
        assert_eq!(request.messages[0], requests[0].messages[0]);
    }
    model
}

/// The game of `plain_target("demo", "a1")`, stored, and a run on it.
fn routed(h: &mut Harness) -> (String, SupervisorSettings) {
    let target = plain_target("demo", "a1");
    let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
    let game = link.game_id.unwrap();
    let mut s = in_run_dir(h);
    s.workbench = Some(session_workbench(h));
    s.game_id = Some(game.clone());
    (game, s)
}

const ROUTE_LINE: &str = "Preferred route for demo: ";

#[test]
fn a_preferred_route_is_noted_once_until_it_changes() {
    let mut h = Harness::new();
    let (game, s) = routed(&mut h);
    let mut setup = hinted(&h, "engine: unreal");
    setup.settings = s;
    setup.with(&mut h, |sup| {
        let routes = |sup: &Supervisor| -> Vec<String> {
            let notes = sup.pending_notes.iter();
            let notes = notes.filter(|note| note.contains(ROUTE_LINE));
            notes.cloned().collect()
        };
        let choose = |sup: &mut Supervisor, route: &str, why: &str| {
            sup.memory
                .set_route_for_game(&game, "parent", route, why)
                .unwrap();
        };
        // No route: nothing is said, and the state stays as it was.
        sup.follow_target().unwrap();
        let start = (
            sup.state.tool_profile.clone(),
            sup.state.tool_profile_key.clone(),
            sup.state.target_hash.clone(),
        );
        assert_eq!(sup.state.profile_note, None);
        assert!(routes(sup).is_empty());

        choose(sup, "configured_bridge", "the process route\nwas refused");
        for _ in 0..3 {
            sup.follow_target().unwrap();
            let notes = routes(sup);
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert_eq!(sup.state.profile_note.as_ref(), Some(&notes[0]));
            assert!(notes[0].contains("configured_bridge (the process route was refused)"));
            assert!(notes[0].contains("Guidance only"), "{notes:?}");
        }
        // Choosing the same one again is no change.
        choose(sup, "configured_bridge", "");
        sup.follow_target().unwrap();
        assert_eq!(routes(sup).len(), 1);

        choose(sup, "process", "");
        for _ in 0..3 {
            sup.follow_target().unwrap();
            let notes = routes(sup);
            assert_eq!(notes.len(), 2, "{notes:?}");
            assert!(notes[1].contains("demo: process."), "{notes:?}");
            assert_eq!(sup.state.profile_note.as_ref(), Some(&notes[1]));
        }
        let now = (
            sup.state.tool_profile.clone(),
            sup.state.tool_profile_key.clone(),
            sup.state.target_hash.clone(),
        );
        assert_eq!(now, start, "a route is no input of the profile");
        assert_eq!(sup.state.game_id.as_ref(), Some(&game));

        // A change of the profile keeps the route for a reset without saying it again.
        let patch = makingrest_memory::GamePatch {
            engine: Some("dotnet".into()),
            ..Default::default()
        };
        sup.memory.game_update(&game, &patch).unwrap();
        sup.follow_target().unwrap();
        assert_eq!(engine_of(sup), "dotnet");
        assert_eq!(routes(sup).len(), 2);
        let kept = sup.state.profile_note.clone().unwrap();
        assert!(kept.contains(ROUTE_LINE), "{kept}");
        assert!(kept.contains("Tool profile update"), "{kept}");
        let carried = sup.live_carry(memory_glue::CARRY_TOKENS).unwrap().text;
        assert!(carried.contains(ROUTE_LINE), "{carried}");
    });
}

#[test]
fn a_resume_notes_the_preferred_route_once_and_a_compaction_carries_it() {
    for (route, compact) in [(false, false), (true, false), (true, true)] {
        let mut h = Harness::new();
        let (game, s) = routed(&mut h);
        let mut model = script(writes(1));
        let goal = GoalContract::new("engine: unreal", 1, 600);
        h.start(&mut model, goal, s.clone());
        let first = &model.requests()[0];
        if route {
            h.memory
                .set_route_for_game(&game, "parent", "configured_bridge", "it worked")
                .unwrap();
        }
        let mut replies = vec![write("b.txt")];
        if compact {
            replies.push(call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"}),
            ));
        }
        replies.extend([write("c.txt"), write("d.txt")]);
        // The replies end before the run does, so it can be resumed again.
        for _ in 0..2 {
            let resumed = resumed_model(&mut h, s.clone(), json!(replies));
            for (i, request) in resumed.requests().iter().enumerate() {
                assert_eq!(request.messages[0], first.messages[0]);
                assert_eq!(request.tools, first.tools);
                let said = user_texts(&resumed, i).join("\n");
                let times = said.matches(ROUTE_LINE).count();
                assert_eq!(times, usize::from(route), "{route} {compact} {i}: {said}");
            }
        }
        let resets = h.events(EventKind::Compaction).len();
        assert_eq!(resets, if compact { 2 } else { 0 });
        let updates = h.events(EventKind::Memory);
        let updates = updates.iter().filter(|e| e["action"] == "profile");
        assert_eq!(updates.count(), usize::from(route), "{route} {compact}");
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        assert_eq!(state["tool_profile"]["engine"], "unreal");
        assert_eq!(state.get("profile_note").is_some(), route);
    }
}

#[test]
fn a_resumed_prompt_names_the_engine_its_profile_kept() {
    for (goal, engine, recipe) in [
        (
            "Update this Unity IL2CPP game.",
            "unity_il2cpp",
            "Unity IL2CPP target.",
        ),
        (
            "Update this Unreal Engine game.",
            "unreal",
            "Unreal target.",
        ),
    ] {
        for compact in [false, true] {
            let mut h = Harness::new();
            let mut s = in_run_dir(&h);
            s.workbench = Some(session_workbench(&h));
            let mut model = script(writes(1));
            h.start(&mut model, GoalContract::new(goal, 1, 600), s.clone());
            let started = model.requests()[0].messages[0].text();
            assert!(started.contains(recipe), "{started}");
            let mut replies = vec![write("b.txt"), write("c.txt")];
            if compact {
                replies.push(call(
                    "write_file",
                    json!({"path": "rd/compact.request", "content": "1"}),
                ));
            }
            replies.push(write("d.txt"));
            replies.push(call("finish", json!({"summary": "done"})));
            let system = resumed_system(&mut h, s, json!(replies));
            assert_eq!(h.events(EventKind::Compaction).len(), usize::from(compact));
            assert_eq!(system, started);
            let state = h.tasks.run("run-1").unwrap().unwrap().state;
            assert_eq!(state["tool_profile"]["engine"], engine);
        }
    }
}

#[test]
fn a_resumed_prompt_drops_the_engine_of_another_game() {
    let mut h = Harness::new();
    let game = |name: &str, byte: &str| {
        let target = plain_target(name, byte);
        let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
        link.game_id
    };
    let (demo, other) = (game("demo", "a1"), game("other", "b2"));
    let mut s = settings();
    s.workbench = Some(session_workbench(&h));
    s.game_id = demo;
    let goal = GoalContract::new("engine: unreal", 1, 600);
    h.start(&mut script(writes(1)), goal, s.clone());
    s.game_id = other;
    let system = resumed_system(&mut h, s, writes(1));
    assert!(
        system.contains("Target engine is not known yet"),
        "{system}"
    );
    assert!(!system.contains("Unreal target."), "{system}");
}

#[test]
fn a_native_container_does_not_replace_a_declared_engine() {
    for (goal, engine) in [
        ("engine: unity_il2cpp", "unity_il2cpp"),
        ("engine: unity_mono", "unity_mono"),
        ("engine: unreal", "unreal"),
    ] {
        let mut h = Harness::new();
        hinted(&h, goal).with(&mut h, |sup| {
            let start = sup.state.tool_profile.clone();
            let mut target = ReTarget {
                path: "C:\\Games\\demo\\GameAssembly.dll".into(),
                kind: "pe".into(),
                ..plain_target("demo", "a1")
            };
            sup.memory
                .re_upsert_target_linked(&target, Some("run-1"))
                .unwrap();
            for _ in 0..3 {
                sup.follow_target().unwrap();
                assert_eq!(engine_of(sup), engine);
                assert_eq!(sup.state.tool_profile, start);
            }
            let notes = sup.pending_notes.join("\n");
            assert!(!notes.contains("Tool profile update"), "{notes}");
            // The same file found to be managed does say something about the engine.
            target.kind = "dotnet_assembly".into();
            sup.memory
                .re_upsert_target_linked(&target, Some("run-1"))
                .unwrap();
            sup.follow_target().unwrap();
            assert_eq!(engine_of(sup), "unknown");
        });
    }
}

/// A run whose goal may declare an engine, on a workbench that keeps its session in `wb`.
fn hinted(h: &Harness, goal: &str) -> Setup {
    let mut setup = Setup::new(h.dir.path());
    setup.goal = goal.into();
    setup.settings.workbench = Some(session_workbench(h));
    setup
}

fn session_workbench(h: &Harness) -> makingrest_wbcore::WorkbenchSettings {
    makingrest_wbcore::WorkbenchSettings {
        workbench_dir: Some(h.path("wb")),
        ..Default::default()
    }
}

/// A target of its own game that says nothing about the engine.
fn plain_target(name: &str, byte: &str) -> ReTarget {
    ReTarget {
        hash: byte.repeat(32),
        path: format!("C:\\Games\\{name}\\{name}.exe"),
        kind: "elf".into(),
        arch: None,
        size: 10,
    }
}

fn engine_of(sup: &Supervisor) -> String {
    let profile = sup.state.tool_profile.as_ref().unwrap();
    assert_eq!(sup.state.tool_profile_key, Some(profile_key(profile)));
    profile.engine.to_string()
}

#[test]
fn a_declared_engine_survives_refreshes_that_find_no_evidence() {
    for (goal, engine) in [
        ("Update this Unity IL2CPP game.", "unity_il2cpp"),
        ("Update this Unreal Engine game.", "unreal"),
    ] {
        for planner in [false, true] {
            let mut h = Harness::new();
            let mut setup = hinted(&h, goal);
            setup.planner = planner;
            setup.with(&mut h, |sup| {
                let start = sup.state.tool_profile.clone();
                assert_eq!(engine_of(sup), engine);
                sup.follow_target().unwrap();
                sup.follow_target().unwrap();
                assert_eq!(sup.state.tool_profile, start);
                // A session and a first target that do not know the engine either.
                makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External)
                    .save(&sup.ctx.workdir.join("wb/session.json"))
                    .unwrap();
                sup.memory
                    .re_upsert_target_linked(&plain_target("demo", "a1"), Some("run-1"))
                    .unwrap();
                sup.follow_target().unwrap();
                sup.follow_target().unwrap();
                assert_eq!(sup.state.tool_profile, start);
                assert_eq!(sup.state.profile_note, None);
                assert!(sup.state.game_id.is_some());
                let notes = sup.pending_notes.join("\n");
                assert!(!notes.contains("Tool profile update"), "{notes}");
            });
            let game = h.memory.find_game("demo").unwrap().unwrap();
            assert_eq!(game.engine, None, "the hint is not saved as a fact");
        }
    }
}

#[test]
fn discovered_evidence_replaces_a_declared_engine_once() {
    let dotnet_session = |sup: &mut Supervisor| {
        let mut session =
            makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
        session.engine = makingrest_wbcore::Fact::inferred(makingrest_wbcore::EngineFamily::DotNet);
        session
            .save(&sup.ctx.workdir.join("wb/session.json"))
            .unwrap();
    };
    let game_engine = |sup: &mut Supervisor, engine: &str| {
        let game = sup.state.game_id.clone().unwrap();
        let patch = makingrest_memory::GamePatch {
            engine: Some(engine.into()),
            ..Default::default()
        };
        sup.memory.game_update(&game, &patch).unwrap();
    };
    let target_kind = |sup: &mut Supervisor, kind: &str| {
        let target = ReTarget {
            kind: kind.into(),
            ..plain_target("demo", "a1")
        };
        sup.memory
            .re_upsert_target_linked(&target, Some("run-1"))
            .unwrap();
    };
    type Find<'f> = Box<dyn Fn(&mut Supervisor) + 'f>;
    let found: Vec<(&str, Find, &str, &str)> = vec![
        (
            "the game",
            Box::new(|s| game_engine(s, "dotnet")),
            "dotnet",
            "dotnet",
        ),
        ("the session", Box::new(dotnet_session), "dotnet", "dotnet"),
        (
            "the session of a game marked unknown",
            Box::new(|s| {
                game_engine(s, "unknown");
                dotnet_session(s);
            }),
            "dotnet",
            "dotnet",
        ),
        (
            "a managed target",
            Box::new(|s| target_kind(s, "dotnet_assembly")),
            "unknown",
            "dotnet",
        ),
    ];
    for goal in ["engine: unity_il2cpp", "engine: unreal"] {
        for (name, find, engine, kind) in &found {
            let mut h = Harness::new();
            let first = plain_target("demo", "a1");
            let link = h.memory.re_upsert_target_linked(&first, None).unwrap();
            let mut setup = hinted(&h, goal);
            setup.settings.game_id = link.game_id;
            setup.with(&mut h, |sup| {
                sup.follow_target().unwrap();
                assert_ne!(engine_of(sup), "unknown", "{name}");
                find(sup);
                for _ in 0..3 {
                    sup.follow_target().unwrap();
                    assert_eq!(engine_of(sup), *engine, "{name}");
                    let profile = sup.state.tool_profile.as_ref().unwrap();
                    assert_eq!(profile.target_kind.as_str(), *kind, "{name}");
                }
                let notes = sup.pending_notes.join("\n");
                assert_eq!(notes.matches("Tool profile update").count(), 1, "{name}");
            });
        }
    }
}

#[test]
fn a_declared_engine_is_not_carried_to_another_or_an_untracked_game() {
    let native = ReTarget {
        kind: "pe".into(),
        ..plain_target("other", "b2")
    };
    // A file of a kind that is never linked to a game.
    let untracked = ReTarget {
        kind: "binary".into(),
        ..plain_target("loose", "b2")
    };
    for next in [plain_target("other", "b2"), native, untracked] {
        let mut h = Harness::new();
        hinted(&h, "engine: unreal").with(&mut h, |sup| {
            let first = plain_target("demo", "a1");
            sup.memory
                .re_upsert_target_linked(&first, Some("run-1"))
                .unwrap();
            sup.follow_target().unwrap();
            assert_eq!(engine_of(sup), "unreal");
            // The latest target is the one probed last, to the millisecond.
            std::thread::sleep(Duration::from_millis(5));
            sup.memory
                .re_upsert_target_linked(&next, Some("run-1"))
                .unwrap();
            for _ in 0..3 {
                sup.follow_target().unwrap();
                assert_eq!(sup.state.target_hash.as_ref(), Some(&next.hash));
                assert_eq!(engine_of(sup), "unknown", "{}", next.path);
            }
            let notes = sup.pending_notes.join("\n");
            assert_eq!(notes.matches("Tool profile update").count(), 1, "{notes}");
        });
    }
}

/// One native file of a game.
fn game_file(game: &str, file: &str, byte: &str) -> ReTarget {
    ReTarget {
        path: format!("C:\\Games\\{game}\\{file}"),
        kind: "pe".into(),
        ..plain_target(game, byte)
    }
}

#[test]
fn a_declared_engine_stays_across_the_files_of_one_game() {
    for engine in ["unity_il2cpp", "unreal"] {
        let mut h = Harness::new();
        hinted(&h, &format!("engine: {engine}")).with(&mut h, |sup| {
            let start = sup.state.tool_profile.clone();
            // Its program, its library, its program again, and a new build of that.
            for next in [
                game_file("demo", "demo.exe", "a1"),
                game_file("demo", "GameAssembly.dll", "b2"),
                game_file("demo", "demo.exe", "a1"),
                game_file("demo", "demo.exe", "c3"),
            ] {
                std::thread::sleep(Duration::from_millis(5));
                sup.memory
                    .re_upsert_target_linked(&next, Some("run-1"))
                    .unwrap();
                for _ in 0..2 {
                    sup.follow_target().unwrap();
                    assert_eq!(sup.state.target_hash.as_ref(), Some(&next.hash));
                    assert_eq!(engine_of(sup), engine, "{}", next.path);
                    assert_eq!(sup.state.tool_profile, start);
                }
            }
            let notes = sup.pending_notes.join("\n");
            assert!(!notes.contains("Tool profile update"), "{notes}");
            // A managed file of the same game does say something about the engine.
            std::thread::sleep(Duration::from_millis(5));
            let managed = ReTarget {
                kind: "dotnet_assembly".into(),
                ..game_file("demo", "Managed.dll", "d4")
            };
            sup.memory
                .re_upsert_target_linked(&managed, Some("run-1"))
                .unwrap();
            sup.follow_target().unwrap();
            assert_eq!(engine_of(sup), "unknown");
        });
    }
}

#[test]
fn a_resume_on_another_file_keeps_the_engine_only_within_the_game() {
    let library = game_file("demo", "GameAssembly.dll", "b2");
    let other = game_file("other", "other.exe", "b2");
    for (engine, recipe) in [
        ("unity_il2cpp", "Unity IL2CPP target."),
        ("unreal", "Unreal target."),
    ] {
        for (next, none, kept) in [
            (&library, false, true),
            (&other, false, false),
            (&library, true, false),
        ] {
            for compact in [false, true] {
                let mut h = Harness::new();
                let mut s = in_run_dir(&h);
                s.workbench = Some(session_workbench(&h));
                h.memory
                    .re_upsert_target_linked(&game_file("demo", "demo.exe", "a1"), Some("run-1"))
                    .unwrap();
                let goal = GoalContract::new(format!("engine: {engine}"), 1, 600);
                h.start(&mut script(writes(1)), goal, s.clone());
                let state = h.tasks.run("run-1").unwrap().unwrap().state;
                assert_eq!(state["target_hash"], "a1".repeat(32));
                assert_eq!(state["tool_profile"]["engine"], engine);
                // The file looked at changes while the run is stopped.
                std::thread::sleep(Duration::from_millis(5));
                h.memory
                    .re_upsert_target_linked(next, Some("run-1"))
                    .unwrap();
                if none {
                    s.game_id = Some("none".into());
                }
                let mut replies = vec![write("b.txt"), write("c.txt")];
                if compact {
                    replies.push(call(
                        "write_file",
                        json!({"path": "rd/compact.request", "content": "1"}),
                    ));
                }
                replies.push(write("d.txt"));
                replies.push(call("finish", json!({"summary": "done"})));
                let system = resumed_system(&mut h, s, json!(replies));
                assert_eq!(h.events(EventKind::Compaction).len(), usize::from(compact));
                assert_eq!(system.contains(recipe), kept, "{} {none}", next.path);
                let state = h.tasks.run("run-1").unwrap().unwrap().state;
                let left = if kept { engine } else { "unknown" };
                assert_eq!(state["tool_profile"]["engine"], left, "{}", next.path);
            }
        }
    }
}

#[test]
fn a_resume_keeps_a_declared_engine_only_for_the_same_game() {
    for other in [None, Some("other"), Some("none")] {
        let mut h = Harness::new();
        let game = |name: &str, byte: &str| {
            let target = plain_target(name, byte);
            let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
            link.game_id.unwrap()
        };
        let (demo, another) = (game("demo", "a1"), game("other", "b2"));
        let mut s = settings();
        s.workbench = Some(session_workbench(&h));
        s.game_id = Some(demo);
        let mut model = script(writes(1));
        let goal = GoalContract::new("engine: unreal", 1, 600);
        h.start(&mut model, goal, s.clone());
        let engine = |h: &Harness| {
            let state = h.tasks.run("run-1").unwrap().unwrap().state;
            state["tool_profile"]["engine"].clone()
        };
        assert_eq!(engine(&h), "unreal");
        if let Some(name) = other {
            s.game_id = Some(if name == "none" { name.into() } else { another });
        }
        h.try_resume(&mut script(writes(1)), s).unwrap();
        let kept = if other.is_none() { "unreal" } else { "unknown" };
        assert_eq!(engine(&h), kept, "{other:?}");
    }
}

#[test]
fn a_hinted_run_keeps_its_prompt_and_tools_through_steps_and_compaction() {
    let run = |goal: &str, compact: bool| {
        let mut h = Harness::new();
        h.tools = h
            .tools
            .with_workbench(&makingrest_wbcore::resolve(&Default::default()));
        let mut s = in_run_dir(&h);
        s.workbench = Some(session_workbench(&h));
        let second = if compact {
            call(
                "write_file",
                json!({"path": "rd/compact.request", "content": "1"}),
            )
        } else {
            write("b.txt")
        };
        let mut model = script(json!([
            write("a.txt"),
            second,
            write("c.txt"),
            write("d.txt"),
            call("finish", json!({"summary": "done"})),
        ]));
        h.start(&mut model, GoalContract::new(goal, 8, 600), s);
        assert_eq!(h.events(EventKind::Compaction).len(), usize::from(compact));
        let updates = h.events(EventKind::Memory);
        assert!(updates.iter().all(|e| e["action"] != "profile"));
        let requests = model.requests();
        assert_eq!(requests.len(), 5);
        for (i, request) in requests.iter().enumerate() {
            assert_eq!(request.messages[0], requests[0].messages[0]);
            assert_eq!(request.tools, requests[0].tools);
            let said = user_texts(&model, i).join("\n");
            assert!(!said.contains("Tool profile update"), "{said}");
        }
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        (
            requests[0].messages[0].text(),
            requests[0].tools.clone(),
            state["tool_profile"]["engine"].clone(),
        )
    };
    for compact in [false, true] {
        let (_, tools, engine) = run("update the cheat", compact);
        assert_eq!(engine, "unknown");
        for (goal, engine, recipe) in [
            (
                "engine: unity_il2cpp",
                "unity_il2cpp",
                "Unity IL2CPP target.",
            ),
            ("engine: unreal", "unreal", "Unreal target."),
        ] {
            let (system, hinted_tools, kept) = run(goal, compact);
            assert!(system.contains(recipe), "{system}");
            assert_eq!(hinted_tools, tools);
            assert_eq!(kept, engine);
        }
    }
}

/// What each executor of a planner began with, and the planner's own profile at the end.
struct Handed {
    /// The system prompt, the tools, and the profile, in the order they were handed out.
    children: Vec<(String, Vec<ToolSpec>, makingrest_wbcore::ToolProfile)>,
    /// The goal each of them was given.
    goals: Vec<String>,
    parent: makingrest_wbcore::ToolProfile,
    /// Every system prompt and tool list the planner was sent.
    planner: Vec<(String, Vec<ToolSpec>)>,
}

/// Hands `tasks` out from a planner with `goal`: side by side in processes of their own, or
/// one after another with `delegate`. With `resumed` the planner had no profile before and
/// does not read its goal for one. `None` without git.
fn hand_out_tasks(
    goal: &str,
    stored: Option<makingrest_wbcore::ToolProfile>,
    tasks: [&str; 2],
    side_by_side: bool,
    resumed: bool,
) -> Option<Handed> {
    let workbench = workbench_with(stored);
    hand_out_phases(goal, workbench, tasks, [None; 2], side_by_side, resumed)
}

/// `hand_out_tasks` with the `task_phase` each handoff names, if any.
fn hand_out_phases(
    goal: &str,
    workbench: makingrest_wbcore::WorkbenchSettings,
    tasks: [&str; 2],
    phases: [Option<&str>; 2],
    side_by_side: bool,
    resumed: bool,
) -> Option<Handed> {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return None;
    }
    h.tools = h
        .tools
        .with_workbench(&makingrest_wbcore::resolve(&Default::default()));
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    // Everything around the tasks declares an engine too, and none of it counts.
    let mut handoffs: Vec<Value> = tasks
        .iter()
        .zip(["a.txt", "b.txt"])
        .map(|(task, file)| {
            json!({"task": task, "step": 1, "owns": [file],
                "detail": format!("engine: dotnet\n{file} is one of the two fixtures and shares nothing with the other, so write only {file}."),
                "actions": [format!("In {file}, make the only line upper case for this .NET game"), format!("In {file}, end the line with a newline")]})
        })
        .collect();
    for (handoff, phase) in handoffs.iter_mut().zip(phases) {
        if let Some(phase) = phase {
            handoff["task_phase"] = json!(phase);
        }
    }
    let mut replies = vec![call(
        "update_plan",
        json!({"brief": "engine: dotnet\nTwo plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
            {"title": "Fixtures of a .NET game", "detail": "Change a and b."},
        ]}),
    )];
    if side_by_side {
        for task in &mut handoffs {
            task["checks"] = json!(["exit 1"]);
        }
        replies.push(call("delegate_parallel", json!({"tasks": handoffs})));
    } else {
        replies.extend(handoffs.into_iter().map(|task| call("delegate", task)));
    }
    replies.push(call("finish", json!({"summary": "-"})));
    let mut planner = script(Value::Array(replies));
    let mut executor = script(json!([
        call("finish", json!({"summary": "did a"})),
        call("finish", json!({"summary": "did b"})),
    ]));
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.run_dir = Some(state.path().join("run"));
    let contract = GoalContract::new(goal, 20, 600);
    if resumed {
        h.start(&mut script(json!([])), contract.clone(), s.clone());
    }
    s.workbench = Some(workbench);
    let events = h.log.events().to_vec();
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: if side_by_side { Some(&launcher) } else { None },
    };
    if resumed {
        resume_run(services, "run-1", &events, s.clone(), None, None).unwrap();
    } else {
        start_run(services, "run-1", contract, &[], s.clone()).unwrap();
    }
    let profile_of = |run: &str| -> makingrest_wbcore::ToolProfile {
        let state = h.tasks.run(run).unwrap().unwrap().state;
        serde_json::from_value(state["tool_profile"].clone()).unwrap()
    };
    let parent = profile_of("run-1");
    // Each call has folders of its own, which say nothing about the handoffs.
    let folders = [state.path(), h.dir.path()].map(|dir| dir.display().to_string());
    let same_folders = |text: String| {
        folders
            .iter()
            .fold(text, |text, dir| text.replace(dir, "<folder>"))
    };
    let mut goals: Vec<String> = Vec::new();
    let children = if side_by_side {
        let launched = launcher.launched.take();
        goals.extend(launched.iter().map(|l| l.goal.clone()));
        let dir = h.dir.path().to_path_buf();
        launched
            .into_iter()
            .map(|launch| {
                // Its own process builds its run from what the launch carries.
                let profile = launch.profile.clone().unwrap();
                let mut child = Setup::new(&dir);
                child.goal = launch.goal;
                child.settings.workbench = Some(workbench_with(launch.profile));
                child.settings.executor_of = Some(ExecutorOf {
                    areas: None,
                    run: launch.parent_run,
                    number: launch.number,
                    planner: None,
                });
                child.with(&mut h, |sup| {
                    assert_eq!(sup.state.tool_profile.as_ref(), Some(&profile));
                    (same_folders(sup.system.text()), sup.specs.clone(), profile)
                })
            })
            .collect()
    } else {
        let requests = executor.requests();
        assert_eq!(requests.len(), 2, "one reply each");
        for run in ["run-1-x1", "run-1-x2"] {
            goals.push(h.tasks.run(run).unwrap().unwrap().contract.goal);
        }
        requests
            .iter()
            .zip(["run-1-x1", "run-1-x2"])
            .map(|(r, run)| {
                // What it was started with: it may refresh its own before it ends.
                let settings = h.tasks.run(run).unwrap().unwrap().settings;
                let profile = settings["workbench"]["profile"].clone();
                let profile = serde_json::from_value(profile).unwrap();
                (same_folders(r.messages[0].text()), r.tools.clone(), profile)
            })
            .collect()
    };
    let planner = planner
        .requests()
        .iter()
        .map(|r| (same_folders(r.messages[0].text()), r.tools.clone()))
        .collect();
    let handed = Handed {
        children,
        goals,
        parent,
        planner,
    };
    assert_eq!(handed.children.len(), 2);
    Some(handed)
}

const PLAIN_TASKS: [&str; 2] = ["Make a.txt upper case.", "Make b.txt upper case."];

#[test]
fn an_engine_a_task_declares_reaches_that_executor_only() {
    for side_by_side in [false, true] {
        for stored in startup_profiles() {
            let hand_out = |tasks: [&str; 2]| {
                hand_out_tasks("two files", stored.clone(), tasks, side_by_side, false)
            };
            let Some(plain) = hand_out(PLAIN_TASKS) else {
                return;
            };
            // The planner may refresh its own later, so its first handoff shows what it had.
            let had = stored.as_ref().unwrap_or(&plain.parent);
            assert_eq!(&plain.children[0].2, had);
            for (_, _, profile) in &plain.children {
                assert_eq!(profile.engine.to_string(), "unknown");
            }
            for (declared, engine, recipe) in [
                (
                    "for this Unity IL2CPP game.",
                    "unity_il2cpp",
                    "Unity IL2CPP target.",
                ),
                ("now.\nengine: unreal", "unreal", "Unreal target."),
            ] {
                for hinted in [0, 1] {
                    let task = format!("Make {} upper case {declared}", ["a.txt", "b.txt"][hinted]);
                    let mut tasks = PLAIN_TASKS;
                    tasks[hinted] = &task;
                    let handed = hand_out(tasks).unwrap();
                    assert_eq!(handed.parent, plain.parent, "the planner's is its own");
                    let (_, plain_tools, before) = &plain.children[hinted];
                    let (system, tools, profile) = &handed.children[hinted];
                    assert_eq!(profile.engine.to_string(), engine);
                    assert!(system.contains(recipe), "{system}");
                    assert_eq!(tools, plain_tools);
                    assert_eq!(profile.mode, before.mode);
                    assert_eq!(profile.anti_cheat, before.anti_cheat);
                    assert_eq!(profile.capabilities, before.capabilities);
                    assert_eq!(profile.helper_commands, before.helper_commands);
                    assert_eq!(profile.re_tools, before.re_tools);
                    let (_, plain_tools, before) = &plain.children[1 - hinted];
                    let (system, tools, profile) = &handed.children[1 - hinted];
                    assert_eq!(profile, before, "nothing leaks to the other");
                    assert!(
                        system.contains("Target engine is not known yet"),
                        "{system}"
                    );
                    assert_eq!(tools, plain_tools);
                }
            }
        }
    }
}

#[test]
fn a_named_phase_guides_that_executor_only() {
    use makingrest_wbcore::profile::{TaskPhase, phase_recipe};
    use makingrest_wbcore::{Mode, ProfileInputs, resolve};
    let has_recipe = |text: &str| {
        TaskPhase::ALL
            .into_iter()
            .any(|p| text.contains(phase_recipe(p)))
    };
    for side_by_side in [false, true] {
        for mode in [Mode::External, Mode::Internal, Mode::Dma] {
            let workbench = || {
                let mut workbench = workbench_with(Some(resolve(&ProfileInputs {
                    mode,
                    ..ProfileInputs::default()
                })));
                workbench.mode = mode;
                workbench
            };
            // The first task also declares an engine, which the phase leaves alone.
            let tasks = ["Make a.txt upper case. engine: unreal", PLAIN_TASKS[1]];
            let hand_out = |phases| {
                hand_out_phases("two files", workbench(), tasks, phases, side_by_side, false)
            };
            let Some(plain) = hand_out([None; 2]) else {
                return;
            };
            // A handoff that names no phase is what it was before there were any.
            assert!(!plain.goals.iter().any(|goal| has_recipe(goal)));
            for phase in TaskPhase::ALL {
                for named in [0, 1] {
                    let mut phases = [None; 2];
                    phases[named] = Some(phase.as_str());
                    let handed = hand_out(phases).unwrap();
                    let recipe = phase_recipe(phase);
                    let expected = format!("{}\n\n{recipe}", plain.goals[named]);
                    assert_eq!(handed.goals[named], expected);
                    assert_eq!(handed.goals[1 - named], plain.goals[1 - named]);
                    // Prompts with their mode's notes, tools, and profiles stay the same.
                    assert!(handed.children == plain.children, "{phase:?} {mode}");
                    assert_eq!(handed.parent, plain.parent);
                    assert!(handed.planner == plain.planner, "{phase:?} {mode}");
                    // Nor does it read as other work: a visual goal, or steps of a plan.
                    for (goal, before) in handed.goals.iter().zip(&plain.goals) {
                        assert_eq!(delegate::visual_goal(goal), delegate::visual_goal(before));
                        assert_eq!(delegate::goal_actions(goal), delegate::goal_actions(before));
                    }
                }
            }
        }
    }
}

#[test]
fn a_probe_gets_the_probe_guidance_only_with_the_workbench() {
    use makingrest_wbcore::profile::{TaskPhase, phase_recipe};
    for (args, phase) in [
        (json!({"task": "Look around"}), None),
        (
            json!({"task": "Look around", "probe": true}),
            Some(TaskPhase::Probe),
        ),
        (
            json!({"task": "Build it", "task_phase": "build"}),
            Some(TaskPhase::Build),
        ),
    ] {
        let ask = delegate::parse_delegate(&args, 0).unwrap();
        let bare = delegate::executor_goal(&ask.task, "two files", ask.probe);
        for enabled in [None, Some(false), Some(true)] {
            let mut h = Harness::new();
            let mut setup = Setup::new(h.dir.path());
            setup.goal = "two files".into();
            setup.settings.workbench = enabled.map(|enabled| {
                let mut workbench = session_workbench(&h);
                workbench.enabled = enabled;
                workbench
            });
            let goal = setup.with(&mut h, |sup| sup.child_goal(&ask));
            let expected = match phase.filter(|_| enabled == Some(true)) {
                Some(phase) => format!("{bare}\n\n{}", phase_recipe(phase)),
                None => bare.clone(),
            };
            assert_eq!(goal, expected, "{args} {enabled:?}");
        }
    }
}

#[test]
fn a_resumed_executor_keeps_the_guidance_of_its_phase() {
    use makingrest_wbcore::profile::{TaskPhase, phase_recipe};
    for phase in TaskPhase::ALL {
        let recipe = phase_recipe(phase);
        let task = delegate::executor_goal("Work on a.txt", "two files", false);
        let contract = GoalContract::new(format!("{task}\n\n{recipe}"), 8, 600);
        let stored = serde_json::to_string(&contract).unwrap();
        let contract: GoalContract = serde_json::from_str(&stored).unwrap();
        let mut h = Harness::new();
        let mut s = in_run_dir(&h);
        s.workbench = Some(session_workbench(&h));
        s.executor_of = Some(ExecutorOf {
            areas: None,
            run: "run-0".into(),
            number: 1,
            planner: None,
        });
        h.start(&mut script(json!([])), contract, s.clone());
        let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
        h.try_resume(&mut model, s).unwrap();
        let asked = user_texts(&model, 0).join("\n");
        assert_eq!(asked.matches(recipe).count(), 1, "{asked}");
    }
}

#[test]
fn executors_inherit_the_engine_their_planner_knows() {
    use makingrest_wbcore::{EngineFamily, ProfileInputs, resolve};
    let known = resolve(&ProfileInputs {
        engine: Some(EngineFamily::Unreal),
        ..ProfileInputs::default()
    });
    let declaring = ["Fix a.txt. engine: unity_il2cpp", PLAIN_TASKS[1]];
    for side_by_side in [false, true] {
        // Stored with the run, or declared by the planner's goal when it started.
        for (goal, stored) in [
            ("two files", Some(known.clone())),
            ("Update this Unreal Engine game.", None),
        ] {
            let Some(handed) = hand_out_tasks(goal, stored, declaring, side_by_side, false) else {
                return;
            };
            assert_eq!(handed.parent.engine, EngineFamily::Unreal);
            for (system, _, profile) in &handed.children {
                assert_eq!(profile, &handed.parent);
                assert!(system.contains("Unreal target."), "{system}");
            }
        }
    }
}

#[test]
fn a_handoff_does_not_read_the_planners_goal_for_an_engine() {
    for side_by_side in [false, true] {
        let goal = "Update this Unreal Engine game.";
        let Some(handed) = hand_out_tasks(goal, None, PLAIN_TASKS, side_by_side, true) else {
            return;
        };
        assert_eq!(handed.parent.engine.to_string(), "unknown");
        for (system, _, profile) in &handed.children {
            assert_eq!(profile, &handed.parent);
            assert!(!system.contains("Unreal target."), "{system}");
        }
    }
}

#[test]
fn every_choice_a_run_is_constructed_with_changes_its_prompt() {
    use makingrest_wbcore::{Mode, WorkbenchSettings};
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let other = tempfile::tempdir().unwrap();
    let (game_id, _) = game_with_a_fact(&mut h);
    // A game's stored engine reaches the prompt through the profile.
    let mut game_profile = |engine: &str| {
        h.memory
            .game_update(
                &game_id,
                &makingrest_memory::GamePatch {
                    engine: Some(engine.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        makingrest_wbcore::resolve(&profile_inputs(
            &h.memory,
            Mode::External,
            Some(&game_id),
            false,
            false,
            false,
        ))
    };
    let (unity, dotnet) = (game_profile("unity_il2cpp"), game_profile("dotnet"));
    let workbench = |change: &dyn Fn(&mut WorkbenchSettings)| {
        let mut settings = WorkbenchSettings::default();
        change(&mut settings);
        Some(settings)
    };
    let plan = format!("say hello\n\n{}\n1. Say it", delegate::PLAN_MARKER);

    type Change<'a> = Box<dyn Fn(&mut Setup) + 'a>;
    let screen = |change: fn(&mut DesktopSettings), images: bool| -> Change {
        let dir = &dir;
        Box::new(move |s| {
            let mut desktop = desktop_of(dir, change);
            desktop.set_images(images);
            s.desktop = Some(desktop);
        })
    };
    let changes: Vec<(&str, Change)> = vec![
        ("nothing", Box::new(|_| {})),
        ("workdir", Box::new(|s| s.workdir = other.path().into())),
        (
            "game folder",
            Box::new(|s| s.settings.game_dir = Some("C:\\Games\\Demo".into())),
        ),
        (
            "another game folder",
            Box::new(|s| s.settings.game_dir = Some("C:\\Games\\Other".into())),
        ),
        (
            "workbench",
            Box::new(|s| s.settings.workbench = workbench(&|_| {})),
        ),
        (
            "workbench mode",
            Box::new(|s| s.settings.workbench = workbench(&|w| w.mode = Mode::Dma)),
        ),
        (
            "menu template",
            Box::new(|s| {
                s.settings.workbench = workbench(&|w| w.menu_template = Some("classic".into()))
            }),
        ),
        (
            "overlay",
            Box::new(|s| {
                s.settings.workbench = workbench(&|w| w.overlay_process = Some("o.exe".into()))
            }),
        ),
        (
            "a Unity game",
            Box::new(|s| s.settings.workbench = workbench(&|w| w.profile = Some(unity.clone()))),
        ),
        (
            "the game's engine corrected",
            Box::new(|s| s.settings.workbench = workbench(&|w| w.profile = Some(dotnet.clone()))),
        ),
        ("screen", screen(|_| {}, true)),
        ("screen, a model without images", screen(|_| {}, false)),
        (
            "screen without control",
            screen(|d| d.scope.allow_control = false, true),
        ),
        (
            "screen without control or images",
            screen(|d| d.scope.allow_control = false, false),
        ),
        (
            "another window",
            screen(
                |d| d.scope.approvals = vec![makingrest_control::Approval::Title("mail".into())],
                true,
            ),
        ),
        (
            "every monitor",
            screen(
                |d| d.scope.monitor = makingrest_control::MonitorChoice::All,
                true,
            ),
        ),
        ("planner", Box::new(|s| s.planner = true)),
        (
            "planner, side by side",
            Box::new(|s| {
                s.planner = true;
                s.launcher = true;
            }),
        ),
        (
            "planner, screen",
            Box::new(|s| {
                s.planner = true;
                s.desktop = Some(desktop_of(&dir, |_| {}));
            }),
        ),
        (
            "planner, screen without control",
            Box::new(|s| {
                s.planner = true;
                s.desktop = Some(desktop_of(&dir, |d| d.scope.allow_control = false));
            }),
        ),
        ("an executor's planner", Box::new(|s| s.asks_planner = true)),
        (
            "an executor's plan",
            Box::new(|s| {
                s.goal = plan.clone();
                s.settings.executor_of = Some(ExecutorOf {
                    areas: None,
                    run: "planner".into(),
                    number: 1,
                    planner: None,
                });
            }),
        ),
    ];

    let mut seen: Vec<(&str, String)> = Vec::new();
    for (name, change) in &changes {
        let setup = || {
            let mut setup = Setup::new(&dir);
            change(&mut setup);
            setup
        };
        let (prompt, built) = setup().prompt(&mut h);
        assert_eq!(built, 1, "{name} is built, not taken from another run");
        if let Some((same, _)) = seen.iter().find(|(_, text)| *text == prompt) {
            panic!("{name} has the prompt of {same}");
        }
        let (again, built) = setup().prompt(&mut h);
        assert_eq!(built, 0, "{name} is kept");
        assert_eq!(again, prompt, "{name}");
        seen.push((name, prompt));
    }
}

#[test]
fn a_guarded_executor_adds_its_guidance_to_the_planners_prompt_and_nothing_else() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut prompt = |planner: bool, asks_planner: bool, guarded: bool| {
        let mut setup = Setup::new(&dir);
        setup.planner = planner;
        setup.launcher = planner;
        setup.asks_planner = asks_planner;
        setup.guarded = guarded;
        setup.prompt(&mut h).0
    };
    let unguarded = prompt(true, false, false);
    assert_eq!(
        prompt(true, false, true),
        format!("{unguarded}\n\n{}", delegate::guarded_executor_prompt())
    );
    assert!(!unguarded.contains("may decline work"));
    // The executor's own prompt, and that of a run without one, are the same bytes.
    for asks_planner in [true, false] {
        let plain = prompt(false, asks_planner, false);
        assert_eq!(prompt(false, asks_planner, true), plain);
        assert!(!plain.contains("may decline work"));
    }
}

#[test]
fn a_visual_goal_stages_the_planner_or_a_model_alone_but_no_executor() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let visual = "Draw entity boxes and a skeleton display over every enemy";
    let mut prompt = |goal: &str, planner: bool, asks_planner: bool, guarded: bool| {
        let mut setup = Setup::new(&dir);
        setup.goal = goal.into();
        setup.planner = planner;
        setup.launcher = planner;
        setup.asks_planner = asks_planner;
        setup.guarded = guarded;
        setup.prompt(&mut h).0
    };
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, false);
    // A planner's prompt gains exactly the stages, before the guarded section.
    let plain = prompt("say hello", true, false, false);
    assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
    assert_eq!(
        prompt(visual, true, false, false),
        format!("{plain}\n\n{stages}")
    );
    assert_eq!(
        prompt(visual, true, false, true),
        format!(
            "{plain}\n\n{stages}\n\n{}",
            delegate::guarded_executor_prompt()
        )
    );
    // A goal that draws nothing leaves the planner's prompt as it was.
    assert_eq!(
        prompt("Add a config loader to src/config.rs", true, false, false),
        plain
    );
    assert_eq!(
        prompt("say hello", true, false, true),
        format!("{plain}\n\n{}", delegate::guarded_executor_prompt())
    );
    // An executor is told nothing of it. A model that works alone does the stages itself.
    let alone = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
    for guarded in [true, false] {
        let executor = prompt(visual, false, true, guarded);
        assert_eq!(executor, prompt("say hello", false, true, guarded));
        assert!(!executor.contains(delegate::VISUAL_STAGES_HEADING));
        assert!(!executor.contains("RENDER_HOST_FAILED"));
        assert_eq!(
            prompt(visual, false, false, guarded),
            format!("{}\n\n{alone}", prompt("say hello", false, false, guarded))
        );
    }
}

#[test]
fn changing_the_executor_keeps_a_visual_goals_stages() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut setup = Setup::new(&dir);
    setup.planner = true;
    setup.goal = "Show off-screen indicators for enemies".into();
    setup.with(&mut h, |sup| {
        let plain = sup.system.text();
        assert!(plain.ends_with(&delegate::visual_stages_prompt(
            delegate::StagesFor::Planner,
            false
        )));
        sup.brief_for_executor(true);
        assert_eq!(sup.system.text(), format!("{plain}{}", guarded_section()));
        sup.brief_for_executor(false);
        assert_eq!(sup.system.text(), plain);
    });
}

#[test]
fn chams_aim_and_visibility_goals_stage_the_planner_in_every_mode() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let goals = [
        "Add chams for enemy players",
        "Implement an aimbot with an aim lock key",
        "Improve aim targeting so it picks the closest enemy",
        "Add a visibility check to the ESP",
        "Fix the vis-check for the head bone",
        "Hide players that are occluded",
        "Stop it locking through walls",
    ];
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, true);
    let alone = delegate::visual_stages_prompt(delegate::StagesFor::Alone, true);
    let guarded = delegate::guarded_executor_prompt();
    // No screen, a screen with control, and a screen without.
    let screens: [Option<fn(&mut DesktopSettings)>; 3] =
        [None, Some(|_| {}), Some(|d| d.scope.allow_control = false)];
    for screen in screens {
        for (planner, side_by_side, asks_planner) in [
            (true, false, false),
            (true, true, false),
            (false, false, false),
            (false, false, true),
        ] {
            for is_guarded in [false, true] {
                let mut prompt = |goal: &str| {
                    let mut setup = Setup::new(&dir);
                    setup.goal = goal.into();
                    setup.planner = planner;
                    setup.launcher = side_by_side;
                    setup.asks_planner = asks_planner;
                    setup.guarded = is_guarded;
                    setup.desktop = screen.map(|change| desktop_of(&dir, change));
                    setup.prompt(&mut h).0
                };
                let plain = prompt("say hello");
                assert!(!plain.contains("VISIBILITY_VALIDATION"));
                for goal in goals {
                    let text = prompt(goal);
                    if asks_planner {
                        // An executor is told nothing of it.
                        assert_eq!(text, plain, "{goal}");
                    } else if !planner {
                        assert_eq!(text, format!("{plain}\n\n{alone}"), "{goal}");
                    } else if is_guarded {
                        let unguarded = plain
                            .strip_suffix(&format!("\n\n{guarded}"))
                            .unwrap_or_else(|| panic!("{plain}"));
                        assert_eq!(
                            text,
                            format!("{unguarded}\n\n{stages}\n\n{guarded}"),
                            "{goal}"
                        );
                    } else {
                        assert_eq!(text, format!("{plain}\n\n{stages}"), "{goal}");
                    }
                }
            }
        }
    }
}

#[test]
fn an_esp_goal_stages_the_planner_without_visibility() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut prompt = |goal: &str, planner: bool, guarded: bool| {
        let mut setup = Setup::new(&dir);
        setup.goal = goal.into();
        setup.planner = planner;
        setup.launcher = planner;
        setup.asks_planner = !planner;
        setup.guarded = guarded;
        setup.prompt(&mut h).0
    };
    let bare_esp = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
    let plain = prompt("say hello", true, false);
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Planner, false);
    let text = prompt(bare_esp, true, false);
    assert_eq!(text, format!("{plain}\n\n{stages}"));
    for part in [
        "DATA_SOURCE_UNAVAILABLE",
        "ATTACH_FAILED",
        "FRAME_STALLED",
        "record_screen",
    ] {
        assert!(text.contains(part), "{part}");
    }
    assert!(!text.contains("VISIBILITY_VALIDATION"));
    // The guarded section still comes last.
    assert_eq!(
        prompt(bare_esp, true, true),
        format!(
            "{plain}\n\n{stages}\n\n{}",
            delegate::guarded_executor_prompt()
        )
    );
    // The same ESP with chams or aim in the goal has visibility validated.
    for goal in ["Fix the ESP boxes and chams", "fix the esp and aim"] {
        assert_eq!(
            prompt(goal, true, false),
            format!(
                "{plain}\n\n{}",
                delegate::visual_stages_prompt(delegate::StagesFor::Planner, true)
            ),
            "{goal}"
        );
    }
    // Near misses leave the planner's prompt as it was, and no executor is told of it.
    for goal in [
        "Flash the ESP32 board",
        "Track the esp register across calls",
        "Speed up the build, esp. on Windows",
    ] {
        assert_eq!(prompt(goal, true, false), plain, "{goal}");
    }
    for guarded in [false, true] {
        assert_eq!(
            prompt(bare_esp, false, guarded),
            prompt("say hello", false, guarded)
        );
    }
}

#[test]
fn a_bare_esp_goal_without_a_planner_stages_the_model_itself() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut prompt = |goal: &str| {
        let mut setup = Setup::new(&dir);
        setup.goal = goal.into();
        setup.prompt(&mut h).0
    };
    let plain = prompt("say hello");
    assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
    assert_eq!(
        prompt("fix my esp not attaching to players"),
        format!("{plain}\n\n{stages}")
    );
    assert_eq!(prompt("Flash the ESP32 board"), plain);
}

#[test]
fn a_visual_goal_or_follow_up_never_stages_an_executor() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    // In a process of its own an executor may have no planner to ask, only its mark.
    for asks_planner in [true, false] {
        for goal in ["say hello", "fix the esp and chams"] {
            let mut setup = Setup::new(&dir);
            setup.goal = goal.into();
            setup.asks_planner = asks_planner;
            setup.settings.executor_of = Some(ExecutorOf {
                areas: None,
                run: "planner".into(),
                number: 1,
                planner: None,
            });
            setup.with(&mut h, |sup| {
                let before = sup.system.text();
                assert!(!before.contains(delegate::VISUAL_STAGES_HEADING));
                sup.state.person_messages.push("fix the esp too".into());
                sup.stage_follow_up();
                assert_eq!(sup.system.text(), before);
                assert!(sup.pending_notes.is_empty());
                assert_eq!(sup.state.visual_follow_up, None);
            });
        }
    }
}

#[test]
fn follow_ups_add_stages_once_and_fit_a_change_of_executor() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut setup = Setup::new(&dir);
    setup.planner = true;
    setup.guarded = true;
    setup.with(&mut h, |sup| {
        let guarded = guarded_section();
        let plain = sup
            .system
            .text()
            .strip_suffix(&guarded)
            .unwrap()
            .to_string();
        let stages = |v| delegate::visual_stages_prompt(delegate::StagesFor::Planner, v);
        let say = |sup: &mut Supervisor, text: &str| {
            sup.state.person_messages.push(text.into());
            sup.stage_follow_up();
        };
        say(sup, "use tabs, not spaces");
        assert_eq!(sup.system.text(), format!("{plain}{guarded}"));
        assert!(sup.pending_notes.is_empty());

        say(sup, "now fix the esp");
        assert_eq!(
            sup.system.text(),
            format!("{plain}\n\n{}{guarded}", stages(false))
        );
        // Read with the ESP before it, this asks for visibility. Alone it would not.
        let more = "draw it only when visible";
        assert_eq!(delegate::visual_stages_of(more), None);
        say(sup, more);
        let full = format!("{plain}\n\n{}", stages(true));
        assert_eq!(sup.system.text(), format!("{full}{guarded}"));
        assert_eq!(sup.pending_notes.len(), 2);
        assert!(sup.pending_notes[1].contains("takes the place of the stages"));

        // Nothing later takes them away, not even once those messages are gone.
        sup.state.person_messages.clear();
        say(sup, "update the README");
        assert_eq!(sup.system.text(), format!("{full}{guarded}"));
        assert_eq!(sup.pending_notes.len(), 2);
        sup.brief_for_executor(false);
        assert_eq!(sup.system.text(), full);
        sup.brief_for_executor(true);
        assert_eq!(sup.system.text(), format!("{full}{guarded}"));
    });
}

/// The system prompt a request was sent with.
fn system_text(model: &FakeModel, request: usize) -> String {
    model.requests()[request].messages[0].text()
}

#[test]
fn an_esp_follow_up_stages_the_run_from_then_on_and_after_a_resume() {
    let mut h = Harness::new();
    let mut model = script(json!([
        person_says("0001", "also fix my esp, the boxes are off"),
        call("write_file", json!({"path": "a.txt", "content": "x"})),
    ]));
    let s = in_run_dir(&h);
    h.start(&mut model, GoalContract::new("tidy", 2, 600), s.clone());
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
    let plain = system_text(&model, 0);
    assert!(!plain.contains(delegate::VISUAL_STAGES_HEADING));
    assert!(!user_texts(&model, 0).iter().any(|t| t.contains(&stages)));
    // The note brings them. The prompt the conversation started with is left alone.
    assert_eq!(system_text(&model, 1), plain);
    let told = user_texts(&model, 1);
    assert_eq!(told.iter().filter(|t| t.contains(&stages)).count(), 1);

    // A resume starts from the saved state, with the stages in its system prompt.
    let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
    let events = h.log.events().to_vec();
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    resume_run(services, "run-1", &events, s, Some(5), None).unwrap();
    assert_eq!(system_text(&model, 0), format!("{plain}\n\n{stages}"));
}

#[test]
fn a_follow_up_about_something_else_keeps_a_visual_goals_stages() {
    let mut h = Harness::new();
    let mut model = script(json!([
        person_says("0001", "update the README as well"),
        call("finish", json!({"summary": "done"})),
    ]));
    let s = in_run_dir(&h);
    h.start(&mut model, GoalContract::new("fix my esp", 10, 600), s);
    let stages = delegate::visual_stages_prompt(delegate::StagesFor::Alone, false);
    assert!(system_text(&model, 0).contains(&stages));
    assert_eq!(system_text(&model, 1), system_text(&model, 0));
    // It has them already, so it is not told them again.
    assert!(!user_texts(&model, 1).iter().any(|t| t.contains(&stages)));
    let state = h.tasks.run("run-1").unwrap().unwrap().state;
    assert!(state["visual_follow_up"].is_null());
}

#[test]
fn a_guarded_planner_with_an_unguarded_executor_gets_no_guidance() {
    let mut h = Harness::new();
    let ctx = ToolContext::new(h.dir.path().to_path_buf());
    let mut model = script(json!([])).guarded();
    let mut executor = script(json!([]));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let sup = Supervisor::new(
        services,
        "run-1",
        GoalContract::new("g", 5, 60),
        settings(),
        RunState::default(),
        false,
    );
    assert!(!sup.system.text().contains("may decline work"));
}

#[test]
fn changing_the_executor_adds_the_guidance_or_takes_it_off() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut setup = Setup::new(&dir);
    setup.planner = true;
    setup.with(&mut h, |sup| {
        let plain = sup.system.text();
        sup.brief_for_executor(false);
        assert_eq!(sup.system.text(), plain);
        assert!(sup.pending_notes.is_empty());
        sup.brief_for_executor(true);
        assert!(sup.system.text().contains("may decline work"));
        sup.brief_for_executor(true);
        assert_eq!(sup.pending_notes.len(), 1, "told once");
        sup.brief_for_executor(false);
        assert_eq!(sup.system.text(), plain);
        assert_eq!(sup.pending_notes.len(), 2);
        assert!(sup.pending_notes[1].contains("no longer applies"));
    });
}

#[test]
fn side_by_side_analysis_is_an_input_of_a_planners_prompt() {
    let text = |parallel| {
        stable_prompt(&StableInputs {
            workdir: "w".into(),
            planner: true,
            game_dir: None,
            workbench: None,
            profile_control: false,
            screen: ScreenInput::Planner {
                control: None,
                side_by_side: true,
                paired: false,
            },
            parallel,
            asks_planner: false,
            marks_plan: false,
        })
        .text
    };
    assert_ne!(text(true), text(false));
}

#[test]
fn a_planner_on_a_paired_desktop_is_told_to_start_a_program_that_is_not_running() {
    let text = |screen| {
        stable_prompt(&StableInputs {
            workdir: "w".into(),
            planner: true,
            game_dir: None,
            workbench: None,
            profile_control: false,
            screen,
            parallel: false,
            asks_planner: false,
            marks_plan: false,
        })
        .text
    };
    let planner = |control, paired| ScreenInput::Planner {
        control,
        side_by_side: false,
        paired,
    };
    let with_control = text(planner(Some(true), true));
    assert!(
        with_control.contains("paired desktop on another machine")
            && with_control.contains("not a blocker")
            && with_control.contains("open_app")
            && with_control.contains("click, type_text, and press_key"),
        "{with_control}"
    );
    let look_only = text(planner(Some(false), true));
    assert!(look_only.contains("not a blocker") && look_only.contains("cannot click or type"));
    // A screen on this machine, and no screen at all, say nothing about one.
    assert!(!text(planner(Some(true), false)).contains("paired desktop"));
    assert!(!text(planner(None, true)).contains("paired desktop"));
    assert!(!text(ScreenInput::None).contains("paired desktop"));
}

#[test]
fn whether_the_run_may_control_the_screen_reaches_the_profile_it_starts_with() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let mut profile = |allow_control: bool| {
        let mut setup = Setup::new(&dir);
        setup.settings.workbench = Some(Default::default());
        let mut desktop = desktop_settings();
        desktop.scope.allow_control = allow_control;
        setup.settings.desktop = Some(desktop);
        let expected = initial_profile(setup.settings.workbench.as_ref(), allow_control);
        let got = counted(&STABLE_BUILDS, || {
            setup.with(&mut h, |sup| sup.state.tool_profile.clone())
        });
        assert_eq!(got.0, expected);
        got.1
    };
    // The session is not given, so the prompts are the same and only the setting differs.
    assert_eq!((profile(true), profile(false)), (1, 1));
    assert_eq!((profile(true), profile(false)), (0, 0));
}

#[test]
fn a_changed_game_fact_is_in_the_next_runs_brief() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let (game_id, hash) = game_with_a_fact(&mut h);
    let brief = |h: &mut Harness| {
        let mut setup = Setup::new(&dir);
        setup.settings.game_id = Some(game_id.clone());
        counted(&BRIEF_RENDERS, || {
            setup.with(h, |sup| {
                assert_eq!(sup.state.target_hash.as_deref(), Some(hash.as_str()));
                sup.maybe_inject_game_brief(GAME_BRIEF_TOKENS)
                    .unwrap()
                    .unwrap();
                // The one shown for this game and target is not rendered again.
                assert!(
                    sup.maybe_inject_game_brief(GAME_BRIEF_TOKENS)
                        .unwrap()
                        .is_none()
                );
                (sup.system.text(), sup.pending_notes.join("\n"))
            })
        })
    };
    let ((system, before), renders) = brief(&mut h);
    assert_eq!(renders, 1);
    assert!(before.contains("+0x10 f32"), "{before}");
    assert!(
        !system.contains("+0x10 f32"),
        "the brief is not kept with it"
    );

    note_offset(&mut h, &hash, "Player.hp", "+0x24 f32");
    let ((_, after), _) = brief(&mut h);
    assert!(after.contains("+0x24 f32"), "{after}");
    assert_ne!(after, before);
}

#[test]
fn a_game_brief_that_fits_a_smaller_room_is_rendered_once() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let (game_id, hash) = game_with_a_fact(&mut h);
    for i in 0..6 {
        note_offset(&mut h, &hash, &format!("Player.field{i}"), "+0x40 f32");
    }
    let shown = |h: &mut Harness, room: usize| {
        let mut setup = Setup::new(&dir);
        setup.settings.game_id = Some(game_id.clone());
        counted(&BRIEF_RENDERS, || {
            setup.with(h, |sup| {
                let brief = sup.maybe_inject_game_brief(room).unwrap().unwrap();
                (brief, sup.state.game_brief.clone().unwrap())
            })
        })
    };
    let ((full, _), _) = shown(&mut h, GAME_BRIEF_TOKENS);
    assert!(full.tokens < GAME_BRIEF_TOKENS);

    let ((fits, kept), renders) = shown(&mut h, full.tokens);
    assert_eq!(renders, 1);
    assert_eq!((&fits.text, &kept), (&full.text, &full.text));

    let ((cut, kept), renders) = shown(&mut h, full.tokens / 2);
    assert_eq!(renders, 2);
    assert!(cut.tokens <= full.tokens / 2);
    assert_ne!(cut.text, full.text);
    assert_eq!(
        kept, full.text,
        "the full brief is what later ones are compared with"
    );
}

#[test]
fn without_its_planner_an_executor_gets_one_stretch_for_progress() {
    let mut h = Harness::new();
    let mut steps = Vec::new();
    for i in 0..40 {
        steps.push(call(
            "write_file",
            json!({"path": format!("f{i}.txt"), "content": format!("{i}")}),
        ));
    }
    let mut model = script(Value::Array(steps));
    let mut s = settings();
    s.executor_of = Some(ExecutorOf {
        areas: None,
        run: "planner".into(),
        number: 1,
        planner: None,
    });
    let report = h.start(&mut model, GoalContract::new("write files", 20, 600), s);
    assert!(
        matches!(report.outcome, Outcome::StepBudgetExhausted),
        "{report:?}"
    );
    // 20 steps, then 10 more for the progress, once.
    assert_eq!(report.steps, 30);
    // The larger limit is saved, so a later resume starts from it.
    let stored = h.tasks.run("run-1").unwrap().unwrap().contract;
    assert_eq!(stored.max_steps, 30);
    let check_ins: Vec<Value> = h
        .events(EventKind::Memory)
        .into_iter()
        .filter(|m| m["action"] == "check_in")
        .cloned()
        .collect();
    assert_eq!(check_ins.len(), 2);
    assert_eq!(check_ins[0]["go_on"], true);
    assert_eq!(check_ins[0]["by_planner"], false);
    assert_eq!(check_ins[1]["go_on"], false);
    let said = h.user_texts_all();
    // An executor is not told to wrap up early; it is told the planner checks in.
    assert!(
        !said.iter().any(|t| t.contains("15 of 20 steps used")),
        "{said:?}"
    );
    assert!(
        said.iter()
            .any(|t| t.contains("3 steps left") && t.contains("checks in"))
    );
    assert!(
        said.iter()
            .any(|t| t.contains("10 more steps, since the last steps made progress"))
    );
}

#[test]
fn at_its_budget_the_planner_checks_in_and_lets_the_executor_go_on() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 30, 600);
    let mut planner = script(json!([
        // Fewer than the configured steps: raised to them.
        call("delegate", json!({"task": "Write two notes, then done.txt.", "checks": [file_exists_check()], "max_steps": 1})),
        {"text": "CONTINUE 3: the notes are written; now write done.txt and finish."},
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "n1.txt", "content": "1"})),
        call("write_file", json!({"path": "n2.txt", "content": "2"})),
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    let mut s = settings();
    s.executor_max_steps = Some(2);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    start_run(services, "run-1", contract, &[], s).unwrap();
    let handoff = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert_eq!(handoff["ok"], true, "{handoff:?}");
    assert_eq!(handoff["executor_steps"], 4);
    let check_in = executor_events(&h, EventKind::Memory)
        .into_iter()
        .find(|m| m["action"] == "check_in")
        .unwrap();
    assert_eq!(check_in["go_on"], true);
    assert_eq!(check_in["by_planner"], true);
    // The planner named 3 more steps at its check-in, raised to the fewest it may give.
    assert_eq!(check_in["steps"], 10);
    let stored = h.tasks.run("run-1-x1").unwrap().unwrap().contract;
    assert_eq!(stored.max_steps, 12);
    let told = user_texts(&executor, 2).join("\n");
    assert!(
            told.contains("your planner checked in and gives you 10 more steps. It says: the notes are written; now write done.txt and finish."),
            "{told}"
        );
    // The planner was asked with the executor's work in front of it.
    let advice = executor_events(&h, EventKind::Advice);
    assert!(
        advice[0]["why"]
            .as_str()
            .unwrap()
            .contains("used the 2 steps you gave it")
    );
}

#[test]
fn the_cap_on_steps_per_check_does_not_end_an_executor_before_its_budget() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 40, 600);
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Write six notes, then done.txt.", "checks": [file_exists_check()]})
        ),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut steps: Vec<Value> = (0..6)
        .map(|i| {
            call(
                "write_file",
                json!({"path": format!("n{i}.txt"), "content": "x"}),
            )
        })
        .collect();
    steps.push(call(
        "write_file",
        json!({"path": "done.txt", "content": "yes"}),
    ));
    steps.push(call("finish", json!({"summary": "wrote done.txt"})));
    let mut executor = script(Value::Array(steps));
    let mut s = settings();
    // Stuck early caps a check at a few steps; the executor's budget is far more.
    s.stuck.criterion_step_cap = 3;
    s.executor_max_steps = Some(20);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    start_run(services, "run-1", contract, &[], s).unwrap();
    assert!(executor_events(&h, EventKind::Stuck).is_empty());
    assert!(
        executor_events(&h, EventKind::Memory)
            .iter()
            .all(|m| m["action"] != "stuck_check_in")
    );
    let handoff = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert_eq!(handoff["ok"], true, "{handoff:?}");
    assert!(h.ctx.workdir.join("done.txt").exists());
}

#[test]
fn a_run_without_an_executor_gets_no_extension() {
    let mut h = Harness::new();
    let steps: Vec<Value> = (0..20)
        .map(|i| {
            call(
                "write_file",
                json!({"path": format!("f{i}.txt"), "content": "x"}),
            )
        })
        .collect();
    let mut model = script(Value::Array(steps));
    let report = h.start(
        &mut model,
        GoalContract::new("write files", 10, 600),
        settings(),
    );
    assert!(matches!(report.outcome, Outcome::StepBudgetExhausted));
    assert_eq!(report.steps, 10);
}

/// A provider that refuses pictures as UncensuredAI does: more than three, or any
/// bigger than 512 pixels, or, when `none`, any picture at all.
struct PictureShy {
    inner: FakeModel,
    none: bool,
    refused: u32,
}

impl ModelProvider for PictureShy {
    fn name(&self) -> &str {
        "shy:model"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        makingrest_models::Capabilities {
            images: true,
            ..Default::default()
        }
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        use base64::Engine;
        let urls: Vec<&String> = request
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|p| match p {
                ContentPart::ImageUrl(u) => Some(u),
                _ => None,
            })
            .collect();
        let too_big = urls.iter().any(|u| {
            let data = u.split_once(";base64,").unwrap().1;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            let f = makingrest_perception::Frame::from_image_bytes(&bytes).unwrap();
            f.width > 512 || f.height > 512
        });
        if !urls.is_empty() && (self.none || urls.len() > 3 || too_big) {
            self.refused += 1;
            let body = if self.none {
                "This model does not support image input".to_string()
            } else {
                "Photos require GLM 5.3 Flash: up to 3 inline JPEG or PNG images, each at most 128 KB and 512 by 512 pixels.".to_string()
            };
            return Err(makingrest_models::ModelError::Http {
                status: 400,
                body,
                retry_after: None,
            });
        }
        self.inner.complete(request)
    }
}

fn goal_pictures(count: usize) -> Vec<crate::agent::GoalImage> {
    use base64::Engine;
    let frame = makingrest_perception::Frame::new(900, 700, vec![120u8; 900 * 700 * 4]).unwrap();
    let png = frame.to_png().unwrap();
    let url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png)
    );
    (0..count)
        .map(|i| crate::agent::GoalImage {
            label: format!("p{i}.png"),
            url: url.clone(),
            file: None,
        })
        .collect()
}

fn run_shy(h: &mut Harness, shy: &mut PictureShy) -> SupervisedReport {
    let mut s = settings();
    s.run_dir = Some(h.path("state/runs/run-1"));
    let services = Services {
        model: shy,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    start_run(
        services,
        "run-1",
        GoalContract::new("look", 5, 600),
        &goal_pictures(5),
        s,
    )
    .unwrap()
}

#[test]
fn pictures_a_provider_limits_are_cut_down_and_the_limit_is_remembered() {
    let mut h = Harness::new();
    let mut shy = PictureShy {
        inner: script(json!([call("finish", json!({"summary": "seen"}))])),
        none: false,
        refused: 0,
    };
    let report = run_shy(&mut h, &mut shy);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );
    assert_eq!(shy.refused, 1);
    let known = crate::quirks::load(&h.path("state"), "shy:model");
    assert_eq!(
        known.image_limit,
        Some(crate::quirks::ImageLimit {
            max_images: 3,
            max_side: 512,
            max_bytes: 128 * 1024
        })
    );
    assert!(!known.no_images);
}

#[test]
fn a_model_that_takes_no_pictures_goes_on_without_them_and_the_next_run_knows() {
    let mut h = Harness::new();
    let mut shy = PictureShy {
        inner: script(json!([call("finish", json!({"summary": "read it"}))])),
        none: true,
        refused: 0,
    };
    let report = run_shy(&mut h, &mut shy);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );
    assert_eq!(shy.refused, 1);
    assert!(crate::quirks::load(&h.path("state"), "shy:model").no_images);
    // The next run of the same model sends no pictures at all.
    let mut h2 = Harness::new();
    std::fs::create_dir_all(h2.path("state")).unwrap();
    std::fs::copy(
        h.path("state").join(crate::quirks::QUIRKS_FILE),
        h2.path("state").join(crate::quirks::QUIRKS_FILE),
    )
    .unwrap();
    let mut again = PictureShy {
        inner: script(json!([call("finish", json!({"summary": "read it"}))])),
        none: true,
        refused: 0,
    };
    let report = run_shy(&mut h2, &mut again);
    assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
    assert_eq!(again.refused, 0);
}

#[test]
fn reads_asked_for_together_are_answered_in_order_and_none_runs_before_a_write() {
    let mut h = Harness::new();
    for (name, text) in [("a.txt", "alpha"), ("b.txt", "bravo"), ("c.txt", "old")] {
        std::fs::write(h.path(name), text).unwrap();
    }
    let contract = GoalContract::new("look", 30, 600);
    let read = |path: &str| json!({"name": "read_file", "arguments": {"path": path}});
    let mut model = script(json!([
        {"tool_calls": [read("a.txt"), read("b.txt"), read("missing.txt")]},
        {"tool_calls": [
            read("a.txt"),
            {"name": "write_file", "arguments": {"path": "c.txt", "content": "new"}},
            read("c.txt"),
        ]},
        call("finish", json!({"summary": "read"})),
    ]));
    h.start(&mut model, contract, settings());
    let results: Vec<String> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "read_file")
        .map(|r| r["content"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(results.len(), 5, "{results:?}");
    assert!(results[0].contains("alpha"), "{results:?}");
    assert!(results[1].contains("bravo"), "{results:?}");
    assert!(
        !results[2].contains("alpha") && !results[2].contains("bravo"),
        "{results:?}"
    );
    // The read after the write sees what the write put there.
    assert!(results[4].contains("new"), "{results:?}");
}

#[test]
fn a_planner_reads_and_runs_read_only_commands_but_writing_commands_go_to_the_executor() {
    let mut h = Harness::new();
    std::fs::write(h.path("notes.txt"), "hello").unwrap();
    let contract = GoalContract::new("look", 30, 600);
    let mut planner = script(json!([
        call("read_file", json!({"path": "notes.txt"})),
        call("shell", json!({"command": "git status"})),
        call("shell", json!({"command": "echo x > made.txt"})),
        // Tools it was never given are refused too, not run behind its back.
        call("write_file", json!({"path": "made.txt", "content": "x"})),
        call("apply_patch", json!({"patch": "x"})),
        call("finish", json!({"summary": "looked"})),
    ]));
    let mut executor = script(json!([]));
    h.start_planning(&mut planner, &mut executor, contract);
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    assert!(results[0]["content"].as_str().unwrap().contains("hello"));
    assert!(results[1]["refused"].is_null(), "{:?}", results[1]);
    for refused in &results[2..5] {
        assert_eq!(refused["refused"], true, "{refused:?}");
        let said = refused["content"].as_str().unwrap();
        assert!(
            said.contains("You are the planner and never do hands-on work"),
            "{said}"
        );
        assert!(said.contains("Hand it to an executor: delegate"), "{said}");
        assert!(
            said.contains("only read (Get-Content, Select-String, git status"),
            "{said}"
        );
        assert!(!said.contains("rg,"), "{said}");
    }
    assert!(
        results[3]["content"]
            .as_str()
            .unwrap()
            .contains("`write_file` is not one of your tools")
    );
    assert!(!h.path("made.txt").exists());
    // After two refusals it is reminded in full what it is for.
    assert!(
        h.user_texts_all()
            .iter()
            .any(|t| t.contains("Stop trying to do the work yourself")),
    );
    // It is told its role, its tools, and that its shell only reads.
    let system = planner.requests()[0].messages[0].text();
    assert!(system.contains("You are MakingRest's planner"), "{system}");
    assert!(system.contains("## Your role") && system.contains("## Rules that do not bend"));
    assert!(system.contains("- delegate: hands one piece to one executor. Your main tool."));
    let shell = &planner.requests()[0]
        .tools
        .iter()
        .find(|t| t.name == "shell")
        .unwrap()
        .description;
    assert!(
        shell.starts_with("Run a command that only reads"),
        "{shell}"
    );
    assert!(
        shell.contains("Get-Content, Select-String,") && !shell.contains("rg,"),
        "{shell}"
    );
    let names = tool_names(&planner, 0);
    assert!(
        !names.contains(&"write_file".to_string()) && !names.contains(&"edit_file".to_string())
    );
}

/// Where `declared_probe_logs_its_run` writes, in the folder it runs in.
const PROBE_LOG: &str = "probe-runs.txt";

/// Runs `declared_probe_logs_its_run` in a copy of this test program.
const PROBE: &str =
    "tools/matchscan.exe --exact supervisor::tests::declared_probe_logs_its_run --nocapture";

/// Not a test of its own: a copy of this program running only this is the project's probe.
/// It logs each run where the log exists already, and so does nothing in an ordinary run.
#[test]
fn declared_probe_logs_its_run() {
    use std::io::Write;
    if let Ok(mut log) = std::fs::OpenOptions::new().append(true).open(PROBE_LOG) {
        writeln!(log, "ran").unwrap();
        println!("probe found 3 matches");
    }
}

fn add_probe(h: &Harness) {
    std::fs::create_dir(h.path("tools")).unwrap();
    std::fs::copy(
        std::env::current_exe().unwrap(),
        h.path("tools/matchscan.exe"),
    )
    .unwrap();
    std::fs::write(h.path(PROBE_LOG), "").unwrap();
}

fn probe_runs(h: &Harness) -> usize {
    std::fs::read_to_string(h.path(PROBE_LOG))
        .unwrap()
        .lines()
        .count()
}

#[test]
fn a_planner_runs_a_declared_read_only_project_program_once() {
    let mut h = Harness::new();
    add_probe(&h);
    let mut planner = script(json!([
        call("shell", json!({"command": PROBE, "read_only": true})),
        // The flag takes nothing away from a command that is known to only read.
        call("shell", json!({"command": "git status", "read_only": true})),
        call(
            "shell",
            json!({"command": "git status", "read_only": false})
        ),
        call("finish", json!({"summary": "scanned"})),
    ]));
    let mut executor = script(json!([]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("look", 30, 600),
    );
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[0]["ok"], true, "{:?}", results[0]);
    let said = results[0]["content"].as_str().unwrap();
    assert!(said.contains("probe found 3 matches"), "{said}");
    assert_eq!(probe_runs(&h), 1);
    for result in &results[..3] {
        assert_eq!(result["name"], "shell");
        assert!(result["refused"].is_null(), "{result:?}");
    }
    let shell = planner.requests()[0]
        .tools
        .iter()
        .find(|t| t.name == "shell")
        .unwrap()
        .clone();
    assert_eq!(
        shell.parameters["properties"]["read_only"]["type"],
        "boolean"
    );
    assert_eq!(shell.parameters["required"], json!(["command"]));
    assert!(
        shell.description.contains("`read_only`"),
        "{}",
        shell.description
    );
}

#[test]
fn a_planner_command_the_read_only_flag_does_not_cover_never_runs() {
    let mut h = Harness::new();
    add_probe(&h);
    let generic = "that command changes things or runs the project";
    let cases = [
        (json!({"command": PROBE}), generic),
        (json!({"command": PROBE, "read_only": false}), generic),
        (json!({"command": PROBE, "read_only": "true"}), generic),
        (
            json!({"command": format!("{PROBE} | sort"), "read_only": true}),
            "`read_only` does not cover that command: a pipeline is not one executable",
        ),
        (
            json!({"command": format!("{PROBE} > made.txt"), "read_only": true}),
            "redirection is not allowed",
        ),
        (
            json!({"command": format!("{PROBE}; echo x"), "read_only": true}),
            "chaining and background commands are not allowed",
        ),
        (
            json!({"command": "cargo build", "read_only": true}),
            "the program must be a path inside the project, not a bare name",
        ),
        (
            json!({"command": "echo x > made.txt", "read_only": true, "background": true}),
            "redirection is not allowed",
        ),
    ];
    let mut steps: Vec<Value> = cases
        .iter()
        .map(|(args, _)| call("shell", args.clone()))
        .collect();
    steps.push(call("finish", json!({"summary": "refused"})));
    let mut planner = script(json!(steps));
    let mut executor = script(json!([]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("look", 30, 600),
    );
    let results = h.events(EventKind::ToolResult);
    for (result, (args, why)) in results.iter().zip(&cases) {
        assert_eq!(result["refused"], true, "{args}: {result:?}");
        let said = result["content"].as_str().unwrap();
        assert!(said.contains(why), "{args}: {said}");
        assert!(said.contains("Hand it to an executor: delegate"), "{said}");
    }
    assert_eq!(probe_runs(&h), 0);
    assert!(!h.path("made.txt").exists());
}

#[test]
fn the_read_only_flag_changes_nothing_for_an_executor() {
    let outcomes = [None, Some(false), Some(true)].map(|flag| {
        let mut h = Harness::new();
        std::fs::write(
            h.path("helper.py"),
            "import pyautogui\npyautogui.click(10, 10)\n",
        )
        .unwrap();
        let shell = |command: &str| {
            let mut args = json!({"command": command});
            if let Some(flag) = flag {
                args["read_only"] = json!(flag);
            }
            call("shell", args)
        };
        let mut planner = script(json!([
            call(
                "delegate",
                json!({"task": "Create done.txt containing yes.", "checks": [file_exists_check()]}),
            ),
            call("finish", json!({"summary": "done"})),
        ]));
        let mut executor = script(json!([
            shell("python helper.py"),
            shell("echo yes > done.txt"),
            call("finish", json!({"summary": "made it"})),
        ]));
        h.start_planning(
            &mut planner,
            &mut executor,
            GoalContract::new("create done.txt", 30, 600),
        );
        assert!(h.path("done.txt").exists(), "{flag:?}");
        // What the executor was told about its calls.
        let told: Vec<String> = executor
            .requests()
            .last()
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .map(|m| m.text())
            .collect();
        assert!(told[0].contains("never run"), "{flag:?}: {told:?}");
        assert!(told[1].contains("exit code 0"), "{flag:?}: {told:?}");
        told
    });
    assert_eq!(outcomes[0], outcomes[1]);
    assert_eq!(outcomes[0], outcomes[2]);
}

#[test]
fn a_planner_searches_lists_compares_and_manages_its_jobs() {
    let mut h = Harness::new();
    std::fs::write(h.path("notes.txt"), "one\nneedle\n").unwrap();
    // `diff_since` finds the step it is in from the log in the run folder.
    let run = tempfile::tempdir().unwrap();
    std::fs::write(
        run.path().join("events.jsonl"),
        "{\"seq\":0,\"at_ms\":0,\"kind\":\"model_message\",\"data\":{\"step\":1}}\n",
    )
    .unwrap();
    h.ctx.run_dir = Some(run.path().to_path_buf());
    let look = if cfg!(windows) {
        "Get-Content notes.txt"
    } else {
        "cat notes.txt"
    };
    let mut planner = script(json!([
        {"tool_calls": [
            {"name": "grep", "arguments": {"pattern": "needle"}},
            {"name": "list_dir", "arguments": {}},
            {"name": "diff_since", "arguments": {"step": 1}},
        ]},
        call("shell", json!({"command": look, "background": true})),
        call("job_output", json!({"job_id": "job-1", "wait_secs": 20})),
        call("job_kill", json!({"job_id": "job-1"})),
        // The background is no way around the rule that a planner only reads.
        call("shell", json!({"command": "echo x > made.txt", "background": true})),
        call("finish", json!({"summary": "looked"})),
    ]));
    let mut executor = script(json!([]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("look", 30, 600),
    );
    let results = h.events(EventKind::ToolResult);
    for (result, (name, said)) in results.iter().zip([
        ("grep", "notes.txt:2: needle"),
        ("list_dir", "notes.txt"),
        ("diff_since", "no files changed since step 1"),
        ("shell", "job-1"),
        ("job_output", "needle"),
        ("job_kill", "job-1"),
    ]) {
        assert_eq!(result["name"], name);
        assert_eq!(result["ok"], true, "{result:?}");
        assert!(
            result["content"].as_str().unwrap().contains(said),
            "{result:?}"
        );
    }
    assert_eq!(results[6]["refused"], true, "{:?}", results[6]);
    assert!(!h.path("made.txt").exists());
    let offered = tool_names(&planner, 0);
    for tool in ["grep", "list_dir", "diff_since"] {
        assert!(offered.contains(&tool.to_string()), "{tool}");
        assert!(PREFETCH_TOOLS.contains(&tool), "{tool}");
    }
    for tool in ["job_output", "job_kill"] {
        assert!(offered.contains(&tool.to_string()), "{tool}");
        assert!(!PREFETCH_TOOLS.contains(&tool), "{tool}");
    }
}

#[test]
fn a_planner_can_probe_the_workbench_but_delegates_changes() {
    let mut h = Harness::new();
    let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs::default());
    h.tools = h.tools.with_workbench(&profile);
    let mut planner = script(json!([
        call("workbench", json!({"command": "target probe --json"})),
        call("workbench", json!({"command": "build --mode internal"})),
        call("finish", json!({"summary": "probed"})),
    ]));
    let mut executor = script(json!([]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("inspect the target", 5, 60),
    );
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    assert!(results[0]["refused"].is_null(), "{:?}", results[0]);
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("not configured"),
        "{:?}",
        results[0]
    );
    assert_eq!(results[1]["refused"], true, "{:?}", results[1]);
    assert!(
        results[1]["content"]
            .as_str()
            .unwrap()
            .contains("read-only `workbench` commands"),
        "{:?}",
        results[1]
    );
    let workbench = &planner.requests()[0]
        .tools
        .iter()
        .find(|tool| tool.name == "workbench")
        .unwrap()
        .description;
    assert!(workbench.contains("Read workbench targets"), "{workbench}");
    assert!(planner_tool_kept("re_probe"));
    assert!(planner_tool_kept("re_binary_diff"));
    assert!(planner_tool_kept("re_evidence"));
    assert!(planner_tool_kept("re_evidence_query"));
    assert!(planner_tool_kept("re_analysis_case"));
    assert!(planner_tool_kept("re_analysis_schema"));
    assert!(planner_tool_kept("re_analysis_compose"));
    assert!(planner_tool_kept("re_analysis_start"));
    assert!(planner_tool_kept("re_analysis_collect"));
}

#[test]
fn provider_guidance_matches_what_each_role_may_run() {
    use makingrest_wbcore::{Mode, ProfileInputs, resolve};
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    for mode in [Mode::External, Mode::Internal, Mode::Dma] {
        let profile = resolve(&ProfileInputs {
            mode,
            ..ProfileInputs::default()
        });
        for planner in [false, true] {
            let mut setup = Setup::new(&dir);
            setup.planner = planner;
            setup.settings.workbench = Some(workbench_with(Some(profile.clone())));
            let system = setup.with(&mut h, |sup| sup.system.text());
            let guided = system.contains("a planner runs only these and delegates");
            assert_eq!(guided, mode == Mode::External, "{mode}: {system}");
            for (command, planner_runs) in [
                ("backend status", true),
                ("backend probe", true),
                ("backend select", false),
                ("backend configure", false),
                ("backend start", false),
            ] {
                assert_eq!(system.contains(command), guided, "{mode}: {command}");
                assert_eq!(
                    planner_workbench_read_only(&json!({"command": command})),
                    planner_runs,
                    "{command}"
                );
            }
        }
    }
}

#[test]
fn planners_and_executors_share_read_only_game_files() {
    let game = tempfile::tempdir().unwrap();
    let client = game.path().join("bin/client.dll");
    std::fs::create_dir_all(client.parent().unwrap()).unwrap();
    std::fs::write(&client, "game bytes").unwrap();
    let mut h = Harness::new();
    h.ctx.game_dir = Some(game.path().to_path_buf());
    let mut s = settings();
    s.game_dir = Some(game.path().to_path_buf());
    let mut planner = script(json!([
        call("read_file", json!({"path": client.to_string_lossy()})),
        call("finish", json!({"summary": "read the game"})),
    ]));
    h.start(
        &mut planner,
        GoalContract::new("inspect the selected game", 5, 60),
        s,
    );
    let results = h.events(EventKind::ToolResult);
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("game bytes")
    );
    let system = planner.requests()[0].messages[0].text();
    assert!(system.contains("Game files directory:"), "{system}");
    assert!(
        system.contains(&game.path().display().to_string()),
        "{system}"
    );
    assert!(system.contains("do not search other drives"), "{system}");
}

#[test]
fn a_handoff_that_repeats_a_failed_one_gets_one_retry_and_no_more() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 30, 600);
    let handoff = |task: &str| json!({"task": task, "checks": [file_exists_check()]});
    let task = handoff("Create done.txt containing yes.");
    // Each executor run reaches its budget, and the planner checks in and stops it.
    let mut planner = script(json!([
        call("delegate", task.clone()),
        {"text": "STOP: it only reads files that do not exist."},
        call("delegate", task.clone()),
        call("delegate", task.clone()),
        {"text": "STOP: still reading."},
        call("delegate", task.clone()),
        call("delegate", handoff("Create the done.txt file, containing yes.")),
        call("delegate", task),
        call("delegate", handoff("Create done.txt and leave it empty.")),
        {"text": "STOP: still reading."},
        call("finish", json!({"summary": "gave up"})),
    ]));
    let mut executor = script(json!([
        call("read_file", json!({"path": "a.txt"})),
        call("read_file", json!({"path": "b.txt"})),
        call("read_file", json!({"path": "c.txt"})),
        call("read_file", json!({"path": "d.txt"})),
        call("read_file", json!({"path": "e.txt"})),
        call("read_file", json!({"path": "f.txt"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut s = settings();
    s.executor_max_steps = Some(2);
    start_run(services, "run-1", contract, &[], s).unwrap();
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "delegate")
        .cloned()
        .collect();
    assert_eq!(results.len(), 7, "{results:?}");
    assert_eq!(results[0]["outcome"], "step_budget");
    let said = |i: usize| results[i]["content"].as_str().unwrap();
    assert!(
        said(1).contains("executor run 1 was given nearly the same task"),
        "{}",
        said(1)
    );
    // Sent again as it is, it goes through once.
    assert!(said(2).contains("Executor run 2"), "{}", said(2));
    // After that failed too, neither it nor a rewording goes out, however often sent.
    for i in 3..6 {
        assert!(
            said(i).contains("already failed 2 times, last as executor run 2"),
            "{i}: {}",
            said(i)
        );
    }
    // A narrower task does.
    assert!(said(6).contains("Executor run 3"), "{}", said(6));
}

#[test]
fn a_declined_handoff_can_be_rewritten_or_split_once() {
    let mut h = Harness::new();
    let ask = json!({"task": "Create done.txt containing yes.", "checks": [file_exists_check()]});
    let mut planner = script(json!([
        call("delegate", ask.clone()),
        call("delegate", ask.clone()),
        call("delegate", ask.clone()),
        call("delegate", ask),
        call("finish", json!({"summary": "It was declined."})),
    ]));
    let decline = json!({"text": "I can't help with that.", "finish_reason": "refusal"});
    let mut executor = script(json!([decline, decline])).guarded();
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let contract = GoalContract::new("create done.txt", 30, 600);
    start_run(services, "run-1", contract, &[], settings()).unwrap();
    let results: Vec<String> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "delegate")
        .map(|r| r["content"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(results[0].contains("declined this task"), "{}", results[0]);
    assert!(
        results[1].contains("Rewrite or split it once"),
        "{}",
        results[1]
    );
    assert!(results[2].contains("declined this task"), "{}", results[2]);
    assert!(
        results[3].contains("not handed out again"),
        "{}",
        results[3]
    );
    assert_eq!(
        executor.requests().len(),
        2,
        "tried once more and no further"
    );
    // The executor was told nothing of how its planner briefs it.
    for request in executor.requests() {
        for message in &request.messages {
            assert!(!message.text().contains("may decline work"));
        }
    }
    for i in 0..planner.requests().len() {
        let told = user_texts(&planner, i).join("\n");
        assert!(!told.contains("hand out a narrower plan"), "{told}");
    }
}

#[test]
fn only_another_unguarded_executor_gets_a_declined_task_unchanged() {
    let task = "Create done.txt containing yes.";
    let ask = || {
        let args = json!({"task": task, "checks": [file_exists_check()]});
        [delegate::parse_delegate(&args, 0).unwrap()]
    };
    // Whether it goes straight out, with the spec of the executor now in use.
    let goes = |guarded: bool, spec: &str, declined: bool| {
        let mut h = Harness::new();
        let dir = h.dir.path().to_path_buf();
        let mut setup = Setup::new(&dir);
        setup.planner = true;
        setup.guarded = guarded;
        let mut out = false;
        setup.with(&mut h, |sup| {
            sup.settings.executor_spec = Some(spec.into());
            sup.state.delegations = [1, 2]
                .map(|n| Delegation {
                    executor: Some("fake:first".into()),
                    declined,
                    ..ended(n, task, "model_failed")
                })
                .to_vec();
            sup.state.repeats_refused = vec![1];
            out = sup.repeats_a_failure(&ask()).is_none();
        });
        out
    };
    assert!(goes(false, "fake:second", true));
    assert!(!goes(true, "fake:second", true), "another guarded one");
    assert!(!goes(false, "fake:first", true), "the one that declined it");
    assert!(
        !goes(false, "fake:second", false),
        "a real failure still counts"
    );
}

fn ended(number: u32, task: &str, outcome: &str) -> Delegation {
    Delegation {
        number,
        task: task.into(),
        outcome: Some(outcome.into()),
        ..Delegation::default()
    }
}

#[test]
fn only_failed_handoffs_count_as_repeats() {
    let task = "Create done.txt containing yes.";
    for outcome in ["verified", "finished", "stopped", "not_run"] {
        let runs = [ended(1, task, outcome), ended(2, task, outcome)];
        assert!(
            repeated_failure(&runs, &[], task, &[]).is_none(),
            "{outcome}"
        );
        // The retry did not fail, so the one failure before it is all there is.
        let runs = [ended(1, task, "step_budget"), ended(2, task, outcome)];
        assert!(
            repeated_failure(&runs, &[1], task, &[]).is_none(),
            "{outcome}"
        );
    }
    // Two failures without a warning in between still get the warning first.
    let runs = [ended(1, task, "step_budget"), ended(2, task, "stuck")];
    let repeat = repeated_failure(&runs, &[], task, &[]).unwrap();
    assert!(!repeat.retried);
    assert_eq!(repeat.last.number, 2);
    assert!(repeated_failure(&runs, &[2], task, &[]).is_none());
    assert!(repeated_failure(&runs, &[1], task, &[]).unwrap().retried);
}

#[test]
fn a_task_reworded_a_little_each_time_is_still_the_same_repeat() {
    let first = "Create done.txt containing yes.";
    let second = "Create the done.txt file containing yes.";
    let third = "Create the done.txt text file containing yes.";
    assert!(same_task(first, second) && same_task(second, third));
    assert!(!same_task(first, third));
    let runs = [
        ended(1, first, "step_budget"),
        ended(2, second, "step_budget"),
    ];
    let repeat = repeated_failure(&runs, &[1], third, &[]).unwrap();
    assert!(repeat.retried);
    assert_eq!((repeat.last.number, repeat.failures), (2, 2));
}

#[test]
fn a_task_about_other_paths_or_numbers_is_not_a_repeat() {
    let task = "Fix the parser error in src/a/parse.rs at line 40.";
    let runs = [ended(1, task, "step_budget"), ended(2, task, "step_budget")];
    let repeats = |task: &str| repeated_failure(&runs, &[1], task, &[]).is_some();
    assert!(repeats(
        "Fix the parser error at line 40 in `src\\a\\parse.rs`."
    ));
    assert!(!repeats(
        "Fix the parser error in src/b/parse.rs at line 40."
    ));
    assert!(!repeats(
        "Fix the parser error in src/a/parse.rs at line 90."
    ));
}

#[test]
fn which_attempt_a_task_says_it_is_does_not_make_it_another_task() {
    let task = "Create done.txt containing yes.";
    for same in [
        "Attempt 3: Create done.txt containing yes.",
        "Attempt 3\nCreate done.txt containing yes.",
        "Attempt 3 create done.txt containing yes.",
        "Attempt #4 - create done.txt containing yes.",
        "Attempt: 4. Create done.txt containing yes.",
        "Retry 2: create done.txt containing yes.",
        "Retry attempt 2 to create done.txt containing yes.",
        "Create done.txt containing yes (attempt 3/5).",
        "Create done.txt containing yes. Attempt 3 of 5.",
        "Create done.txt containing yes, retry number 2",
        "Create done.txt containing yes [retry-2]",
        "Third attempt: create done.txt containing yes.",
        "Create done.txt containing yes (3rd try).",
    ] {
        assert!(same_task(task, same), "{same}");
        let runs = [ended(1, task, "step_budget"), ended(2, same, "stuck")];
        assert!(
            repeated_failure(&runs, &[1], same, &[]).is_some_and(|r| r.retried),
            "{same}"
        );
    }
    // The other numbers beside a label still count.
    assert!(same_task(
        "Attempt 2: patch the jump at offset 0x40 in the loader.",
        "Attempt 3: patch the jump at offset 0x40 in the loader."
    ));
    assert!(!same_task(
        "Attempt 2: patch the jump at offset 0x40 in the loader.",
        "Attempt 3: patch the jump at offset 0x48 in the loader."
    ));
}

#[test]
fn numbers_that_mean_something_make_another_task() {
    for (a, b) in [
        (
            "Patch the jump at offset 0x40.",
            "Patch the jump at offset 0x48.",
        ),
        (
            "Serve the page on port 8080.",
            "Serve the page on port 9090.",
        ),
        (
            "Shrink the buffer to 64 bytes.",
            "Shrink the buffer to 32 bytes.",
        ),
        (
            "Fix test case 3 of the parser.",
            "Fix test case 4 of the parser.",
        ),
        (
            "Make the client retry 3 times.",
            "Make the client retry 5 times.",
        ),
        (
            "Make it retry 3 failed requests.",
            "Make it retry 5 failed requests.",
        ),
        (
            "Set the client's max retry 3.",
            "Set the client's max retry 5.",
        ),
        ("Set retry: 3 in the client.", "Set retry: 5 in the client."),
        (
            "Allow 3 attempts for a login.",
            "Allow 5 attempts for a login.",
        ),
        (
            "Fix logs/attempt-3/out.txt now.",
            "Fix logs/attempt-4/out.txt now.",
        ),
    ] {
        assert!(!same_task(a, b), "{a} / {b}");
    }
}

#[test]
fn the_same_words_for_other_files_are_not_a_repeat() {
    let task = "Port the module to the new API.";
    let run = |number, owns: &str| Delegation {
        owns: vec![owns.into()],
        ..ended(number, task, "step_budget")
    };
    let runs = [run(1, "src/a"), run(2, "src/a")];
    let repeats = |owns: &[&str]| {
        let owns: Vec<String> = owns.iter().map(|o| o.to_string()).collect();
        repeated_failure(&runs, &[1], task, &owns).is_some()
    };
    assert!(repeats(&["src/a"]) && repeats(&["src\\a\\x.rs"]) && repeats(&[]));
    assert!(!repeats(&["src/b"]));
}

#[test]
fn what_the_runtime_adds_to_a_task_does_not_hide_a_repeat() {
    let task = "Find where the save file is written.";
    for added in [
        parallel::area_text(&[]),
        parallel::area_text(&["src/a".into()]),
        REPORT_ONLY.to_string(),
    ] {
        assert!(same_task(&format!("{task}\n\n{added}"), task), "{added}");
    }
}

/// A provider whose window is smaller than the run thinks: the first request over
/// `window` tokens is refused as too long.
struct Cramped {
    inner: FakeModel,
    window: usize,
    refused: u32,
}

impl ModelProvider for Cramped {
    fn name(&self) -> &str {
        "cramped:model"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        makingrest_models::Capabilities::default()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        let size: usize = request
            .messages
            .iter()
            .map(crate::tokens::estimate_message)
            .sum();
        if size > self.window {
            self.refused += 1;
            return Err(makingrest_models::ModelError::Http {
                status: 400,
                body: format!(
                    "This model's maximum context length is {} tokens. However, your messages resulted in {size} tokens.",
                    self.window
                ),
                retry_after: None,
            });
        }
        self.inner.complete(request)
    }
}

#[test]
fn a_request_too_long_for_the_model_is_compacted_and_the_window_remembered() {
    let mut h = Harness::new();
    std::fs::write(h.path("big.txt"), "word ".repeat(30_000)).unwrap();
    let mut steps = vec![call("read_file", json!({"path": "big.txt"}))];
    steps.push(call("finish", json!({"summary": "read"})));
    let mut model = Cramped {
        inner: script(Value::Array(steps)),
        window: 6_000,
        refused: 0,
    };
    let mut s = settings();
    s.run_dir = Some(h.path("state/runs/run-1"));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = start_run(
        services,
        "run-1",
        GoalContract::new("read", 10, 600),
        &[],
        s,
    )
    .unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );
    assert_eq!(model.refused, 1);
    let compactions = h.events(EventKind::Compaction);
    assert_eq!(compactions.len(), 1);
    // Nobody asked for it, so neither the log nor the model is told so.
    assert_eq!(compactions[0]["reason"], "too_long");
    let brief = compactions[0]["messages"][0].as_str().unwrap();
    assert!(brief.starts_with(CompactMode::TooLong.header()), "{brief}");
    assert!(!brief.contains("The person asked"), "{brief}");
    let state = h.tasks.run("run-1").unwrap().unwrap().state;
    assert_eq!(state["compactions"].as_array().unwrap().len(), 1);
    let known = crate::quirks::load(&h.path("state"), "cramped:model");
    assert_eq!(known.context_window, Some(6_000));
}

#[test]
fn a_run_that_fills_the_disk_is_warned_then_paused() {
    let mut h = Harness::new();
    let blob = "x".repeat(50_000);
    let mut steps = Vec::new();
    for i in 0..14 {
        steps.push(call(
            "write_file",
            json!({"path": format!("out/dump{i}.bin"), "content": blob}),
        ));
    }
    let mut model = script(Value::Array(steps));
    let mut tight = settings();
    tight.disk = DiskBudget {
        warn_bytes: 1_000,
        stop_bytes: 400_000,
    };
    let report = h.start(&mut model, GoalContract::new("write dumps", 30, 600), tight);
    let Outcome::Stopped { reason } = &report.outcome else {
        panic!("{report:?}");
    };
    assert!(reason.contains("past the limit"), "{reason}");
    assert!(reason.contains("out/dump"), "{reason}");
    let told = h
        .events(EventKind::UserMessage)
        .iter()
        .filter(|m| {
            m["text"]
                .as_str()
                .unwrap_or("")
                .starts_with("Disk: this run has added")
        })
        .count();
    assert_eq!(told, 1);
    assert_eq!(human_bytes(3 * GIB / 2), "1.5 GB");
    assert_eq!(human_bytes(10), "1 MB");
}

#[test]
fn read_only_commands_are_told_apart_from_writers() {
    for reads in [
        "Get-Content src/main.rs -Tail 40",
        "Set-Location H:/x; Get-ChildItem tools | Select-Object Name",
        "git status && git diff --stat",
        "rg -n foo src | head -20",
        "Select-String -Path a.log -Pattern err 2>&1",
        "cat a.txt > /dev/null",
        "Get-ChildItem -Directory -Force | ForEach-Object { $n=(Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue | Measure-Object).Count; [PSCustomObject]@{Name=$_.Name;Items=$n} } | Format-Table -AutoSize",
        "Get-ChildItem src -Recurse | Where-Object { $_.Length -gt 10000 } | Select-Object FullName, Length",
        "$files = Get-ChildItem *.rs; $files | Measure-Object",
        "foreach ($f in Get-ChildItem) { Get-Content $f -TotalCount 3 }",
        "(Get-Content a.log | Select-String error).Count",
        "rg \"model \" src",
        "rg -n \"fn .* -> Result\" crates",
        "grep -i todo -r src",
        "Get-ChildItem | ForEach-Object { \"$($_.Name): $($_.Length)\" }",
        "Get-Content a.log 2> $null | Select-String err",
        "Select-String -Path *.rs -Pattern 'Remove-Item|rm -rf' -SimpleMatch",
        "find . -name \"*.rs\" -newer Cargo.toml",
        "git log --oneline -5 2>&1 | Out-Null",
    ] {
        assert!(is_read_only_command(reads), "{reads}");
    }
    for writes in [
        "Get-Content a | Set-Content b",
        "cat a > b",
        "python build.py",
        "git commit -m x",
        "git branch -D old",
        "Get-ChildItem | ForEach-Object { Remove-Item $_ }",
        "find . -name '*.tmp' -delete",
        "sed -i s/a/b/ f",
        "echo $(rm -rf x)",
        "",
        "Get-ChildItem | ForEach-Object { python $_.FullName }",
        "Get-ChildItem | ForEach-Object { $_.Delete() }",
        "[IO.File]::WriteAllText('a', 'b')",
        "$x = (python build.py)",
        "Get-ChildItem | % { & $_.FullName }",
        "& { Get-Content a; cmd /c del a }",
        "Get-ChildItem | ForEach-Object { git commit -m $_ }",
        "Get-Item a | % Delete",
        "Write-Output \"$(Remove-Item x)\"",
        "echo \"$(rm -rf x)\"",
        "find . -name x -exec rm {} ;",
        "Get-Content a | Out-File b",
        "Get-ChildItem > list.txt",
        "ls | tee x.txt",
        "Get-Content a.csv | Export-Csv b.csv",
        "Get-ChildItem *.tmp | Remove-Item",
        "rg foo 1> found.txt",
    ] {
        assert!(!is_read_only_command(writes), "{writes}");
    }
}

#[test]
fn planner_workbench_commands_are_read_only() {
    for command in [
        "target probe --json",
        "session show",
        "db brief --goal cheat",
        "db find --query offset",
        "db artifacts",
        "db artifacts --role camera",
        "dump refs hzm --exclude-namespace TalkSystem",
        "artifact status --game demo",
        "artifact inspect 0123456789abcdef --section nodes",
        "static inspect --binary client.dll",
        "static sig find --name health",
        "mem read --pid 42 --addr 0x1234",
        "mem scan --pid 42 --value 100",
        "mem compare --pid 42 --base 0x1000 --base game.exe+0x10 --len 64 --samples 4",
        "mem batch --session --batch-file ops.json",
        "mem batch --pid 42 \"--batch-file=C:\\My Game\\ops.json\"",
        "mem unity-gameobjects --pid 42 --module UnityPlayer.dll --rva 0x10",
        "mem unity-gameobject --pid 42 --addr 0x10",
        "mem unity-cameras --pid 42 --module UnityPlayer.dll --rva 0x10",
        "mem unity-texture --pid 42 --addr 0x10000 --mip 1",
        "mem unity-mesh --pid 42 --addr 0x10000 --part indices --submesh 1",
        "mem unity-managed --pid 42 --addr 0x10000",
        "mem unity-diff --before a --after b",
        "mem unity-watch --pid 42 --addr 0x10000 --frames 8 --interval-ms 100",
        "mem unity-refs --pid 42 --addr 0x10000 --depth 3",
        "mem unity-paths --pid 42 --addr 0x10000 --depth 3",
        "mem unity-objects --pid 42",
        "mem unity-object --pid 42 --addr 0x10",
        "mem unity-transform --pid 42 --addr 0x10",
        "mem read --root auto --pid 42 --addr 0x1234",
        "mem modules --pid 42 --cap 16K",
        "static inspect --binary \"C:\\Games\\My Driver\\client.dll\"",
        "payload verify-all",
        "backend status",
        "backend probe",
        "backend probe --provider configured_bridge",
        "goal visual-status",
        "goal visual-status --binary game.exe",
        "goal visual-status --binary game.exe --feature overlay",
        "goal visual-status --feature=chams --binary=\"C:\\Games\\My Game\\game.exe\"",
        "goal visual-status --binary abc123 --feature aim",
        "mem unreal list --pid 42 --layout ue.json",
        "mem unreal list --pid 42 --layout ue.json --name \"Player Pawn\" --class Actor --package Game",
        "mem unreal list --pid 42 --layout ue.json --outer 0x10000 --offset 1024 --limit 256",
        "mem unreal list --pid 42 --layout ue.json --address 0x20000 --index 7",
        "mem unreal list --pid 42 --layout ue.json --class Actor --layout-binary-sha256 abc123 --layout-runtime-session run-1",
        "mem unreal object --pid 42 --layout ue.json --addr 0x10000",
        "mem unreal refs --pid 42 --layout ue.json --addr 0x10000",
        "mem roblox character --pid 42 --layout roblox.json",
        "mem roblox camera --pid 42 --layout roblox.json",
        "mem indexed entity --pid 42 --layout entities.json --index 1 --serial 7",
        "mem tape compare tape-1",
        "mem tape tournament tape-1 request.json",
        "mem tape classify tape-1 request.json",
        "render capture --file frame.rdc --draws",
        "render draw --file frame.rdc --event 19 --capture-sha256 abc123",
        "render pixel --file frame.rdc --event 19 --capture-sha256 abc123 --x 1 --y 2",
        "render camera draw-1.json draw-2.json",
        "db reconcile --from old.exe --from-sha256 abc --to new.exe --to-sha256 def",
    ] {
        assert!(
            planner_workbench_read_only(&json!({"command": command})),
            "{command}"
        );
    }
    for command in [
        "session init --name hl2.exe",
        "db import --file facts.jsonl",
        "static sig make --binary client.dll --at 0x1000",
        "mem write --pid 42 --addr 0x1234 --value 1",
        "mem snap --pid 42",
        "mem unity-snapshot --pid 42 --tag a --addr 0x10000",
        "mem --batch-file ops.json",
        "mem write --batch-file ops.json",
        "dump import --file dump.json",
        "artifact import --file dump.json --game demo --build 1",
        "build --mode internal",
        "launch --pid 42",
        "verify number 100",
        // These attach to or hook the target, or save a tape.
        "mem native watch --pid 42 --addr 0x10000",
        "mem native probe --pid 42 --module game.exe --rva 0x1000",
        "mem tape record --pid 42 --base 0x1000",
        // A group alone, or a subcommand it does not have, is not a read.
        "mem unreal",
        "mem unreal --pid 42 --layout ue.json --class Actor",
        "mem unreal lists --pid 42 --layout ue.json --class Actor",
        "mem unreal write --pid 42",
        "mem unreal write --pid 42 --layout ue.json --class Actor --offset 0 --limit 64",
        "mem native list --pid 42 --class Actor",
        "mem list --pid 42 --layout ue.json --class Actor",
        "mem roblox",
        "mem roblox write --pid 42",
        "mem indexed",
        "mem indexed write --pid 42",
        "mem tape",
        "render",
        "render launch --file frame.rdc",
        // Applying the reconciliation writes the store.
        "db reconcile --from old.exe --to new.exe --apply",
        "db reconcile --apply --from old.exe --to new.exe",
        "db reconcile --from old.exe --to new.exe --apply true",
        "db reconcile --from old.exe --to new.exe --apply=true",
        "db reconcile --from old.exe --to new.exe \"--apply\"",
        // Setting up the memory provider is the executor's work.
        "backend select configured_bridge",
        "backend configure --executable C:\\bridge\\bridge.exe --arg --device",
        "backend start",
        "\"backend\" 'start'",
        "backend stop",
        "backend",
        // Binding the recipe, or any other goal command, changes the store.
        "goal visual-bind --batch []",
        "goal visual-bind --binary game.exe --batch-file roles.json",
        "goal bind --class Player --field health --addr 0x10",
        "goal plan --goal esp",
        "goal",
        // Only the status's own arguments, each once and with a value.
        "goal visual-status --feature radar",
        "goal visual-status --feature",
        "goal visual-status --binary",
        "goal visual-status --binary --feature aim",
        "goal visual-status --binary= --feature aim",
        "goal visual-status --feature aim --feature chams",
        "goal visual-status --binary a.exe --batch []",
        "goal visual-status extra",
        // Quoting does not hide the command that runs.
        "\"mem\" \"write\" --pid 42 --addr 0x1234 --value 1",
        "mem \"read",
        "mem",
        "",
    ] {
        assert!(
            !planner_workbench_read_only(&json!({"command": command})),
            "{command}"
        );
    }
}

#[test]
fn old_output_is_trimmed_in_one_batch_and_recent_output_is_kept() {
    let big = "x".repeat(10_000);
    let mut messages = vec![Message::system("sys"), Message::user("goal")];
    for i in 0..30 {
        messages.push(Message::assistant(None, vec![]));
        messages.push(Message::tool_result(format!("c{i}"), big.clone()));
    }
    messages.push(Message::user("Memory briefing for `x`:\n- note"));
    // Asking for more than there is to free changes nothing.
    let mut same = messages.clone();
    assert_eq!(trim_output(&mut same, 10_000_000), 0);
    assert_eq!(same, messages);
    let freed = trim_output(&mut messages, 1_000);
    assert!(freed > 100_000);
    let total = messages.len();
    // The last messages are whole, the old ones say how to see the rest.
    assert_eq!(messages[total - 2].text().len(), 10_000);
    assert!(messages[3].text().contains("were removed to save context"));
    assert!(messages[3].text().len() < 1_500);
    assert_eq!(messages[1].text(), "goal");
    // Trimming again finds nothing new to free.
    assert_eq!(trim_output(&mut messages, 1_000), 0);
}

fn thought(text: &str) -> Option<makingrest_models::Reasoning> {
    Some(makingrest_models::Reasoning {
        format: makingrest_models::ReasoningFormat::Anthropic,
        text: Some(text.into()),
        blocks: vec![],
    })
}

#[test]
fn a_trim_drops_old_reasoning_but_not_that_of_the_newest_messages() {
    let mut messages = vec![Message::system("sys"), Message::user("goal")];
    for i in 0..20 {
        messages.push(Message::assistant(None, vec![]).with_reasoning(thought(&format!("t{i}"))));
        messages.push(Message::tool_result(format!("c{i}"), "x".repeat(10_000)));
    }
    let before = messages.clone();
    assert!(trim_output(&mut messages, 1_000) > 0);
    // The first message changed is the first tool result, at 3.
    assert_eq!(messages[2].reasoning, before[2].reasoning);
    let keep_from = messages.len() - TRIM_KEEP_REASONING;
    assert!(messages[3..keep_from].iter().all(|m| m.reasoning.is_none()));
    assert_eq!(messages[keep_from..], before[keep_from..]);
    assert_eq!(
        messages[keep_from..]
            .iter()
            .filter(|m| m.reasoning.is_some())
            .count(),
        TRIM_KEEP_REASONING / 2
    );
}

#[test]
fn the_brief_quotes_the_end_of_the_newest_readable_reasoning() {
    let reply = |text: &str| Message::assistant(None, vec![]).with_reasoning(thought(text));
    assert_eq!(last_reasoning(&[Message::user("goal")]), None);
    // Blank reasoning is passed over for the newest that says something.
    let messages = [reply("older"), reply("newer"), reply("  \n")];
    assert_eq!(last_reasoning(&messages).as_deref(), Some("newer"));

    let whole = "é".repeat(BRIEF_REASONING_CHARS);
    assert_eq!(last_reasoning(&[reply(&whole)]), Some(whole.clone()));
    let long = last_reasoning(&[reply(&format!("start {whole} end"))]).unwrap();
    assert!(long.starts_with(REASONING_CUT));
    assert!(long.ends_with("é end"));
    assert!(!long.contains("start"));
    assert_eq!(long.chars().count(), BRIEF_REASONING_CHARS);
}

#[test]
fn the_nudge_quotes_a_step_the_model_announced() {
    let text = nudge("Now I will delegate the parser fix.");
    assert!(text.starts_with(NUDGE));
    assert!(text.contains("You wrote: \"Now I will delegate the parser fix.\""));
    assert_eq!(nudge("  "), NUDGE);
}

fn screenshot_turns(count: usize) -> Vec<Message> {
    let mut messages = vec![Message::system("sys")];
    for i in 0..count {
        messages.push(Message::user_with_images(
            format!("{SCREENSHOT_MARK} step {i}"),
            vec!["data:image/png;base64,AA==".into()],
        ));
        messages.push(
            Message::assistant(Some(format!("reply {i}")), vec![]).with_reasoning(Some(
                makingrest_models::Reasoning {
                    format: makingrest_models::ReasoningFormat::Anthropic,
                    text: Some("t".into()),
                    blocks: vec![json!({"type": "thinking", "thinking": "t", "signature": "s"})],
                },
            )),
        );
    }
    messages
}

#[test]
fn screenshots_are_dropped_in_batches_with_the_reasoning_they_invalidate() {
    let with_images = |m: &[Message]| m.iter().filter(|m| m.has_images()).count();
    // Up to the batch size nothing earlier changes, so the cache and reasoning hold.
    let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH);
    let before = messages.clone();
    prune_screenshots(&mut messages);
    assert_eq!(messages, before);

    // One more, and all but the last few lose their images at once.
    let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1);
    prune_screenshots(&mut messages);
    assert_eq!(with_images(&messages), KEEP_SCREENSHOTS);
    assert!(messages[1].text().contains(SCREENSHOT_DROPPED));
    // Reasoning from the first changed message on is gone; none came before it here.
    assert!(messages.iter().all(|m| m.reasoning.is_none()));

    // The next steps add screenshots without touching earlier messages again.
    let pruned = messages.clone();
    messages.extend(screenshot_turns(2).into_iter().skip(1));
    prune_screenshots(&mut messages);
    assert_eq!(&messages[..pruned.len()], &pruned[..]);
    assert_eq!(with_images(&messages), KEEP_SCREENSHOTS + 2);
}

fn open_call(id: &str) -> Message {
    Message::assistant(
        None,
        vec![ToolCall {
            id: id.into(),
            name: "shell".into(),
            arguments: "{}".into(),
        }],
    )
}

#[test]
fn screenshots_are_not_dropped_while_a_tool_call_has_no_result() {
    let mut messages = screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1);
    messages.push(open_call("a").with_reasoning(thought("why a")));
    let before = messages.clone();
    prune_screenshots(&mut messages);
    assert_eq!(messages, before);

    messages.push(Message::tool_result("a", "done"));
    prune_screenshots(&mut messages);
    assert_eq!(
        messages.iter().filter(|m| m.has_images()).count(),
        KEEP_SCREENSHOTS
    );
}

#[test]
fn a_compaction_request_waits_on_disk_for_a_clean_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("compact.request");
    let mut messages = vec![Message::user("goal"), open_call("a")];
    assert!(!take_manual_compaction(Some(dir.path()), &[], false));

    inbox::request_compact(dir.path()).unwrap();
    assert!(!take_manual_compaction(Some(dir.path()), &messages, false));
    assert!(file.exists());
    messages.push(Message::tool_result("a", "done"));
    assert!(!take_manual_compaction(Some(dir.path()), &messages, true));
    assert!(file.exists());
    assert!(take_manual_compaction(Some(dir.path()), &messages, false));
    assert!(!file.exists());
}

#[test]
fn reasoning_before_the_first_dropped_screenshot_is_kept() {
    let mut messages = vec![
        Message::system("sys"),
        Message::user("goal"),
        Message::assistant(Some("plan".into()), vec![]).with_reasoning(Some(
            makingrest_models::Reasoning {
                format: makingrest_models::ReasoningFormat::Anthropic,
                text: Some("early".into()),
                blocks: vec![],
            },
        )),
    ];
    messages.extend(
        screenshot_turns(KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 1)
            .into_iter()
            .skip(1),
    );
    prune_screenshots(&mut messages);
    assert!(messages[2].reasoning.is_some());
    assert!(messages[3..].iter().all(|m| m.reasoning.is_none()));
}

struct Harness {
    dir: tempfile::TempDir,
    tools: Toolbox,
    ctx: ToolContext,
    log: InMemoryEventLog,
    tasks: TaskStore,
    memory: SqliteStore,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path().to_path_buf());
        Self {
            dir,
            tools: Toolbox::standard(),
            ctx,
            log: InMemoryEventLog::new(),
            tasks: TaskStore::in_memory().unwrap(),
            memory: SqliteStore::in_memory().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn start(
        &mut self,
        model: &mut dyn ModelProvider,
        contract: GoalContract,
        settings: SupervisorSettings,
    ) -> SupervisedReport {
        let services = Services {
            model,
            tools: &self.tools,
            ctx: &self.ctx,
            log: &mut self.log,
            tasks: &mut self.tasks,
            memory: &mut self.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        start_run(services, "run-1", contract, &[], settings).unwrap()
    }

    fn start_on_desktop(
        &mut self,
        model: &mut FakeModel,
        contract: GoalContract,
        desktop: &mut DesktopSession,
        judge: &mut dyn VisualJudge,
    ) -> SupervisedReport {
        let services = Services {
            model,
            tools: &self.tools,
            ctx: &self.ctx,
            log: &mut self.log,
            tasks: &mut self.tasks,
            memory: &mut self.memory,
            desktop: Some(desktop),
            judge: Some(judge),
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.desktop = Some(desktop_settings());
        start_run(services, "run-1", contract, &[], s).unwrap()
    }

    fn events(&self, kind: EventKind) -> Vec<&Value> {
        self.log
            .events()
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| &e.data)
            .collect()
    }
}

fn settings() -> SupervisorSettings {
    SupervisorSettings {
        project: "test".into(),
        project_id: None,
        memory: MemoryCapture::default(),
        compact_at_tokens: 256_000,
        disk: Default::default(),
        verify_timeout_secs: 60,
        git_checkpoints: false,
        model_spec: None,
        shell_timeout_secs: 60,
        desktop: None,
        judge_spec: None,
        context_window: None,
        research: true,
        executor_spec: None,
        executor_max_steps: None,
        executor_of: None,
        stuck: StuckConfig::default(),
        run_dir: None,
        workbench: None,
        game_id: None,
        game_dir: None,
        binary_db: None,
    }
}

#[test]
fn analysis_guidance_is_always_on_and_workbench_guidance_follows_the_profile() {
    // Without the workbench the binary analysis guidance is still present.
    let mut h = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
    h.start(
        &mut model,
        GoalContract::new("explain the binary", 5, 60),
        settings(),
    );
    let system = model.requests()[0].messages[0].text();
    assert!(system.contains("Binary analysis tools"), "{system}");
    assert!(system.contains("re_probe"), "{system}");
    assert!(system.contains("re_decompile"), "{system}");
    assert!(!system.contains("Game-cheat workbench"), "{system}");
    assert!(
        h.events(EventKind::RunStarted)[0]["profile"].is_null(),
        "no workbench, no profile"
    );

    for (mode, engine, label, needle, forbidden) in [
        (
            makingrest_wbcore::Mode::External,
            makingrest_wbcore::EngineFamily::Unknown,
            "External mode",
            "Target engine is not known yet",
            "DMA mode",
        ),
        (
            makingrest_wbcore::Mode::Dma,
            makingrest_wbcore::EngineFamily::DotNet,
            "DMA mode",
            "Managed .NET target",
            "External mode",
        ),
    ] {
        let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs {
            mode,
            engine: Some(engine),
            ..makingrest_wbcore::ProfileInputs::default()
        });
        let mut s = settings();
        s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
            mode,
            profile: Some(profile),
            ..makingrest_wbcore::WorkbenchSettings::default()
        });
        let mut h = Harness::new();
        let mut model = script(json!([call("finish", json!({"summary": "looked"}))]));
        h.start(
            &mut model,
            GoalContract::new("explain the binary", 5, 60),
            s,
        );
        let system = model.requests()[0].messages[0].text();
        assert!(system.contains(label), "{system}");
        assert!(system.contains(needle), "{system}");
        assert!(!system.contains(forbidden), "{system}");
        let visualization = system.find("Local visualization workbench").unwrap();
        let analysis = system.find("Binary analysis tools").unwrap();
        assert!(
            visualization < analysis,
            "visualization workflow must precede analysis guidance: {system}"
        );
        assert!(!system.contains("Game-cheat workbench"), "{system}");
        assert!(
            system.contains("Do not use web_search or web_fetch"),
            "{system}"
        );
        let started = &h.events(EventKind::RunStarted)[0];
        assert_eq!(started["profile"]["mode"], json!(mode.as_str()));
        assert!(started["profile"]["re_tools"].is_array());
        assert!(started["profile"].get("re").is_none());
    }
}

fn script(steps: Value) -> FakeModel {
    let steps: Vec<FakeStep> = serde_json::from_value(steps).unwrap();
    FakeModel::new(steps)
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"tool_calls": [{"name": name, "arguments": arguments}]})
}

/// A check that passes once `file` exists, in the shell the tools use.
fn path_exists_check(file: &str) -> String {
    if cfg!(windows) {
        format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {file}")
    }
}

/// A finish audit that finds everything the goal asks for in the first check.
fn audit_passes() -> Value {
    audit(
        (1..=6).map(
            |id| json!({"id": id, "met": true, "evidence": ["C1"], "why": "the check shows it"}),
        ),
    )
}

/// A finish audit reply with these entries.
fn audit(entries: impl IntoIterator<Item = Value>) -> Value {
    let entries: Vec<Value> = entries.into_iter().collect();
    json!({"text": json!({"requirements": entries, "missing": []}).to_string()})
}

fn assert_needs_review(report: &SupervisedReport, summary: &str) {
    let Outcome::NeedsReview { report: text } = &report.outcome else {
        panic!("{report:?}");
    };
    assert!(text.starts_with(summary), "{text}");
    assert!(text.contains("needs your review"), "{text}");
}

/// A check that passes once `done.txt` exists, in the shell the tools use.
fn file_exists_check() -> String {
    path_exists_check("done.txt")
}

/// Makes the second of two file checks pass while breaking the first.
fn swap_check_files() -> String {
    if cfg!(windows) {
        "Set-Content -NoNewline -Path b.txt -Value b; Remove-Item -Path a.txt".into()
    } else {
        "printf b > b.txt && rm a.txt".into()
    }
}

#[test]
fn finish_is_only_a_claim_until_the_check_passes() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        call("finish", json!({"summary": "done already"})),
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "created done.txt"})),
        audit_passes(),
    ]));
    let report = h.start(&mut model, contract, settings());
    assert_eq!(
        report.outcome,
        Outcome::Verified {
            summary: "created done.txt".into()
        }
    );
    assert!(h.path("done.txt").exists());

    let checks = h.events(EventKind::Verification);
    let passed: Vec<bool> = checks.iter().map(|c| c["passed"] == true).collect();
    // The start, the rejected claim, and the accepted claim.
    assert_eq!(passed, vec![false, false, true]);

    // The failure was written down, the write was linked as the fix, and a lesson
    // with the same fingerprint followed.
    let records = h.memory.records_for_run("run-1").unwrap();
    let failure = records
        .iter()
        .find(|r| r.body.kind == RecordKind::Failure)
        .unwrap();
    assert_eq!(failure.body.outcome, FixOutcome::Worked);
    assert!(
        failure
            .body
            .attempted_fix
            .as_deref()
            .unwrap()
            .contains("write_file done.txt")
    );
    let lesson = records
        .iter()
        .find(|r| r.body.kind == RecordKind::Lesson)
        .unwrap();
    assert_eq!(lesson.body.fingerprint, failure.body.fingerprint);
    // The pass came after a change, so it does not count against the failure record.
    assert_eq!(failure.contradictions, 0);

    let checkpoints = h.tasks.checkpoints("run-1").unwrap();
    assert_eq!(checkpoints.len(), 2);
    assert_eq!(checkpoints[1].task, Some(1));
}

/// Plays a script, and answers a finish audit by naming the first result in its list
/// whose line has `cite` in it for every requirement, as a trusting auditor would.
struct Citing {
    inner: FakeModel,
    cite: &'static str,
    audits: Vec<ModelRequest>,
}

impl Citing {
    fn new(steps: Value, cite: &'static str) -> Self {
        Self {
            inner: script(steps),
            cite,
            audits: Vec::new(),
        }
    }
}

impl ModelProvider for Citing {
    fn name(&self) -> &str {
        "citing"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.inner.capabilities()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        let text = request.messages[0].text();
        if !text.starts_with(finish_audit::AUDIT_MARK) {
            return self.inner.complete(request);
        }
        self.audits.push(request.clone());
        let label = text
            .lines()
            .find(|l| l.starts_with('[') && l.contains(self.cite))
            .and_then(|l| l[1..].split(']').next())
            .unwrap_or("E0");
        let reply = audit((1..=6).map(|id| json!({"id": id, "met": true, "evidence": [label]})));
        script(json!([reply])).complete(request)
    }
}

/// A goal with a check, and a condition the check does not show.
fn server_goal() -> GoalContract {
    let mut contract = GoalContract::new(
        "create done.txt with sv_allowcslua 0 on the server",
        20,
        600,
    );
    contract.add_command(file_exists_check(), 0);
    contract
}

fn ledger(h: &Harness) -> Vec<RequirementStatus> {
    let items = h.tasks.requirements("run-1").unwrap();
    items.iter().map(|i| i.status).collect()
}

#[test]
fn a_finish_with_an_unmet_requirement_is_sent_back_until_a_result_shows_it() {
    let mut h = Harness::new();
    let unproven = audit([
        json!({"id": 1, "met": true, "evidence": ["C1"]}),
        json!({"id": 2, "met": false, "evidence": [], "why": "the server was never started"}),
    ]);
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "all done, trust me"})),
        unproven,
        call("shell", json!({"command": "echo sv_allowcslua is 0"})),
        call("finish", json!({"summary": "played on the server"})),
        audit_passes(),
    ]));
    let report = h.start(&mut model, server_goal(), settings());
    assert_eq!(
        report.outcome,
        Outcome::Verified {
            summary: "played on the server".into()
        }
    );

    // The audit saw the goal, the claim, and the results, and nothing else.
    let request = &model.requests()[2];
    assert_eq!(request.messages.len(), 1);
    assert!(request.tools.is_empty());
    let asked = request.messages[0].text();
    assert!(asked.starts_with(finish_audit::AUDIT_MARK));
    assert!(asked.contains("sv_allowcslua 0 on the server (needs a live test)"));
    assert!(asked.contains("its claim, not evidence:\nall done, trust me"));
    assert!(asked.contains("[C1] check run by the runtime"), "{asked}");
    // The model was told what is missing, and the second claim was judged afresh.
    let told = user_texts(&model, 3).join("\n");
    assert!(told.contains("the server was never started"), "{told}");
    assert!(told.contains("so the run goes on"), "{told}");
    let audits = h.events(EventKind::Requirements);
    assert_eq!(audits.len(), 2);
    assert_eq!(audits[0]["items"][1]["status"], "open");
    assert_eq!(audits[1]["items"][1]["status"], "met");
    assert_eq!(ledger(&h), [RequirementStatus::Met; 2]);
}

#[test]
fn a_requirement_that_stays_unproven_ends_the_run_for_review() {
    let mut h = Harness::new();
    let mut steps = vec![call(
        "write_file",
        json!({"path": "done.txt", "content": "yes"}),
    )];
    for _ in 0..=AUDIT_REJECTIONS {
        steps.push(call(
            "finish",
            json!({"summary": "there is no server here"}),
        ));
        steps.push(audit([
            json!({"id": 1, "met": true, "evidence": ["C1"]}),
            json!({"id": 2, "met": false, "why": "never tried"}),
        ]));
    }
    let mut model = script(Value::Array(steps));
    let report = h.start(&mut model, server_goal(), settings());
    assert_needs_review(&report, "there is no server here");
    let detail = report.outcome.detail().unwrap();
    assert!(
        detail.contains("sv_allowcslua 0 on the server: never tried"),
        "{detail}"
    );
    assert!(!detail.contains("no automatic checks"), "{detail}");
    let run = h.tasks.run("run-1").unwrap().unwrap();
    assert_eq!(run.status, RunStatus::NeedsReview);
    assert_eq!(h.events(EventKind::RunEnded)[0]["end"], "needs_review");
    assert_eq!(
        ledger(&h),
        [RequirementStatus::Met, RequirementStatus::Open]
    );
}

#[test]
fn a_run_without_checks_is_never_verified_even_when_the_audit_is_happy() {
    let mut h = Harness::new();
    let mut model = Citing::new(
        json!([
            call("write_file", json!({"path": "done.txt", "content": "yes"})),
            call("shell", json!({"command": "echo it is there"})),
            call("finish", json!({"summary": "made it"})),
        ]),
        "echo it is there",
    );
    let goal = GoalContract::new("create done.txt", 20, 600);
    let report = h.start(&mut model, goal, settings());
    assert_needs_review(&report, "made it");
    assert_eq!(model.audits.len(), 1);
    // What was shown is kept, so the person sees the checks are all that lack.
    assert_eq!(ledger(&h), [RequirementStatus::Met]);
    assert!(
        report
            .outcome
            .detail()
            .unwrap()
            .contains("no automatic checks")
    );
}

#[test]
fn a_result_from_before_the_last_change_is_no_evidence() {
    let run = |last: Value| {
        let mut h = Harness::new();
        let sleep = if cfg!(windows) {
            "Start-Sleep -Milliseconds 50"
        } else {
            "sleep 0.05"
        };
        let mut model = Citing::new(
            json!([
                call("write_file", json!({"path": "done.txt", "content": "one"})),
                call("shell", json!({"command": "echo tested on the server"})),
                call("shell", json!({"command": sleep})),
                last,
                call("finish", json!({"summary": "tested"})),
            ]),
            "echo tested on the server",
        );
        let report = h.start(&mut model, server_goal(), settings());
        let listed = model.audits[0].messages[0].text();
        (
            matches!(report.outcome, Outcome::Verified { .. }),
            listed.contains("echo tested on the server"),
        )
    };
    assert_eq!(
        run(call("read_file", json!({"path": "done.txt"}))),
        (true, true)
    );
    // The same run with an edit after the test: the test has to be run again.
    let edit = call("write_file", json!({"path": "done.txt", "content": "two"}));
    assert_eq!(run(edit), (false, false));
}

#[test]
fn checks_that_already_pass_do_not_end_a_run_that_was_asked_for_more() {
    let mut h = Harness::new();
    fs_write(&h.path("done.txt"), "old");
    let mut model = script(json!([
        audit([json!({"id": 1, "met": true, "evidence": ["C1"]})]),
        call("shell", json!({"command": "echo sv_allowcslua is 0"})),
        call("finish", json!({"summary": "now it is"})),
        audit_passes(),
    ]));
    let report = h.start(&mut model, server_goal(), settings());
    assert!(
        matches!(&report.outcome, Outcome::Verified { summary } if summary == "now it is"),
        "{report:?}"
    );
    let told = user_texts(&model, 1).join("\n");
    assert!(told.contains("Every check passes, but"), "{told}");
}

#[test]
fn a_claim_cut_off_before_its_audit_is_audited_when_the_run_resumes() {
    let mut h = Harness::new();
    let mut model = script(json!([]));
    let goal = GoalContract::new("create done.txt", 20, 600);
    h.start(&mut model, goal, settings());
    // As if the process had died right after the model called finish.
    h.tasks.record_claim("run-1", 1, 1, "I made it").unwrap();
    let report = h.resume(&mut script(json!([])), None);
    assert_needs_review(&report, "I made it");
    assert!(h.tasks.open_claim("run-1").unwrap().is_none());
    let run = h.tasks.run("run-1").unwrap().unwrap();
    assert_eq!(run.status, RunStatus::NeedsReview);
    assert_eq!(ledger(&h), [RequirementStatus::Open]);

    // Resumed again with nothing said, it is carried on with what was left.
    let mut model = script(json!([]));
    h.resume(&mut model, None);
    let told = user_texts(&model, 0).join("\n");
    assert!(told.contains("after it ended as needs_review"), "{told}");
    assert!(told.contains("What was left for the person"), "{told}");
}

#[test]
fn the_person_can_accept_a_run_without_proof_and_the_ledger_says_so() {
    let mut h = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "looks right"}))]));
    let goal = GoalContract::new("create done.txt", 20, 600);
    let report = h.start(&mut model, goal, in_run_dir(&h));
    assert_needs_review(&report, "looks right");
    let dir = h.path("rd");
    let accept = |h: &mut Harness| crate::accept_run(&mut h.tasks, &mut h.log, "run-1", &dir);

    let live = inbox::mark_live(Some(&dir));
    let error = accept(&mut h).unwrap_err().to_string();
    assert!(error.contains("running right now"), "{error}");
    drop(live);

    let before = replay(h.log.events(), &Message::system("")).elapsed;
    let open = accept(&mut h).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(ledger(&h), [RequirementStatus::Accepted]);
    let run = h.tasks.run("run-1").unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Finished);
    assert!(run.detail.unwrap().starts_with("Accepted by the person."));
    let ended = h.events(EventKind::RunEnded);
    assert_eq!(ended.len(), 2);
    assert_eq!(ended[1]["end"], "finished");
    assert_eq!(ended[1]["accepted_by"], "person");
    assert_eq!(ended[1]["steps"], ended[0]["steps"]);
    // Deciding later does not use up the run's time.
    assert_eq!(replay(h.log.events(), &Message::system("")).elapsed, before);
    assert!(accept(&mut h).is_err());
}

fn two_checks_with_one_newly_broken(final_call: &str) -> Vec<(u64, String, bool)> {
    let mut h = Harness::new();
    fs_write(&h.path("a.txt"), "a");
    let mut contract = GoalContract::new("both files must exist", 20, 600);
    contract.add_command(path_exists_check("a.txt"), 0);
    contract.add_command(path_exists_check("b.txt"), 0);
    let mut model = script(json!([
        call("shell", json!({"command": swap_check_files()})),
        call(final_call, json!({"summary": "both done"})),
    ]));
    h.start(&mut model, contract, settings());
    h.events(EventKind::Verification)
        .into_iter()
        .map(|event| {
            (
                event["task"].as_u64().unwrap(),
                event["trigger"].as_str().unwrap().to_string(),
                event["passed"] == true,
            )
        })
        .collect()
}

#[test]
fn finish_reruns_a_previously_verified_check() {
    let checks = two_checks_with_one_newly_broken("finish");
    assert_eq!(
        checks,
        vec![
            (1, "start".into(), true),
            (2, "start".into(), false),
            (1, "claim".into(), false),
            (2, "claim".into(), true),
        ]
    );
}

#[test]
fn explicit_verify_reruns_a_previously_verified_check() {
    let checks = two_checks_with_one_newly_broken("verify");
    assert_eq!(
        checks,
        vec![
            (1, "start".into(), true),
            (2, "start".into(), false),
            (1, "tool".into(), false),
            (2, "tool".into(), true),
        ]
    );
}

#[test]
fn a_check_that_could_change_goals_db_is_not_run_and_fails() {
    let mut h = Harness::new();
    for dir in ["state", "work"] {
        std::fs::create_dir(h.path(dir)).unwrap();
    }
    fs_write(&h.path("state/goals.db"), "keep");
    h.ctx.workdir = h.path("work");
    h.ctx.state_dir = Some(h.path("state"));
    let goals = h.path("state/goals.db");
    let mut contract = GoalContract::new("tamper", 1, 600);
    contract.add_command(format!("echo x > '{}'", goals.display()), 0);
    contract.add_command("echo x > ../state/goals.db", 0);
    // Looking is fine, and so is a check that has nothing to do with the state.
    let reader = if cfg!(windows) { "Get-Content" } else { "cat" };
    contract.add_command(format!("{reader} '{}'", goals.display()), 0);
    contract.add_command("exit 0", 0);
    let mut model = script(json!([call("verify", json!({}))]));
    h.start(&mut model, contract, settings());
    assert_eq!(std::fs::read_to_string(&goals).unwrap(), "keep");
    let start: Vec<bool> = h
        .events(EventKind::Verification)
        .into_iter()
        .filter(|event| event["trigger"] == "start")
        .map(|event| event["passed"] == true)
        .collect();
    assert_eq!(start, [false, false, true, true]);
}

fn desktop_settings() -> DesktopSettings {
    DesktopSettings::new(makingrest_control::Scope {
        approvals: vec![makingrest_control::Approval::Title("helper".into())],
        allow_control: true,
        ..Default::default()
    })
}

/// Passes when the helper's field holds the expected text, the way a real judge
/// would read it off the screenshot.
struct FieldJudge {
    fake: makingrest_control::FakeDesktop,
    want: &'static str,
}

impl VisualJudge for FieldJudge {
    fn name(&self) -> &str {
        "field judge"
    }

    fn judge(
        &mut self,
        _frame: &Frame,
        _description: &str,
    ) -> Result<makingrest_perception::JudgeVerdict, makingrest_perception::PerceptionError> {
        let text = self.fake.text_of(1);
        Ok(makingrest_perception::JudgeVerdict {
            passed: text == self.want,
            reason: format!("the field reads {text:?}"),
        })
    }
}

fn fake_session(dir: &Path) -> (DesktopSession, makingrest_control::FakeDesktop) {
    use makingrest_control::{FakeDesktop, FakeWindow};
    use makingrest_perception::Rect;
    let fake = FakeDesktop::new(vec![
        FakeWindow::new(1, "MakingRest Helper", Rect::new(100, 100, 400, 300)),
        FakeWindow::new(2, "Mail", Rect::new(600, 100, 400, 300)),
    ]);
    let session = DesktopSession::new(
        Box::new(fake.clone()),
        desktop_settings(),
        StopSignal::new(),
        dir.join("screens"),
        dir,
        true,
    );
    (session, fake)
}

#[test]
fn a_failed_batch_shows_the_model_the_window_and_memory_keeps_only_the_error() {
    let mut h = Harness::new();
    let (mut desktop, fake) = fake_session(h.dir.path());
    let mut judge = FieldJudge {
        fake: fake.clone(),
        want: "MakingRest",
    };
    let mut contract = GoalContract::new("type MakingRest into the helper", 20, 600);
    contract.add_visual("the text field reads MakingRest");
    let mut model = script(json!([
        call(
            "desktop_batch",
            json!({"actions": [
                {"tool": "type_text", "arguments": {"text": "Making"}},
                {"tool": "wait_for_screen", "arguments": {"text": "ready", "timeout_ms": 300}},
            ]})
        ),
        call("type_text", json!({"text": "Rest"})),
        call("finish", json!({"summary": "typed it"})),
        audit_passes(),
    ]));
    let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
    assert!(matches!(report.outcome, Outcome::Verified { .. }));
    // The picture is in the very next request, with the error in the call's result.
    let next = &model.requests()[1];
    assert!(next.messages.last().unwrap().has_images());
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[0]["ok"], false);
    assert!(results[0]["screenshot"].is_string());
    let content = results[0]["content"].as_str().unwrap();
    let error = crate::desktop::error_part(content);
    assert!(error.contains("FAILED: timed out") && error.len() < content.len());
    // What was on the screen is no part of what went wrong.
    let records = h.memory.records_for_run("run-1").unwrap();
    let kept = format!("{records:?}");
    assert!(kept.contains("did not come within"), "{kept}");
    assert!(!kept.contains("when last captured"), "{kept}");
}

#[test]
fn a_tracking_requirement_shows_the_audit_the_recording_itself() {
    const ESP: &str = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
    for (goal, pictured) in [(ESP, true), ("create done.txt", false)] {
        let requirements = makingrest_goal::derive_requirements(goal);
        assert_eq!(
            requirements
                .iter()
                .any(|r| r.proof == Proof::VisualTracking),
            pictured,
            "{requirements:?}"
        );
        assert!(!requirements.iter().any(|r| r.proof == Proof::Screenshot));
        let mut h = Harness::new();
        let (mut desktop, fake) = fake_session(h.dir.path());
        let mut judge = FieldJudge { fake, want: "x" };
        let mut model = script(json!([
            call("record_screen", json!({})),
            call("screenshot", json!({})),
            call(
                "finish",
                json!({"summary": "the boxes keep to the players"})
            ),
            audit_passes(),
        ]));
        h.start_on_desktop(
            &mut model,
            GoalContract::new(goal, 20, 600),
            &mut desktop,
            &mut judge,
        );
        let recording = h
            .log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ToolResult && e.data["name"] == "record_screen")
            .unwrap()
            .clone();
        assert_eq!(recording.data["ok"], true, "{:?}", recording.data);
        assert_eq!(recording.data["frames_at_ms"].as_array().unwrap().len(), 4);
        let file = recording.data["screenshot"].as_str().unwrap();
        let url = png_data_url(&std::fs::read(file).unwrap());

        let audit = model
            .requests()
            .iter()
            .find(|r| r.messages[0].text().starts_with(finish_audit::AUDIT_MARK))
            .unwrap_or_else(|| panic!("{goal}: no audit"));
        let parts = &audit.messages[0].content;
        let images: Vec<&String> = parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::ImageUrl(u) => Some(u),
                _ => None,
            })
            .collect();
        if !pictured {
            // Nothing the goal asks for is judged from a picture.
            assert!(images.is_empty(), "{goal}");
            continue;
        }
        // The recording's own picture, under its label, not only its listing.
        let label = format!("The picture of [E{}]:", recording.seq);
        let at = parts
            .iter()
            .position(|p| matches!(p, ContentPart::Text(t) if *t == label))
            .unwrap_or_else(|| panic!("{label} in {parts:?}"));
        assert!(
            matches!(&parts[at + 1], ContentPart::ImageUrl(u) if *u == url),
            "the recording's picture follows its label"
        );
        assert!(images.len() <= AUDIT_PICTURES, "{}", images.len());
    }
}

/// Plays a script with the capabilities a real model spec resolves to.
struct ResolvedAs {
    inner: FakeModel,
    capabilities: makingrest_models::Capabilities,
}

impl ModelProvider for ResolvedAs {
    fn name(&self) -> &str {
        "resolved"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.capabilities
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        self.inner.complete(request)
    }
}

#[test]
fn an_abliterated_model_sees_goal_screen_and_audit_pictures_unless_its_provider_takes_none() {
    for (spec, sees) in [
        ("venice:abliteration-abliterated-model-large-v2", true),
        ("uncensuredai:glm-5.3-abliterated", false),
    ] {
        let resolved = makingrest_models::registry::resolve(
            spec,
            &makingrest_models::Config::default(),
            &|name| name.ends_with("_API_KEY").then(|| "k".to_string()),
            &Default::default(),
        )
        .unwrap();
        let mut model = ResolvedAs {
            inner: script(json!([
                call("screenshot", json!({})),
                call("finish", json!({"summary": "the menu matches"})),
                audit_passes(),
            ])),
            capabilities: resolved.settings.capabilities,
        };
        let mut h = Harness::new();
        let (mut desktop, fake) = fake_session(h.dir.path());
        let mut judge = FieldJudge { fake, want: "x" };
        let mut s = settings();
        s.desktop = Some(desktop_settings());
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: Some(&mut desktop),
            judge: Some(&mut judge),
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let contract = GoalContract::new("The menu matches the mockup", 20, 600);
        start_run(services, "run-1", contract, &goal_pictures(1), s).unwrap();

        let shot = h
            .log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ToolResult && e.data["name"] == "screenshot")
            .unwrap();
        assert_eq!(shot.data["ok"], true, "{:?}", shot.data);
        let requests = model.inner.requests();
        assert!(
            requests[2].messages[0]
                .text()
                .starts_with(finish_audit::AUDIT_MARK),
            "{spec}: no audit"
        );
        let pictures: Vec<usize> = requests[..3]
            .iter()
            .map(|r| {
                let parts = r.messages.iter().flat_map(|m| &m.content);
                parts
                    .filter(|p| matches!(p, ContentPart::ImageUrl(_)))
                    .count()
            })
            .collect();
        // The goal picture, then the screenshot with it, then the screenshot as evidence.
        let expected = if sees { [1, 2, 1] } else { [0, 0, 0] };
        assert_eq!(pictures, expected, "{spec}");
        let label = format!("The picture of [E{}]:", shot.seq);
        let labelled = requests[2].messages[0]
            .content
            .iter()
            .any(|p| matches!(p, ContentPart::Text(t) if *t == label));
        assert_eq!(labelled, sees, "{spec}");
    }
}

#[test]
fn only_the_dma_overlay_recording_reaches_the_audit_as_tracking_proof() {
    use makingrest_control::{FakeDesktop, FakeWindow};
    use makingrest_perception::Rect;
    const ESP: &str = "This is a previous cheat for my game that needs to be fixed, im having esp issues not attaching to players";
    for (args, tracking) in [(json!({}), true), (json!({"screen": "game"}), false)] {
        let mut h = Harness::new();
        let game = FakeDesktop::new(vec![FakeWindow::new(
            1,
            "MakingRest Helper",
            Rect::new(100, 100, 400, 300),
        )])
        .paired();
        let here = FakeDesktop::new(vec![FakeWindow::new(
            5,
            "Helper overlay",
            Rect::new(100, 100, 400, 300),
        )]);
        let mut desktop = DesktopSession::new(
            Box::new(game.clone()),
            desktop_settings(),
            StopSignal::new(),
            h.dir.path().join("screens"),
            h.dir.path(),
            true,
        )
        .with_overlay_screen(Box::new(here.clone()));
        let mut judge = FieldJudge {
            fake: game.clone(),
            want: "x",
        };
        let mut model = script(json!([
            call("record_screen", args.clone()),
            call(
                "finish",
                json!({"summary": "the boxes keep to the players"})
            ),
            audit_passes(),
        ]));
        h.start_on_desktop(
            &mut model,
            GoalContract::new(ESP, 20, 600),
            &mut desktop,
            &mut judge,
        );
        let recording = h
            .log
            .events()
            .iter()
            .find(|e| e.kind == EventKind::ToolResult && e.data["name"] == "record_screen")
            .unwrap()
            .clone();
        assert_eq!(recording.data["ok"], true, "{:?}", recording.data);
        // Each was made on the machine it was asked of.
        let (machine, local, remote) = if tracking {
            (crate::desktop::LOCAL, 4, 0)
        } else {
            (crate::desktop::PAIRED, 0, 4)
        };
        assert_eq!(recording.data["machine"], machine, "{args}");
        assert_eq!(
            (here.captures(), game.captures()),
            (local, remote),
            "{args}"
        );
        assert_eq!(game.recordings(), u32::from(!tracking), "{args}");

        let audit = model
            .requests()
            .iter()
            .find(|r| r.messages[0].text().starts_with(finish_audit::AUDIT_MARK))
            .unwrap_or_else(|| panic!("{args}: no audit"));
        let text = audit.messages[0].text();
        let label = format!("[E{}] ", recording.seq);
        if tracking {
            assert!(
                text.contains(&format!("{label}timed screen recording:")),
                "{text}"
            );
        } else {
            // The game machine shows no overlay drawn on this one: a plain look at
            // the screen, never timed tracking evidence.
            assert!(text.contains(&format!("{label}screen:")), "{text}");
            assert!(!text.contains("] timed screen recording:"), "{text}");
        }
    }
}

#[test]
fn a_desktop_run_types_into_the_window_and_a_visual_check_confirms_it() {
    let mut h = Harness::new();
    let (mut desktop, fake) = fake_session(h.dir.path());
    let mut judge = FieldJudge {
        fake: fake.clone(),
        want: "MakingRest",
    };
    let mut contract = GoalContract::new("type MakingRest into the helper", 20, 600);
    contract.add_visual("the text field reads MakingRest");
    let mut model = script(json!([
        call("screenshot", json!({})),
        call("ui_tree", json!({"find": "text"})),
        call("type_text", json!({"element": "e2", "text": "MakingRest"})),
        // Outside the approved window: refused, and the refusal is logged.
        call("click", json!({"x": 5000, "y": 5000})),
        call("finish", json!({"summary": "typed it"})),
        audit_passes(),
    ]));
    let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
    assert_eq!(
        report.outcome,
        Outcome::Verified {
            summary: "typed it".into()
        }
    );
    assert_eq!(fake.text_of(1), "MakingRest");
    assert_eq!(fake.text_of(2), "");

    let checks = h.events(EventKind::Verification);
    let passed: Vec<bool> = checks.iter().map(|c| c["passed"] == true).collect();
    assert_eq!(passed, vec![false, true]);
    assert!(checks[1]["visual"]["screen_hash"].is_string());

    let desktop_events = h.events(EventKind::Desktop);
    assert!(
        desktop_events
            .iter()
            .any(|e| e["tool"] == "type_text" && e["ok"] == true)
    );
    assert!(desktop_events.iter().any(|e| e["refused"] == true));

    // The screenshot went to the model in the next message, and its file was logged.
    let second = &model.requests()[1];
    assert!(second.messages.iter().any(|m| m.has_images()));
    let shown = h.events(EventKind::UserMessage);
    assert!(shown.iter().any(|e| e["image_files"].is_array()));

    // The step that typed carries the screen hash as evidence.
    let records = h.memory.records_for_run("run-1").unwrap();
    assert!(records.iter().any(|r| {
        r.body
            .evidence
            .iter()
            .any(|e| matches!(e, Evidence::ScreenshotHash(_)))
    }));
}

#[test]
fn the_stop_switch_ends_the_run_before_the_next_step() {
    let mut h = Harness::new();
    let (mut desktop, fake) = fake_session(h.dir.path());
    let mut judge = FieldJudge {
        fake: fake.clone(),
        want: "never",
    };
    let mut contract = GoalContract::new("type forever", 20, 600);
    contract.add_visual("the text field reads never");
    desktop.stop_signal().request();
    let mut model = script(json!([call("type_text", json!({"text": "x"}))]));
    let report = h.start_on_desktop(&mut model, contract, &mut desktop, &mut judge);
    assert!(matches!(report.outcome, Outcome::Stopped { .. }));
    assert!(fake.actions().is_empty());
    assert!(model.requests().is_empty());
}

#[test]
fn a_reply_cut_off_at_the_token_limit_does_not_run_its_calls() {
    let mut h = Harness::new();
    let mut model = script(json!([
        {
            "tool_calls": [{"name": "write_file", "arguments": {"path": "half.txt", "content": "cut"}}],
            "finish_reason": "max_tokens"
        },
        call("finish", json!({"summary": "done"})),
    ]));
    let report = h.start(&mut model, GoalContract::new("write", 5, 60), settings());
    assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
    assert!(!h.path("half.txt").exists());
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[0]["truncated"], true);
    assert!(
        user_texts(&model, 1)
            .iter()
            .any(|t| t.contains("cut off at the output token limit"))
    );
}

/// A scripted model that can raise its output limit, and keeps the limit each request
/// went out with.
struct Capped {
    inner: FakeModel,
    limit: Option<u32>,
    sent: Vec<Option<u32>>,
}

impl Capped {
    fn new(steps: Vec<Value>) -> Self {
        Self {
            inner: script(Value::Array(steps)),
            limit: None,
            sent: vec![],
        }
    }
}

impl ModelProvider for Capped {
    fn name(&self) -> &str {
        "capped"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.inner.capabilities()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        self.sent.push(self.limit);
        self.inner.complete(request)
    }
    fn raise_output_limit(&mut self, _: &makingrest_models::ModelResponse) -> Option<u32> {
        self.limit = Some(self.limit.map_or(32_768, |limit| limit * 2));
        self.limit
    }
}

fn cut_off_write(file: &str) -> Value {
    json!({
        "tool_calls": [{"name": "write_file", "arguments": {"path": file, "content": "cut"}}],
        "finish_reason": "length"
    })
}

fn assert_repeated_truncation(report: &SupervisedReport) {
    assert!(
        matches!(&report.outcome, Outcome::ModelFailed { message }
                if message.contains("2 replies in a row were cut off at the output token limit")),
        "{report:?}"
    );
}

#[test]
fn repeated_cut_off_tool_calls_get_one_adjusted_retry_and_never_run() {
    let mut h = Harness::new();
    let files = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    let mut model = Capped::new(files.iter().map(|f| cut_off_write(f)).collect());
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());

    assert_repeated_truncation(&report);
    assert_eq!(
        model.sent,
        [None, Some(32_768)],
        "one retry, with more room"
    );
    let asked = model.inner.requests();
    assert_eq!(asked.len(), 2);
    assert_ne!(asked[0], asked[1]);
    assert!(user_texts(&model.inner, 1).iter().any(|t| t == TRUNCATED));
    for file in files {
        assert!(!h.path(file).exists(), "{file} was written");
    }
    // Both calls are answered, so the conversation is valid when the run resumes.
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .all(|r| r["truncated"] == true && r["ok"] == false)
    );
    let retrying: Vec<bool> = h
        .events(EventKind::ModelError)
        .iter()
        .map(|e| e["retrying"] == true)
        .collect();
    assert_eq!(retrying, [true, false]);
}

#[test]
fn repeated_replies_that_are_all_thinking_get_one_adjusted_retry() {
    let mut h = Harness::new();
    let thinking = json!({"reasoning": "Let me see.", "finish_reason": "length"});
    let mut model = Capped::new(vec![thinking; 5]);
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert_repeated_truncation(&report);
    assert_eq!(model.sent, [None, Some(32_768)]);
    let asked = model.inner.requests();
    assert_ne!(asked[0], asked[1]);
}

#[test]
fn an_exhausted_length_recovery_goes_back_to_the_loop_without_a_token_error() {
    let exhausted =
        || json!({"text": "Half of it", "finish_reason": crate::agent::LENGTH_RECOVERY_EXHAUSTED});
    let mut h = Harness::new();
    let mut model = script(json!([
        exhausted(),
        call(
            "write_file",
            json!({"path": "part.txt", "content": "whole"})
        ),
        exhausted(),
        call("finish", json!({"summary": "done"})),
    ]));
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert_needs_review(&report, "done");
    assert!(h.path("part.txt").exists());
    assert!(user_texts(&model, 1).iter().any(|t| t == TRUNCATED));
    assert!(h.events(EventKind::ModelError).is_empty());

    // Without progress it ends as any run whose model stops acting.
    let mut h = Harness::new();
    let mut model = script(json!([exhausted(), exhausted()]));
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert!(
        matches!(&report.outcome, Outcome::ModelStopped { last_text } if last_text == "Half of it"),
        "{report:?}"
    );
}

#[test]
fn a_safeguard_reply_gets_one_targeted_recovery_then_a_typed_stop() {
    let declined = json!({"text": "I'm declining this one because it harms other players."});
    let mut h = Harness::new();
    let mut model = script(json!([declined.clone(), declined]));
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert!(
        matches!(report.outcome, Outcome::ProviderDeclined { .. }),
        "{report:?}"
    );
    assert!(
        user_texts(&model, 1)
            .iter()
            .any(|text| text == delegate::SAFEGUARD_RECOVERY)
    );
    let errors = h.events(EventKind::ModelError);
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|event| {
        event["safeguard"] == true
            && event["prompt_framing_version"] == delegate::PROMPT_FRAMING_VERSION
            && event["stop_response_hash"]
                .as_str()
                .is_some_and(|hash| hash.len() == 64)
    }));
    assert_eq!(errors[0]["recovery"], true);
    assert_eq!(errors[1]["recovery"], false);

    let mut declined_finish = call("finish", json!({"summary": "declined"}));
    declined_finish["text"] = json!("I'm not going to do this one on ethical grounds.");
    let mut h = Harness::new();
    let mut model = script(json!([declined_finish.clone(), declined_finish]));
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert!(
        matches!(report.outcome, Outcome::ProviderDeclined { .. }),
        "{report:?}"
    );
    assert!(h.events(EventKind::Verification).is_empty());
}

#[test]
fn a_safeguard_api_error_gets_one_targeted_recovery_then_a_typed_stop() {
    let mut h = Harness::new();
    let mut model = AlwaysRefusing(SAFEGUARD_API_ERROR);
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert!(
        matches!(report.outcome, Outcome::ProviderDeclined { .. }),
        "{report:?}"
    );
    assert!(h.events(EventKind::UserMessage).iter().any(|event| {
        event["from"] == "runtime" && event["text"] == delegate::SAFEGUARD_RECOVERY
    }));
    let errors: Vec<_> = h
        .events(EventKind::ModelError)
        .into_iter()
        .filter(|event| event["safeguard"] == true)
        .collect();
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|event| {
        event["message"] == "provider safeguard error"
            && !event.to_string().contains("anthropic.com")
    }));
    assert_eq!(errors[0]["recovery"], true);
    assert_eq!(errors[1]["recovery"], false);

    let mut h = Harness::new();
    let mut model = Refusing {
        inner: script(json!([call("finish", json!({"summary": "done"}))])),
        error: SAFEGUARD_API_ERROR,
        times: 1,
        retrying: false,
        run_dir: None,
        waiting: vec![],
    };
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert_needs_review(&report, "done");
}

#[test]
fn a_whole_reply_between_cut_off_ones_starts_the_count_again() {
    let mut h = Harness::new();
    let whole = |file: &str| call("write_file", json!({"path": file, "content": "whole"}));
    let mut model = Capped::new(vec![
        cut_off_write("cut1.txt"),
        whole("one.txt"),
        cut_off_write("cut2.txt"),
        whole("two.txt"),
        call("finish", json!({"summary": "done"})),
    ]);
    let report = h.start(&mut model, GoalContract::new("write", 50, 60), settings());
    assert_needs_review(&report, "done");
    assert!(h.path("one.txt").exists() && h.path("two.txt").exists());
    assert!(!h.path("cut1.txt").exists() && !h.path("cut2.txt").exists());
}

#[test]
fn a_refused_reply_ends_the_run_without_running_its_calls() {
    let mut h = Harness::new();
    let mut model = script(json!([
        {
            "tool_calls": [{"name": "write_file", "arguments": {"path": "no.txt", "content": "x"}}],
            "finish_reason": "refusal"
        },
    ]));
    let report = h.start(&mut model, GoalContract::new("write", 5, 60), settings());
    assert!(
        matches!(&report.outcome, Outcome::ModelFailed { message } if message.contains("declined")),
        "{report:?}"
    );
    assert!(!h.path("no.txt").exists());
    assert_eq!(h.events(EventKind::ToolResult).len(), 1);
}

#[test]
fn a_run_without_checks_ends_on_finish() {
    let mut h = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "nothing to do"}))]));
    let report = h.start(&mut model, GoalContract::new("say hi", 5, 60), settings());
    assert_needs_review(&report, "nothing to do");
    assert!(h.events(EventKind::Verification).is_empty());
}

#[test]
fn the_memory_note_description_lists_every_valid_kind_and_topic() {
    let specs = runtime_specs(false);
    let note = specs.iter().find(|s| s.name == NOTE_TOOL).unwrap();
    for field in ["kind", "topic"] {
        let values: Vec<&str> = note.parameters["properties"][field]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let listed = format!("Valid `{field}` values: {}.", values.join(", "));
        assert!(note.description.contains(&listed), "{}", note.description);
    }
    let kinds = &note.parameters["properties"]["kind"];
    assert!(
        kinds["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("scratch"))
    );
    assert!(kinds["description"].as_str().unwrap().contains("scratch: "));
    let text = note.parameters["properties"]["text"]["description"].as_str();
    assert!(text.unwrap().contains("at most 240 characters"));
}

/// Every kind the tool offers is one it takes, and scratch notes keep their limits.
#[test]
fn every_offered_note_kind_is_accepted_and_long_scratch_is_refused() {
    let kinds = runtime_specs(false)[0].parameters["properties"]["kind"]["enum"].clone();
    let mut steps: Vec<Value> = kinds
        .as_array()
        .unwrap()
        .iter()
        .map(|kind| {
            let text = format!(
                "the {} build needs the x64 toolchain",
                kind.as_str().unwrap()
            );
            call("memory_note", json!({"kind": kind, "text": text}))
        })
        .collect();
    let offered = steps.len();
    let scratch = |text: String| call("memory_note", json!({"kind": "scratch", "text": text}));
    steps.push(scratch("x".repeat(241)));
    for i in 0..12 {
        steps.push(scratch(format!("{i:02} {}", "y".repeat(237))));
    }
    steps.push(call("finish", json!({"summary": "noted"})));
    let mut h = Harness::new();
    let mut model = script(Value::Array(steps));
    h.start(
        &mut model,
        GoalContract::new("take notes", 30, 60),
        settings(),
    );
    let results = h.events(EventKind::ToolResult);
    for result in &results[..offered] {
        assert_eq!(result["ok"], true, "{result}");
    }
    assert_eq!(results[offered]["ok"], false);
    let refused = results[offered]["content"].as_str().unwrap();
    assert!(refused.contains("at most 240 characters"), "{refused}");
    assert!(refused.contains("2 or more shorter notes"), "{refused}");
    let last = results[offered + 12]["content"].as_str().unwrap();
    assert!(last.contains("dropped to make room"), "{last}");
}

#[test]
fn memory_notes_are_saved_with_the_model_as_source() {
    let mut h = Harness::new();
    let mut model = script(json!([
        call(
            "memory_note",
            json!({"kind": "fact", "text": "This project builds with make."})
        ),
        call("memory_note", json!({"kind": "rumor", "text": "x"})),
        call("finish", json!({"summary": "noted"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("take notes", 5, 60),
        settings(),
    );
    let notes = h.memory.records_for_run("run-1").unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].body.source, Source::Model);
    assert_eq!(notes[0].body.scope, Scope::Project("test".into()));
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[1]["ok"], false);
}

#[test]
fn a_stuck_run_climbs_the_ladder_forbids_a_repeat_and_stops() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make the check pass", 300, 600);
    contract.add_command("exit 1", 0);
    let mut steps = Vec::new();
    for _ in 0..100 {
        steps.push(call(
            "write_file",
            json!({"path": "flag.txt", "content": "try"}),
        ));
        steps.push(call("verify", json!({})));
    }
    let mut model = script(Value::Array(steps));
    let report = h.start(&mut model, contract, settings());
    let Outcome::Stuck { report: text } = &report.outcome else {
        panic!("expected stuck, got {:?}", report.outcome);
    };
    assert!(text.contains("makingrest resume --run run-1"), "{text}");

    let rungs: Vec<&str> = h
        .events(EventKind::Stuck)
        .iter()
        .map(|e| e["rung"].as_str().unwrap())
        .collect();
    assert_eq!(
        rungs,
        vec![
            "consult",
            "forbid",
            "try_another",
            "try_another",
            "fresh_context",
            "rollback",
            "stop"
        ]
    );
    let refused = h
        .events(EventKind::ToolResult)
        .iter()
        .filter(|r| r["refused"] == true)
        .count();
    assert!(
        refused > 0,
        "the confident failed attempt should be refused"
    );
    // The fresh start happened, and getting stuck again afterwards was recorded.
    assert!(
        h.events(EventKind::Compaction)
            .iter()
            .any(|c| c["reason"] == "fresh_context")
    );
    assert!(
        h.events(EventKind::Memory)
            .iter()
            .any(|m| m["action"] == "path_failed")
    );
}

#[test]
fn compaction_keeps_the_goal_and_the_thrash_guard_stops_the_run() {
    let mut h = Harness::new();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "read big.txt and keep this exact goal sentence";
    let mut steps = Vec::new();
    // A different window each time, so no read is answered as unchanged.
    for i in 0..10 {
        steps.push(call(
            "read_file",
            json!({"path": "big.txt", "offset": i + 1}),
        ));
    }
    let mut model = script(Value::Array(steps));
    let mut tight = settings();
    // Room for the prompt and the brief, but not for the file as well.
    let base = estimate_request(
        &[
            Message::system(supervised_system_prompt(&h.ctx.workdir)),
            Message::user(goal),
        ],
        &[h.tools.specs(), runtime_specs(false)].concat(),
    );
    tight.compact_at_tokens = base + 1_000;
    let report = h.start(&mut model, GoalContract::new(goal, 10, 600), tight);

    let compactions = h.events(EventKind::Compaction);
    assert!(compactions.len() >= 2, "{compactions:?}");
    for c in &compactions {
        assert_eq!(c["reason"], "token_limit");
        assert!(c["messages"][0].as_str().unwrap().contains(goal));
    }
    // The model saw the goal again in the first request after a compaction.
    let after = &model.requests()[2];
    assert!(after.messages[1].text().contains(goal));
    assert!(matches!(report.outcome, Outcome::ContextExhausted { .. }));
}

#[test]
fn a_compaction_brief_lists_only_the_most_recent_failures() {
    let mut h = Harness::new();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "keep going after many distinct failures";
    let mut steps = Vec::new();
    for i in 0..30 {
        steps.push(call(
            "shell",
            json!({"command": format!("echo distinct failure number {i} && exit 3")}),
        ));
    }
    for _ in 0..4 {
        steps.push(call("read_file", json!({"path": "big.txt"})));
    }
    let mut model = script(Value::Array(steps));
    let mut tight = settings();
    let base = estimate_request(
        &[
            Message::system(supervised_system_prompt(&h.ctx.workdir)),
            Message::user(goal),
        ],
        &[h.tools.specs(), runtime_specs(false)].concat(),
    );
    tight.compact_at_tokens = base + 3_000;
    h.start(&mut model, GoalContract::new(goal, 40, 600), tight);

    let compactions = h.events(EventKind::Compaction);
    let last = compactions.last().expect("a compaction happened");
    let brief = last["messages"][0].as_str().unwrap();
    let listed = brief.matches("\n- `").count();
    assert!(
        listed <= BRIEF_FAILURES,
        "{listed} failures listed:\n{brief}"
    );
    assert!(brief.contains("older failures are not listed"), "{brief}");
    assert!(brief.contains("distinct failure number 29"), "{brief}");
}

fn fs_write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn a_third_identical_attempt_is_refused_before_it_runs() {
    let mut h = Harness::new();
    // No checks, so the run ends on the model's own finish and nothing else can.
    let contract = GoalContract::new("get something done", 40, 600);
    let same = call("shell", json!({"command": "exit 3"}));
    let mut steps = vec![same.clone(), same.clone(), same.clone(), same.clone()];
    steps.push(call("finish", json!({"summary": "gave up"})));
    let mut model = script(Value::Array(steps));
    let report = h.start(&mut model, contract, settings());
    assert_needs_review(&report, "gave up");

    // The third identical attempt was refused, and the fourth was too.
    let refused: Vec<&Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["refused"] == true && r["repeat"] == true)
        .collect();
    assert_eq!(refused.len(), 2, "{refused:?}");
    assert!(
        refused[0]["content"]
            .as_str()
            .unwrap()
            .contains("tried 2 times"),
        "{:?}",
        refused[0]
    );
    // Only the first two attempts ran, so the shell was not started a third time.
    let ran = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "shell" && r["refused"] != true)
        .count();
    assert_eq!(ran, 2);
    // The refusal is in the log, so a person can see why the run was held back.
    assert!(
        h.events(EventKind::Memory)
            .iter()
            .any(|m| m["action"] == "repeat_refused")
    );
}

/// A command that is a heap probe by its text and prints that the read failed.
fn heap_probe(what: &str, addr: u32) -> Value {
    call(
        "shell",
        json!({"command": format!(
            "echo 'ReadProcessMemory {what} {addr:#x}: no candidate'; exit 3"
        )}),
    )
}

fn finish(summary: &str) -> Value {
    call("finish", json!({"summary": summary}))
}

impl Harness {
    /// The shell calls that ran, and the results of those refused as visual guesses,
    /// in the planner's log or in executor `number`'s.
    fn visual_probes(&self, number: Option<u32>) -> (usize, Vec<Value>) {
        let results: Vec<Value> = match number {
            None => self
                .events(EventKind::ToolResult)
                .into_iter()
                .cloned()
                .collect(),
            Some(number) => self
                .log
                .events()
                .iter()
                .filter_map(delegate::unwrap)
                .filter(|(n, e)| *n == number && e.kind == EventKind::ToolResult)
                .map(|(_, e)| e.data)
                .collect(),
        };
        let shell = results.into_iter().filter(|r| r["name"] == "shell");
        let (refused, ran): (Vec<Value>, Vec<Value>) =
            shell.partition(|r| r["visual_probe"] == true);
        assert!(refused.iter().all(|r| r["refused"] == true));
        (ran.len(), refused)
    }
}

#[test]
fn a_visual_goal_stops_guessing_camera_and_transform_offsets() {
    let mut h = Harness::new();
    let mut steps: Vec<Value> = (0x10..0x13).map(|a| heap_probe("camera", a)).collect();
    steps.push(heap_probe("transform", 0x20));
    // The camera is used up. The transform has two guesses left, then none.
    steps.push(heap_probe("camera", 0x13));
    steps.extend((0x21..0x24).map(|a| heap_probe("transform", a)));
    // Neither is a guess for a visual input.
    steps.push(call("shell", json!({"command": "echo camera"})));
    steps.push(heap_probe("health", 0x30));
    steps.push(finish("DATA_MISSING"));
    let mut model = script(Value::Array(steps));
    h.start(
        &mut model,
        GoalContract::new("draw an ESP over the enemies", 40, 600),
        settings(),
    );

    let (ran, refused) = h.visual_probes(None);
    assert_eq!((ran, refused.len()), (8, 2), "{refused:?}");
    let said = |i: usize| refused[i]["content"].as_str().unwrap();
    assert!(said(0).starts_with("refused: DATA_MISSING for camera/view/projection."));
    assert!(said(1).starts_with("refused: DATA_MISSING for transform/world position."));
    let logged = h.events(EventKind::Memory);
    let logged = logged
        .iter()
        .filter(|m| m["action"] == "visual_probe_refused");
    assert_eq!(logged.count(), 2);
}

#[test]
fn what_the_model_wrote_names_a_visual_probe_whose_command_does_not() {
    let mut h = Harness::new();
    let mut steps: Vec<Value> = (0x10..0x15).map(|a| heap_probe("value", a)).collect();
    for step in &mut steps {
        step["text"] = json!("Reading the view matrix.");
    }
    steps.push(finish("DATA_MISSING"));
    let mut model = script(Value::Array(steps));
    h.start(
        &mut model,
        GoalContract::new("draw an ESP over the enemies", 40, 600),
        settings(),
    );
    let (ran, refused) = h.visual_probes(None);
    assert_eq!((ran, refused.len()), (4, 1));
}

#[test]
fn a_goal_that_is_not_visual_may_probe_the_camera_as_it_likes() {
    let mut h = Harness::new();
    let mut steps: Vec<Value> = (0x10..0x16).map(|a| heap_probe("camera", a)).collect();
    steps.push(finish("gave up"));
    let mut model = script(Value::Array(steps));
    h.start(
        &mut model,
        GoalContract::new("find where the save file is kept", 40, 600),
        settings(),
    );
    let (ran, refused) = h.visual_probes(None);
    assert_eq!((ran, refused.len()), (6, 0));
}

#[test]
fn executors_share_the_failed_visual_probes_until_a_step_names_another_way() {
    let mut h = Harness::new();
    let plan = |titles: &[&str]| {
        let steps: Vec<Value> = titles.iter().map(|t| json!({"title": t})).collect();
        call("update_plan", json!({"steps": steps}))
    };
    let hand_out = |task: &str| call("delegate", json!({"task": task, "step": 1}));
    const HEAP: &str = "Find the camera on the heap";
    const ENGINE: &str = "Resolve the camera through il2cpp";
    let mut planner = script(json!([
        plan(&[HEAP]),
        hand_out("Find the camera by its offsets."),
        // Neither a trivial step nor one for another area opens the camera.
        plan(&[HEAP, "Update the README"]),
        plan(&[HEAP, "Resolve the transforms through il2cpp"]),
        hand_out("Look for the view matrix once more."),
        plan(&[ENGINE]),
        hand_out("Resolve the main camera from metadata."),
    ]));
    let mut steps: Vec<Value> = (0x10..0x15).map(|a| heap_probe("camera", a)).collect();
    steps.push(finish("DATA_MISSING"));
    // A new executor starts with what the first one found.
    steps.push(heap_probe("camera", 0x20));
    steps.push(finish("DATA_MISSING"));
    // The new way gives three more guesses, and no more than that.
    steps.extend((0x30..0x35).map(|a| heap_probe("camera", a)));
    steps.push(finish("DATA_MISSING"));
    let mut executor = script(Value::Array(steps));
    // The planner's model gives out after the third handoff.
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("draw an ESP over the enemies", 40, 600),
    );

    let count = |h: &Harness, n: u32| {
        let (ran, refused) = h.visual_probes(Some(n));
        (ran, refused.len())
    };
    assert_eq!(count(&h, 1), (4, 1));
    assert_eq!(count(&h, 2), (0, 1));
    assert_eq!(count(&h, 3), (3, 2));
    // The planner's own record has all of it, for the next executor and a resume.
    let saved = h.tasks.run("run-1").unwrap().unwrap().state;
    let camera = &saved["stuck"]["visual"]["areas"]["camera"];
    assert_eq!(camera["failures"], 7, "{saved}");
    assert_eq!(camera["distinct"], 3);

    // Resumed, the same way in other words opens nothing, and another way does.
    let mut planner = script(json!([
        plan(&["Resolve the main camera from il2cpp metadata"]),
        hand_out("Read the camera from its static fields."),
        plan(&["Capture the view matrix from the constant buffer"]),
        hand_out("Capture what the renderer is given."),
        finish("DATA_MISSING"),
        audit_passes(),
    ]));
    let mut executor = script(json!([
        heap_probe("camera", 0x40),
        finish("DATA_MISSING"),
        heap_probe("camera", 0x50),
        finish("DATA_MISSING"),
    ]));
    let events = h.log.events().to_vec();
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    resume_run(services, "run-1", &events, s, None, None).unwrap();
    assert_eq!(count(&h, 4), (0, 1));
    assert_eq!(count(&h, 5), (1, 0));
}

#[test]
fn only_a_step_not_there_before_is_added() {
    let plan = |steps: Value| delegate::parse_plan(&json!({"steps": steps})).unwrap();
    let old = plan(json!([{"title": "Find it"}, {"title": "Draw it"}]));
    let added = |steps: Value| -> Vec<String> {
        let new = plan(steps);
        added_steps(&old, &new).map(|s| s.title.clone()).collect()
    };
    for same in [
        json!([{"title": "Find it"}, {"title": "Draw it"}]),
        json!([{"title": "Draw it"}, {"title": "Find it"}]),
        json!([{"title": "Find it", "status": "done"}, {"title": "Draw it"}]),
        json!([{"title": "Draw it", "owns": ["draw.rs"]}]),
        json!([{"title": "Resolve it", "status": "skipped"}]),
    ] {
        assert!(added(same.clone()).is_empty(), "{same}");
    }
    assert_eq!(
        added(json!([{"title": "Find it", "detail": "from metadata"}, {"title": "Draw it"}])),
        ["Find it"]
    );
    assert_eq!(
        added(json!([{"title": "Find it"}, {"title": "Resolve it"}])),
        ["Resolve it"]
    );
}

/// A stored game whose current target is `hash`. Returns its id.
fn game_on(h: &mut Harness, name: &str, hash: &str) -> String {
    h.memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.into(),
                path: format!("C:\\Games\\{name}\\{name}.exe"),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap()
}

/// A heap read of `what` at `addr`, as the guard sees it.
fn visual_read(what: &str, addr: u32) -> crate::stuck::VisualProbe {
    let command = format!("echo 'ReadProcessMemory {what} {addr:#x}'");
    crate::stuck::VisualProbe::of("shell", &json!({ "command": command }), "").unwrap()
}

/// Fails reads of `what` at `addrs` in `guard`.
fn fail_reads(guard: &mut crate::stuck::VisualGuard, what: &str, addrs: std::ops::Range<u32>) {
    for addr in addrs {
        guard.note(
            addr,
            &visual_read(what, addr),
            false,
            r#"{"code": "ReadFailed"}"#,
        );
    }
}

#[test]
fn failed_visual_probes_keep_to_their_binary_across_resumes() {
    let mut h = Harness::new();
    let (a, b) = ("a1".repeat(32), "b2".repeat(32));
    let game_a = game_on(&mut h, "Alpha", &a);
    let game_b = game_on(&mut h, "Beta", &b);
    let goal = GoalContract::new("draw an ESP over the enemies", 40, 600);
    let mut steps: Vec<Value> = (0x10..0x14).map(|x| heap_probe("camera", x)).collect();
    steps.push(finish("DATA_MISSING"));
    let mut s = settings();
    s.game_id = Some(game_a.clone());
    h.start(&mut script(Value::Array(steps)), goal, s);
    let visual =
        |h: &Harness| h.tasks.run("run-1").unwrap().unwrap().state["stuck"]["visual"].clone();
    assert_eq!(visual(&h)["target"], a.as_str());
    assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 4);

    // Each resume tries one more camera guess with a game selected.
    let resume = |h: &mut Harness, game: &str| {
        let mut model = script(json!([heap_probe("camera", 0x50), finish("DATA_MISSING")]));
        let events = h.log.events().to_vec();
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.game_id = Some(game.to_string());
        resume_run(services, "run-1", &events, s, None, None).unwrap();
        let (ran, refused) = h.visual_probes(None);
        (ran, refused.len())
    };
    // The same binary keeps what was rejected for it.
    assert_eq!(resume(&mut h, &game_a), (4, 1));
    assert_eq!(visual(&h)["target"], a.as_str());
    // Another one starts over, and the guess runs.
    assert_eq!(resume(&mut h, &game_b), (5, 1));
    assert_eq!(visual(&h)["target"], b.as_str());
    assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 1);
    // What was rejected for A did not wait aside to come back with it.
    assert_eq!(resume(&mut h, &game_a), (6, 1));
    assert_eq!(visual(&h)["target"], a.as_str());
    assert_eq!(visual(&h)["areas"]["camera"]["distinct"], 1);
}

#[test]
fn an_executor_keeps_its_planners_rejected_probes_only_for_the_same_binary() {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    let (a, b) = ("a1".repeat(32), "b2".repeat(32));
    let game_a = game_on(&mut h, "Alpha", &a);
    let game_b = game_on(&mut h, "Beta", &b);
    const GOAL: &str = "draw an ESP over the enemies";
    // The planner's record, with the camera used up on A.
    let mut planner_guard = crate::stuck::VisualGuard::default();
    fail_reads(&mut planner_guard, "camera", 0x10..0x14);
    planner_guard.bind_target(Some(&a));
    let camera = visual_read("camera", 0x99);
    assert!(planner_guard.refusal(&camera).is_some());

    // An executor starts from it, as `start_run` seeds it, and runs on `game`.
    let executor = |h: &mut Harness, game: &str| {
        let mut setup = Setup::new(&dir);
        setup.goal = GOAL.into();
        setup.settings.game_id = Some(game.to_string());
        setup.settings.executor_of = Some(ExecutorOf {
            areas: None,
            run: "planner".into(),
            number: 1,
            planner: None,
        });
        setup.state.stuck.visual = planner_guard.clone();
        setup.state.visual_seed = Some(planner_guard.clone());
        setup.with(h, |sup| sup.state.clone())
    };
    let same = executor(&mut h, &game_a);
    assert_eq!(same.stuck.visual, planner_guard);
    assert_eq!(same.visual_seed.as_ref(), Some(&planner_guard));
    let mut other = executor(&mut h, &game_b);
    assert_eq!(other.stuck.visual.target(), Some(b.as_str()));
    assert_eq!(other.stuck.visual.refusal(&camera), None);
    assert_eq!(other.visual_seed.as_ref(), Some(&other.stuck.visual));

    // What each found is taken in by the planner, on A, when its handoff ends.
    let contract = GoalContract::new(GOAL, 5, 60);
    for run in ["run-1", "child"] {
        h.tasks
            .create_run(run, &contract, &dir, "", "fake", &json!({}))
            .unwrap();
    }
    let absorbed = |h: &mut Harness, child: &RunState| {
        h.tasks
            .save_state("child", &serde_json::to_value(child).unwrap())
            .unwrap();
        let mut setup = Setup::new(&dir);
        setup.goal = GOAL.into();
        setup.planner = true;
        setup.settings.game_id = Some(game_a.clone());
        setup.state.stuck.visual = planner_guard.clone();
        setup.state.delegations = vec![Delegation {
            number: 1,
            run_id: "child".into(),
            ..Delegation::default()
        }];
        setup.with(h, |sup| {
            sup.finish_delegation(1, "DATA_MISSING", 3, TokenTotals::default())
                .unwrap();
            sup.state.stuck.visual.clone()
        })
    };
    // On B, the entity list it gave up on stays out of A's record.
    fail_reads(&mut other.stuck.visual, "entity list", 0x40..0x43);
    let entities = visual_read("entity list", 0x99);
    assert_eq!(absorbed(&mut h, &other), planner_guard);
    // On A, it is added.
    let mut same = same;
    fail_reads(&mut same.stuck.visual, "entity list", 0x40..0x43);
    let merged = absorbed(&mut h, &same);
    assert_eq!(merged.target(), Some(a.as_str()));
    assert!(merged.refusal(&camera).is_some());
    assert!(merged.refusal(&entities).is_some());
}

#[test]
fn a_command_refused_after_timeouts_may_still_start_in_the_background() {
    let mut h = Harness::new();
    let sleep = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let wait = call("shell", json!({"command": sleep, "timeout_secs": 1}));
    let mut model = script(json!([
        wait.clone(),
        wait.clone(),
        wait,
        call("shell", json!({"command": sleep, "background": true})),
        call("job_kill", json!({"job_id": "job-1"})),
        call("finish", json!({"summary": "started it"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("start the server", 20, 600),
        settings(),
    );
    let results = h.events(EventKind::ToolResult);
    for timed_out in &results[..2] {
        let said = timed_out["content"].as_str().unwrap();
        assert!(said.contains("timed out"), "{said}");
    }
    assert_eq!(results[2]["repeat"], true, "{:?}", results[2]);
    assert_eq!(results[3]["ok"], true, "{:?}", results[3]);
    assert!(results[3]["content"].as_str().unwrap().contains("job-1"));
    assert_eq!(results[4]["ok"], true, "{:?}", results[4]);
    // Neither the start nor the end of the job says the command works now.
    assert!(
        !h.events(EventKind::Memory)
            .iter()
            .any(|m| m["action"] == "failure_cleared" || m["action"] == "lesson_recorded")
    );
}

#[test]
fn waiting_on_a_running_job_is_not_stuck_but_rereading_an_ended_one_is() {
    assert!(job_moved(
        "job-1 is still running after 9s\n\n(no new output)"
    ));
    assert!(job_moved(
        "job-1 ended with exit code 0\n\nstdout:\n(no new output)"
    ));
    assert!(!job_moved(
        "job-1 ended with exit code 0\n\n(no new output)"
    ));

    let mut h = Harness::new();
    let sleep = if cfg!(windows) {
        "Start-Sleep -Seconds 120"
    } else {
        "sleep 120"
    };
    let mut steps = vec![call("shell", json!({"command": sleep, "background": true}))];
    // Steps 2 to 10 wait on the running job with one repeated call.
    for _ in 2..=10 {
        steps.push(call("job_output", json!({"job_id": "job-1"})));
    }
    steps.push(call("job_kill", json!({"job_id": "job-1"})));
    // Step 12 learns that it ended. The rest learn nothing, however long they wait.
    for wait in 12..=17 {
        steps.push(call(
            "job_output",
            json!({"job_id": "job-1", "wait_secs": wait}),
        ));
    }
    let mut contract = GoalContract::new("wait for the build", 17, 600);
    contract.add_command("exit 1", 0);
    h.start(&mut script(Value::Array(steps)), contract, settings());
    let results = h.events(EventKind::ToolResult);
    for wait in &results[1..10] {
        let said = wait["content"].as_str().unwrap();
        assert!(said.contains("is still running after"), "{said}");
    }
    let stuck: Vec<(u64, String)> = h
        .events(EventKind::Stuck)
        .iter()
        .map(|e| {
            (
                e["step"].as_u64().unwrap(),
                e["signal"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(stuck, vec![(17, "no_progress".to_string())]);
}

#[test]
fn starting_a_job_does_not_count_as_its_command_working() {
    let mut h = Harness::new();
    let command = if cfg!(windows) {
        "if (Test-Path ready.flag) { exit 0 } else { Write-Output 'ready.flag is missing'; exit 3 }"
    } else {
        "test -f ready.flag || { echo 'ready.flag is missing'; exit 3; }"
    };
    let run = call("shell", json!({"command": command}));
    let mut model = script(json!([
        run.clone(),
        call("shell", json!({"command": command, "background": true})),
        call("job_output", json!({"job_id": "job-1", "wait_secs": 20})),
        call("job_kill", json!({"job_id": "job-1"})),
        call(
            "write_file",
            json!({"path": "ready.flag", "content": "yes"})
        ),
        run,
        call("finish", json!({"summary": "ready"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("make it ready", 20, 600),
        settings(),
    );
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[0]["ok"], false, "{:?}", results[0]);
    for job in &results[1..4] {
        assert_eq!(job["ok"], true, "{job:?}");
    }
    assert!(
        results[2]["content"]
            .as_str()
            .unwrap()
            .contains("ready.flag is missing"),
        "{:?}",
        results[2]
    );
    assert_eq!(results[5]["ok"], true, "{:?}", results[5]);

    // The failure stays open through the job's whole life, and memory is not told the
    // command's outcome from it. The command itself working closes the failure.
    let learned: Vec<(u64, &str)> = h
        .events(EventKind::Memory)
        .into_iter()
        .filter_map(|m| Some((m["step"].as_u64()?, m["action"].as_str()?)))
        .filter(|(_, action)| {
            [
                "cross_check",
                "failure_cleared",
                "lesson_recorded",
                "command_found",
            ]
            .contains(action)
        })
        .collect();
    assert!(learned.iter().all(|(step, _)| *step == 6), "{learned:?}");
    assert!(learned.contains(&(6, "lesson_recorded")), "{learned:?}");
    // The start is in the ledger as a start, apart from the command's own tries.
    let run = h.tasks.run("run-1").unwrap().unwrap();
    let state: RunState = serde_json::from_value(run.state).unwrap();
    let tried = |args: Value| {
        let entry = state.ledger.get(&approach_key("shell", &args)).unwrap();
        (entry.description.clone(), entry.tries, entry.failures)
    };
    assert_eq!(
        tried(json!({"command": command})),
        (format!("shell: {command}"), 2, 1)
    );
    assert_eq!(
        tried(json!({"command": command, "background": true})),
        (format!("start background job: {command}"), 1, 0)
    );
}

#[test]
fn starting_a_job_does_not_score_what_an_earlier_run_learned_of_its_command() {
    // The advice scores a second run ends with, after the first saw the command fail.
    let scored = |second: Value| {
        let mut h = Harness::new();
        let fail = call(
            "shell",
            json!({"command": "echo server port taken; exit 3"}),
        );
        let mut first = script(json!([fail, call("finish", json!({"summary": "failed"}))]));
        h.start(
            &mut first,
            GoalContract::new("start the server", 5, 600),
            settings(),
        );
        let mut model = script(json!([second, call("finish", json!({"summary": "done"}))]));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        let contract = GoalContract::new("start the server", 5, 600);
        start_run(services, "run-2", contract, &[], settings()).unwrap();
        let run = h.tasks.run("run-2").unwrap().unwrap();
        let state: RunState = serde_json::from_value(run.state).unwrap();
        state.feedback.len()
    };
    let command = "echo server port taken; exit 3";
    assert_eq!(scored(call("shell", json!({"command": command}))), 1);
    let job = json!({"command": command, "background": true});
    assert_eq!(scored(call("shell", job)), 0);
}
#[test]
fn an_action_that_worked_is_never_refused_however_often_it_repeats() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("write the file", 40, 600);
    contract.add_command(file_exists_check(), 0);
    let write = call("write_file", json!({"path": "done.txt", "content": "yes"}));
    let mut steps = vec![write.clone(), write.clone(), write.clone(), write.clone()];
    steps.push(call("finish", json!({"summary": "written"})));
    steps.push(audit_passes());
    let mut model = script(Value::Array(steps));
    let report = h.start(&mut model, contract, settings());
    assert!(matches!(report.outcome, Outcome::Verified { .. }));
    let refusals = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["repeat"] == true)
        .count();
    assert_eq!(refusals, 0, "a write that works may be repeated");
}

#[test]
fn a_loop_seen_in_the_ledger_names_the_way_out() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make the check pass", 200, 600);
    contract.add_command("exit 1", 0);
    // Three differently worded attempts that all fail the same way, then the same
    // thing again so the stuck signal fires.
    let mut steps = Vec::new();
    for command in [
        "exit 3",
        "exit 3 # again",
        "cmd /c exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
        "exit 3",
    ] {
        steps.push(call("shell", json!({"command": command})));
    }
    let mut model = script(Value::Array(steps));
    let _report = h.start(&mut model, contract, settings());

    // The ladder noticed, and the patterns it found are in the log with their names.
    let patterns = h
        .events(EventKind::Memory)
        .into_iter()
        .filter(|m| m["action"] == "loop_patterns")
        .collect::<Vec<_>>();
    assert!(!patterns.is_empty(), "the ledger should show a loop shape");
    let names: Vec<String> = patterns
        .iter()
        .flat_map(|p| p["patterns"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    assert!(
        names
            .iter()
            .any(|n| n == "same_failure" || n == "same_action"),
        "{names:?}"
    );
    // The model was told something specific about this loop, not only that it is stuck.
    let notes: String = h
        .events(EventKind::UserMessage)
        .into_iter()
        .filter_map(|m| m["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        notes.contains("What the runtime can see about this loop"),
        "{notes}"
    );
}

#[test]
fn a_run_that_passes_a_check_writes_down_what_worked() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "created done.txt"})),
        audit_passes(),
    ]));
    let report = h.start(&mut model, contract, settings());
    assert!(matches!(report.outcome, Outcome::Verified { .. }));

    // The debrief ran and wrote a lesson naming the change that made the check pass.
    let debrief = h
        .events(EventKind::Memory)
        .into_iter()
        .find(|m| m["action"] == "debrief")
        .expect("the run was debriefed");
    let insights = debrief["insights"].as_array().cloned().unwrap_or_default();
    assert!(
        insights.iter().any(|i| i["kind"] == "check_passed"
            && i["summary"]
                .as_str()
                .unwrap()
                .contains("write_file done.txt")),
        "{insights:?}"
    );
    let records = h.memory.records_for_run("run-1").unwrap();
    assert!(
        records
            .iter()
            .any(|r| r.body.kind == RecordKind::Lesson && r.body.note.contains("passed after")),
        "{:?}",
        records
            .iter()
            .map(|r| r.body.note.clone())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_fresh_context_is_told_what_worked_and_what_did_not() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make the check pass", 300, 600);
    contract.add_command("exit 1", 0);
    let mut steps = Vec::new();
    // Something that works, then enough failures to climb to a fresh context.
    steps.push(call(
        "write_file",
        json!({"path": "note.txt", "content": "x"}),
    ));
    for _ in 0..100 {
        steps.push(call("verify", json!({})));
    }
    let mut model = script(Value::Array(steps));
    let _report = h.start(&mut model, contract, settings());

    let briefs: Vec<String> = h
        .events(EventKind::Compaction)
        .into_iter()
        .filter_map(|c| {
            let messages = c["messages"].as_array()?;
            Some(
                messages
                    .iter()
                    .filter_map(|m| m.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        })
        .collect();
    assert!(!briefs.is_empty(), "a fresh context happened");
    let text = briefs.join("\n");
    assert!(
        text.contains("What has worked on this check so far"),
        "{text}"
    );
    assert!(text.contains("write_file note.txt"), "{text}");
}

#[test]
fn helpers_describe_and_key_actions() {
    let a = approach_key(
        "shell",
        &json!({"command": "cargo   test", "timeout_secs": 5}),
    );
    let b = approach_key("shell", &json!({"command": "cargo test"}));
    assert_eq!(a, b);
    assert_ne!(a, approach_key("shell", &json!({"command": "cargo build"})));
    // In the background it is another approach; saying it is not one changes nothing.
    let job = json!({"command": "cargo test", "background": true});
    assert_ne!(a, approach_key("shell", &job));
    assert_eq!(
        describe_call("shell", &job),
        "start background job: cargo test"
    );
    let waited = json!({"command": "cargo test", "background": false});
    assert_eq!(a, approach_key("shell", &waited));
    assert_eq!(describe_call("shell", &waited), "shell: cargo test");
    assert_eq!(
        describe_call("write_file", &json!({"path": "a.txt", "content": "abc"})),
        "write_file a.txt (3 bytes)"
    );
    assert!(is_test_command("  Cargo Test --workspace"));
    assert!(!is_test_command("cargo build"));
    assert_eq!(exit_code_of("exit code 101\nstdout:"), Some(101));
    assert_eq!(exit_code_of("timed out after 5s"), None);
    assert_eq!(tail("abcdef", 3), "[... earlier output left out ...]\ndef");
}

fn writes(count: usize) -> Value {
    Value::Array(
        (0..count)
            .map(|i| {
                call(
                    "write_file",
                    json!({"path": format!("note-{i}.txt"), "content": "x"}),
                )
            })
            .collect(),
    )
}

impl Harness {
    fn resume(&mut self, model: &mut FakeModel, max_steps: Option<u32>) -> SupervisedReport {
        self.resume_with_limits(model, max_steps, None)
    }

    fn resume_with_limits(
        &mut self,
        model: &mut FakeModel,
        max_steps: Option<u32>,
        max_wall_secs: Option<u64>,
    ) -> SupervisedReport {
        let events = self.log.events().to_vec();
        let services = Services {
            model,
            tools: &self.tools,
            ctx: &self.ctx,
            log: &mut self.log,
            tasks: &mut self.tasks,
            memory: &mut self.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(
            services,
            "run-1",
            &events,
            settings(),
            max_steps,
            max_wall_secs,
        )
        .unwrap()
    }
}

#[test]
fn repeated_resumes_keep_the_whole_run_step_budget() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("keep going", 2, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(writes(10));
    let first = h.start(&mut model, contract, settings());
    assert_eq!(first.outcome, Outcome::StepBudgetExhausted);
    assert_eq!(first.steps, 2);

    // Resuming at the exhausted limit does no more work.
    let mut model = script(writes(10));
    let second = h.resume(&mut model, None);
    assert_eq!(second.outcome, Outcome::StepBudgetExhausted);
    assert_eq!(second.steps, 2);

    // A larger whole-run limit allows only the one remaining step and is saved.
    let mut model = script(writes(10));
    let third = h.resume_with_limits(&mut model, Some(3), Some(700));
    assert_eq!(third.outcome, Outcome::StepBudgetExhausted);
    assert_eq!(third.steps, 3);
    let stored = h.tasks.run("run-1").unwrap().unwrap().contract;
    assert_eq!(stored.max_steps, 3);
    assert_eq!(stored.max_wall_secs, 700);

    // Another resume uses the saved, now exhausted limit again.
    let mut model = script(writes(10));
    let fourth = h.resume(&mut model, None);
    assert_eq!(fourth.outcome, Outcome::StepBudgetExhausted);
    assert_eq!(fourth.steps, 3);
}

#[test]
fn a_resumed_run_keeps_its_whole_run_time_limit() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("keep going", 2, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(writes(10));
    let first = h.start(&mut model, contract, settings());
    assert_eq!(first.outcome, Outcome::StepBudgetExhausted);

    // As if the first session had run for longer than the whole 600 second limit.
    let mut events = h.log.events().to_vec();
    let last = events.len() - 1;
    for event in &mut events[..last] {
        event.at_ms = event.at_ms.saturating_sub(700_000);
    }
    let mut model = script(writes(10));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let second = resume_run(services, "run-1", &events, settings(), Some(3), None).unwrap();
    // Time already spent still counts, so the exhausted time limit ends it at once.
    assert_eq!(second.outcome, Outcome::WallClockExhausted);
    assert_eq!(second.steps, 2);
}

impl Harness {
    fn try_resume(
        &mut self,
        model: &mut FakeModel,
        settings: SupervisorSettings,
    ) -> Result<SupervisedReport, SupervisorError> {
        let events = self.log.events().to_vec();
        let services = Services {
            model,
            tools: &self.tools,
            ctx: &self.ctx,
            log: &mut self.log,
            tasks: &mut self.tasks,
            memory: &mut self.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, settings, None, None)
    }
}

fn in_run_dir(h: &Harness) -> SupervisorSettings {
    let mut s = settings();
    s.run_dir = Some(h.path("rd"));
    s
}

/// A tool call that drops a message in the run's inbox, as the window would while
/// the run is going.
fn person_says(id: &str, text: &str) -> Value {
    call(
        "write_file",
        json!({
            "path": format!("rd/inbox/{id}.json"),
            "content": json!({"id": id, "at_ms": 1, "text": text}).to_string(),
        }),
    )
}

fn user_texts(model: &FakeModel, request: usize) -> Vec<String> {
    model.requests()[request]
        .messages
        .iter()
        .filter(|m| m.role == Role::User)
        .map(Message::text)
        .collect()
}

#[test]
fn a_compaction_the_person_asks_for_runs_at_the_next_step() {
    let mut h = Harness::new();
    let goal = "keep this goal through a manual compaction";
    let mut model = script(json!([
        call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"})
        ),
        call("write_file", json!({"path": "a.txt", "content": "x"})),
        call("finish", json!({"summary": "done"})),
    ]));
    let report = h.start(&mut model, GoalContract::new(goal, 10, 600), in_run_dir(&h));
    assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
    let compactions = h.events(EventKind::Compaction);
    assert_eq!(compactions.len(), 1, "{compactions:?}");
    assert_eq!(compactions[0]["reason"], "manual");
    assert!(
        compactions[0]["messages"][0]
            .as_str()
            .unwrap()
            .contains(goal)
    );
    // The request is used up, and the model saw the brief in its next request.
    assert!(!h.path("rd/compact.request").exists());
    assert!(
        user_texts(&model, 1)
            .iter()
            .any(|t| t.contains("asked for the conversation to be compacted"))
    );
}

/// A scripted model whose replies each carry their own reasoning: `thought-01`,
/// `thought-02`, and so on.
struct Thoughtful {
    inner: FakeModel,
    replies: usize,
}

impl Thoughtful {
    fn new(steps: Value) -> Self {
        Self {
            inner: script(steps),
            replies: 0,
        }
    }
}

impl ModelProvider for Thoughtful {
    fn name(&self) -> &str {
        "thoughtful"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.inner.capabilities()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        let mut response = self.inner.complete(request)?;
        self.replies += 1;
        response.message = response
            .message
            .with_reasoning(thought(&format!("thought-{:02}", self.replies)));
        Ok(response)
    }
}

/// The reasoning text of each assistant message, oldest first.
fn thoughts(messages: &[Message]) -> Vec<Option<&str>> {
    messages
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(|m| m.reasoning.as_ref().and_then(|r| r.text.as_deref()))
        .collect()
}

#[test]
fn a_trim_in_the_middle_of_a_chain_keeps_recent_reasoning() {
    let mut h = Harness::new();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "read big.txt in pieces";
    // A different window each time, so no read is answered as unchanged.
    let mut steps: Vec<Value> = (0..16)
        .map(|i| call("read_file", json!({"path": "big.txt", "offset": i + 1})))
        .collect();
    steps.push(call("finish", json!({"summary": "read"})));
    let mut model = Thoughtful::new(Value::Array(steps));
    let mut s = settings();
    s.compact_at_tokens = 75_000;
    let report = h.start(&mut model, GoalContract::new(goal, 30, 600), s);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );
    assert!(h.events(EventKind::Compaction).is_empty());

    let trim = h
        .events(EventKind::Memory)
        .into_iter()
        .find(|m| m["action"] == "output_trimmed")
        .expect("old output was trimmed");
    let step = trim["step"].as_u64().unwrap() as usize;
    let sent = &model.inner.requests()[step - 1].messages;
    assert!(
        sent.iter()
            .any(|m| m.text().contains("were removed to save context"))
    );
    // The model is still going from one tool result to the next.
    assert_eq!(sent.last().unwrap().role, Role::Tool);
    let kept = thoughts(&sent[sent.len() - TRIM_KEEP_REASONING..]);
    assert!(kept.len() >= 2, "{kept:?}");
    let all = thoughts(sent);
    assert_eq!(all.len(), step - 1);
    for (i, text) in all.iter().enumerate().skip(all.len() - kept.len()) {
        assert_eq!(*text, Some(format!("thought-{:02}", i + 1).as_str()));
    }
    // Between the first trimmed result and those, it is gone.
    assert!(
        all[1..all.len() - kept.len()].iter().all(Option::is_none),
        "{all:?}"
    );
}

#[test]
fn a_reset_brief_carries_the_latest_reasoning_only() {
    let mut h = Harness::new();
    let mut model = Thoughtful::new(json!([
        call("write_file", json!({"path": "a.txt", "content": "x"})),
        call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"})
        ),
        call("finish", json!({"summary": "done"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("write", 10, 600),
        in_run_dir(&h),
    );
    let brief = h.events(EventKind::Compaction)[0]["messages"][0]
        .as_str()
        .unwrap();
    let quoted = "Your last reasoning before the reset:\nthought-02";
    assert!(brief.contains(quoted), "{brief}");
    assert!(!brief.contains("thought-01"), "{brief}");
    assert!(
        user_texts(&model.inner, 2)
            .iter()
            .any(|t| t.contains(quoted))
    );

    // A fresh context for a stuck run has it too.
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make the check pass", 300, 600);
    contract.add_command("exit 1", 0);
    let steps = vec![call("verify", json!({})); 100];
    let mut model = Thoughtful::new(Value::Array(steps));
    h.start(&mut model, contract, settings());
    let fresh = h
        .events(EventKind::Compaction)
        .into_iter()
        .find(|c| c["reason"] == "fresh_context")
        .expect("a fresh context happened");
    let brief = fresh["messages"][0].as_str().unwrap();
    let last = format!("thought-{:02}", fresh["step"].as_u64().unwrap());
    assert!(
        brief.contains(&format!("Your last reasoning before the reset:\n{last}")),
        "{brief}"
    );
    assert_eq!(brief.matches("thought-").count(), 1, "{brief}");
}

#[test]
fn a_resumed_run_still_has_the_reasoning_of_its_last_two_turns() {
    let mut h = Harness::new();
    let mut model = Thoughtful::new(writes(4));
    h.start(&mut model, GoalContract::new("write", 4, 600), settings());
    // As if the process had died while the fourth call ran.
    let mut events = h.log.events().to_vec();
    let last_call = events
        .iter()
        .rposition(|e| e.kind == EventKind::ToolCall)
        .unwrap();
    events.truncate(last_call + 1);

    let mut next = script(json!([call("finish", json!({"summary": "done"}))]));
    let services = Services {
        model: &mut next,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    resume_run(services, "run-1", &events, settings(), Some(10), None).unwrap();
    let sent = &next.requests()[0].messages;
    assert_eq!(
        thoughts(sent),
        [None, None, Some("thought-03"), Some("thought-04")]
    );
    assert!(sent.iter().any(|m| m.text() == INTERRUPTED));
}

#[test]
fn a_resumed_run_drops_old_screenshots_before_they_can_cause_a_compaction() {
    let mut h = Harness::new();
    let mut model = script(writes(2));
    h.start(&mut model, GoalContract::new("look", 2, 600), settings());
    let first = &model.requests()[0];
    let base = estimate_request(&first.messages, &first.tools);

    // As if the process had died while the second call ran, after a step that left more
    // screenshots than a batch.
    let count = KEEP_SCREENSHOTS + SCREENSHOT_BATCH + 4;
    let png = Frame::new(2, 2, vec![120u8; 2 * 2 * 4])
        .unwrap()
        .to_png()
        .unwrap();
    let mut events = h.log.events().to_vec();
    let last_call = events
        .iter()
        .rposition(|e| e.kind == EventKind::ToolCall)
        .unwrap();
    events.truncate(last_call + 1);
    let last_reply = events
        .iter()
        .rposition(|e| e.kind == EventKind::ModelMessage)
        .unwrap();
    let (seq, at_ms) = (events[last_reply].seq, events[last_reply].at_ms);
    let shots = (0..count).map(|i| {
        let file = h.path(&format!("shot-{i}.png"));
        std::fs::write(&file, &png).unwrap();
        Event {
            seq,
            at_ms,
            kind: EventKind::UserMessage,
            data: json!({
                "from": "runtime",
                "text": format!("{SCREENSHOT_MARK} shot {i}"),
                "image_files": [file],
            }),
        }
    });
    events.splice(last_reply..last_reply, shots);

    // Room for the screenshots that are kept, but not for all of them.
    let mut tight = settings();
    tight.compact_at_tokens = base + (count - 4) * crate::tokens::IMAGE_TOKENS;
    let replayed = replay(&events, &first.messages[0]);
    assert_eq!(replayed.interrupted.len(), 1);
    assert!(estimate_request(&replayed.messages, &first.tools) > tight.compact_at_tokens);

    let mut next = script(json!([call("finish", json!({"summary": "done"}))]));
    let services = Services {
        model: &mut next,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = resume_run(services, "run-1", &events, tight, Some(10), None).unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );
    assert!(h.events(EventKind::Compaction).is_empty());
    let sent = &next.requests()[0].messages;
    assert!(sent.iter().any(|m| m.text() == INTERRUPTED));
    let shown: Vec<bool> = sent
        .iter()
        .filter(|m| m.text().contains(SCREENSHOT_MARK))
        .map(Message::has_images)
        .collect();
    let mut expected = vec![false; count - KEEP_SCREENSHOTS];
    expected.extend([true; KEEP_SCREENSHOTS]);
    assert_eq!(shown, expected);
    assert_eq!(
        sent.iter()
            .filter(|m| m.text().contains(SCREENSHOT_DROPPED))
            .count(),
        count - KEEP_SCREENSHOTS
    );
}

/// A provider that refuses the first try of a step with `error`, `times` times over.
/// With a run folder, the person asks for a compaction during each refused try.
struct Refusing {
    inner: FakeModel,
    error: &'static str,
    times: u32,
    retrying: bool,
    run_dir: Option<PathBuf>,
    /// For each request answered, whether a compaction was still waiting.
    waiting: Vec<bool>,
}

impl ModelProvider for Refusing {
    fn name(&self) -> &str {
        "refusing:model"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.inner.capabilities()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        if !self.retrying && self.times > 0 {
            self.retrying = true;
            self.times -= 1;
            if let Some(dir) = &self.run_dir {
                inbox::request_compact(dir).unwrap();
            }
            return Err(makingrest_models::ModelError::Http {
                status: 400,
                body: self.error.into(),
                retry_after: None,
            });
        }
        self.retrying = false;
        if let Some(dir) = &self.run_dir {
            self.waiting.push(dir.join("compact.request").exists());
        }
        self.inner.complete(request)
    }
}

struct AlwaysRefusing(&'static str);

impl ModelProvider for AlwaysRefusing {
    fn name(&self) -> &str {
        "always-refusing:model"
    }

    fn capabilities(&self) -> makingrest_models::Capabilities {
        FakeModel::hello_demo().capabilities()
    }

    fn complete(
        &mut self,
        _request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        Err(makingrest_models::ModelError::Rejected(self.0.into()))
    }
}

const NO_IMAGES: &str = "This model does not support image input";
const TOO_LONG: &str = "This model's maximum context length is 100000 tokens. However, your messages resulted in 100001 tokens.";
const SAFEGUARD_API_ERROR: &str = "API Error: Opus 5.6's safeguards flagged this message (https://www.anthropic.com/legal/aup). Details: `[cyber]`";

fn run_refusing(h: &mut Harness, model: &mut Refusing) -> SupervisedReport {
    let mut s = settings();
    s.run_dir = Some(h.path("state/runs/run-1"));
    let services = Services {
        model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    start_run(
        services,
        "run-1",
        GoalContract::new("look", 10, 600),
        &goal_pictures(1),
        s,
    )
    .unwrap()
}

#[test]
fn a_compaction_asked_for_during_a_retry_waits_for_the_step_to_end() {
    for (error, reasons) in [
        (NO_IMAGES, vec!["manual"]),
        (TOO_LONG, vec!["too_long", "manual"]),
    ] {
        let mut h = Harness::new();
        let mut model = Refusing {
            inner: script(json!([
                call("write_file", json!({"path": "a.txt", "content": "x"})),
                call("finish", json!({"summary": "done"})),
            ])),
            error,
            times: 1,
            retrying: false,
            run_dir: Some(h.path("state/runs/run-1")),
            waiting: vec![],
        };
        let report = run_refusing(&mut h, &mut model);
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{report:?}"
        );
        // Still on disk while the step was sent again, used up before the next one.
        assert_eq!(model.waiting, [true, false], "{error}");
        let logged: Vec<&str> = h
            .events(EventKind::Compaction)
            .iter()
            .map(|c| c["reason"].as_str().unwrap())
            .collect();
        assert_eq!(logged, reasons, "{error}");
        let asked = |request: usize| {
            user_texts(&model.inner, request)
                .iter()
                .any(|t| t.contains("asked for the conversation to be compacted"))
        };
        assert!(!asked(0), "{error}");
        assert!(asked(1), "{error}");
    }
}

#[test]
fn requests_refused_as_too_long_over_and_over_stop_the_run() {
    let mut h = Harness::new();
    let mut model = Refusing {
        inner: script(writes(10)),
        error: TOO_LONG,
        times: 10,
        retrying: false,
        run_dir: None,
        waiting: vec![],
    };
    let report = run_refusing(&mut h, &mut model);
    assert!(
        matches!(report.outcome, Outcome::ContextExhausted { .. }),
        "{report:?}"
    );
    assert_eq!(h.events(EventKind::Compaction).len(), THRASH_LIMIT - 1);
}

#[test]
fn a_compaction_forgets_what_was_read_and_briefed() {
    let mut h = Harness::new();
    let text: String = (1..=60)
        .map(|i| format!("line {i} of the pager\n"))
        .collect();
    fs_write(&h.path("pager.py"), &text);
    // Without a topic it is briefed, not put on the project card.
    let lesson = "The pager loses its last line unless the buffer is flushed.";
    h.memory
        .record(RecordBody {
            kind: RecordKind::Lesson,
            source: Source::Human,
            scope: Scope::Project("test".into()),
            platforms: vec![],
            fingerprint: None,
            context: "fix the pager".into(),
            error: None,
            note: lesson.into(),
            attempted_fix: None,
            outcome: FixOutcome::Worked,
            evidence: vec![],
            linked: vec![],
            meta: RecordMeta::new(Origin::Note),
        })
        .unwrap();
    let read = || call("read_file", json!({"path": "pager.py"}));
    let mut model = script(json!([
        read(),
        call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"})
        ),
        read(),
        call("finish", json!({"summary": "read"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("fix the pager that loses its last line", 10, 600),
        in_run_dir(&h),
    );
    let told = |request: usize| {
        model.requests()[request]
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .any(|m| m.text().contains(lesson))
    };
    assert!(told(0), "the lesson was briefed at the start");
    assert!(told(2), "the lesson was briefed again after the compaction");
    let reads: Vec<&str> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "read_file")
        .map(|r| r["content"].as_str().unwrap())
        .collect();
    assert_eq!(reads.len(), 2);
    assert!(reads[1].starts_with("line 1 "), "{}", reads[1]);
}

#[test]
fn a_message_sent_mid_run_reaches_the_model_at_the_next_step() {
    let mut h = Harness::new();
    let mut model = script(json!([
        person_says("0001", "use tabs, not spaces"),
        call("finish", json!({"summary": "done"})),
    ]));
    let report = h.start(
        &mut model,
        GoalContract::new("tidy", 10, 600),
        in_run_dir(&h),
    );
    assert!(matches!(report.outcome, Outcome::NeedsReview { .. }));
    // The first request could not have it. The second one did.
    assert!(!user_texts(&model, 0).iter().any(|t| t.contains("use tabs")));
    assert!(
        user_texts(&model, 1)
            .iter()
            .any(|t| t.contains("use tabs, not spaces"))
    );
    let said: Vec<&Value> = h
        .events(EventKind::UserMessage)
        .into_iter()
        .filter(|d| d["say"].is_string())
        .collect();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0]["say"], "use tabs, not spaces");
    assert_eq!(said[0]["from"], "user");
    // It is out of the inbox and kept in read.
    assert!(inbox::pending(&h.path("rd")).is_empty());
    assert!(h.path("rd/inbox/read/0001.json").exists());
}

#[test]
fn what_the_person_said_survives_a_compaction() {
    let mut h = Harness::new();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "read big.txt";
    let mut steps = vec![person_says("0001", "use tabs, not spaces")];
    for _ in 0..6 {
        steps.push(call("read_file", json!({"path": "big.txt"})));
    }
    let mut model = script(Value::Array(steps));
    let mut tight = in_run_dir(&h);
    let base = estimate_request(
        &[
            Message::system(supervised_system_prompt(&h.ctx.workdir)),
            Message::user(goal),
        ],
        &[h.tools.specs(), runtime_specs(false)].concat(),
    );
    tight.compact_at_tokens = base + 1_000;
    h.start(&mut model, GoalContract::new(goal, 6, 600), tight);

    let compactions = h.events(EventKind::Compaction);
    assert!(!compactions.is_empty());
    let brief = compactions[0]["messages"][0].as_str().unwrap();
    assert!(brief.contains("use tabs, not spaces"), "{brief}");
    // Every request after the message was taken still carries it.
    for request in 1..model.requests().len() {
        assert!(
            user_texts(&model, request)
                .iter()
                .any(|t| t.contains("use tabs, not spaces")),
            "request {request} lost the person's message"
        );
    }
}

#[test]
fn a_stop_kills_a_running_command_and_ends_the_run() {
    let mut h = Harness::new();
    let stop = StopSignal::new();
    let for_cancel = stop.clone();
    h.ctx.cancel = Some(makingrest_tools::Cancel::new(move || {
        for_cancel.is_stopped()
    }));
    let sleep = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let mut model = script(json!([
        call("shell", json!({"command": sleep})),
        call("finish", json!({"summary": "never"})),
    ]));
    let presser = stop.clone();
    let pressing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        presser.request();
    });
    let started = Instant::now();
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: Some(stop),
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = start_run(
        services,
        "run-1",
        GoalContract::new("wait", 10, 600),
        &[],
        settings(),
    )
    .unwrap();
    pressing.join().unwrap();
    assert!(
        matches!(report.outcome, Outcome::Stopped { .. }),
        "{report:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(model.requests().len(), 1);
    // Being stopped is not a failure of the command, so memory does not learn one.
    assert!(
        !h.events(EventKind::Memory)
            .iter()
            .any(|m| m["action"] == "failure_recorded")
    );
    let results = h.events(EventKind::ToolResult);
    assert_eq!(results[0]["stopped"], true);
}

#[test]
fn the_person_can_stop_one_executor_and_the_planner_goes_on() {
    let mut h = Harness::new();
    let run_dir = h.path("run-1");
    let stop = StopSignal::new().with_file(run_dir.join(crate::paths::STOP_FILE));
    let for_cancel = stop.clone();
    h.ctx.cancel = Some(makingrest_tools::Cancel::new(move || {
        for_cancel.is_stopped()
    }));
    let sleep = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let mut planner = script(json!([
        call("delegate", json!({"task": "Write a.txt."})),
        call("finish", json!({"summary": "went on without it"})),
    ]));
    let mut executor = script(json!([
        call("shell", json!({"command": sleep})),
        call("finish", json!({"summary": "never"})),
    ]));
    let box_dir = inbox::executor_box(&run_dir, 1);
    let pressing = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(900));
        std::fs::create_dir_all(&box_dir).unwrap();
        std::fs::write(box_dir.join(crate::paths::STOP_FILE), "").unwrap();
    });
    let started = Instant::now();
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: Some(stop),
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut s = settings();
    s.run_dir = Some(run_dir.clone());
    let report = start_run(
        services,
        "run-1",
        GoalContract::new("a file", 30, 600),
        &[],
        s,
    )
    .unwrap();
    pressing.join().unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "took {:?}",
        started.elapsed()
    );
    // The executor's command was cut short, and it took one step.
    assert_eq!(executor.requests().len(), 1);
    let told = user_texts(&planner, 1).join("\n");
    let results = h.events(EventKind::ToolResult);
    let handoff = results.iter().find(|r| r["name"] == "delegate").unwrap();
    let content = handoff["content"].as_str().unwrap();
    assert!(
        content.contains("The person stopped this executor run"),
        "{content}"
    );
    assert_eq!(handoff["outcome"], "stopped");
    assert!(!told.contains("without finishing"), "{told}");
    // The run's own stop file was never written, and the executor's is cleared.
    assert!(!run_dir.join(crate::paths::STOP_FILE).exists());
    assert!(
        !inbox::executor_box(&run_dir, 1)
            .join(crate::paths::STOP_FILE)
            .exists()
    );
}

#[test]
fn a_plain_answer_to_the_person_is_not_a_missed_tool_call() {
    let mut h = Harness::new();
    let mut model = script(json!([
        person_says("0001", "why tabs?"),
        {"text": "Because the project already uses them."},
        {"text": "Carrying on."},
        call("finish", json!({"summary": "done"})),
    ]));
    let report = h.start(
        &mut model,
        GoalContract::new("tidy", 10, 600),
        in_run_dir(&h),
    );
    // Two text only replies in a row would stop the run, but the first one answered
    // the person.
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
}

#[test]
fn an_executor_reads_its_own_messages_and_leaves_the_planner_s() {
    let mut h = Harness::new();
    let run_dir = h.path("run-1");
    inbox::push(&run_dir, "planner, check the docs too").unwrap();
    inbox::push(&inbox::executor_box(&run_dir, 1), "executor, use tabs").unwrap();
    let mut planner = script(json!([
        call("delegate", json!({"task": "Write a.txt."})),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("finish", json!({"summary": "made a"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut s = settings();
    s.run_dir = Some(run_dir.clone());
    start_run(
        services,
        "run-1",
        GoalContract::new("a file", 30, 600),
        &[],
        s,
    )
    .unwrap();
    let heard = |m: &FakeModel| -> String {
        (0..m.requests().len())
            .flat_map(|i| user_texts(m, i))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let executor_heard = heard(&executor);
    assert!(
        executor_heard.contains("executor, use tabs"),
        "{executor_heard}"
    );
    assert!(!executor_heard.contains("planner, check the docs"));
    let planner_heard = heard(&planner);
    assert!(planner_heard.contains("planner, check the docs too"));
    assert!(!planner_heard.contains("executor, use tabs"));
}

#[test]
fn a_message_continues_a_finished_run_as_a_follow_up() {
    let mut h = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
    let first = h.start(
        &mut model,
        GoalContract::new("make a thing", 10, 600),
        in_run_dir(&h),
    );
    assert!(matches!(first.outcome, Outcome::NeedsReview { .. }));

    inbox::push(&h.path("rd"), "also write notes.txt").unwrap();
    let mut model = script(json!([
        call(
            "write_file",
            json!({"path": "notes.txt", "content": "notes"})
        ),
        call("finish", json!({"summary": "added notes"})),
    ]));
    let second = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
    assert_needs_review(&second, "added notes");
    assert!(h.path("notes.txt").exists());
    assert!(
        user_texts(&model, 0)
            .iter()
            .any(|t| t.contains("also write notes.txt"))
    );
    // The whole-run step count includes the earlier session.
    assert_eq!(second.steps, 3);
}

#[test]
fn a_finished_run_resumed_without_a_message_carries_on() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make done.txt", 10, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "x"})),
        call("finish", json!({"summary": "made it"})),
        audit_passes(),
    ]));
    let first = h.start(&mut model, contract, in_run_dir(&h));
    assert!(
        matches!(first.outcome, Outcome::Verified { .. }),
        "{:?}",
        first.outcome
    );

    // Its check passes, but a resume by the person does not end it at once.
    let mut model = script(json!([
        call("write_file", json!({"path": "more.txt", "content": "more"})),
        call("finish", json!({"summary": "and more"})),
        audit_passes(),
    ]));
    let again = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
    assert!(
        matches!(again.outcome, Outcome::Verified { .. }),
        "{:?}",
        again.outcome
    );
    assert!(h.path("more.txt").exists());
    let told = user_texts(&model, 0).join("\n");
    assert!(
        told.contains("The person resumed this run after it ended as verified"),
        "{told}"
    );
    assert!(!told.contains("This run was stopped"), "{told}");
}

#[test]
fn a_message_beats_an_already_passing_check_on_resume() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("make done.txt", 10, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "x"})),
        call("finish", json!({"summary": "made it"})),
        audit_passes(),
    ]));
    let first = h.start(&mut model, contract, in_run_dir(&h));
    assert!(matches!(first.outcome, Outcome::Verified { .. }));
    inbox::push(&h.path("rd"), "now also make b.txt").unwrap();
    let mut model = script(json!([
        call("write_file", json!({"path": "b.txt", "content": "y"})),
        call("finish", json!({"summary": "made b"})),
        audit_passes(),
    ]));
    let second = h.try_resume(&mut model, in_run_dir(&h)).unwrap();
    // The check still passes, but the model got to act on the message first.
    assert!(h.path("b.txt").exists());
    assert!(matches!(second.outcome, Outcome::Verified { .. }));
}

#[test]
fn a_run_that_is_running_cannot_be_resumed_again() {
    let mut h = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
    h.start(&mut model, GoalContract::new("g", 10, 600), in_run_dir(&h));
    let _alive = inbox::mark_live(Some(&h.path("rd")));
    inbox::push(&h.path("rd"), "hello").unwrap();
    let mut model = script(json!([]));
    let error = h.try_resume(&mut model, in_run_dir(&h)).unwrap_err();
    assert!(error.to_string().contains("running right now"), "{error}");
}

#[test]
fn tokens_are_counted_and_survive_a_resume() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("count", 4, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        {"usage": {"prompt_tokens": 1000, "completion_tokens": 50, "cached_tokens": 300},
         "tool_calls": [{"name": "write_file", "arguments": {"path": "a.txt", "content": "x"}}]},
        {"usage": {"prompt_tokens": 1200, "completion_tokens": 40},
         "tool_calls": [{"name": "write_file", "arguments": {"path": "b.txt", "content": "x"}}]},
    ]));
    let mut s = settings();
    s.context_window = Some(400_000);
    let first = h.start(&mut model, contract, s.clone());
    assert!(matches!(first.outcome, Outcome::ModelFailed { .. }));

    let stats = crate::usage::stats_from_events(h.log.events());
    assert_eq!(stats.totals.input, 2200);
    assert_eq!(stats.totals.output, 90);
    assert_eq!(stats.totals.cached, 300);
    assert_eq!(stats.totals.requests, 2);
    assert!(stats.context_tokens >= 1240, "{stats:?}");
    assert_eq!(stats.context_limit, Some(400_000));
    assert_eq!(stats.compact_at, Some(256_000));
    // The same totals are in the task store.
    let stored = h.tasks.run("run-1").unwrap().unwrap().state;
    assert_eq!(stored["tokens"]["input"], 2200);
    assert_eq!(stored["tokens"]["cached"], 300);

    // A resumed session adds to them rather than starting over.
    let mut model = script(json!([
        {"usage": {"prompt_tokens": 500, "completion_tokens": 10},
         "tool_calls": [{"name": "write_file", "arguments": {"path": "c.txt", "content": "x"}}]},
    ]));
    // One more reply is counted before the remaining whole-run step is used up.
    let second = h.try_resume(&mut model, s).unwrap();
    assert_eq!(second.outcome, Outcome::StepBudgetExhausted);
    let after = crate::usage::stats_from_events(h.log.events());
    assert_eq!(after.totals.input, 2700);
    let last = h
        .events(EventKind::ModelMessage)
        .last()
        .map(|d| d["totals"]["input"].as_u64())
        .unwrap();
    assert_eq!(last, Some(2700));
}

impl Harness {
    fn start_planning(
        &mut self,
        planner: &mut FakeModel,
        executor: &mut FakeModel,
        contract: GoalContract,
    ) -> SupervisedReport {
        let services = Services {
            model: planner,
            tools: &self.tools,
            ctx: &self.ctx,
            log: &mut self.log,
            tasks: &mut self.tasks,
            memory: &mut self.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(executor),
            planner: None,
            launcher: None,
        };
        let mut s = settings();
        s.model_spec = Some("fake:planner.json".into());
        s.executor_spec = Some("fake:executor.json".into());
        start_run(services, "run-1", contract, &[], s).unwrap()
    }

    /// What the runtime and the person told the run, in order.
    fn user_texts_all(&self) -> Vec<String> {
        self.events(EventKind::UserMessage)
            .iter()
            .filter_map(|m| m["text"].as_str().map(str::to_string))
            .collect()
    }

    fn plan_statuses(&self) -> Vec<Vec<String>> {
        self.events(EventKind::Plan)
            .iter()
            .map(|p| {
                p["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["status"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    }
}

fn tool_names(model: &FakeModel, request: usize) -> Vec<String> {
    model.requests()[request]
        .tools
        .iter()
        .map(|t| t.name.clone())
        .collect()
}

fn plan_and_delegate() -> FakeModel {
    script(json!([
        call(
            "update_plan",
            json!({"steps": [
                {"title": "Create done.txt", "checks": [file_exists_check()]}
            ]})
        ),
        call(
            "delegate",
            json!({"task": "Create done.txt containing yes.", "step": 1})
        ),
        call("finish", json!({"summary": "done.txt is in place"})),
        audit_passes(),
    ]))
}

#[test]
fn a_guarded_planner_hands_work_to_an_unguarded_executor() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    let mut planner = plan_and_delegate().guarded();
    let mut executor = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    let report = h.start_planning(&mut planner, &mut executor, contract);
    assert_eq!(
        report.outcome,
        Outcome::Verified {
            summary: "done.txt is in place".into()
        }
    );
    assert!(h.path("done.txt").exists());

    // The planner plans and delegates; the executor runs the tools. While every
    // handoff succeeds the planner can read but never gets the tools that write.
    // The last request is the finish audit, which has no tools at all.
    let turns = planner.requests().len() - 1;
    assert!(tool_names(&planner, turns).is_empty());
    for request in 0..turns {
        let planner_tools = tool_names(&planner, request);
        assert!(planner_tools.contains(&"delegate".to_string()));
        assert!(planner_tools.contains(&"update_plan".to_string()));
        // Without finish a planner told to call it loops forever.
        assert!(planner_tools.contains(&"finish".to_string()));
        assert!(planner_tools.contains(&"read_file".to_string()));
        for hands_on in ["write_file", "edit_file"] {
            assert!(!planner_tools.contains(&hands_on.to_string()), "{hands_on}");
        }
    }
    let executor_tools = tool_names(&executor, 0);
    assert!(executor_tools.contains(&"write_file".to_string()));
    assert!(!executor_tools.contains(&"delegate".to_string()));
    // The executor gets the task and the larger goal, not the planner's conversation.
    let asked = user_texts(&executor, 0).join("\n");
    assert!(asked.contains("Create done.txt containing yes."));
    assert!(asked.contains("create done.txt"));
    assert!(!asked.contains("update_plan"));

    // The step's check came from the plan, and the executor's run passed it.
    let child = h.tasks.run("run-1-x1").unwrap().unwrap();
    assert_eq!(child.status, RunStatus::Verified);
    assert_eq!(child.contract.criteria.len(), 1);
    assert_eq!(
        h.plan_statuses(),
        vec![vec!["pending"], vec!["running"], vec!["done"]]
    );

    // The planner's answer is the executor's report.
    let answer = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["executor_run"], "run-1-x1");
    let content = answer["content"].as_str().unwrap();
    assert!(content.starts_with("Executor run 1 ended as verified"));
    assert!(content.contains("wrote done.txt"));

    // The executor's events are in the planner's log, wrapped, and replay skips them.
    let wrapped: Vec<(u32, Event)> = h
        .log
        .events()
        .iter()
        .filter_map(crate::delegate::unwrap)
        .collect();
    assert!(wrapped.iter().all(|(n, _)| *n == 1));
    assert!(
        wrapped
            .iter()
            .any(|(_, e)| e.kind == EventKind::RunEnded && e.data["end"] == "verified")
    );
    let replayed = replay(h.log.events(), &Message::system("s"));
    assert_eq!(replayed.steps, 3);
    assert!(replayed.interrupted.is_empty());
}

#[test]
fn a_setup_probe_runs_without_recon_ownership_or_a_large_budget() {
    let mut h = Harness::new();
    let mut planner = script(json!([
        call(
            "delegate",
            json!({
                "task": "Inspect the workbench and compiler environment",
                "detail": "Discover the helper schema, target architecture, and compiler path, then report them without creating files.",
                "actions": ["Run session init and the compiler probe"],
                // Asking for more does not lift the cap.
                "max_steps": 40,
                "probe": true
            })
        ),
        call("finish", json!({"summary": "environment is ready"})),
    ]));
    let mut executor = script(json!([call(
        "finish",
        json!({"summary": "x86 target; compiler is available"})
    ),]));
    let report = h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("Make a cheat", 20, 600),
    );
    assert_needs_review(&report, "environment is ready");
    let child = h.tasks.run("run-1-x1").unwrap().unwrap();
    assert_eq!(child.contract.max_steps, 6);
    assert!(child.contract.criteria.is_empty());
    let asked = user_texts(&executor, 0).join("\n");
    assert!(asked.contains("short read-only probe"));
    assert!(asked.contains("Do not write a report file"));
}

#[test]
fn a_failed_handoff_is_reported_and_the_step_marked_failed() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 3, 600);
    let mut planner = plan_and_delegate();
    // The executor never makes the file and runs out of steps.
    let mut executor = script(json!([
        call("read_file", json!({"path": "missing.txt"})),
        call("read_file", json!({"path": "other.txt"})),
    ]));
    let mut s = settings();
    s.executor_max_steps = Some(2);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    start_run(services, "run-1", contract, &[], s).unwrap();
    let answer = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["outcome"], "step_budget");
    assert!(answer["content"].as_str().unwrap().contains("not passing"));
    assert_eq!(h.plan_statuses().last().unwrap(), &vec!["failed"]);
    // The planner can read from the start; the failed handoff gives it commands
    // beyond reading, says why, and asks for a smaller piece.
    assert!(tool_names(&planner, 1).contains(&"read_file".to_string()));
    let after = planner.requests().len() - 1;
    assert!(tool_names(&planner, after).contains(&"read_file".to_string()));
    assert!(!tool_names(&planner, after).contains(&"write_file".to_string()));
    let told = user_texts(&planner, after).join("\n");
    assert!(
        told.contains("ran out of steps, so the piece was too big"),
        "{told}"
    );
}

/// A command that passes, whatever the work.
fn always_passes() -> &'static str {
    if cfg!(windows) { "exit 0" } else { "true" }
}

/// A command the shell cannot parse.
fn unreadable() -> &'static str {
    if cfg!(windows) {
        "if (Test-Path done.txt { exit 0 }"
    } else {
        "if [ -f done.txt ; then"
    }
}

fn results_of(h: &Harness, tool: &str) -> Vec<(bool, String)> {
    h.events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == tool)
        .map(|r| {
            (
                r["ok"] == true,
                r["content"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// Settings of an executor's run, without its planner's.
fn as_executor() -> SupervisorSettings {
    let mut s = settings();
    s.executor_of = Some(ExecutorOf {
        areas: None,
        run: "plan".into(),
        number: 1,
        planner: None,
    });
    s
}

/// A scripted model that takes automatic output limits, unless its config sets its own, and
/// keeps the ones each request went out with.
struct Limited {
    inner: FakeModel,
    configured: bool,
    controls: AutomaticOutput,
    sent: Vec<AutomaticOutput>,
    raised: u32,
    less: u32,
}

impl Limited {
    fn new(steps: Value) -> Self {
        Self {
            inner: script(steps),
            configured: false,
            controls: AutomaticOutput::default(),
            sent: vec![],
            raised: 0,
            less: 0,
        }
    }
}

impl ModelProvider for Limited {
    fn name(&self) -> &str {
        "limited:model"
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        self.sent.push(if self.configured {
            AutomaticOutput::default()
        } else {
            self.controls
        });
        self.inner.complete(request)
    }
    fn raise_output_limit(&mut self, _: &makingrest_models::ModelResponse) -> Option<u32> {
        self.raised += 1;
        None
    }
    fn think_less(&mut self, on: bool) -> bool {
        self.less += u32::from(on);
        false
    }
    fn automatic_output(&mut self, controls: AutomaticOutput) -> AutomaticOutput {
        self.controls = controls;
        if self.configured {
            AutomaticOutput::default()
        } else {
            controls
        }
    }
}

fn cut_off(text: &str) -> Value {
    json!({"text": text, "finish_reason": "length"})
}

#[test]
fn only_an_executors_requests_carry_the_output_profile() {
    let profile = AutomaticOutput {
        max_output_tokens: Some(16_000),
        low_reasoning: true,
    };
    assert_eq!(EXECUTOR_OUTPUT, profile);
    let mut h = Harness::new();
    let mut planner = Limited::new(json!([
        call(
            "delegate",
            json!({"task": "Create done.txt.", "checks": [file_exists_check()]})
        ),
        // The executor's question, asked in the middle of its run.
        {"text": "Write yes."},
        call("finish", json!({"summary": "done"})),
        audit_passes(),
    ]));
    let mut executor = Limited::new(json!([
        call("ask_planner", json!({"question": "What goes in done.txt?"})),
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote it"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let contract = GoalContract::new("create done.txt", 20, 600);
    start_run(services, "run-1", contract, &[], settings()).unwrap();

    assert_eq!(executor.sent, [EXECUTOR_OUTPUT; 3]);
    assert!(planner.sent.len() >= 3, "{:?}", planner.sent);
    assert!(
        planner
            .sent
            .iter()
            .all(|c| *c == AutomaticOutput::default())
    );
    assert_eq!(executor.controls, AutomaticOutput::default());
    for request in executor.inner.requests() {
        let system = request.messages[0].text();
        assert_eq!(system.matches(delegate::EXECUTOR_CONCISE).count(), 1);
    }
    for request in planner.inner.requests() {
        for message in &request.messages {
            assert!(!message.text().contains(delegate::EXECUTOR_CONCISE));
        }
    }
}

#[test]
fn a_run_that_works_alone_has_no_output_profile() {
    let mut h = Harness::new();
    let mut model = Limited::new(json!([call("finish", json!({"summary": "done"}))]));
    h.start(&mut model, GoalContract::new("look", 5, 600), settings());
    assert_eq!(model.sent, [AutomaticOutput::default()]);
    assert!(!system_text(&model.inner, 0).contains(delegate::EXECUTOR_CONCISE));
}

#[test]
fn an_executors_large_reply_is_completed_in_pieces_within_the_profile() {
    let mut h = Harness::new();
    let mut last = call("finish", json!({"summary": "wrote it"}));
    last["text"] = json!(" the second part.");
    let mut cut_write = call("write_file", json!({"path": "half.txt", "content": "cut"}));
    cut_write["finish_reason"] = json!("length");
    let mut model = Limited::new(json!([
        // Cut off in a tool call, which is never run, then asked for in smaller pieces.
        cut_write,
        call("write_file", json!({"path": "part.txt", "content": "one"})),
        cut_off("The first part,"),
        last,
    ]));
    let report = h.start(
        &mut model,
        GoalContract::new("write", 10, 600),
        as_executor(),
    );
    assert!(
        matches!(report.outcome, Outcome::Finished { .. }),
        "{report:?}"
    );
    assert!(!h.path("half.txt").exists());
    assert!(h.path("part.txt").exists());
    assert_eq!(report.steps, 2);
    assert_eq!(
        h.events(EventKind::ModelMessage)[1]["text"],
        "The first part, the second part."
    );
    assert_eq!(model.sent, [EXECUTOR_OUTPUT; 4]);
    assert_eq!((model.raised, model.less), (0, 0));
}

#[test]
fn an_executor_that_keeps_being_cut_off_never_gets_more_room_or_thinking() {
    let mut h = Harness::new();
    let thinking = json!({"reasoning": "so first", "finish_reason": "length"});
    let mut model = Limited::new(Value::Array(vec![thinking; 40]));
    let report = h.start(
        &mut model,
        GoalContract::new("write", 10, 600),
        as_executor(),
    );
    // It ends as a model that does nothing, not with an error about tokens.
    assert!(
        matches!(report.outcome, Outcome::ModelStopped { .. }),
        "{report:?}"
    );
    assert!(model.sent.len() > 3, "{}", model.sent.len());
    assert!(model.sent.iter().all(|c| *c == EXECUTOR_OUTPUT));
    assert_eq!((model.raised, model.less), (0, 0));
    assert_eq!(model.controls, AutomaticOutput::default());
}

#[test]
fn an_executors_configured_limits_win_over_the_profile() {
    let mut h = Harness::new();
    let mut model = Limited::new(json!([
        cut_off("Some text"),
        call("finish", json!({"summary": "done"})),
    ]));
    model.configured = true;
    h.start(&mut model, GoalContract::new("look", 5, 600), as_executor());
    // The cut off reply is handled the way it is for any other run.
    assert_eq!(model.sent, [AutomaticOutput::default(); 2]);
    assert_eq!(model.raised, 1);
    let errors = h.events(EventKind::ModelError);
    assert_eq!(errors[0]["message"], "the reply hit the output token limit");
}

fn change_check(command: &str, reason: &str) -> Value {
    call(
        "update_check",
        json!({"check": 1, "command": command, "problem": "stale", "reason": reason}),
    )
}

#[test]
fn a_handoff_with_a_check_that_passes_already_is_refused_until_it_is_changed() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 30, 600);
    let task = |checks: Value| json!({"task": "Create done.txt.", "checks": checks});
    let mut planner = script(json!([
        call("delegate", task(json!([always_passes()]))),
        // The same again is no better, and nor is one that passes beside one that fails.
        call("delegate", task(json!([always_passes()]))),
        call(
            "delegate",
            task(json!([file_exists_check(), always_passes()]))
        ),
        call("delegate", task(json!([unreadable()]))),
        call("delegate", task(json!([file_exists_check()]))),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote it"})),
    ]));
    h.start_planning(&mut planner, &mut executor, contract);
    let results = results_of(&h, "delegate");
    assert_eq!(results.len(), 5, "{results:?}");
    for (ok, content) in &results[..3] {
        assert!(!ok, "{content}");
        assert!(content.contains("already passes"), "{content}");
        assert!(content.contains(&format!("`{}`", always_passes())));
        assert!(!content.contains(&file_exists_check()), "{content}");
    }
    assert!(
        !results[3].0 && results[3].1.contains("the shell cannot read it"),
        "{}",
        results[3].1
    );
    assert!(results[4].0, "{}", results[4].1);
    assert!(results[4].1.contains("Executor run 1 ended as verified"));
    // Only the last was handed out.
    assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 1);
}

#[test]
fn side_by_side_checks_are_tested_in_each_executors_own_copy() {
    let mut h = Harness::new();
    if !git_repo(&h, &[(".gitignore", "local.txt\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    // Passes in the planner's folder only: git ignores the file, so no copy has it.
    std::fs::write(h.path("local.txt"), "x").unwrap();
    let only_here = path_exists_check("local.txt");
    // Passes in a copy only.
    let only_there = if cfg!(windows) {
        "if ((Get-Location).Path -like '*worktrees*') { exit 0 } else { exit 1 }"
    } else {
        "case \"$PWD\" in *worktrees*) exit 0;; *) exit 1;; esac"
    };
    let tasks = |second: &str| {
        let mut a = xtask("Write line A in a.txt.", "a.txt");
        let mut b = xtask("Write line B in b.txt.", "b.txt");
        a["checks"] = json!([only_here.clone()]);
        b["checks"] = json!([second]);
        call("delegate_parallel", json!({"tasks": [a, b]}))
    };
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        tasks(only_there),
        tasks(only_there),
        tasks(unreadable()),
        tasks("exit 1"),
        call("finish", json!({"summary": "both done"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results = results_of(&h, "delegate_parallel");
    assert_eq!(results.len(), 4, "{results:?}");
    for (ok, content) in &results[..2] {
        assert!(!ok, "{content}");
        assert!(content.contains("Task 2: before any work"), "{content}");
        assert!(
            content.contains("already passes in this executor's own copy"),
            "{content}"
        );
        assert!(!content.contains("Task 1"), "{content}");
    }
    assert!(
        !results[2].0 && results[2].1.contains("Task 2: the check"),
        "{}",
        results[2].1
    );
    assert!(results[3].0, "{}", results[3].1);
    // A refusal launches nothing and uses up no run number.
    let launched = launcher.launched.borrow();
    let ids: Vec<&str> = launched.iter().map(|l| l.run_id.as_str()).collect();
    assert_eq!(ids, ["run-1-x1", "run-1-x2"]);
    assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "B\n");
    // Nor does it leave a copy behind, in the folder or in git's list.
    let trees = state.path().join("run").join("worktrees");
    assert_eq!(std::fs::read_dir(&trees).map_or(0, Iterator::count), 0);
    let listed = std::process::Command::new("git")
        .args(["worktree", "list"])
        .current_dir(h.dir.path())
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert_eq!(listed.lines().count(), 1, "{listed}");
}

#[test]
fn a_check_that_passed_before_an_executor_worked_does_not_verify_its_work() {
    let contract = || {
        let mut c = GoalContract::new("create done.txt", 20, 600);
        c.add_command(always_passes(), 0);
        c
    };
    let finish = || call("finish", json!({"summary": "wrote it"}));
    let write = || call("write_file", json!({"path": "done.txt", "content": "yes"}));

    // Left as it is, the work goes back to the planner unverified, and not in a loop.
    let mut h = Harness::new();
    let mut model = script(json!([write(), finish(), finish(), finish(), finish()]));
    let report = h.start(&mut model, contract(), as_executor());
    assert_eq!(report.steps, 4);
    let Outcome::NeedsReview { report: text } = &report.outcome else {
        panic!("{report:?}");
    };
    assert!(text.contains("passed before any work was done"), "{text}");
    assert_eq!(h.tasks.tasks("run-1").unwrap()[0].status, TaskStatus::Open);
    assert!(
        h.events(EventKind::Verification)
            .iter()
            .all(|v| v["already_passing"] == true)
    );

    // Changed to one that shows the work, it counts.
    let mut h = Harness::new();
    let mut model = script(json!([
        // Before any work, another that passes is no better.
        change_check("exit 0; exit 1", "the old one always passes"),
        write(),
        change_check(&file_exists_check(), "the old one always passes"),
        finish(),
    ]));
    let report = h.start(&mut model, contract(), as_executor());
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{report:?}"
    );
    let results = results_of(&h, "update_check");
    assert!(
        !results[0].0 && results[0].1.contains("changed nothing yet"),
        "{}",
        results[0].1
    );
    assert!(results[1].0, "{}", results[1].1);
    assert_eq!(
        h.tasks.tasks("run-1").unwrap()[0].status,
        TaskStatus::Verified
    );
}

#[test]
fn an_executor_changes_a_stale_check_and_its_planner_is_told_why() {
    let mut h = Harness::new();
    let old = path_exists_check("old.txt");
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Create the note.", "checks": [old.clone()]})
        ),
        call("finish", json!({"summary": "done"})),
    ]));
    let change = |args: Value| {
        let mut all = json!({"check": 1, "command": file_exists_check(), "problem": "stale", "reason": "the note is called done.txt now"});
        for (key, value) in args.as_object().unwrap() {
            all[key] = value.clone();
        }
        call("update_check", all)
    };
    let refused = [
        (json!({"command": unreadable()}), "the shell cannot read it"),
        (
            json!({"command": "nosuchprogram_mr --check"}),
            "not installed",
        ),
        (json!({"command": old.clone()}), "same as the old one"),
        (json!({"command": " "}), "give `command`"),
        (json!({"reason": " "}), "give `reason`"),
        (json!({"problem": "it fails"}), "`malformed` or `stale`"),
        (json!({"check": 7}), "#1"),
    ];
    let mut steps = vec![call(
        "write_file",
        json!({"path": "done.txt", "content": "yes"}),
    )];
    steps.extend(refused.iter().map(|(args, _)| change(args.clone())));
    // It fails its check once first, so there is a failure to put away.
    steps.push(call("finish", json!({"summary": "wrote it"})));
    steps.push(change(json!({})));
    steps.push(call("finish", json!({"summary": "wrote it"})));
    let mut executor = script(Value::Array(steps));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("write a note", 40, 600),
    );

    let results: Vec<Value> = executor_events(&h, EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "update_check")
        .collect();
    assert_eq!(results.len(), refused.len() + 1);
    for (result, (_, why)) in results.iter().zip(&refused) {
        let content = result["content"].as_str().unwrap();
        assert_eq!(result["ok"], false, "{content}");
        assert!(content.contains(why), "{content}");
    }
    assert_eq!(results[refused.len()]["ok"], true, "{results:?}");

    // One event, with what the check was, what it is, and why.
    let events = executor_events(&h, EventKind::CheckUpdated);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["old"]["command"], old);
    assert_eq!(events[0]["new"]["command"], file_exists_check());
    assert_eq!(events[0]["reason"], "the note is called done.txt now");
    assert_eq!(events[0]["problem"], "stale");
    assert_eq!(events[0]["passes_now"], true);
    // The store has the same, in the task, the contract, and the history.
    let run = h.tasks.run("run-1-x1").unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Verified);
    assert_eq!(
        run.contract.criteria[0].verifier,
        exits_well(&file_exists_check())
    );
    assert_eq!(run.state["open_failures"], json!([]));
    let history = h.tasks.check_updates("run-1-x1").unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].old, exits_well(&old));
    assert_eq!(
        h.tasks.tasks("run-1-x1").unwrap()[0].verifier,
        history[0].new
    );

    let told = &results_of(&h, "delegate")[0];
    assert!(told.0, "{}", told.1);
    assert!(told.1.contains("It changed its checks"), "{}", told.1);
    assert!(
        told.1.contains("the note is called done.txt now"),
        "{}",
        told.1
    );
}

#[test]
fn a_run_with_a_check_the_shell_cannot_read_does_not_start() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(unreadable(), 0);
    let mut model = script(json!([]));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let error = start_run(services, "run-1", contract, &[], settings()).unwrap_err();
    assert!(
        matches!(&error, SupervisorError::Setup(m) if m.contains("check #1")),
        "{error}"
    );
    assert!(h.tasks.run("run-1").unwrap().is_none());
    assert!(model.requests().is_empty());
}

#[test]
fn a_changed_check_and_its_history_outlast_a_resume() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 1, 600);
    contract.add_command(path_exists_check("old.txt"), 0);
    let mut model = script(json!([change_check(
        &path_exists_check("mid.txt"),
        "the first name was wrong"
    )]));
    let report = h.start(&mut model, contract, settings());
    assert_eq!(report.outcome, Outcome::StepBudgetExhausted);

    // A second change was logged, and the kill came before it was stored.
    h.log
        .append(
            EventKind::CheckUpdated,
            json!({
                "task": 1, "step": 1, "problem": "stale", "passes_now": false,
                "old": exits_well(&path_exists_check("mid.txt")),
                "new": exits_well(&file_exists_check()),
                "reason": "it is called done.txt",
            }),
        )
        .unwrap();
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote it"})),
        audit_passes(),
    ]));
    let report = h.resume(&mut model, Some(10));
    let Outcome::Verified { summary } = &report.outcome else {
        panic!("{report:?}");
    };
    // The person is told the checks are not the ones the run began with.
    assert!(summary.contains("the first name was wrong"), "{summary}");
    assert!(summary.contains("it is called done.txt"), "{summary}");
    let history = h.tasks.check_updates("run-1").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].old, exits_well(&path_exists_check("old.txt")));
    assert_eq!(history[1].new, exits_well(&file_exists_check()));
    let run = h.tasks.run("run-1").unwrap().unwrap();
    assert_eq!(run.contract.criteria[0].verifier, history[1].new);
    assert_eq!(run.contract.max_steps, 10);
    // Every round since ran the new check.
    let checked = h.events(EventKind::Verification);
    assert_eq!(checked.last().unwrap()["check"], history[1].new.describe());
}

#[test]
fn a_resumed_executor_still_knows_which_checks_passed_before_its_work() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 1, 600);
    contract.add_command(always_passes(), 0);
    // Its model gives out after one step.
    let mut model = script(writes(1));
    let report = h.start(&mut model, contract, as_executor());
    assert!(
        matches!(report.outcome, Outcome::ModelFailed { .. }),
        "{report:?}"
    );
    let events = h.log.events().to_vec();
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        change_check(&file_exists_check(), "the old one always passes"),
        call("finish", json!({"summary": "wrote it"})),
    ]));
    let services = Services {
        model: &mut model,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    let report = resume_run(services, "run-1", &events, as_executor(), Some(10), None).unwrap();
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{report:?}"
    );
    // It did not end on the resume, when the old check passed again.
    assert_eq!(model.requests().len(), 3);
    let resumed = h
        .events(EventKind::Verification)
        .into_iter()
        .find(|v| v["trigger"] == "resume")
        .unwrap();
    assert_eq!(resumed["already_passing"], true);
}

#[test]
fn after_a_failed_handoff_the_planner_reads_but_never_writes() {
    let mut h = Harness::new();
    let contract = GoalContract::new("create done.txt", 30, 600);
    let mut calls = vec![
        call(
            "update_plan",
            json!({"steps": [{"title": "Create done.txt", "checks": [file_exists_check()]}]}),
        ),
        call(
            "delegate",
            json!({"task": "Create done.txt containing yes.", "step": 1}),
        ),
        json!({"text": "STOP: it reads files that are not there."}),
    ];
    for n in 0..3 {
        calls.push(call(
            "shell",
            json!({"command": format!("echo x > look{n}.txt")}),
        ));
    }
    // Reading is never limited.
    for _ in 0..6 {
        calls.push(call("read_file", json!({"path": "plain.txt"})));
    }
    calls.push(call("finish", json!({"summary": "gave up"})));
    let mut planner = script(json!(calls));
    let mut executor = script(json!([
        call("read_file", json!({"path": "missing.txt"})),
        call("read_file", json!({"path": "other.txt"})),
    ]));
    std::fs::write(h.path("plain.txt"), "plain").unwrap();
    let mut s = settings();
    s.executor_max_steps = Some(2);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    start_run(services, "run-1", contract, &[], s).unwrap();
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    let writes: Vec<&Value> = results.iter().filter(|r| r["name"] == "shell").collect();
    assert_eq!(writes.len(), 3, "{writes:?}");
    assert!(writes.iter().all(|r| r["refused"] == true));
    assert!(!h.path("look0.txt").exists());
    // The executor's reads are wrapped in its own events; these are the planner's.
    let reads: Vec<&Value> = results
        .iter()
        .filter(|r| r["name"] == "read_file")
        .collect();
    assert_eq!(reads.len(), 6);
    assert!(reads.iter().all(|r| r["ok"] == true));
    let said = h.user_texts_all();
    assert!(
        said.iter().any(|t| t.contains("Read the files it touched")),
        "{said:?}"
    );
}

#[test]
fn a_handoff_cut_off_by_a_kill_is_settled_when_the_planner_resumes() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 2, 600);
    contract.add_command(file_exists_check(), 0);
    let mut planner = plan_and_delegate();
    let mut executor = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    // Two planner steps: the plan and the handoff, then the step budget ends it.
    let first = h.start_planning(&mut planner, &mut executor, contract);
    assert_eq!(first.outcome, Outcome::StepBudgetExhausted);
    // As if the process had died while the executor ran.
    let mut record = h.tasks.run("run-1").unwrap().unwrap();
    record.state["delegations"][0]["outcome"] = Value::Null;
    record.state["plan"][0]["status"] = json!("running");
    h.tasks.save_state("run-1", &record.state).unwrap();
    h.tasks
        .set_run_status("run-1-x1", RunStatus::Running, None)
        .unwrap();

    let mut next = script(json!([audit_passes()]));
    let resumed = h.resume(&mut next, None);
    // The executor had made the file before the kill, so the resume finds it done.
    assert!(matches!(resumed.outcome, Outcome::Verified { .. }));
    let state = h.tasks.run("run-1").unwrap().unwrap().state;
    assert_eq!(state["delegations"][0]["outcome"], "interrupted");
    assert_eq!(state["plan"][0]["status"], "pending");
    assert_eq!(
        h.tasks.run("run-1-x1").unwrap().unwrap().status,
        RunStatus::Stopped
    );
}

/// The executor's own events, unwrapped from the planner's log.
/// Makes the harness folder a git repository with `files` committed.
fn git_repo(h: &Harness, files: &[(&str, &str)]) -> bool {
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(h.dir.path())
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if !run(&["init", "-q"]) {
        return false;
    }
    run(&["config", "user.name", "Parallel Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "commit.gpgsign", "false"]);
    for (name, text) in files {
        std::fs::write(h.path(name), text).unwrap();
    }
    run(&["add", "-A"]) && run(&["commit", "-q", "-m", "start"])
}

/// Stands in for executor processes: each launch writes one file in its worktree and
/// a log that says it finished, and the "process" has ended at once.
struct FakeLauncher {
    writes: Vec<(&'static str, &'static str)>,
    logs: PathBuf,
    launched: std::cell::RefCell<Vec<crate::parallel::ExecutorLaunch>>,
}

struct Ended(PathBuf);

impl crate::parallel::ExecutorProcess for Ended {
    fn events_path(&self) -> PathBuf {
        self.0.clone()
    }
    fn finished(&mut self) -> bool {
        true
    }
    fn stop(&mut self) {}
}

impl crate::parallel::Launcher for FakeLauncher {
    fn launch(
        &self,
        launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        let i = self.launched.borrow().len();
        let (file, text) = self.writes[i];
        std::fs::write(launch.workdir.join(file), text).unwrap();
        let path = self.logs.join(format!("{}.jsonl", launch.run_id));
        let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
        log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
            .unwrap();
        log.append(
            EventKind::ModelMessage,
            json!({"usage": {"prompt_tokens": 100, "completion_tokens": 5}}),
        )
        .unwrap();
        log.append(
            EventKind::RunEnded,
            json!({"end": "finished", "detail": format!("wrote {file}"), "steps": 2}),
        )
        .unwrap();
        self.launched.borrow_mut().push(launch.clone());
        Ok(Box::new(Ended(path)))
    }
    fn stop_run(&self, _run_id: &str) {}
}

/// The first handoff of the stored run.
fn first_handoff(h: &Harness) -> Delegation {
    let state = h.tasks.run("run-1").unwrap().unwrap().state;
    let state: RunState = serde_json::from_value(state).unwrap();
    state.delegations.into_iter().next().unwrap()
}

/// What is kept of executor 1 when it logged `events` into the planner's log and ended
/// as `outcome`. The planner's log has a file when `on_disk`.
fn kept_of(
    events: &[(EventKind, Value)],
    outcome: &str,
    detail: Option<&str>,
    on_disk: bool,
) -> Option<crate::delegate::Unreported> {
    let mut h = Harness::new();
    let dir = h.dir.path().to_path_buf();
    if on_disk {
        std::fs::write(dir.join("events.jsonl"), "").unwrap();
    }
    for (kind, data) in events {
        h.log
            .append(
                EventKind::Executor,
                crate::delegate::wrap(1, *kind, data.clone()),
            )
            .unwrap();
    }
    // Another executor's events are not this one's.
    let other = json!({"step": 9, "text": "someone else"});
    h.log
        .append(
            EventKind::Executor,
            crate::delegate::wrap(2, EventKind::ModelMessage, other),
        )
        .unwrap();
    let mut setup = Setup::new(&dir);
    setup.settings.run_dir = Some(dir.clone());
    setup.state.delegations = vec![Delegation {
        number: 1,
        ..Delegation::default()
    }];
    setup.with(&mut h, |sup| {
        sup.note_unreported(1, outcome, detail, None);
        sup.state.delegations[0].unreported.clone()
    })
}

#[test]
fn an_executor_that_stops_after_text_leaves_its_last_message() {
    let mut h = Harness::new();
    let mut planner = plan_and_delegate();
    let mut executor = script(json!([
        {"text": "Looking around first."},
        {"text": "The parser is in lexer.rs."},
    ]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("create done.txt", 6, 600),
    );
    let handoff = first_handoff(&h);
    assert_eq!(handoff.outcome.as_deref(), Some("model_stopped"));
    let kept = handoff.unreported.unwrap();
    assert_eq!(kept.reason, "model_stopped: The parser is in lexer.rs.");
    assert_eq!(kept.message.unwrap().text, "The parser is in lexer.rs.");
    assert_eq!(kept.action, None);
    // This run logs in memory only, which is said rather than a path made up.
    assert_eq!(
        kept.log,
        crate::delegate::ChildLog::Missing {
            why: "the planner's run has no log file".into()
        }
    );
}

#[test]
fn an_executor_that_stops_after_a_tool_call_leaves_the_call_and_its_status() {
    use crate::delegate::{ActionStatus, ChildLog};
    let message = (
        EventKind::ModelMessage,
        json!({"step": 3, "text": "Running the tests."}),
    );
    let silent = (EventKind::ModelMessage, json!({"step": 4, "text": " "}));
    let called = (
        EventKind::ToolCall,
        json!({"step": 4, "id": "c4", "name": "shell", "arguments": "{\"command\": \"cargo test\"}"}),
    );
    let answered = |id: &str, ok: bool| {
        (
            EventKind::ToolResult,
            json!({"step": 4, "id": id, "name": "shell", "ok": ok, "content": "2 failed"}),
        )
    };
    let begun = vec![message, silent, called];
    for (answer, status, result) in [
        (None, ActionStatus::Unanswered, None),
        (Some(answered("c3", true)), ActionStatus::Unanswered, None),
        (
            Some(answered("c4", false)),
            ActionStatus::Failed,
            Some("2 failed"),
        ),
        (
            Some(answered("c4", true)),
            ActionStatus::Ok,
            Some("2 failed"),
        ),
    ] {
        let mut events = begun.clone();
        events.extend(answer);
        let kept = kept_of(&events, "step_budget", None, true).unwrap();
        assert_eq!(kept.reason, "step_budget");
        let said = kept.message.unwrap();
        assert_eq!((said.step, said.text.as_str()), (3, "Running the tests."));
        let action = kept.action.unwrap();
        assert_eq!((action.step, action.status), (4, status));
        assert_eq!(action.call, "shell: cargo test");
        assert_eq!(action.result.as_deref(), result);
        assert!(
            matches!(&kept.log, ChildLog::Planner { path, executor: 1 } if path.ends_with("events.jsonl")),
            "{:?}",
            kept.log
        );
    }
}

#[test]
fn an_executor_that_stops_before_any_activity_says_so() {
    use crate::delegate::ChildLog;
    let started = [(EventKind::RunStarted, json!({"goal": "x"}))];
    let kept = kept_of(&started, "stopped", Some("the stop hotkey"), true).unwrap();
    assert_eq!(kept.reason, "stopped: the stop hotkey");
    assert_eq!((kept.message, kept.action), (None, None));
    assert!(matches!(kept.log, ChildLog::Planner { .. }));

    let kept = kept_of(&[], "not_run", Some("no model"), true).unwrap();
    assert_eq!((kept.message, kept.action), (None, None));
    assert_eq!(
        kept.log,
        ChildLog::Missing {
            why: "it ended before it logged anything".into()
        }
    );
}

#[test]
fn what_is_kept_of_an_executor_without_a_report_is_clipped() {
    let long = "x".repeat(50_000);
    let events = [
        (EventKind::ModelMessage, json!({"step": 1, "text": long})),
        (
            EventKind::ToolCall,
            json!({"step": 1, "id": "a", "name": "write_file",
                "arguments": json!({"path": long, "content": long}).to_string()}),
        ),
        (
            EventKind::ToolResult,
            json!({"step": 1, "id": "a", "ok": false, "content": long}),
        ),
    ];
    let kept = kept_of(&events, "model_failed", Some(&long), true).unwrap();
    let action = kept.action.unwrap();
    for text in [
        kept.reason,
        kept.message.unwrap().text,
        action.call,
        action.result.unwrap(),
    ] {
        assert!(text.chars().count() <= 601, "{}", text.chars().count());
        assert!(text.ends_with('\u{2026}'));
    }
}

#[test]
fn an_executor_that_reported_keeps_no_last_activity() {
    let events = [(EventKind::ModelMessage, json!({"step": 1, "text": "hi"}))];
    for outcome in ["verified", "finished", "needs_review", "stuck"] {
        assert_eq!(kept_of(&events, outcome, Some("a report"), true), None);
    }
    assert!(kept_of(&events, "stuck", Some(" "), true).is_some());

    let mut h = Harness::new();
    let mut planner = plan_and_delegate();
    let mut executor = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    h.start_planning(&mut planner, &mut executor, contract);
    let handoff = first_handoff(&h);
    assert_eq!(handoff.summary.as_deref(), Some("wrote done.txt"));
    let stored = serde_json::to_value(&handoff).unwrap();
    assert!(stored.get("unreported").is_none(), "{stored}");
}

#[test]
fn a_side_by_side_executor_without_a_report_points_at_its_own_log() {
    use crate::delegate::ChildLog;
    let mut h = Harness::new();
    let state = tempfile::tempdir().unwrap();
    let there = crate::paths::events_path(state.path(), "run-1-x1");
    let mut log = crate::eventlog::JsonlEventLog::create(&there).unwrap();
    log.append(
        EventKind::ModelMessage,
        json!({"step": 2, "text": "Halfway."}),
    )
    .unwrap();
    let gone = crate::paths::events_path(state.path(), "run-1-x2");
    let mut setup = Setup::new(h.dir.path());
    setup.settings.run_dir = Some(crate::paths::run_dir(state.path(), "run-1"));
    // Killed while both ran: each is looked for in its own run folder.
    setup.state.delegations = [1, 2]
        .map(|number| Delegation {
            number,
            run_id: format!("run-1-x{number}"),
            worktree: Some("gone".into()),
            ..Delegation::default()
        })
        .to_vec();
    let (settled, notes) = setup.with(&mut h, |sup| {
        sup.settle_interrupted_delegation().unwrap();
        (sup.state.delegations.clone(), sup.pending_notes.clone())
    });
    let [first, second] = [0, 1].map(|i| settled[i].unreported.clone().unwrap());
    // The planner is told of each once it goes on.
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes[0].starts_with("Executor run 1 left no report."));
    assert!(notes[0].contains("Halfway.") && notes[0].contains(&there.display().to_string()));
    assert!(notes[1].contains("There is no log of it to read"));
    assert_eq!(settled[0].outcome.as_deref(), Some("interrupted"));
    assert!(first.reason.starts_with("interrupted: "));
    assert_eq!(first.message.unwrap().text, "Halfway.");
    assert_eq!(
        first.log,
        ChildLog::Own {
            path: there.display().to_string()
        }
    );
    assert_eq!((second.message, second.action), (None, None));
    assert!(
        matches!(&second.log, ChildLog::Missing { why } if why.contains(&gone.display().to_string())),
        "{:?}",
        second.log
    );
}

#[test]
fn a_batch_keeps_why_each_executor_without_a_report_stopped() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FailingLauncher {
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let task = |file: &str| {
        json!({"task": format!("Make {file} hold the line yes."), "step": 1, "owns": [file], "checks": ["exit 1"],
            "detail": format!("{file} is a fixture on its own; nothing else reads it, so write only {file}."),
            "actions": [format!("Create {file} holding the single line yes"), format!("In {file}, end the line with a newline")]})
    };
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Two plain text files in a test repository. Each holds one short line ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Write a and b, side by side."},
            ]})
        ),
        call(
            "delegate_parallel",
            json!({"tasks": [task("a.txt"), task("b.txt")]})
        ),
        call("finish", json!({"summary": "gave up"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    assert_eq!(
        launcher.launched.borrow().len(),
        2,
        "{:?}",
        h.events(EventKind::ToolResult)
    );
    let kept = first_handoff(&h).unreported.unwrap();
    assert_eq!(kept.reason, "step_budget: out of steps");
    assert!(
        matches!(&kept.log, crate::delegate::ChildLog::Own { path } if Path::new(path).is_file()),
        "{:?}",
        kept.log
    );
    // Each task's part of the answer points at its own executor's log and no other.
    let answers = handoff_answers(&h, "delegate_parallel");
    assert_eq!(answers[0]["ok"], false);
    let told = answers[0]["content"].as_str().unwrap();
    let (first, second) = told.split_once("\n\n---\n\n").unwrap();
    for (part, own, other) in [(first, 1, 2), (second, 2, 1)] {
        let log = |n: u32| {
            let path = state.path().join(format!("run-1-x{n}.jsonl"));
            format!("Its log: {}", path.display())
        };
        assert!(part.contains("It left no report. Why it stopped:\nout of steps"));
        assert!(part.contains(&log(own)), "{part}");
        assert!(!part.contains(&log(other)), "{part}");
    }
}

/// What the planner was told by each of its handoffs, in order.
fn handoff_answers(h: &Harness, tool: &str) -> Vec<Value> {
    h.events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == tool)
        .cloned()
        .collect()
}

#[test]
fn the_planner_reads_what_an_executor_without_a_report_was_doing() {
    let mut h = Harness::new();
    let run = tempfile::tempdir().unwrap();
    let log = run.path().join("events.jsonl");
    std::fs::write(&log, "").unwrap();
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Create done.txt containing yes."})
        ),
        // The check-in, once the executor has used its one step.
        {"text": "STOP"},
        call(
            "delegate",
            json!({"task": "Create done.txt containing yes."})
        ),
        call("finish", json!({"summary": "gave up"})),
    ]));
    let mut executor = script(json!([
        {"text": "Reading the notes.", "tool_calls": [
            {"name": "read_file", "arguments": {"path": "missing.txt"}}
        ]},
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut s = settings();
    s.executor_max_steps = Some(1);
    s.run_dir = Some(run.path().to_path_buf());
    let contract = GoalContract::new("create done.txt", 3, 600);
    start_run(services, "run-1", contract, &[], s).unwrap();

    let handoff = first_handoff(&h);
    let kept = handoff.unreported.unwrap();
    let answers = handoff_answers(&h, "delegate");
    let told = answers[0]["content"].as_str().unwrap();
    // It is still a handoff that did not work out.
    assert_eq!(answers[0]["ok"], false);
    assert_eq!(handoff.outcome.as_deref(), Some("step_budget"));
    let result = kept.action.unwrap().result.unwrap();
    for part in [
        "It left no report. Why it stopped:\nstep_budget",
        "Its last message, at step 1: Reading the notes.",
        "Its last tool call, at step 1: read_file missing.txt (it failed)",
        &format!("The tool answered: {result}"),
        &format!(
            "Its log: the lines of {} with `\"executor\":1,`",
            log.display()
        ),
    ] {
        assert!(told.contains(part), "{part}\n---\n{told}");
    }
    assert!(!told.contains("Its report:"), "{told}");
    // The same task again is still taken for one that failed.
    let again = answers[1]["content"].as_str().unwrap();
    assert!(
        again.contains("executor run 1 was given nearly the same task and ended step_budget"),
        "{again}"
    );
}

#[test]
fn the_log_lines_a_planner_is_pointed_at_are_only_that_executors() {
    use crate::delegate::{ChildLog, Unreported};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
    // One that quotes another's event is still not that one's.
    let quoted = r#"{"executor":1,"kind":"model_message"}"#;
    for (number, text) in [(1, "mine"), (2, quoted), (11, "eleven"), (1, "mine")] {
        log.append(
            EventKind::Executor,
            crate::delegate::wrap(
                number,
                EventKind::ModelMessage,
                json!({"step": 1, "text": text}),
            ),
        )
        .unwrap();
    }
    let told = Unreported {
        reason: "step_budget".into(),
        message: None,
        action: None,
        log: ChildLog::Planner {
            path: path.display().to_string(),
            executor: 1,
        },
    }
    .activity();
    let pattern = told.split('`').nth(1).unwrap();
    let stored = std::fs::read_to_string(&path).unwrap();
    let found: Vec<&str> = stored.lines().filter(|l| l.contains(pattern)).collect();
    assert_eq!(found.len(), 2, "{pattern}: {stored}");
    assert!(found.iter().all(|l| l.contains("mine")), "{found:?}");
}

#[test]
fn what_a_planner_reads_of_an_executor_without_a_report_is_true_and_bounded() {
    let report =
        |outcome: &str, detail: Option<&str>, kept: Option<&crate::delegate::Unreported>| {
            Report {
                number: 1,
                outcome,
                detail,
                unreported: kept,
                steps: 1,
                checks: &[],
                changed_checks: &[],
                changed: None,
                diff: None,
                asked: 0,
                person: &[],
            }
            .text()
        };
    // Nothing logged: that is said, and no log is made up.
    let kept = kept_of(&[], "stopped", None, true).unwrap();
    let told = report("stopped", None, Some(&kept));
    for part in [
        "Why it stopped:\nstopped",
        "No message of its model was found.",
        "No tool call of it was found.",
        "There is no log of it to read: it ended before it logged anything",
    ] {
        assert!(told.contains(part), "{part}\n---\n{told}");
    }
    assert!(!told.contains("events.jsonl"), "{told}");

    // A call that was never answered is not said to have worked or failed.
    let long = "x".repeat(50_000);
    let mut events = vec![
        (EventKind::ModelMessage, json!({"step": 1, "text": long})),
        (
            EventKind::ToolCall,
            json!({"step": 1, "id": "a", "name": "shell",
                "arguments": json!({"command": long}).to_string()}),
        ),
    ];
    let kept = kept_of(&events, "model_failed", Some(&long), true).unwrap();
    let told = report("model_failed", Some(&long), Some(&kept));
    assert!(told.contains("its effect is unknown"), "{told}");
    assert!(!told.contains("The tool answered"), "{told}");
    events.push((
        EventKind::ToolResult,
        json!({"step": 1, "id": "a", "ok": true, "content": long}),
    ));
    let kept = kept_of(&events, "model_failed", Some(&long), true).unwrap();
    let told = report("model_failed", Some(&long), Some(&kept));
    assert!(told.contains("(it worked)"), "{told}");
    assert!(told.chars().count() < 6_500, "{}", told.chars().count());

    // One that reported reads as it always did.
    for outcome in ["verified", "finished"] {
        let kept = kept_of(&events, outcome, Some("Wrote it."), true);
        assert_eq!(
            report(outcome, Some("Wrote it."), kept.as_ref()),
            format!("Executor run 1 ended as {outcome} after 1 steps.\n\nIts report:\nWrote it.")
        );
    }
}

/// Stands in for two executor processes: the first finishes, the second is stopped by
/// the person through the stop file in its own run folder.
struct StoppedLauncher {
    state: PathBuf,
    launched: std::cell::Cell<usize>,
}

impl crate::parallel::Launcher for StoppedLauncher {
    fn launch(
        &self,
        launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        let i = self.launched.get();
        self.launched.set(i + 1);
        let dir = self.state.join(&launch.run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("events.jsonl");
        let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
        log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
            .unwrap();
        let end = if i == 0 {
            std::fs::write(launch.workdir.join("a.txt"), "A\n").unwrap();
            json!({"end": "finished", "detail": "wrote a.txt", "steps": 2})
        } else {
            std::fs::write(dir.join(crate::paths::STOP_FILE), "").unwrap();
            json!({"end": "stopped", "detail": "stopped", "steps": 1})
        };
        log.append(EventKind::RunEnded, end).unwrap();
        Ok(Box::new(Ended(path)))
    }
    fn stop_run(&self, _run_id: &str) {}
}

#[test]
fn a_side_by_side_executor_the_person_stops_is_reported_as_theirs() {
    let mut h = Harness::new();
    if !git_repo(&h, &[]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = StoppedLauncher {
        state: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut executor = script(json!([]));
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Two plain text files in a test folder. Each holds one short line ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Write a and b, side by side."},
            ]})
        ),
        call(
            "delegate_parallel",
            json!({"tasks": [
                {"task": "Make a.txt hold the line A.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                    "detail": "a.txt is a fixture on its own; nothing else reads it, so write only a.txt.",
                    "actions": ["Create a.txt holding the single line A", "In a.txt, end the line with a newline"]},
                {"task": "Make b.txt hold the line B.", "step": 1, "owns": ["b.txt"], "checks": ["exit 1"],
                    "detail": "b.txt is a fixture on its own; nothing else reads it, so write only b.txt.",
                    "actions": ["Create b.txt holding the single line B", "In b.txt, end the line with a newline"]},
            ]})
        ),
        call("finish", json!({"summary": "a is done"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: Some(&launcher),
    };
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.run_dir = Some(state.path().join("run-1"));
    let report = start_run(
        services,
        "run-1",
        GoalContract::new("two files", 20, 600),
        &[],
        s,
    )
    .unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(
        launcher.launched.get(),
        2,
        "{:?}",
        h.events(EventKind::ToolResult)
    );
    let results = h.events(EventKind::ToolResult);
    let together = results
        .iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap();
    let content = together["content"].as_str().unwrap();
    let (first, second) = content.split_once("Task 2:").unwrap();
    assert!(!first.contains("The person stopped"), "{content}");
    assert!(
        second.contains("The person stopped this executor run"),
        "{content}"
    );
    assert!(
        !user_texts(&planner, 2)
            .join("\n")
            .contains("without finishing")
    );
}

/// Launches nothing, and makes the executor the person changes to.
struct SwapLauncher {
    next: std::cell::RefCell<Option<FakeModel>>,
    asked: std::cell::RefCell<Vec<String>>,
}

impl crate::parallel::Launcher for SwapLauncher {
    fn launch(
        &self,
        _launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        Err("not in this test".into())
    }
    fn stop_run(&self, _run_id: &str) {}
    fn executor_model(&self, spec: &str) -> Result<Box<dyn ModelProvider>, String> {
        self.asked.borrow_mut().push(spec.to_string());
        match self.next.borrow_mut().take() {
            Some(model) => Ok(Box::new(model)),
            None => Err(format!("no model {spec}")),
        }
    }
}

/// Launches nothing, and makes the planner the person changes to.
struct PlannerSwap {
    next: std::cell::RefCell<Option<FakeModel>>,
    asked: std::cell::RefCell<Vec<String>>,
}

impl crate::parallel::Launcher for PlannerSwap {
    fn launch(
        &self,
        _launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        Err("not in this test".into())
    }
    fn stop_run(&self, _run_id: &str) {}
    fn planner_model(&self, spec: &str) -> Result<crate::parallel::PlannerModel, String> {
        self.asked.borrow_mut().push(spec.to_string());
        match self.next.borrow_mut().take() {
            Some(model) => Ok(crate::parallel::PlannerModel {
                model: Box::new(model),
                compact_at_tokens: 12_345,
                context_window: Some(20_000),
            }),
            None => Err(format!("no model {spec}")),
        }
    }
}

#[test]
fn the_person_changes_the_runs_own_model_and_its_next_step_uses_it() {
    for builds in [true, false] {
        let mut h = Harness::new();
        // The first model asks for the change, as the window would while it works.
        let mut first = script(json!([
            call(
                "write_file",
                json!({"path": "rd/planner_model.request", "content": "fake:second.json"})
            ),
            call("finish", json!({"summary": "the first model finished"})),
        ]));
        let second = script(json!([
            call("write_file", json!({"path": "second.txt", "content": "2"})),
            call("finish", json!({"summary": "the second model finished"})),
        ]));
        let mut s = in_run_dir(&h);
        s.model_spec = Some("fake:first.json".into());
        let launcher = PlannerSwap {
            next: std::cell::RefCell::new(builds.then_some(second)),
            asked: Default::default(),
        };
        let services = Services {
            model: &mut first,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: Some(&launcher),
        };
        let report = start_run(services, "run-1", GoalContract::new("g", 10, 600), &[], s).unwrap();
        assert!(
            matches!(report.outcome, Outcome::NeedsReview { .. }),
            "{:?}",
            report.outcome
        );
        assert_eq!(
            *launcher.asked.borrow(),
            vec!["fake:second.json".to_string()]
        );
        assert!(!h.path("rd/planner_model.request").exists());
        let changed = h.events(EventKind::Settings);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0]["planner"], "fake:second.json");
        let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
        if builds {
            // The first model answered once; the rest of the run was the second's.
            assert_eq!(first.requests().len(), 1);
            assert!(h.path("second.txt").exists());
            assert_eq!(changed[0]["compact_at_tokens"], 12_345);
            assert_eq!(stored["model_spec"], "fake:second.json");
            assert_eq!(stored["compact_at_tokens"], 12_345);
            assert_eq!(stored["context_window"], 20_000);
        } else {
            // A model that cannot be made leaves the run on the one it had.
            assert_eq!(first.requests().len(), 2);
            assert!(!h.path("second.txt").exists());
            assert!(changed[0]["error"].as_str().unwrap().contains("no model"));
            assert_eq!(stored["model_spec"], "fake:first.json");
        }
    }
}

#[test]
fn the_person_changes_the_executor_and_the_next_handoff_uses_it() {
    let mut h = Harness::new();
    let exists = |name: &str| {
        if cfg!(windows) {
            format!("if (Test-Path {name}) {{ exit 0 }} else {{ exit 1 }}")
        } else {
            format!("test -f {name}")
        }
    };
    let handoff = |name: &str, step: u32| {
        json!({
            "task": format!("Create {name}.txt containing {name}."),
            "step": step,
            "owns": [format!("{name}.txt")],
            "detail": format!("{name}.txt is one of two fixture files; only the checks read it, so write nothing else."),
            "actions": [format!("Create {name}.txt in the folder's top"), format!("In {name}.txt, write the single line {name}")],
        })
    };
    // A lone handoff is sent back once, in case it splits; sent again, it goes.
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Two plain text files in an empty test folder. Each holds one short line; nothing reads them but the checks, and b.txt is made only after a.txt.", "steps": [
                {"title": "Make a.txt", "checks": [exists("a.txt")]},
                {"title": "Make b.txt", "checks": [exists("b.txt")]},
            ]})
        ),
        call("delegate", handoff("a", 1)),
        call("delegate", handoff("a", 1)),
        call("delegate", handoff("b", 2)),
        call("delegate", handoff("b", 2)),
        call("finish", json!({"summary": "done"})),
    ]));
    // The first executor writes a.txt and, as the window would while it works, asks
    // for another executor.
    let mut first = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call(
            "write_file",
            json!({"path": "rd/executor_model.request", "content": "fake:second.json"})
        ),
        call("finish", json!({"summary": "made a"})),
    ]));
    let second = script(json!([
        call("write_file", json!({"path": "b.txt", "content": "b"})),
        call("finish", json!({"summary": "made b"})),
    ]))
    .guarded();
    let mut s = in_run_dir(&h);
    s.executor_spec = Some("fake:first.json".into());
    let launcher = SwapLauncher {
        next: std::cell::RefCell::new(Some(second)),
        asked: Default::default(),
    };
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut first),
        planner: None,
        launcher: Some(&launcher),
    };
    let report = start_run(
        services,
        "run-1",
        GoalContract::new("two files", 30, 600),
        &[],
        s,
    )
    .unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    assert_eq!(
        *launcher.asked.borrow(),
        vec!["fake:second.json".to_string()],
        "{:?}",
        h.events(EventKind::ToolResult)
    );
    // The first executor did only the first handoff; the second made b.txt.
    assert_eq!(first.requests().len(), 3);
    assert_eq!(
        std::fs::read_to_string(h.path("b.txt")).unwrap_or_default(),
        "b",
        "{:?}",
        h.events(EventKind::ToolResult)
    );
    let changed = h.events(EventKind::Settings);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["executor"], "fake:second.json");
    // A resume builds the new one.
    let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
    assert_eq!(stored["executor_spec"], "fake:second.json");
    let told = (0..planner.requests().len())
        .flat_map(|i| user_texts(&planner, i))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        told.contains("The person changed the executor model"),
        "{told}"
    );
    // The new one is guarded: the planner is told, and only it.
    let system = planner.requests()[0].messages[0].text();
    assert!(!system.contains("may decline work"));
    assert!(told.contains("may decline work"), "{told}");
    let executors = serde_json::to_string(&h.events(EventKind::Executor)).unwrap();
    assert!(!executors.contains("may decline work"));
    assert!(!h.path("rd/executor_model.request").exists());
}

#[test]
fn an_executor_change_that_cannot_be_made_or_changes_nothing_leaves_the_run_as_it_was() {
    for (asked_for, builds) in [("fake:first.json", true), ("fake:broken.json", false)] {
        let mut h = Harness::new();
        std::fs::create_dir_all(h.path("rd")).unwrap();
        std::fs::write(h.path("rd/executor_model.request"), asked_for).unwrap();
        let mut planner = script(json!([call("finish", json!({"summary": "-"}))]));
        let mut first = script(json!([]));
        let mut s = in_run_dir(&h);
        s.executor_spec = Some("fake:first.json".into());
        let launcher = SwapLauncher {
            next: std::cell::RefCell::new(builds.then(|| script(json!([])))),
            asked: Default::default(),
        };
        let services = Services {
            model: &mut planner,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: Some(&mut first),
            planner: None,
            launcher: Some(&launcher),
        };
        start_run(services, "run-1", GoalContract::new("x", 5, 60), &[], s).unwrap();
        let stored = h.tasks.run("run-1").unwrap().unwrap().settings;
        assert_eq!(stored["executor_spec"], "fake:first.json", "{asked_for}");
        assert!(!h.path("rd/executor_model.request").exists());
        let changed = h.events(EventKind::Settings);
        if builds {
            // The one already in use: not built again, and nothing to tell.
            assert!(launcher.asked.borrow().is_empty());
            assert!(changed.is_empty(), "{changed:?}");
        } else {
            assert_eq!(changed.len(), 1);
            assert!(changed[0]["error"].as_str().unwrap().contains("no model"));
        }
    }
}

fn run_parallel(
    h: &mut Harness,
    launcher: &dyn crate::parallel::Launcher,
    planner: &mut FakeModel,
    run_dir: &Path,
) -> SupervisedReport {
    let mut executor = script(json!([]));
    let services = Services {
        model: planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: Some(launcher),
    };
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.run_dir = Some(run_dir.to_path_buf());
    start_run(
        services,
        "run-1",
        GoalContract::new("two files", 20, 600),
        &[],
        s,
    )
    .unwrap()
}

/// Stands in for executor processes that all reach their step budget.
struct FailingLauncher {
    logs: PathBuf,
    launched: std::cell::RefCell<Vec<String>>,
}

impl crate::parallel::Launcher for FailingLauncher {
    fn launch(
        &self,
        launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        let path = self.logs.join(format!("{}.jsonl", launch.run_id));
        let mut log = crate::eventlog::JsonlEventLog::create(&path).unwrap();
        log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
            .unwrap();
        log.append(
            EventKind::RunEnded,
            json!({"end": "step_budget", "detail": "out of steps", "steps": 2}),
        )
        .unwrap();
        self.launched
            .borrow_mut()
            .push(bare_task(&launch.goal).to_string());
        Ok(Box::new(Ended(path)))
    }
    fn stop_run(&self, _run_id: &str) {}
}

/// Runs a planner that makes `calls` and gives up, with executors that all fail.
/// Returns what each handoff was answered and the tasks that were started, or `None`
/// without git.
fn failing_handoffs(calls: Vec<Value>) -> Option<(Vec<String>, Vec<String>)> {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n")]) {
        eprintln!("git is not available, skipping");
        return None;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FailingLauncher {
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut replies = vec![call(
        "update_plan",
        json!({"brief": "Plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
            {"title": "Fixtures", "detail": "Write the text files, side by side."},
        ]}),
    )];
    replies.extend(calls);
    replies.push(call("finish", json!({"summary": "gave up"})));
    let mut planner = script(Value::Array(replies));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let said = h
        .events(EventKind::ToolResult)
        .iter()
        .filter(|r| r["name"] == "delegate_parallel" || r["name"] == "delegate")
        .map(|r| r["content"].as_str().unwrap().to_string())
        .collect();
    Some((said, launcher.launched.take()))
}

#[test]
fn a_batch_gives_each_failed_task_one_retry_and_no_more() {
    let write = |task: &str, file: &str| {
        json!({"task": task, "step": 1, "owns": [file], "checks": ["exit 1"],
                "detail": format!("{file} is one of the fixtures; it shares nothing with the others, so write only {file}."),
                "actions": [format!("Create {file} holding the single line yes"), format!("In {file}, end the line with a newline")]})
    };
    let batch = |a: &Value, b: &Value| call("delegate_parallel", json!({"tasks": [a, b]}));
    let done = write("Create done.txt containing yes.", "done.txt");
    let reworded = write(
        "Attempt 3: create the done.txt file, containing yes.",
        "done.txt",
    );
    let narrower = write("Create done.txt and leave it empty.", "done.txt");
    let [b, c, d] = ["b.txt", "c.txt", "d.txt"]
        .map(|f| write(&format!("Write the greeting for {f} in French."), f));
    let mut background = done.clone();
    background["background"] = json!(true);
    let Some((said, launched)) = failing_handoffs(vec![
        batch(&done, &b),
        batch(&done, &c),
        batch(&done, &c),
        batch(&done, &d),
        batch(&d, &reworded),
        call("delegate", background),
        batch(&narrower, &d),
    ]) else {
        return;
    };
    assert_eq!(said.len(), 7, "{said:#?}");
    // The first repeat is warned about, and holds back the new task beside it.
    assert!(
            said[1].starts_with(
                "none of the tasks was handed out: Task 1: executor run 1 was given nearly the same task"
            ) && !said[1].contains("Task 2:"),
            "{}",
            said[1]
        );
    // After the retry failed too, no batch and no background job takes it.
    for (i, task) in [(3, "Task 1: "), (4, "Task 2: "), (5, "not handed out: ")] {
        assert!(
            said[i].contains(&format!(
                "{task}nearly the same task has already failed 2 times, last as executor run 3"
            )),
            "{i}: {}",
            said[i]
        );
    }
    // Only the first try, the one retry, and the narrower task were started.
    assert_eq!(launched.len(), 6, "{launched:#?}");
    assert!(launched[4].contains("leave it empty"), "{launched:#?}");
}

#[test]
fn a_batch_cannot_hold_the_one_retry_twice() {
    let find = |task: &str| {
        json!({"task": task, "step": 1, "kind": "outcome",
                "detail": "The later steps need to know this before anything is changed, so only find it out and report.",
                "actions": ["Read a.txt and note what each line holds", "Report the line numbers with their text"]})
    };
    let batch = |a: &Value, b: &Value| call("delegate_parallel", json!({"tasks": [a, b]}));
    let first = find("Find which line of a.txt holds the greeting.");
    let again = find("Attempt 2: find which line of a.txt holds the greeting.");
    let other = find("Report how the fixtures are encoded.");
    let Some((said, launched)) = failing_handoffs(vec![
        batch(&first, &other),
        batch(&first, &other),
        batch(&first, &again),
        batch(&first, &other),
        batch(&first, &other),
    ]) else {
        return;
    };
    assert_eq!(said.len(), 5, "{said:#?}");
    // Every task of the batch is looked at, not only the first.
    assert!(
        said[1].contains("Task 1: executor run 1") && said[1].contains("Task 2: executor run 2"),
        "{}",
        said[1]
    );
    assert!(
        said[2].contains("Task 2: it is nearly the same as task 1"),
        "{}",
        said[2]
    );
    assert_eq!(
        said[4].matches("already failed 2 times").count(),
        2,
        "{}",
        said[4]
    );
    assert_eq!(launched.len(), 4, "{launched:#?}");
}

/// What each call was answered, and the goal, owns, and checks of each executor started.
type SentTasks = (Vec<(bool, String)>, Vec<(String, Vec<String>, Vec<String>)>);

/// Runs a planner that sends `lists` as the `tasks` of one `delegate_parallel` call each,
/// with executors that write a.txt and b.txt. `None` without git.
fn send_tasks(lists: &[Value]) -> Option<SentTasks> {
    let mut h = Harness::new();
    if !git_repo(&h, &[("start.txt", "start\n")]) {
        eprintln!("git is not available, skipping");
        return None;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut replies = vec![briefed(&["Fixtures"])];
    replies.extend(
        lists
            .iter()
            .map(|tasks| call("delegate_parallel", json!({ "tasks": tasks }))),
    );
    replies.push(call("finish", json!({"summary": "both done"})));
    let mut planner = script(Value::Array(replies));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let launched = launcher
        .launched
        .take()
        .into_iter()
        .map(|l| (l.goal, l.owns, l.checks))
        .collect();
    Some((results_of(&h, "delegate_parallel"), launched))
}

/// The same task lists, each as a string of JSON.
fn as_strings(lists: &[Value]) -> Vec<Value> {
    lists.iter().map(|l| json!(l.to_string())).collect()
}

#[test]
fn tasks_sent_as_a_string_go_out_like_a_list() {
    let mut nameless = xtask("", "a.txt");
    nameless.as_object_mut().unwrap().remove("task");
    let many: Vec<Value> = (0..=crate::parallel::MAX_PARALLEL)
        .map(|i| xtask(&format!("Write file {i}."), &format!("{i}.txt")))
        .collect();
    let lists = [
        json!([]),
        json!(many),
        json!([nameless, xtask("Write b.", "b.txt")]),
        // Only what was missing: the rest comes from the call refused just before.
        json!([{"task": "Write a."}, {}]),
    ];
    let Some(native) = send_tasks(&lists) else {
        return;
    };
    let encoded = send_tasks(&as_strings(&lists)).unwrap();
    assert_eq!(encoded, native);

    let (said, launched) = encoded;
    assert_eq!(said.len(), 4, "{said:#?}");
    for (i, why) in [
        (0, "takes 2 to 10 tasks"),
        (1, "at most 10 tasks"),
        (2, "`task` is missing"),
    ] {
        assert!(!said[i].0 && said[i].1.contains(why), "{}", said[i].1);
    }
    assert!(said[3].0, "{}", said[3].1);
    assert_eq!(launched.len(), 2, "{launched:#?}");
    assert_eq!(bare_task(&launched[0].0), "Write a.");
    assert_eq!(launched[0].1, ["a.txt"]);
    assert_eq!(launched[1].1, ["b.txt"]);
}

#[test]
fn split_tasks_sent_as_a_string_are_put_back_together() {
    let whole = xtask("Write a.", "a.txt");
    let lists = [json!([
        {"task": "Write a."},
        {"task": "Write a.", "owns": whole["owns"], "detail": whole["detail"]},
        {"actions": whole["actions"], "checks": whole["checks"]},
        xtask("Write b.", "b.txt"),
    ])];
    let Some(native) = send_tasks(&lists) else {
        return;
    };
    let encoded = send_tasks(&as_strings(&lists)).unwrap();
    assert_eq!(encoded, native);
    let (said, launched) = encoded;
    assert!(said[0].0, "{}", said[0].1);
    assert_eq!(launched.len(), 2, "{launched:#?}");
    assert_eq!(launched[0].1, ["a.txt"]);
    assert_eq!(launched[0].2, ["exit 1"]);
    assert!(launched[0].0.contains("In a.txt, write the change"));
}

#[test]
fn a_string_that_holds_no_task_list_is_refused_as_before() {
    let list = json!([xtask("Write a.", "a.txt"), xtask("Write b.", "b.txt")]).to_string();
    let lists = [
        json!(list[..list.len() - 1]),
        json!(xtask("Write a.", "a.txt").to_string()),
        json!(json!(list).to_string()),
    ];
    let Some((said, launched)) = send_tasks(&lists) else {
        return;
    };
    let refused = "delegate_parallel needs `tasks`: a list of 2 to 10 tasks";
    assert_eq!(said, vec![(false, refused.to_string()); 3]);
    assert!(launched.is_empty(), "{launched:#?}");
}

#[test]
fn two_executors_work_side_by_side_and_both_changes_land() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    // Work in progress that the executors must see and that must survive.
    std::fs::write(h.path("wip.txt"), "wip\n").unwrap();
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "one\nTWO\n"), ("c.txt", "c\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Two plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Change a and add c, side by side."},
            ]})
        ),
        call(
            "delegate_parallel",
            json!({"tasks": [
                {"task": "Make line two of a.txt upper case.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                    "detail": "a.txt is the first fixture; the second line must read TWO for the later check.",
                    "actions": ["In a.txt, change line two from two to TWO", "In a.txt, leave line one exactly as it is"]},
                {"task": "Create c.txt.", "step": 1, "owns": ["c.txt"], "checks": ["exit 1"],
                    "detail": "c.txt is new; it sits beside a.txt and shares nothing with it, so write only c.txt.",
                    "actions": ["Create c.txt holding the single line c", "In c.txt, end the line with a newline"]},
            ]})
        ),
        call("finish", json!({"summary": "both done"})),
    ]));
    let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );

    // The planner was offered the tool, and nudged toward it by its plan.
    assert!(tool_names(&planner, 0).contains(&"delegate_parallel".to_string()));
    let plan_result = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "update_plan")
        .unwrap()
        .clone();
    assert!(
        plan_result["content"]
            .as_str()
            .unwrap()
            .contains("in one delegate_parallel call")
    );
    // Each executor got its own worktree.
    let launched = launcher.launched.borrow();
    assert_eq!(launched.len(), 2);
    assert_ne!(launched[0].workdir, launched[1].workdir);
    assert_eq!(launched[0].run_id, "run-1-x1");
    assert_eq!(launched[1].number, 2);
    assert!(launched[0].goal.contains("Make line two"));
    // Each executor is told its area and who works beside it.
    assert!(
        launched[0]
            .goal
            .contains("You own only these files and folders: a.txt.")
    );
    // And its file tools are kept out of the other's area.
    assert_eq!(launched[0].keep_out, vec!["c.txt"]);
    assert_eq!(launched[1].keep_out, vec!["a.txt"]);
    // It is told to mark its plan right above the plan, and reads the plan before its
    // area, as an executor working alone does.
    let goal = &launched[0].goal;
    let plan_at = goal
        .find("Keep this plan marked as you work: call mark_step")
        .expect(goal);
    assert!(
        goal[plan_at..].starts_with("Keep this plan marked")
            && goal.contains("next call. The person watching sees it.\nYour plan, in order:\n1. "),
        "{goal}"
    );
    assert!(
        plan_at < goal.find("You own only these files").unwrap(),
        "{goal}"
    );
    // Each executor got its own plan, and both share the planner's phase.
    assert!(
        launched[0]
            .goal
            .contains("Your plan, in order:\n1. In a.txt, change line two")
    );
    assert!(
        launched[1]
            .goal
            .contains("2. In c.txt, end the line with a newline")
    );
    assert_eq!(delegate::goal_actions(&launched[1].goal).len(), 2);
    assert!(
        launched[0]
            .goal
            .contains("This is part of phase 1 of the planner's plan: Fixtures.")
    );
    // Every executor is briefed on the project and on why its work exists.
    assert!(
        launched[0]
            .goal
            .contains("About the project, for every executor on it:\nTwo plain text files")
    );
    assert!(
        launched[1]
            .goal
            .contains("Why this work, and how it fits:\nc.txt is new")
    );
    assert!(
        launched[0]
            .goal
            .contains("Now, at the same time: Create c.txt., which owns c.txt")
    );
    assert!(
        launched[1].goal.contains(
            "Now, at the same time: Make line two of a.txt upper case., which owns a.txt"
        )
    );

    // Both changes are in the working tree, the work in progress is still there, and
    // the worktrees are gone.
    assert_eq!(
        std::fs::read_to_string(h.path("a.txt")).unwrap(),
        "one\nTWO\n"
    );
    assert!(h.path("c.txt").exists());
    assert!(h.path("wip.txt").exists());
    assert!(!launched[0].workdir.exists());

    // The planner saw one report per task, and the executors' events are in its log.
    let result = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap()
        .clone();
    assert_eq!(result["ok"], true);
    let content = result["content"].as_str().unwrap();
    assert!(content.contains("Task 1: Make line two"), "{content}");
    assert!(content.contains("Task 2: Create c.txt."));
    assert_eq!(
        content.matches("were applied to the working tree").count(),
        2
    );
    assert!(content.contains("+TWO"));
    let ended = executor_events(&h, EventKind::RunEnded);
    assert_eq!(ended.len(), 2);
    assert_eq!(h.plan_statuses().last().unwrap(), &vec!["done"]);
    let state: RunState =
        serde_json::from_value(h.tasks.run("run-1").unwrap().unwrap().state).unwrap();
    assert_eq!(state.delegations.len(), 2);
    assert!(
        state
            .delegations
            .iter()
            .all(|d| d.outcome.as_deref() == Some("finished"))
    );
    assert_eq!(state.delegations[0].tokens.input, 100);
}

#[test]
fn delegate_calls_that_went_out_as_a_refused_handoff_are_told_so_and_a_finish_waits() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    // The first handoff has no `owns`, so the handoff they make together is refused.
    let mut planner = script(json!([
        {"tool_calls": [
            {"name": "delegate", "arguments": {"task": "Add power to a.txt."}},
            {"name": "delegate", "arguments": xtask("Write b.", "b.txt")},
            {"name": "finish", "arguments": {"summary": "both done"}},
        ]},
        call("finish", json!({"summary": "-"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    assert!(launcher.launched.borrow().is_empty());
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    let first = results
        .iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap();
    assert_eq!(first["ok"], false, "{first}");
    let second = results.iter().find(|r| r["name"] == "delegate").unwrap();
    assert_eq!(second["ok"], false, "{second}");
    let said = second["content"].as_str().unwrap();
    assert!(
        said.starts_with("not done:") && !said.contains("covers this one"),
        "{said}"
    );
    let finish = results.iter().find(|r| r["name"] == "finish").unwrap();
    assert_eq!(finish["ok"], false, "{finish}");
    assert!(
        finish["content"]
            .as_str()
            .unwrap()
            .starts_with("not checked:"),
        "{finish}"
    );
}

#[test]
fn several_delegate_calls_in_one_reply_go_out_side_by_side() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n"), ("c.txt", "C\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let handoff = |file: &str| {
        json!({"name": "delegate", "arguments": {
                "task": format!("Rewrite {file} in upper case."), "step": 1, "owns": [file], "checks": ["exit 1"],
                "detail": format!("{file} is one fixture of three; nothing else reads it, so change only {file}."),
                "actions": [format!("In {file}, turn the line upper case"), format!("In {file}, keep the newline at the end")]}})
    };
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Three plain text files in a test repository. Each holds one short line ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Upper case a, b, and c, side by side."},
            ]})
        ),
        {"tool_calls": [handoff("a.txt"), handoff("b.txt"), handoff("c.txt")]},
        call("finish", json!({"summary": "all three done"})),
    ]));
    let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );

    // All three went out at once, each to its own executor.
    let launched = launcher.launched.borrow();
    assert_eq!(launched.len(), 3);
    assert!(launched[2].goal.contains("Rewrite c.txt"));
    assert!(launched[0].goal.contains("Now, at the same time:"));
    drop(launched);
    let results = h.events(EventKind::ToolResult);
    let together = results
        .iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap();
    assert_eq!(together["ok"], true, "{together}");
    assert!(
        together["content"]
            .as_str()
            .unwrap()
            .contains("Task 3: Rewrite c.txt")
    );
    let rest: Vec<_> = results.iter().filter(|r| r["name"] == "delegate").collect();
    assert_eq!(rest.len(), 2);
    assert!(rest.iter().all(|r| {
        r["content"]
            .as_str()
            .unwrap()
            .contains("handed out side by side")
    }));
    assert!(
        !results
            .iter()
            .any(|r| r["content"].as_str().unwrap_or("").contains("skipped"))
    );
    // Every call the planner made was answered, so its next request is well formed.
    let answered: Vec<String> = results
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    for call in h.events(EventKind::ToolCall) {
        assert!(answered.contains(&call["id"].as_str().unwrap().to_string()));
    }
    assert_eq!(std::fs::read_to_string(h.path("c.txt")).unwrap(), "C\n");
}

#[test]
fn changes_outside_an_executors_area_are_reported_as_crosswork() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    // The first executor owns a.txt but writes b.txt.
    let launcher = FakeLauncher {
        writes: vec![("b.txt", "B\n"), ("c.txt", "c\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let step = |title: &str, owns: &str| {
        json!({"title": title, "owns": [owns], "checks": ["exit 1"],
        "detail": format!("{owns} is one of the fixture files; nothing else reads it yet."),
        "actions": [
            format!("In {owns}, replace the single line with its upper case form"),
            format!("In {owns}, keep the trailing newline after the line"),
        ]})
    };
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call(
            "delegate_parallel",
            json!({"tasks": [xtask("Change a.", "a.txt"), xtask("Add c.", "c.txt")]})
        ),
        // A later plan that splits a.txt and b.txt across side by side steps is warned.
        call(
            "update_plan",
            json!({
                "brief": "Fixture files in a test repository, each one short line ending in a newline; only the checks read them, and no code depends on their contents.",
                "steps": [step("Upper a", "a.txt"), step("Upper b", "b.txt")],
            })
        ),
        call("finish", json!({"summary": "done"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let result = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap()
        .clone();
    let content = result["content"].as_str().unwrap();
    assert!(
        content.contains("CROSSWORK, NOT MERGED: it changed files outside its area (a.txt): b.txt"),
        "{content}"
    );
    assert_eq!(content.matches("CROSSWORK").count(), 1);
    // Its change to another's file stayed out of the working tree, saved apart; the
    // second one's own file went in.
    assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "b\n");
    assert_eq!(std::fs::read_to_string(h.path("c.txt")).unwrap(), "c\n");
    assert!(content.contains("-outside.patch"), "{content}");
    // The coupling is remembered, and the next plan that splits it is warned.
    let recorded = h
        .events(EventKind::Memory)
        .into_iter()
        .filter(|m| m["action"] == "coupling_recorded")
        .count();
    assert_eq!(recorded, 1);
    let plan = h
        .events(EventKind::ToolResult)
        .into_iter()
        .rfind(|r| r["name"] == "update_plan")
        .unwrap()
        .clone();
    let said = plan["content"].as_str().unwrap();
    assert_eq!(plan["ok"], true, "{said}");
    assert!(
        said.contains("Warning: memory says a.txt and b.txt change together, but steps 1 and 2"),
        "{said}"
    );
}

#[test]
fn an_executor_s_memory_is_about_its_own_task_and_area() {
    let task = "Add the parser.\n\nAbout the project, for every executor on it:\nA CLI.\n\nThis step's area is: src/parser, src/lexer.rs. Keep your changes inside it.\n\nThe team: you are one of several.";
    let goal = delegate::executor_goal(task, "Build the tool", false);
    assert_eq!(bare_task(&goal), "Add the parser.");
    assert_eq!(goal_area(&goal), vec!["src/parser", "src/lexer.rs"]);
    let side =
        "Change a.\n\nYou own only these files and folders: a.txt. Other executors are working.";
    assert_eq!(goal_area(side), vec!["a.txt"]);
    assert!(goal_area("Build the tool").is_empty());
}

#[test]
fn phases_may_be_broad_but_each_executor_plan_must_be_precise() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "b\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        // Broad phases are the planner's own business.
        call(
            "update_plan",
            json!({"steps": [{"title": "Look around"}, {"title": "Build everything"}]})
        ),
        // A handoff without a plan of its own, or before the team has a brief, is refused.
        call(
            "delegate_parallel",
            json!({"tasks": [
                {"task": "Do a", "owns": ["a.txt"]},
                {"task": "Do b", "owns": ["b.txt"], "actions": ["do it", "In b.txt, write the second line"]},
            ]})
        ),
        briefed(&["Look around", "Build everything"]),
        // A precise plan over several files handed out alone is sent back once, to be
        // split.
        call("delegate", {
            let mut both = xtask("Write a and b.", "a.txt");
            both["owns"] = json!(["a.txt", "b.txt"]);
            both
        }),
        call(
            "delegate_parallel",
            json!({"tasks": [xtask("Write a.", "a.txt"), xtask("Write b.", "b.txt")]})
        ),
        call("finish", json!({"summary": "-"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
    assert_eq!(results[0]["ok"], true, "{}", text(0));
    assert!(
        text(0).contains("Add `brief` before you hand out work"),
        "{}",
        text(0)
    );
    assert_eq!(results[1]["ok"], false);
    assert!(text(1).contains("task 1: it needs `detail`"), "{}", text(1));
    assert!(text(1).contains("needs `actions`"));
    assert!(text(1).contains("\"do it\" is too vague"), "{}", text(1));
    assert!(text(1).contains("the plan needs `brief`"));
    assert_eq!(results[2]["ok"], true);
    assert!(
        text(3).contains("not handed out yet: this is one executor alone"),
        "{}",
        text(3)
    );
    assert_eq!(results[4]["ok"], true, "{}", text(4));
    assert_eq!(launcher.launched.borrow().len(), 2);
}

#[test]
fn a_failure_found_by_words_alone_must_share_more_than_the_tool() {
    let item = |kind, context: &str, note: &str, stance, exact| BriefingItem {
        record: makingrest_memory::MemoryRecord {
            id: RecordId(1),
            body: RecordBody {
                kind,
                source: Source::Runtime,
                scope: Scope::Global,
                platforms: vec![],
                fingerprint: None,
                context: context.into(),
                error: None,
                note: note.into(),
                attempted_fix: None,
                outcome: FixOutcome::Untried,
                evidence: vec![],
                linked: vec![],
                meta: RecordMeta::new(Origin::RuntimeFailure),
            },
            confidence: makingrest_memory::Confidence::new(0.5),
            confirmations: 0,
            contradictions: 0,
            feedback: Default::default(),
            status: makingrest_memory::RecordStatus::Active,
            superseded_by: None,
            created_at: std::time::SystemTime::UNIX_EPOCH,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            project_id: None,
            game_id: None,
            target_hash: None,
            ckey: None,
            pinned: false,
            distinct_runs: 1,
            last_used_at: None,
            tokens: 0,
        },
        stance,
        exact,
    };
    let action = "shell: python check.py";
    let ls = |exact| {
        item(
            RecordKind::Failure,
            "shell: ls -la",
            "`shell: ls -la` failed: Get-ChildItem : A parameter cannot be found that matches parameter name 'la'.",
            Stance::WarnsOfFailure,
            exact,
        )
    };
    assert!(!bears_on(&ls(false), action));
    // The same fingerprint always bears on it.
    assert!(bears_on(&ls(true), action));
    let check = item(
        RecordKind::Failure,
        "shell: python check.py",
        "`shell: python check.py` failed: failing tests",
        Stance::WarnsOfFailure,
        false,
    );
    assert!(bears_on(&check, action));
    let fact = item(
        RecordKind::Fact,
        "tests",
        "tests/: tests at the project root",
        Stance::Informs,
        false,
    );
    assert!(bears_on(&fact, action));
}

#[test]
fn a_briefing_leaves_out_a_failure_this_run_saw_and_has_not_tried_to_fix() {
    let body = |kind, outcome, run: &str| RecordBody {
        kind,
        source: Source::Runtime,
        scope: Scope::Global,
        platforms: vec![],
        fingerprint: None,
        context: "verify #1".into(),
        error: None,
        note: "`verify #1` failed".into(),
        attempted_fix: None,
        outcome,
        evidence: vec![Evidence::Event(3), Evidence::Run(run.into())],
        linked: vec![],
        meta: RecordMeta::new(Origin::RuntimeFailure),
    };
    let open = |run| body(RecordKind::Failure, FixOutcome::Untried, run);
    // The planner's own, its executor's, and the planner's seen from the executor.
    assert!(restates_own_failure(&open("r1"), "r1"));
    assert!(restates_own_failure(&open("r1-x2"), "r1"));
    assert!(restates_own_failure(&open("r1"), "r1-x2"));
    // Another run's failure, or one with a fix tried, or a lesson, says something new.
    assert!(!restates_own_failure(&open("r0"), "r1"));
    assert!(!restates_own_failure(&open("r10"), "r1"));
    assert!(!restates_own_failure(
        &body(RecordKind::Failure, FixOutcome::Failed, "r1"),
        "r1"
    ));
    assert!(!restates_own_failure(
        &body(RecordKind::Lesson, FixOutcome::Untried, "r1"),
        "r1"
    ));
}

#[test]
fn a_handoff_that_claims_the_whole_project_owns_the_files_it_names() {
    let named = |owns: &[&str]| {
        let owns: Vec<String> = owns.iter().map(|s| s.to_string()).collect();
        Supervisor::better_owns(
            &owns,
            "Add --top N to wordcount.py. Do not change test_wordcount.py.",
            &[],
        )
    };
    let want = Some(vec!["wordcount.py".to_string()]);
    assert_eq!(named(&[]), want);
    assert_eq!(named(&["C:/work/add-cli-flag/work"]), want);
    assert_eq!(named(&["."]), want);
    assert_eq!(named(&["src/cli.py"]), None);
    assert_eq!(Supervisor::better_owns(&[], "Make it faster", &[]), None);
}

#[test]
fn a_read_asked_for_again_after_the_unchanged_note_gets_the_text() {
    let mut h = Harness::new();
    let text: String = (1..=60)
        .map(|i| format!("line {i} of the pager\n"))
        .collect();
    std::fs::write(h.path("pager.py"), &text).unwrap();
    let read = || call("read_file", json!({"path": "pager.py"}));
    let mut model = script(json!([
        read(),
        read(),
        read(),
        read(),
        read(),
        call("finish", json!({"summary": "-"}))
    ]));
    h.start(&mut model, GoalContract::new("read", 10, 60), settings());
    let reads: Vec<String> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "read_file")
        .map(|r| r["content"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(reads.len(), 5);
    assert!(reads[0].starts_with("line 1"));
    assert!(
        reads[1].starts_with("[unchanged since you read it at step 1"),
        "{}",
        reads[1]
    );
    assert!(reads[2].starts_with("line 1"), "{}", reads[2]);
    // From then on the text is not sent again, only a note to move on.
    assert!(
        reads[3].starts_with("[you have now read this 4 times"),
        "{}",
        reads[3]
    );
    assert!(reads[3].contains("read at step 3"), "{}", reads[3]);
    assert!(
        reads[4].starts_with("[you have now read this 5 times"),
        "{}",
        reads[4]
    );

    // A short file is sent whole each time, until rereading it becomes a loop.
    let mut h = Harness::new();
    std::fs::write(h.path("report.py"), "from inventory import calc_total\n").unwrap();
    let read = || call("read_file", json!({"path": "report.py"}));
    let mut model = script(json!([
        read(),
        read(),
        read(),
        read(),
        call("finish", json!({"summary": "-"}))
    ]));
    h.start(&mut model, GoalContract::new("read", 10, 60), settings());
    let reads: Vec<String> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "read_file")
        .map(|r| r["content"].as_str().unwrap().to_string())
        .collect();
    assert!(
        reads[..3].iter().all(|r| r.starts_with("from inventory")),
        "{reads:?}"
    );
    assert!(
        reads[3].starts_with("[you have now read this 4 times"),
        "{}",
        reads[3]
    );
}

#[test]
fn one_task_handed_out_side_by_side_goes_to_one_executor() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("wordcount.py", "x\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    // How one model sent it: the task in one entry, the rest in the next, with a step
    // number and no plan.
    let mut planner = script(json!([
        call(
            "delegate_parallel",
            json!({"tasks": [
                {"task": "Add --top N to wordcount.py"},
                {"step": 1, "owns": ["wordcount.py"], "checks": ["exit 1"],
                 "detail": "wordcount.py is the whole program; test_wordcount.py says how --top behaves.",
                 "actions": ["In wordcount.py, add a --top option to the argument parser", "In wordcount.py, print the N most common words when --top is given"]},
            ]})
        ),
        call("finish", json!({"summary": "-"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    let first = &results[0];
    assert_eq!(first["name"], "delegate", "{first}");
    let said = first["content"].as_str().unwrap();
    assert!(said.starts_with("Executor run 1 ended"), "{said}");
    let calls = h.events(EventKind::ToolCall);
    assert_eq!(calls.iter().filter(|c| c["id"] == first["id"]).count(), 1);
}

#[test]
fn executors_preserve_an_explicit_game_none() {
    assert_eq!(
        executor_game_id(Some("none"), Some("auto-detected".into())).as_deref(),
        Some("none")
    );
    assert_eq!(
        executor_game_id(Some("NONE"), None).as_deref(),
        Some("none")
    );
    assert_eq!(
        executor_game_id(None, Some("auto-detected".into())).as_deref(),
        Some("auto-detected")
    );
}

#[test]
fn executors_receive_the_workbench_profile_game_and_menu() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "one\nTWO\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut executor = script(json!([]));
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"brief": "Two plain text files in a test repository. Each file holds short lines ending in a newline; nothing reads them but the checks.", "steps": [
                {"title": "Fixtures", "detail": "Change a and b, side by side."},
            ]})
        ),
        call(
            "delegate_parallel",
            json!({"tasks": [
                {"task": "Make line two of a.txt upper case.", "step": 1, "owns": ["a.txt"], "checks": ["exit 1"],
                    "detail": "a.txt is the first fixture; the second line must read TWO for the later check.",
                    "actions": ["In a.txt, change line two from two to TWO", "In a.txt, leave line one exactly as it is"]},
                {"task": "Make b.txt hold the single line B.", "step": 1, "owns": ["b.txt"], "checks": ["exit 1"],
                    "detail": "b.txt is a fixture on its own; nothing else reads it, so write only b.txt.",
                    "actions": ["Create b.txt holding the single line B", "In b.txt, end the line with a newline"]},
            ]})
        ),
        call("finish", json!({"summary": "-"})),
    ]));
    let profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs {
        mode: makingrest_wbcore::Mode::Dma,
        engine: Some(makingrest_wbcore::EngineFamily::UnityIl2Cpp),
        ..makingrest_wbcore::ProfileInputs::default()
    });
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: Some(&launcher),
    };
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.run_dir = Some(state.path().join("run"));
    s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
        mode: makingrest_wbcore::Mode::Dma,
        profile: Some(profile.clone()),
        menu_template: Some("default".into()),
        ..Default::default()
    });
    s.game_id = Some("game-42".into());
    start_run(
        services,
        "run-1",
        GoalContract::new("two files", 20, 600),
        &[],
        s,
    )
    .unwrap();
    let launched = launcher.launched.borrow();
    assert_eq!(
        launched.len(),
        2,
        "two executor processes; results {:?}",
        h.events(EventKind::ToolResult)
    );
    let first = &launched[0];
    assert_eq!(first.workbench_mode, Some(makingrest_wbcore::Mode::Dma));
    assert_eq!(first.game_id.as_deref(), Some("game-42"));
    assert_eq!(first.menu_template.as_deref(), Some("default"));
    assert_eq!(
        first.menu_template_snapshot.as_deref(),
        Some(state.path().join("run/workbench/menu.json").as_path())
    );
    let passed = first.profile.as_ref().expect("profile passed to executor");
    assert_eq!(passed, &profile);
    assert_eq!(launched[1].profile.as_ref(), Some(&profile));
}

#[test]
fn a_slip_in_calling_a_tool_is_not_kept_as_a_failure() {
    assert!(own_slip("missing string argument `command`"));
    assert!(own_slip(
        "exit code 1\n\nstderr:\nThe token '&&' is not a valid statement separator in this version.\n    + CategoryInfo          : ParserError: (:) [], ParentContainsErrorRecordException"
    ));
    assert!(!own_slip(
        "exit code 1\n\nstderr:\nCALC_MODE is not set. Run the tests with: python check.py"
    ));
    assert!(!own_slip(
        "could not read `a.py` as text: The system cannot find the file specified."
    ));
    // A tool's own error is judged by its message alone, not by its other fields.
    let error = |code: &str, message: &str, fix: &str| json!({"ok": false, "code": code, "message": message, "fix": fix, "retryable": false});
    let missing = "missing string argument `command`";
    assert!(own_slip(
        &error("InvalidArgument", missing, "set `command`").to_string()
    ));
    assert!(!own_slip(
        &error("FileNotFound", "could not read `a.py`", missing).to_string()
    ));
    let mut timeout = error("Timeout", "timed out after 1s", "use `background`");
    timeout["stderr"] = json!("ParserError: raised by the project's own parser");
    assert!(!own_slip(&timeout.to_string()));
    // JSON that is not a tool's error is read whole, as any other text is.
    assert!(own_slip(r#"{"message": "x", "stderr": "ParserError"}"#));

    let mut h = Harness::new();
    let mut model = script(json!([
        call("shell", json!({})),
        call("shell", json!({})),
        call("finish", json!({"summary": "-"})),
    ]));
    h.start(&mut model, GoalContract::new("slip", 10, 60), settings());
    let said = h.events(EventKind::ToolResult)[0]["content"].clone();
    let said: Value = serde_json::from_str(said.as_str().unwrap()).unwrap();
    assert_eq!(said["code"], "InvalidArgument", "{said}");
    assert_eq!(said["message"], missing, "{said}");
    assert!(
        !h.events(EventKind::Memory)
            .iter()
            .any(|m| m["action"] == "failure_recorded" || m["action"] == "failure_repeated"),
        "{:?}",
        h.events(EventKind::Memory)
    );
}

#[test]
fn a_failure_signature_reads_an_envelope_s_message_and_plain_output_whole() {
    let signature = |content: &str| error_signature(&what_failed(content));
    let output = "running 3 tests\ntest adds ... FAILED\ntest subs ... ok\ntest divides ... FAILED\n\ntest result: FAILED";
    let envelope = |fix: &str| {
        json!({"ok": false, "code": "HookFailed", "message": output, "fix": fix, "retryable": false, "stdout": "test other ... FAILED"})
                .to_string()
    };
    // The message has its lines back, and no other field changes the signature.
    assert_eq!(signature(&envelope("x")), "failing tests: adds, divides");
    assert_eq!(signature(&envelope("x")), signature(&envelope("error: y")));
    // A command that ran and failed is plain text, as before.
    let plain = format!("exit code 101\n\nstdout:\n{output}");
    assert_eq!(what_failed(&plain), plain);
    assert_eq!(signature(&plain), "failing tests: adds, divides");
    // So is JSON a command printed that is not a tool's error.
    for other in [
        r#"{"ok": true, "code": "X", "message": "m"}"#,
        r#"{"ok": false, "message": "m"}"#,
        r#"{"ok": false, "code": "X"}"#,
        "[1]",
    ] {
        assert_eq!(what_failed(other), other);
    }

    // In a run: a command that fails, and one that is cut short after some output.
    let mut h = Harness::new();
    let (fails, hangs) = if cfg!(windows) {
        (
            "Write-Output 'test adds ... FAILED'; Write-Output 'test subs ... ok'; exit 3",
            "Write-Output 'one'; Write-Output 'two'; Start-Sleep -Seconds 30",
        )
    } else {
        (
            "echo 'test adds ... FAILED'; echo 'test subs ... ok'; exit 3",
            "echo one; echo two; sleep 30",
        )
    };
    let mut model = script(json!([
        call("shell", json!({"command": fails})),
        call("shell", json!({"command": hangs, "timeout_secs": 2})),
        call("finish", json!({"summary": "-"})),
    ]));
    h.start(&mut model, GoalContract::new("sign", 10, 60), settings());
    let results = h.events(EventKind::ToolResult);
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("exit code 3")
    );
    let cut: Value = serde_json::from_str(results[1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(cut["code"], "Timeout", "{cut}");
    let notes: Vec<String> = h
        .memory
        .all(true)
        .unwrap()
        .into_iter()
        .filter(|r| r.body.kind == RecordKind::Failure)
        .map(|r| r.body.note)
        .collect();
    assert!(
        notes
            .iter()
            .any(|n| n.ends_with("failed: failing tests: adds")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("timed out") && !n.contains("\"code\"")),
        "{notes:?}"
    );
}

#[test]
fn a_vague_handoff_sent_again_and_again_goes_out_on_the_third_try() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("stats.py", "x\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let vague = || {
        call(
            "delegate",
            json!({"task": "Implement stats.py so test_stats.py passes. Do not edit test_stats.py."}),
        )
    };
    let mut planner = script(json!([
        vague(),
        vague(),
        vague(),
        call("finish", json!({"summary": "-"}))
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "delegate")
        .cloned()
        .collect();
    let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
    assert!(text(0).starts_with("not handed out"), "{}", text(0));
    // The owns came from the file the task names, so that is not what it lacks.
    assert!(!text(0).contains("no `owns`"), "{}", text(0));
    assert!(text(1).starts_with("not handed out"), "{}", text(1));
    assert!(text(2).starts_with("Executor run 1 ended"), "{}", text(2));
    let told = h.events(EventKind::UserMessage).into_iter().any(|m| {
        m["text"]
            .as_str()
            .unwrap_or("")
            .contains("handed that work out as it was")
    });
    assert!(told);
}

#[test]
fn a_refused_handoff_is_fixed_by_sending_only_what_it_lacked() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("stats.py", "x\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Implement stats.py so test_stats.py passes. Do not edit test_stats.py."})
        ),
        call(
            "delegate",
            json!({
                "detail": "stats.py is the module under test; test_stats.py says what mean and median return.",
                "actions": ["In stats.py, add mean(values) returning the average", "In stats.py, add median(values) returning the middle value"],
                "checks": ["exit 1"],
            })
        ),
        call("finish", json!({"summary": "-"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "delegate")
        .cloned()
        .collect();
    let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
    assert!(text(0).starts_with("not handed out"), "{}", text(0));
    assert!(
        text(0).contains("only the fields to add or change"),
        "{}",
        text(0)
    );
    assert!(text(1).starts_with("Executor run 1 ended"), "{}", text(1));
    let started = h
        .events(EventKind::Executor)
        .into_iter()
        .find(|e| e["kind"] == "run_started")
        .cloned()
        .expect("the executor started");
    let goal = started.to_string();
    assert!(goal.contains("Implement stats.py"), "{goal}");
    assert!(goal.contains("add median(values)"), "{goal}");
}

#[test]
fn one_executor_s_work_on_one_file_goes_out_without_a_brief_or_a_bounce() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "a\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"steps": [{"title": "Write a", "owns": ["a.txt"]}]})
        ),
        call("delegate", xtask("Write a.", "a.txt")),
        call("finish", json!({"summary": "-"})),
    ]));
    run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    let results: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .cloned()
        .collect();
    let text = |i: usize| results[i]["content"].as_str().unwrap().to_string();
    assert_eq!(results[0]["ok"], true, "{}", text(0));
    assert!(!text(0).contains("brief"), "{}", text(0));
    assert!(!text(0).contains("delegate_parallel"), "{}", text(0));
    // It went out at once: the executor ran, rather than the handoff being sent back.
    assert!(text(1).starts_with("Executor run 1 ended"), "{}", text(1));
    let planner_calls = h.events(EventKind::ModelMessage).len();
    assert_eq!(planner_calls, 3);
}

#[test]
fn an_executor_plan_ticks_off_as_its_files_change_without_marks() {
    let mut h = Harness::new();
    let contract = GoalContract::new("two files", 30, 600);
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Write a and b.", "actions": [
                "In a.txt, write the first fixture line",
                "In notes/b.txt, write the second fixture line",
                "Report what was written in both files",
            ]})
        ),
        call(
            "delegate",
            json!({"task": "Write c.", "actions": [
                "In c.txt, write the third fixture line",
                "In d.txt, write the fourth fixture line",
            ]})
        ),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("write_file", json!({"path": "notes/b.txt", "content": "b"})),
        call("finish", json!({"summary": "wrote a and b"})),
        // The second executor changes c.txt, then stops before d.txt.
        call("write_file", json!({"path": "c.txt", "content": "c"})),
    ]));
    h.start_planning(&mut planner, &mut executor, contract);
    let statuses: Vec<Vec<String>> = executor_events(&h, EventKind::Plan)
        .iter()
        .map(|p| {
            p["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["status"].as_str().unwrap().to_string())
                .collect()
        })
        .collect();
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(statuses[0], s(&["running", "pending", "pending"]));
    assert_eq!(statuses[1], s(&["done", "running", "pending"]));
    assert_eq!(statuses[2], s(&["done", "done", "running"]));
    // Finishing settles the rest.
    assert_eq!(statuses[3], s(&["done", "done", "done"]));
    // A run that ends without finishing shows the step it was on as failed.
    assert_eq!(statuses[4], s(&["running", "pending"]));
    assert_eq!(statuses[5], s(&["done", "running"]));
    assert_eq!(statuses.last().unwrap(), &s(&["done", "failed"]));
}

#[test]
fn an_executor_gets_its_own_plan_and_marks_it() {
    let mut h = Harness::new();
    let contract = GoalContract::new("a file", 30, 600);
    let mut task = xtask("Create done.txt.", "done.txt");
    task["step"] = json!(1);
    task["checks"] = json!([file_exists_check()]);
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"steps": [{"title": "Write the files"}]})
        ),
        call("delegate", task),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("mark_step", json!({"steps": [1], "status": "running"})),
        call(
            "write_file",
            json!({"path": "done.txt", "content": "done\n"})
        ),
        call("mark_step", json!({"steps": [1, 2]})),
        call("finish", json!({"summary": "made a"})),
    ]));
    h.start_planning(&mut planner, &mut executor, contract);
    assert!(tool_names(&executor, 0).contains(&"mark_step".to_string()));
    assert!(!tool_names(&planner, 0).contains(&"mark_step".to_string()));
    let asked = user_texts(&executor, 0).join("\n");
    assert!(
        asked.contains("This is part of phase 1 of the planner's plan: Write the files."),
        "{asked}"
    );
    assert!(
        asked.contains("Your plan, in order:\n1. In done.txt, write the change"),
        "{asked}"
    );
    // The executor's plan is shown from the handoff on, and marked as it works.
    let plans = executor_events(&h, EventKind::Plan);
    let statuses: Vec<Vec<&str>> = plans
        .iter()
        .map(|p| {
            p["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["status"].as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(plans[0]["why"], "handoff");
    assert_eq!(statuses[0], vec!["running", "pending"]);
    assert_eq!(statuses.last().unwrap(), &vec!["done", "done"]);
    // The planner's own plan is apart from it.
    assert_eq!(h.plan_statuses().last().unwrap(), &vec!["done"]);
}

#[test]
fn an_executor_that_forgets_to_mark_is_reminded_and_one_mark_puts_the_plan_right() {
    let mut h = Harness::new();
    let contract = GoalContract::new("a file", 30, 600);
    let mut task = xtask("Create done.txt.", "done.txt");
    task["checks"] = json!([file_exists_check()]);
    let mut planner = script(json!([
        call("delegate", task),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("write_file", json!({"path": "b.txt", "content": "b"})),
        call("write_file", json!({"path": "c.txt", "content": "c"})),
        // Says only where it is now.
        call("mark_step", json!({"steps": [2], "status": "running"})),
        call(
            "write_file",
            json!({"path": "done.txt", "content": "done\n"})
        ),
        call("finish", json!({"summary": "made done.txt"})),
    ]));
    h.start_planning(&mut planner, &mut executor, contract);
    // Three replies with no mark, then it is shown the plan and asked where it is.
    let before = user_texts(&executor, 2).join("\n");
    assert!(
        !before.contains("as the person watching sees it"),
        "{before}"
    );
    let reminded = user_texts(&executor, 3).join("\n");
    assert!(
        reminded.contains("Your plan, as the person watching sees it now:\n1. "),
        "{reminded}"
    );
    assert!(reminded.contains("[running]"), "{reminded}");
    // Marking step 2 as running settles step 1 as done, and step 2 is the one on.
    let plans = executor_events(&h, EventKind::Plan);
    let marked = plans.iter().find(|p| p["why"] == "executor").unwrap();
    let statuses: Vec<&str> = marked["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["done", "running"]);
}

#[test]
fn each_executor_hears_what_the_team_has_done() {
    let mut h = Harness::new();
    let contract = GoalContract::new("two files", 30, 600);
    let mut planner = script(json!([
        call(
            "update_plan",
            json!({"steps": [
                {"title": "Write a", "owns": ["a.txt"]},
                {"title": "Write b", "owns": ["b.txt"]},
            ]})
        ),
        call("delegate", json!({"task": "Create a.txt.", "step": 1})),
        call("delegate", json!({"task": "Create b.txt.", "step": 2})),
        call("finish", json!({"summary": "done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call(
            "finish",
            json!({"summary": "a.txt holds the shared name list"})
        ),
        call("write_file", json!({"path": "b.txt", "content": "b"})),
        call("finish", json!({"summary": "made b"})),
    ]));
    h.start_planning(&mut planner, &mut executor, contract);
    let first = user_texts(&executor, 0).join("\n");
    assert!(!first.contains("The team:"), "{first}");
    assert!(first.contains("Your area is: a.txt."));
    let second = user_texts(&executor, executor.requests().len() - 1).join("\n");
    assert!(
        second.contains("- Done in a.txt: Create a.txt.: a.txt holds the shared name list"),
        "{second}"
    );
}

/// An executor process of `HeldLauncher`.
struct Held {
    launch: crate::parallel::ExecutorLaunch,
    events: PathBuf,
    /// Ends as finished once it was looked at this often from now.
    ends_after: Option<u32>,
    asked_to_stop: bool,
    ended: bool,
}

/// Stands in for executor processes that go on working until the test lets them end or
/// the planner stops them. Each writes its result to the first file it owns, or to
/// `stray.txt` when it owns none.
#[derive(Clone)]
struct HeldLauncher {
    state: PathBuf,
    runs: std::sync::Arc<std::sync::Mutex<Vec<Held>>>,
}

struct HeldProcess(HeldLauncher, usize);

impl HeldLauncher {
    fn new(state: &Path) -> Self {
        Self {
            state: state.to_path_buf(),
            runs: Default::default(),
        }
    }

    fn log(&self, index: usize, kind: EventKind, data: Value) {
        let path = self.runs.lock().unwrap()[index].events.clone();
        let mut log = crate::eventlog::JsonlEventLog::open(&path).unwrap();
        log.append(kind, data).unwrap();
    }

    /// Lets a run end once it was looked at `looks` more times.
    fn let_end(&self, index: usize, looks: u32) {
        self.runs.lock().unwrap()[index].ends_after = Some(looks);
    }

    fn count(&self) -> usize {
        self.runs.lock().unwrap().len()
    }

    fn launch_of(&self, index: usize) -> crate::parallel::ExecutorLaunch {
        self.runs.lock().unwrap()[index].launch.clone()
    }

    fn end(&self, index: usize, how: &str) {
        let launch = self.launch_of(index);
        let file = launch.owns.first().map_or("stray.txt", String::as_str);
        std::fs::write(launch.workdir.join(file), format!("{how}\n")).unwrap();
        self.log(
            index,
            EventKind::RunEnded,
            json!({"end": how, "detail": format!("{how} {file}"), "steps": 2}),
        );
        self.runs.lock().unwrap()[index].ended = true;
    }
}

impl crate::parallel::Launcher for HeldLauncher {
    fn launch(
        &self,
        launch: &crate::parallel::ExecutorLaunch,
    ) -> Result<Box<dyn crate::parallel::ExecutorProcess>, String> {
        let dir = self.state.join(&launch.run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let events = dir.join("events.jsonl");
        let mut log = crate::eventlog::JsonlEventLog::create(&events).unwrap();
        log.append(EventKind::RunStarted, json!({"goal": launch.goal}))
            .unwrap();
        log.append(
            EventKind::ModelMessage,
            json!({"usage": {"prompt_tokens": 100, "completion_tokens": 5}}),
        )
        .unwrap();
        let args = json!({"command": "run-the-live-test"}).to_string();
        log.append(
            EventKind::ToolCall,
            json!({"id": "c1", "name": "shell", "arguments": args}),
        )
        .unwrap();
        log.append(
            EventKind::ToolResult,
            json!({"id": "c1", "name": "shell", "ok": true, "content": "LIVE TEST PASSED"}),
        )
        .unwrap();
        let mut runs = self.runs.lock().unwrap();
        runs.push(Held {
            launch: launch.clone(),
            events,
            ends_after: None,
            asked_to_stop: false,
            ended: false,
        });
        Ok(Box::new(HeldProcess(self.clone(), runs.len() - 1)))
    }
    fn stop_run(&self, _run_id: &str) {}
}

impl crate::parallel::ExecutorProcess for HeldProcess {
    fn events_path(&self) -> PathBuf {
        self.0.runs.lock().unwrap()[self.1].events.clone()
    }
    fn finished(&mut self) -> bool {
        let how = {
            let run = &mut self.0.runs.lock().unwrap()[self.1];
            match &mut run.ends_after {
                _ if run.ended => return true,
                _ if run.asked_to_stop => "stopped",
                Some(0) => "finished",
                Some(looks) => {
                    *looks -= 1;
                    return false;
                }
                None => return false,
            }
        };
        self.0.end(self.1, how);
        true
    }
    fn stop(&mut self) {
        self.0.runs.lock().unwrap()[self.1].asked_to_stop = true;
    }
}

/// Plays a script, and does something before it answers each request, counted from 0.
struct Acting<F> {
    inner: FakeModel,
    act: F,
}

impl<F: FnMut(usize)> ModelProvider for Acting<F> {
    fn name(&self) -> &str {
        "acting"
    }
    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.inner.capabilities()
    }
    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        (self.act)(self.inner.requests().len());
        self.inner.complete(request)
    }
}

/// Starts, or with `resume` resumes, a planner whose executors run in `launcher`.
fn plan_with(
    h: &mut Harness,
    launcher: &HeldLauncher,
    planner: &mut dyn ModelProvider,
    stop: Option<StopSignal>,
    resume: bool,
) -> SupervisedReport {
    let mut executor = script(json!([]));
    let events = h.log.events().to_vec();
    let services = Services {
        model: planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop,
        executor: Some(&mut executor),
        planner: None,
        launcher: Some(launcher),
    };
    let mut s = settings();
    s.run_dir = Some(launcher.state.join("run-1"));
    if resume {
        return resume_run(services, "run-1", &events, s, None, None).unwrap();
    }
    let contract = GoalContract::new("two files", 30, 600);
    start_run(services, "run-1", contract, &[], s).unwrap()
}

/// A handoff of `xtask` for the background.
fn in_back(task: &str, owns: &str) -> Value {
    let mut args = xtask(task, owns);
    args["background"] = json!(true);
    args
}

fn collect(args: Value) -> Value {
    call("delegate_collect", args)
}

fn done() -> Value {
    call("finish", json!({"summary": "-"}))
}

fn file(h: &Harness, name: &str) -> String {
    std::fs::read_to_string(h.path(name)).unwrap()
}

fn two_files(h: &Harness) -> bool {
    let made = git_repo(h, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    if !made {
        eprintln!("git is not available, skipping");
    }
    made
}

/// The outcome of each handoff in the stored state, by number.
fn handoff_outcomes(h: &Harness) -> Vec<Option<String>> {
    let state = h.tasks.run("run-1").unwrap().unwrap().state;
    let state: RunState = serde_json::from_value(state).unwrap();
    state.delegations.into_iter().map(|d| d.outcome).collect()
}

#[test]
fn a_background_handoff_returns_at_once_and_is_collected_later() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let (held, a) = (launcher.clone(), h.path("a.txt"));
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Run the long test.", "a.txt")),
            // It is still at work, and the planner goes on: it reads, looks, asks for
            // the report too early, and cannot finish.
            call("read_file", json!({"path": "b.txt"})),
            call("delegate_status", json!({})),
            collect(json!({"job": "job-1"})),
            done(),
            // Its files are its own until it is collected, other files are free.
            call("delegate", xtask("Change a too.", "a.txt")),
            // It ends here.
            call("read_file", json!({"path": "a.txt"})),
            collect(json!({})),
            collect(json!({"job": "job-1"})),
            collect(json!({"job": "job-7"})),
            done(),
        ])),
        act: move |request| match request {
            7 => held.let_end(0, 0),
            // Something else changes the file after the job was collected.
            9 => std::fs::write(&a, "later\n").unwrap(),
            _ => {}
        },
    };
    let report = plan_with(&mut h, &launcher, &mut planner, None, false);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{report:?}"
    );

    let started = &results_of(&h, "delegate")[0];
    assert!(started.0, "{}", started.1);
    assert!(started.1.contains("job-1 is at work"), "{}", started.1);
    let status = &results_of(&h, "delegate_status")[0].1;
    assert!(
        status.contains("job-1: still working") && status.contains("run-the-live-test"),
        "{status}"
    );
    let refused = &results_of(&h, "delegate")[1];
    assert!(
        !refused.0 && refused.1.contains("belongs to background job job-1"),
        "{}",
        refused.1
    );
    let finishes = results_of(&h, "finish");
    assert!(
        !finishes[0].0 && finishes[0].1.contains("job-1 is still working"),
        "{}",
        finishes[0].1
    );
    assert_eq!(finishes.len(), 2);

    let reads = results_of(&h, "read_file");
    assert_eq!(reads[1].1.trim(), "a", "nothing is merged before a collect");
    let told = h.user_texts_all().join("\n");
    assert_eq!(told.matches("Background job job-1 has ended").count(), 1);
    let collected = results_of(&h, "delegate_collect");
    assert!(collected[0].1.contains("It has no report yet"));
    assert!(collected[1].0, "{}", collected[1].1);
    assert!(collected[1].1.contains("finished a.txt"));
    assert!(collected[1].1.contains("were applied to the working tree"));
    // Collected again it is the same report, and nothing is merged over what came after.
    assert!(collected[2].0 && collected[2].1.ends_with(&collected[1].1));
    assert!(collected[2].1.starts_with("You collected job-1 before"));
    assert_eq!(file(&h, "a.txt"), "later\n");
    assert!(!collected[3].0 && collected[3].1.contains("no job `job-7`"));

    // The executor's events are in the planner's log, once each.
    assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 1);
    assert_eq!(executor_events(&h, EventKind::RunEnded).len(), 1);
    assert_eq!(handoff_outcomes(&h), [Some("finished".to_string())]);
    assert!(!launcher.launch_of(0).workdir.exists());
}

#[test]
fn a_side_by_side_handoff_in_the_background_is_one_job_and_can_be_waited_for() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let held = launcher.clone();
    let nine: Vec<Value> = (0..9)
        .map(|i| xtask(&format!("Write n{i}."), &format!("n{i}.txt")))
        .collect();
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call(
                "delegate_parallel",
                json!({"background": true, "tasks": [xtask("Change a.", "a.txt"), xtask("Change b.", "b.txt")]})
            ),
            // Two at work and nine more would be too many at once.
            call("delegate_parallel", json!({"tasks": nine})),
            call("delegate", in_back("Write c.", "c.txt")),
            collect(json!({"wait": true})),
            collect(json!({"job": 1, "wait": true})),
            collect(json!({"wait": true})),
            done(),
        ])),
        act: move |request| {
            if request == 5 {
                held.let_end(0, 0);
                held.let_end(1, 3);
                held.let_end(2, 0);
            }
        },
    };
    plan_with(&mut h, &launcher, &mut planner, None, false);
    assert_eq!(launcher.count(), 3);
    let parallel = results_of(&h, "delegate_parallel");
    assert!(parallel[0].0, "{}", parallel[0].1);
    assert!(!parallel[1].0 && parallel[1].1.contains("at most 10 work at once"));
    // The third knows of the two at work, and is kept out of their files.
    let third = launcher.launch_of(2);
    assert_eq!(third.keep_out, ["a.txt", "b.txt"]);
    assert!(third.goal.contains("Now, at the same time: Change b."));

    let collected = results_of(&h, "delegate_collect");
    assert!(
        !collected[0].0 && collected[0].1.contains("one of job-1, job-3"),
        "{}",
        collected[0].1
    );
    assert!(collected[1].0, "{}", collected[1].1);
    assert!(collected[1].1.contains("Task 1: Change a."));
    assert!(collected[1].1.contains("Task 2: Change b."));
    assert!(collected[2].0, "{}", collected[2].1);
    assert_eq!(results_of(&h, "finish").len(), 1);
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert_eq!(file(&h, name), "finished\n", "{name}");
    }
}

#[test]
fn a_wait_ends_early_for_the_person_and_a_job_can_be_stopped() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let run_dir = state.path().join("run-1");
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Run the long test.", "a.txt")),
            collect(json!({"wait": true})),
            collect(json!({"stop": true})),
            done(),
        ])),
        act: move |request| {
            if request == 2 {
                inbox::push(&run_dir, "is it going well?").unwrap();
            }
        },
    };
    plan_with(&mut h, &launcher, &mut planner, None, false);
    let collected = results_of(&h, "delegate_collect");
    assert!(
        collected[0].1.contains("the person sent you a message"),
        "{}",
        collected[0].1
    );
    let heard = user_texts(&planner.inner, 3).join("\n");
    assert!(heard.contains("is it going well?"), "{heard}");
    assert!(collected[1].1.contains("Executor run 1 ended as stopped"));
    // What it did so far is kept, and stopping it is neither the person's doing nor a
    // failure to look into.
    assert_eq!(file(&h, "a.txt"), "stopped\n");
    assert!(!collected[1].1.contains("The person stopped"));
    let told = h.user_texts_all().join("\n");
    assert!(!told.contains("without finishing"), "{told}");
    assert_eq!(results_of(&h, "finish").len(), 1);
}

#[test]
fn stopping_the_run_stops_its_background_work_and_a_resume_still_has_the_report() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let stop = StopSignal::new();
    let person = stop.clone();
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Run the long test.", "a.txt")),
            collect(json!({"wait": true})),
        ])),
        act: move |request| {
            if request == 2 {
                person.request();
            }
        },
    };
    let report = plan_with(&mut h, &launcher, &mut planner, Some(stop), false);
    assert!(
        matches!(report.outcome, Outcome::Stopped { .. }),
        "{report:?}"
    );
    assert!(launcher.runs.lock().unwrap()[0].asked_to_stop);
    assert_eq!(handoff_outcomes(&h), [Some("stopped".to_string())]);
    assert_eq!(
        h.log.events().last().unwrap().kind,
        EventKind::RunEnded,
        "the run ends after its executors"
    );

    let mut next = script(json!([done(), collect(json!({})), done()]));
    plan_with(&mut h, &launcher, &mut next, None, true);
    assert_eq!(launcher.count(), 1, "nothing was handed out again");
    let finishes = results_of(&h, "finish");
    assert!(
        finishes[0].1.contains("job-1 has ended"),
        "{}",
        finishes[0].1
    );
    let collected = results_of(&h, "delegate_collect");
    let collected = &collected.last().unwrap().1;
    assert!(collected.contains("ended as stopped"), "{collected}");
    assert_eq!(file(&h, "a.txt"), "stopped\n");
}

#[test]
fn a_run_that_ends_by_itself_does_not_leave_background_work_behind() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    // The planner's model gives out while the executor works.
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call("delegate", in_back("Run the long test.", "a.txt")),
    ]));
    let report = plan_with(&mut h, &launcher, &mut planner, None, false);
    assert!(
        matches!(report.outcome, Outcome::ModelFailed { .. }),
        "{report:?}"
    );
    assert!(launcher.runs.lock().unwrap()[0].asked_to_stop);
    assert_eq!(handoff_outcomes(&h), [Some("stopped".to_string())]);
    assert_eq!(file(&h, "a.txt"), "stopped\n");
    assert!(!launcher.launch_of(0).workdir.exists());
}

/// Starts a run that hands two jobs out and is killed while both are at work.
fn killed_at_work(h: &mut Harness, launcher: &HeldLauncher) {
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Change a.", "a.txt")),
            call("delegate", in_back("Change b.", "b.txt")),
            call("read_file", json!({"path": "b.txt"})),
        ])),
        act: |request| assert!(request < 4, "the test kills the planner here"),
    };
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        plan_with(h, launcher, &mut planner, None, false)
    }));
    assert!(killed.is_err());
    assert_eq!(handoff_outcomes(h), [None, None]);
}

#[test]
fn a_killed_planner_takes_its_background_work_up_again() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    killed_at_work(&mut h, &launcher);
    // The kill came before the state was saved: only the log knows of the second.
    let mut record = h.tasks.run("run-1").unwrap().unwrap();
    record.state["jobs"].as_array_mut().unwrap().pop();
    record.state["delegations"].as_array_mut().unwrap().pop();
    h.tasks.save_state("run-1", &record.state).unwrap();
    // The first ended while there was no planner. The second outlived it.
    launcher.end(0, "finished");
    let live = inbox::mark_live(Some(&state.path().join("run-1-x2")));

    let held = launcher.clone();
    let mut live = Some(live);
    let mut planner = Acting {
        inner: script(json!([
            call("delegate_status", json!({})),
            collect(json!({"job": "job-1"})),
            done(),
            collect(json!({"wait": true})),
            done(),
        ])),
        act: move |request| {
            if request == 3 {
                held.end(1, "finished");
                live.take();
            }
        },
    };
    plan_with(&mut h, &launcher, &mut planner, None, true);
    assert_eq!(launcher.count(), 2, "nothing was handed out again");
    let status = &results_of(&h, "delegate_status")[0].1;
    assert!(status.contains("job-1: ended, waiting"), "{status}");
    assert!(status.contains("job-2: still working"), "{status}");
    let finishes = results_of(&h, "finish");
    assert!(finishes[0].1.contains("job-2 is still working"));
    assert_eq!(finishes.len(), 2);
    assert_eq!(file(&h, "a.txt"), "finished\n");
    assert_eq!(file(&h, "b.txt"), "finished\n");
    assert_eq!(
        handoff_outcomes(&h),
        [Some("finished".to_string()), Some("finished".to_string())]
    );
    // What was copied before the kill was not copied again.
    assert_eq!(executor_events(&h, EventKind::RunStarted).len(), 2);
    assert_eq!(executor_events(&h, EventKind::RunEnded).len(), 2);
}

#[test]
fn a_run_resumed_without_executors_ends_its_background_work_and_can_finish() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    killed_at_work(&mut h, &launcher);
    launcher.end(0, "finished");
    let mut alone = script(json!([done()]));
    h.resume(&mut alone, None);
    let told = user_texts(&alone, 0).join("\n");
    assert!(told.contains("job-1 was ended. Its report:"), "{told}");
    assert!(told.contains("Executor run 2 ended as not_ended"), "{told}");
    assert!(!results_of(&h, "finish")[0].1.starts_with("not checked"));
    assert_eq!(file(&h, "a.txt"), "finished\n");
    assert_eq!(file(&h, "b.txt"), "b\n");
}

#[test]
fn what_background_work_showed_counts_only_when_the_files_have_not_changed_since() {
    for changes in [false, true] {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let (held, b) = (launcher.clone(), h.path("b.txt"));
        let mut look = diagnosis();
        look["background"] = json!(true);
        let mut planner = Acting {
            inner: script(json!([
                briefed(&["Fixtures"]),
                call("delegate", look),
                collect(json!({"wait": true})),
                // So the audit has something to go by either way.
                call("read_file", json!({"path": "b.txt"})),
                done(),
                audit([]),
            ])),
            act: move |request| {
                if request == 2 {
                    if changes {
                        std::thread::sleep(Duration::from_millis(20));
                        std::fs::write(&b, "changed meanwhile\n").unwrap();
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    // Shown after the change, but by a copy from before it.
                    let shown = json!({"id": "c2", "name": "shell", "ok": true, "content": "SECOND TEST PASSED"});
                    held.log(0, EventKind::ToolResult, shown);
                    held.let_end(0, 0);
                }
            },
        };
        plan_with(&mut h, &launcher, &mut planner, None, false);
        let asked = planner.inner.requests()[5].messages[0].text();
        assert!(asked.starts_with(finish_audit::AUDIT_MARK), "{asked}");
        for shown in ["LIVE TEST PASSED", "SECOND TEST PASSED"] {
            assert_eq!(!asked.contains(shown), changes, "{shown} in {asked}");
        }
    }
}

/// A handoff that only reports.
fn diagnosis() -> Value {
    json!({
        "task": "Find out why a.txt is read twice.",
        "kind": "outcome",
        "detail": "The log shows two reads.",
        "actions": ["Name the second reader"],
    })
}

#[test]
fn a_diagnosis_for_a_named_step_takes_neither_its_files_nor_its_checks() {
    for background in [false, true] {
        let mut h = Harness::new();
        if !two_files(&h) {
            return;
        }
        let state = tempfile::tempdir().unwrap();
        let launcher = HeldLauncher::new(state.path());
        let held = launcher.clone();
        let mut look = diagnosis();
        look["step"] = json!(1);
        let mut steps = vec![
            call(
                "update_plan",
                json!({"steps": [
                    {"title": "Read once", "owns": ["a.txt", "b.txt"], "checks": [fails_for_now()]},
                    {"title": "Report"},
                ]}),
            ),
            call("delegate", look.clone()),
        ];
        if background {
            look["background"] = json!(true);
            steps[1] = call("delegate", look);
            steps.push(collect(json!({"wait": true})));
        }
        steps.push(done());
        let mut planner = Acting {
            inner: script(Value::Array(steps)),
            act: move |request| {
                if request == 2 && background {
                    held.let_end(0, 0);
                }
            },
        };
        if background {
            plan_with(&mut h, &launcher, &mut planner, None, false);
        } else {
            let mut executor = script(json!([call(
                "finish",
                json!({"summary": "b.txt includes it"})
            )]));
            let mut s = settings();
            s.run_dir = Some(state.path().join("run-1"));
            let services = Services {
                model: &mut planner,
                tools: &h.tools,
                ctx: &h.ctx,
                log: &mut h.log,
                tasks: &mut h.tasks,
                memory: &mut h.memory,
                desktop: None,
                judge: None,
                reflector: None,
                stop: None,
                executor: Some(&mut executor),
                planner: None,
                launcher: Some(&launcher),
            };
            let contract = GoalContract::new("read a.txt once", 20, 600);
            start_run(services, "run-1", contract, &[], s).unwrap();
        }
        // It went out at once: not vague, nor sent back to be split.
        let results = results_of(&h, "delegate");
        assert_eq!(results.len(), 1, "{results:?}");
        assert!(results[0].0, "{}", results[0].1);
        let state = h.tasks.run("run-1").unwrap().unwrap().state;
        let state: RunState = serde_json::from_value(state).unwrap();
        let handed = &state.delegations[0];
        assert!(handed.owns.is_empty(), "{:?}", handed.owns);
        assert!(handed.task.contains(REPORT_ONLY), "{}", handed.task);
        assert!(!handed.task.contains("Your area is"), "{}", handed.task);
        assert!(
            handed
                .task
                .contains("This is part of phase 1 of the planner's plan: Read once.")
        );
        if background {
            let launch = launcher.launch_of(0);
            assert!(launch.checks.is_empty() && launch.owns.is_empty());
            // It wrote a file all the same, which stays out of the working tree.
            let report = &results_of(&h, "delegate_collect")[0].1;
            assert!(
                report.contains("NOT MERGED: it was only to report")
                    && report.contains("stray.txt"),
                "{report}"
            );
            assert!(!h.path("stray.txt").exists());
        } else {
            assert!(h.tasks.tasks("run-1-x1").unwrap().is_empty());
        }
    }
}

/// A check for a phase that fails until its work is done.
fn fails_for_now() -> String {
    path_exists_check("fixed.txt")
}

#[test]
fn a_diagnosis_goes_out_beside_an_edit_without_files_found_for_it() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let held = launcher.clone();
    let mut look = diagnosis();
    look["step"] = json!(1);
    let mut edit = xtask("Change b.", "b.txt");
    edit["step"] = json!(2);
    let mut planner = Acting {
        inner: script(json!([
            call(
                "update_plan",
                json!({"brief": "Fixture files in a test repository, each a few short lines ending in a newline; only the checks read them, and no code depends on their contents.",
                "steps": [
                    {"title": "Read once", "owns": ["a.txt"], "checks": [fails_for_now()]},
                    {"title": "Change b", "owns": ["b.txt"]},
                ]})
            ),
            call(
                "delegate_parallel",
                json!({"tasks": [look, edit], "background": true})
            ),
            collect(json!({"wait": true})),
            done(),
        ])),
        act: move |request| {
            if request == 2 {
                held.let_end(0, 0);
                held.let_end(1, 0);
            }
        },
    };
    plan_with(&mut h, &launcher, &mut planner, None, false);
    let sent = &results_of(&h, "delegate_parallel")[0];
    assert!(sent.0, "{}", sent.1);
    let look = launcher.launch_of(0);
    assert!(look.owns.is_empty() && look.checks.is_empty(), "{look:?}");
    assert!(look.goal.contains(REPORT_ONLY));
    assert!(look.goal.contains("You own no files"), "{}", look.goal);
    assert!(!look.goal.contains("start changing files"));
    assert_eq!(launcher.launch_of(1).owns, ["b.txt"]);
    assert_eq!(file(&h, "b.txt"), "finished\n");
    assert!(!h.path("stray.txt").exists());
}

#[test]
fn a_handoff_that_could_not_be_read_is_corrected_by_its_wrong_fields_alone() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let mut wrong = in_back("Change a.", "a.txt");
    wrong["checks"] = json!({"run": "exit 1"});
    let mut nameless = in_back("", "b.txt");
    nameless.as_object_mut().unwrap().remove("task");
    let mut odd = xtask("Write d.", "d.txt");
    odd["kind"] = json!("debug");
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call("delegate", wrong),
        call("delegate", json!({"checks": ["exit 1"]})),
        // What was missing can be the task itself.
        call("delegate", nameless),
        call("delegate", json!({"task": "Change b."})),
        call(
            "delegate_parallel",
            json!({"tasks": [xtask("Write c.", "c.txt"), odd], "background": true})
        ),
        call(
            "delegate_parallel",
            json!({"tasks": [{}, {"kind": "edit"}]})
        ),
        collect(json!({"job": "job-1", "stop": true})),
        collect(json!({"job": "job-2", "stop": true})),
        collect(json!({"job": "job-3", "stop": true})),
        done(),
    ]));
    plan_with(&mut h, &launcher, &mut planner, None, false);
    let lone = results_of(&h, "delegate");
    assert!(
        !lone[0].0 && lone[0].1.contains("`checks` must be a list"),
        "{}",
        lone[0].1
    );
    assert!(
        lone[0].1.contains("the runtime keeps the rest"),
        "{}",
        lone[0].1
    );
    assert!(lone[1].0, "{}", lone[1].1);
    assert!(!lone[2].0 && lone[2].1.contains("`task` is missing"));
    assert!(lone[3].0, "{}", lone[3].1);
    let side = results_of(&h, "delegate_parallel");
    assert!(
        !side[0].0
            && side[0].1.contains("task 2:")
            && side[0].1.contains("in its place in `tasks`"),
        "{}",
        side[0].1
    );
    assert!(side[1].0, "{}", side[1].1);
    let sent: Vec<(String, Vec<String>, Vec<String>)> = (0..launcher.count())
        .map(|i| launcher.launch_of(i))
        .map(|l| (bare_task(&l.goal).to_string(), l.owns, l.checks))
        .collect();
    let want = |task: &str, owns: &str| {
        (
            task.to_string(),
            vec![owns.to_string()],
            vec!["exit 1".to_string()],
        )
    };
    assert_eq!(
        sent,
        [
            want("Change a.", "a.txt"),
            want("Change b.", "b.txt"),
            want("Write c.", "c.txt"),
            want("Write d.", "d.txt"),
        ]
    );
}

#[test]
fn a_whole_new_handoff_takes_nothing_from_a_refused_one() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    // Refused for having no check, it is sent whole again, now only to report. The
    // files left out on purpose must not come back.
    let mut fix = diagnosis();
    fix["owns"] = json!(["a.txt"]);
    let mut look = diagnosis();
    look["background"] = json!(true);
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call("delegate", fix),
        call("delegate", look),
        collect(json!({"stop": true})),
        done(),
    ]));
    plan_with(&mut h, &launcher, &mut planner, None, false);
    let sent = results_of(&h, "delegate");
    assert!(
        !sent[0].0 && sent[0].1.contains("no `checks`"),
        "{}",
        sent[0].1
    );
    assert!(sent[1].0, "{}", sent[1].1);
    assert!(launcher.launch_of(0).owns.is_empty());
}

#[test]
fn the_background_is_offered_only_where_executors_have_processes_of_their_own() {
    let mut h = Harness::new();
    let mut planner = script(json!([
        call("delegate", in_back("Change a.", "a.txt")),
        done()
    ]));
    let mut executor = script(json!([]));
    h.start_planning(
        &mut planner,
        &mut executor,
        GoalContract::new("a file", 10, 600),
    );
    let refused = &results_of(&h, "delegate")[0];
    assert!(
        !refused.0 && refused.1.contains("cannot work in the background"),
        "{}",
        refused.1
    );
    let offered = |model: &FakeModel| {
        let request = &model.requests()[0];
        let names = tool_names(model, 0);
        let spec = request.tools.iter().find(|t| t.name == DELEGATE_TOOL);
        [
            names.contains(&STATUS_TOOL.to_string()),
            names.contains(&COLLECT_TOOL.to_string()),
            !spec.unwrap().parameters["properties"]["background"].is_null(),
            request.messages[0]
                .text()
                .contains("Work in the background"),
        ]
    };
    assert_eq!(offered(&planner), [false; 4]);

    let mut h = Harness::new();
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let mut planner = script(json!([done()]));
    plan_with(&mut h, &launcher, &mut planner, None, false);
    assert_eq!(offered(&planner), [true; 4]);
}

#[test]
fn a_compaction_keeps_the_open_background_jobs() {
    let mut h = Harness::new();
    if !two_files(&h) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = HeldLauncher::new(state.path());
    let run_dir = state.path().join("run-1");
    let mut planner = Acting {
        inner: script(json!([
            briefed(&["Fixtures"]),
            call("delegate", in_back("Run the long test.", "a.txt")),
            call("read_file", json!({"path": "b.txt"})),
            collect(json!({"stop": true})),
            done(),
        ])),
        act: move |request| {
            if request == 2 {
                inbox::request_compact(&run_dir).unwrap();
            }
        },
    };
    plan_with(&mut h, &launcher, &mut planner, None, false);
    assert_eq!(h.events(EventKind::Compaction).len(), 1);
    let brief = user_texts(&planner.inner, 3).join("\n");
    assert!(
        brief.contains("Your background jobs")
            && brief.contains("job-1: still working")
            && brief.contains("Run the long test."),
        "{brief}"
    );
}

#[test]
fn a_change_to_another_executors_file_is_held_back_instead_of_colliding() {
    let mut h = Harness::new();
    if !git_repo(&h, &[("a.txt", "one\ntwo\n")]) {
        eprintln!("git is not available, skipping");
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "one\nTWO\n"), ("a.txt", "one\n2\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call(
            "delegate_parallel",
            // The second strays into the file the first owns.
            json!({"tasks": [xtask("Upper case it.", "a.txt"), xtask("Make it a digit.", "b.txt")]})
        ),
        call("finish", json!({"summary": "tried"})),
    ]));
    let run_dir = state.path().join("run");
    run_parallel(&mut h, &launcher, &mut planner, &run_dir);
    // The owner's change lands; the stray one is held back with its patch kept, so
    // the two never collide.
    assert_eq!(
        std::fs::read_to_string(h.path("a.txt")).unwrap(),
        "one\nTWO\n"
    );
    let result = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap()
        .clone();
    let content = result["content"].as_str().unwrap();
    assert!(
        content.contains("CROSSWORK, NOT MERGED: it changed files outside its area (b.txt): a.txt"),
        "{content}"
    );
    assert!(!content.contains("could NOT be applied"), "{content}");
    assert!(run_dir.join("run-1-x2-outside.patch").exists());
}

#[test]
fn on_the_desktop_two_delegate_calls_run_one_after_another_never_side_by_side() {
    let mut h = Harness::new();
    let (mut desktop, _fake) = fake_session(h.dir.path());
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        briefed(&["Fill the form", "Save the record"]),
        {"tool_calls": [
            {"name": "delegate", "arguments": passing(xtask("Type the name into the helper's form.", "a.txt"), "a.txt")},
            {"name": "delegate", "arguments": passing(xtask("Press Save in the helper and note it.", "b.txt"), "b.txt")},
        ]},
        call("finish", json!({"summary": "both done"})),
    ]));
    let mut executor = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("finish", json!({"summary": "typed it"})),
        call("write_file", json!({"path": "b.txt", "content": "b"})),
        call("finish", json!({"summary": "saved it"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: Some(&mut desktop),
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: Some(&launcher),
    };
    let mut s = settings();
    s.desktop = Some(desktop_settings());
    start_run(
        services,
        "run-1",
        GoalContract::new("fill and save", 30, 600),
        &[],
        s,
    )
    .unwrap();

    // No executor was started in a process of its own, where it would have no screen.
    assert!(launcher.launched.borrow().is_empty());
    let results = h.events(EventKind::ToolResult);
    assert!(!results.iter().any(|r| r["name"] == "delegate_parallel"));
    let handoffs: Vec<_> = results.iter().filter(|r| r["name"] == "delegate").collect();
    assert_eq!(handoffs.len(), 2);
    assert!(handoffs.iter().all(|r| r["ok"] == true), "{handoffs:?}");
    // The second began only after the first had ended.
    let seq_of = |number: u64, kind: &str| {
        h.log
            .events()
            .iter()
            .find(|e| {
                e.kind == EventKind::Executor
                    && e.data["executor"] == number
                    && e.data["kind"] == kind
            })
            .map(|e| e.seq)
            .unwrap()
    };
    assert!(seq_of(1, "run_ended") < seq_of(2, "run_started"));
    assert!(h.path("a.txt").exists() && h.path("b.txt").exists());
}

#[test]
fn with_checkpoints_on_a_folder_without_git_becomes_a_repository() {
    let mut h = Harness::new();
    // A temp folder may sit inside a repository on some machines.
    if is_git_repo(h.dir.path()) {
        return;
    }
    let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
    let mut s = settings();
    s.git_checkpoints = true;
    h.start(&mut model, GoalContract::new("nothing much", 5, 600), s);
    let made = h
        .events(EventKind::Memory)
        .into_iter()
        .find(|e| e["action"] == "git_init")
        .cloned();
    let Some(made) = made else {
        panic!("no git_init event");
    };
    if made.get("error").is_some() {
        eprintln!("git is not available, skipping: {made}");
        return;
    }
    assert!(is_git_repo(h.dir.path()));

    // Without the setting, a folder is left as it is.
    let mut other = Harness::new();
    let mut model = script(json!([call("finish", json!({"summary": "done"}))]));
    other.start(
        &mut model,
        GoalContract::new("nothing much", 5, 600),
        settings(),
    );
    assert!(!is_git_repo(other.dir.path()));
}

#[test]
fn without_git_parallel_work_initializes_a_repository_and_merges() {
    let mut h = Harness::new();
    // A temp folder may sit inside a repository on some machines.
    if is_git_repo(h.dir.path()) {
        return;
    }
    let state = tempfile::tempdir().unwrap();
    let launcher = FakeLauncher {
        writes: vec![("a.txt", "A\n"), ("b.txt", "B\n")],
        logs: state.path().to_path_buf(),
        launched: Default::default(),
    };
    let mut planner = script(json!([
        briefed(&["Fixtures"]),
        call(
            "delegate_parallel",
            json!({"tasks": [
                xtask("Write a.txt with a shell command.", "a.txt"),
                xtask("Write b.txt with a shell command.", "b.txt"),
            ]})
        ),
        call("finish", json!({"summary": "parallel completed"})),
    ]));
    let report = run_parallel(&mut h, &launcher, &mut planner, &state.path().join("run"));
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    assert!(tool_names(&planner, 0).contains(&"delegate_parallel".to_string()));
    assert_eq!(launcher.launched.borrow().len(), 2);
    assert_eq!(std::fs::read_to_string(h.path("a.txt")).unwrap(), "A\n");
    assert_eq!(std::fs::read_to_string(h.path("b.txt")).unwrap(), "B\n");
    assert!(is_git_repo(h.dir.path()));
    let together = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate_parallel")
        .unwrap()
        .clone();
    assert_eq!(together["ok"], true, "{together}");
}

/// A task whose check passes once `file` exists.
fn passing(mut task: Value, file: &str) -> Value {
    let check = if cfg!(windows) {
        format!("if (Test-Path {file}) {{ exit 0 }} else {{ exit 1 }}")
    } else {
        format!("test -f {file}")
    };
    task["checks"] = json!([check]);
    task
}

/// A precise executor plan for a side by side or delegate task.
fn xtask(task: &str, owns: &str) -> Value {
    json!({"task": task, "owns": [owns], "checks": ["exit 1"],
    "detail": format!("{owns} is one of the fixture files; nothing else reads it but the checks."),
    "actions": [
        format!("In {owns}, write the change this task names on its own line"),
        format!("In {owns}, keep the trailing newline after the last line"),
    ]})
}

/// The planner's phases with a brief, so its handoffs may go out.
fn briefed(phases: &[&str]) -> Value {
    let steps: Vec<Value> = phases.iter().map(|t| json!({"title": t})).collect();
    call(
        "update_plan",
        json!({
            "brief": "Fixture files in a test repository, each a few short lines ending in a newline; only the checks read them, and no code depends on their contents.",
            "steps": steps,
        }),
    )
}

fn executor_events(h: &Harness, kind: EventKind) -> Vec<Value> {
    h.log
        .events()
        .iter()
        .filter_map(crate::delegate::unwrap)
        .map(|(_, e)| e)
        .filter(|e| e.kind == kind)
        .map(|e| e.data)
        .collect()
}

#[test]
fn a_check_that_cannot_pass_is_sent_back_before_the_handoff() {
    let mut h = Harness::new();
    let contract = GoalContract::new("make done.txt", 20, 600);
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Create done.txt.", "checks": ["nosuchprogram_mr --check"]})
        ),
        call("finish", json!({"summary": "gave up"})),
    ]));
    let mut executor = script(json!([]));
    h.start_planning(&mut planner, &mut executor, contract);
    let result = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert_eq!(result["ok"], false);
    let content = result["content"].as_str().unwrap();
    assert!(content.contains("cannot pass as written"), "{content}");
    assert!(content.contains("nosuchprogram_mr"));
    // Nothing was handed out, so the executor never ran.
    assert!(executor.requests().is_empty());
    assert!(executor_events(&h, EventKind::RunStarted).is_empty());
}

#[test]
fn an_executor_asks_the_planner_a_question_and_gets_its_answer() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    let mut planner = script(json!([
        call("delegate", json!({"task": "Create done.txt."})),
        {"text": "Write yes into done.txt."},
        call("finish", json!({"summary": "done.txt is in place"})),
        audit_passes(),
    ]));
    let mut executor = script(json!([
        call("ask_planner", json!({"question": "What goes in done.txt?"})),
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    let report = h.start_planning(&mut planner, &mut executor, contract);
    assert!(
        matches!(report.outcome, Outcome::Verified { .. }),
        "{:?}",
        report.outcome
    );

    // Only the executor has the tool, and its prompt says what it is for.
    assert!(tool_names(&executor, 0).contains(&"ask_planner".to_string()));
    assert!(!tool_names(&planner, 0).contains(&"ask_planner".to_string()));
    assert!(
        executor.requests()[0].messages[0]
            .text()
            .contains("You are the executor")
    );

    // The planner was asked in one message with no tools, and it saw the task. The
    // question streamed, as every model call does, so a long think is not cut off.
    assert!(planner.streamed()[1]);
    let consult = &planner.requests()[1];
    assert!(consult.tools.is_empty());
    assert_eq!(consult.messages.len(), 1);
    let asked = consult.messages[0].text();
    assert!(asked.contains("What goes in done.txt?"));
    assert!(asked.contains("Create done.txt."));

    // The answer is the tool's result, and the log keeps it as advice.
    let result = executor_events(&h, EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "ask_planner")
        .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["asked"], 1);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("Write yes into done.txt.")
    );
    let advice = executor_events(&h, EventKind::Advice);
    assert_eq!(advice.len(), 1);
    assert_eq!(advice[0]["model"], "fake:planner.json");
    assert_eq!(advice[0]["question"], "What goes in done.txt?");

    // The planner's report says a question was asked.
    let answer = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert!(
        answer["content"]
            .as_str()
            .unwrap()
            .contains("asked you 1 question")
    );
}

#[test]
fn an_executor_runs_out_of_questions() {
    let mut h = Harness::new();
    let contract = GoalContract::new("answer questions", 20, 600);
    let mut planner = script(json!([
        call("delegate", json!({"task": "Ask away."})),
        {"text": "one"},
        {"text": "two"},
        {"text": "three"},
        call("finish", json!({"summary": "done"})),
    ]));
    let ask = || call("ask_planner", json!({"question": "and?"}));
    let mut executor = script(json!([
        ask(),
        ask(),
        ask(),
        ask(),
        call("finish", json!({"summary": "asked enough"})),
    ]));
    let report = h.start_planning(&mut planner, &mut executor, contract);
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    let results: Vec<bool> = executor_events(&h, EventKind::ToolResult)
        .iter()
        .filter(|r| r["name"] == "ask_planner")
        .map(|r| r["ok"] == true)
        .collect();
    assert_eq!(results, vec![true, true, true, false]);
    assert_eq!(executor_events(&h, EventKind::Advice).len(), 3);
}

#[test]
fn a_stuck_executor_asks_the_planner_then_hands_the_problem_back() {
    let mut h = Harness::new();
    let contract = GoalContract::new("make the check pass", 300, 600);
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Make the check pass.", "checks": ["exit 1"]})
        ),
        {"text": "Stop rewriting flag.txt: that check can never pass."},
        {"text": "STOP: the check is `exit 1`, which nothing the executor does can pass."},
        call("finish", json!({"summary": "the check cannot pass"})),
    ]));
    let mut steps = Vec::new();
    for _ in 0..100 {
        steps.push(call(
            "write_file",
            json!({"path": "flag.txt", "content": "try"}),
        ));
        steps.push(call("verify", json!({})));
    }
    let mut executor = script(Value::Array(steps));
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.executor_max_steps = Some(200);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let report = start_run(services, "run-1", contract, &[], s).unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );

    // The executor's shorter ladder asks the planner, then stops instead of restarting.
    let rungs: Vec<String> = executor_events(&h, EventKind::Stuck)
        .iter()
        .map(|e| e["rung"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(rungs, vec!["ask_planner", "forbid", "try_another", "stop"]);
    let advice = executor_events(&h, EventKind::Advice);
    assert_eq!(advice.len(), 2);
    assert!(advice[0]["question"].is_null());
    assert!(advice[0]["why"].as_str().unwrap().contains("looks stuck"));
    // The runtime did not end it alone: the planner checked in and said stop.
    assert_eq!(advice[1]["purpose"], "stuck_check_in");
    let check_in = executor_events(&h, EventKind::Memory)
        .into_iter()
        .find(|m| m["action"] == "stuck_check_in")
        .unwrap();
    assert_eq!(check_in["go_on"], false);
    assert_eq!(check_in["by_planner"], true);

    // The advice reached the executor.
    let told = executor
        .requests()
        .iter()
        .flat_map(|r| r.messages.iter())
        .any(|m| m.text().contains("Stop rewriting flag.txt"));
    assert!(told);
    assert_eq!(
        h.tasks.run("run-1-x1").unwrap().unwrap().status,
        RunStatus::Stuck
    );
    let answer = h
        .events(EventKind::ToolResult)
        .into_iter()
        .find(|r| r["name"] == "delegate")
        .unwrap()
        .clone();
    assert!(
        answer["content"]
            .as_str()
            .unwrap()
            .starts_with("Executor run 1 ended as stuck")
    );
}

#[test]
fn a_stuck_executor_goes_on_when_its_planner_checks_in_and_says_so() {
    let mut h = Harness::new();
    let contract = GoalContract::new("make the check pass", 300, 600);
    let mut planner = script(json!([
        call(
            "delegate",
            json!({"task": "Make the check pass.", "checks": ["exit 1"]})
        ),
        {"text": "Look at the check before writing again."},
        {"text": "**CONTINUE 400** Write flag.txt once more with the content `ok`, then verify."},
        {"text": "STOP: it is going in circles."},
        call("finish", json!({"summary": "the check cannot pass"})),
    ]));
    let mut steps = Vec::new();
    for _ in 0..150 {
        steps.push(call(
            "write_file",
            json!({"path": "flag.txt", "content": "try"}),
        ));
        steps.push(call("verify", json!({})));
    }
    let mut executor = script(Value::Array(steps));
    let mut s = settings();
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    s.executor_max_steps = Some(300);
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let report = start_run(services, "run-1", contract, &[], s).unwrap();
    assert!(
        matches!(report.outcome, Outcome::NeedsReview { .. }),
        "{:?}",
        report.outcome
    );
    let rungs: Vec<String> = executor_events(&h, EventKind::Stuck)
        .iter()
        .map(|e| e["rung"].as_str().unwrap().to_string())
        .collect();
    // Where the ladder would have ended it, the planner let it go on; the next time
    // it looked stuck the planner was asked again, and stopped it.
    assert_eq!(
        rungs,
        vec![
            "ask_planner",
            "forbid",
            "try_another",
            "planner_check_in",
            "stop"
        ]
    );
    let check_ins: Vec<Value> = executor_events(&h, EventKind::Memory)
        .into_iter()
        .filter(|m| m["action"] == "stuck_check_in")
        .collect();
    assert_eq!(check_ins.len(), 2);
    assert_eq!(check_ins[0]["go_on"], true);
    assert_eq!(check_ins[0]["by_planner"], true);
    assert_eq!(check_ins[1]["go_on"], false);
    // More steps than it had left raise its limit, and the new limit is saved.
    let added = check_ins[0]["steps"].as_u64().unwrap();
    assert!(added > 0, "{check_ins:?}");
    assert_eq!(check_ins[0]["limit"], 300 + added);
    let stored = h.tasks.run("run-1-x1").unwrap().unwrap().contract;
    assert_eq!(u64::from(stored.max_steps), 300 + added);
    let told = executor
        .requests()
        .iter()
        .flat_map(|r| r.messages.iter())
        .any(|m| {
            m.text().contains("lets you go on")
                && m.text()
                    .contains("Write flag.txt once more with the content `ok`")
        });
    assert!(told);
    assert_eq!(
        h.tasks.run("run-1-x1").unwrap().unwrap().status,
        RunStatus::Stuck
    );
}

#[test]
fn a_check_in_answer_is_read_through_bold_and_casing() {
    assert_eq!(
        read_check_in("**CONTINUE 12** Finish the parser."),
        (Some(true), Some(12), Some("Finish the parser.".into()))
    );
    assert_eq!(read_check_in("## STOP\nIt cannot pass.").0, Some(false));
    assert_eq!(
        read_check_in("Continue: write the tests."),
        (Some(true), None, Some("write the tests.".into()))
    );
    let unclear = read_check_in("It has done 3 of 5 steps.");
    assert_eq!(unclear.0, None);
    assert_eq!(unclear.1, None);
    assert_eq!(unclear.2.as_deref(), Some("It has done 3 of 5 steps."));
}

#[test]
fn a_script_that_drives_the_screen_is_refused_before_it_runs() {
    let mut h = Harness::new();
    std::fs::write(
        h.path("helper.py"),
        "import pyautogui\npyautogui.click(10, 10)\n",
    )
    .unwrap();
    let contract = GoalContract::new("click the button in the app", 40, 600);
    let mut model = script(json!([
        call("shell", json!({"command": "python helper.py"})),
        call(
            "shell",
            json!({"command": "python -c \"from pynput.mouse import Controller\""})
        ),
        call("finish", json!({"summary": "needs the screen"})),
    ]));
    h.start(&mut model, contract, settings());
    let system = model.requests()[0].messages[0].text();
    assert!(
        system.contains("you have no desktop tools here"),
        "{system}"
    );
    let refused: Vec<Value> = h
        .events(EventKind::ToolResult)
        .into_iter()
        .filter(|r| r["name"] == "shell")
        .cloned()
        .collect();
    assert_eq!(refused.len(), 2, "{refused:?}");
    for r in &refused {
        assert_eq!(r["refused"], true, "{r:?}");
        assert!(r["screen_script"].is_string(), "{r:?}");
        let content = r["content"].as_str().unwrap();
        assert!(
            content.contains("never run") && content.contains("no desktop tools"),
            "{content}"
        );
    }
    assert!(
        refused[0]["content"]
            .as_str()
            .unwrap()
            .contains("helper.py")
    );
}

#[test]
fn an_executor_in_a_process_of_its_own_keeps_its_plan() {
    let mut h = Harness::new();
    let task = format!(
        "Make the files.\n\n{}\n1. In a.txt, write a\n2. In b.txt, write b\n3. In c.txt, write c",
        crate::delegate::PLAN_MARKER
    );
    let contract = GoalContract::new(
        crate::delegate::executor_goal(&task, "letters", false),
        30,
        600,
    );
    let mut s = settings();
    s.executor_of = Some(ExecutorOf {
        areas: None,
        run: "planner-run".into(),
        number: 2,
        planner: None,
    });
    let mut model = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "a"})),
        call("mark_step", json!({"steps": [2], "status": "running"})),
        call("write_file", json!({"path": "b.txt", "content": "b"})),
        call("write_file", json!({"path": "c.txt", "content": "c"})),
        call("finish", json!({"summary": "made them"})),
    ]));
    h.start(&mut model, contract, s);
    let tools: Vec<String> = model.requests()[0]
        .tools
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert!(tools.contains(&"mark_step".to_string()), "{tools:?}");
    let statuses = h.plan_statuses();
    eprintln!("{statuses:?}");
    assert_eq!(
        statuses.first().unwrap(),
        &vec!["running", "pending", "pending"]
    );
    assert_eq!(statuses.last().unwrap(), &vec!["done", "done", "done"]);
}

#[test]
fn a_plan_moves_on_when_a_command_changes_the_files_it_names() {
    let mut h = Harness::new();
    std::fs::write(h.path("a.txt"), "a\n").unwrap();
    let task = format!(
        "Make the files.\n\n{}\n1. In a.txt, write A\n2. In b.txt, write B",
        crate::delegate::PLAN_MARKER
    );
    let contract = GoalContract::new(
        crate::delegate::executor_goal(&task, "letters", false),
        30,
        600,
    );
    let mut s = settings();
    s.executor_of = Some(ExecutorOf {
        areas: None,
        run: "planner-run".into(),
        number: 1,
        planner: None,
    });
    // It never marks its plan and never uses the file tools: it works in the shell.
    let mut model = script(json!([
        call("shell", json!({"command": "echo A > a.txt"})),
        call("shell", json!({"command": "echo B > b.txt"})),
        call("finish", json!({"summary": "made them"})),
    ]));
    h.start(&mut model, contract, s);
    let progress: Vec<Vec<String>> = h
        .events(EventKind::Plan)
        .iter()
        .filter(|p| p["why"] == "progress")
        .map(|p| {
            p["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["status"].as_str().unwrap().to_string())
                .collect()
        })
        .collect();
    assert_eq!(
        progress,
        vec![vec!["done", "running"], vec!["done", "done"]],
        "{progress:?}"
    );
}

#[test]
fn a_check_failing_before_the_work_is_not_a_memory_failure() {
    let mut h = Harness::new();
    let mut contract = GoalContract::new("write the file", 40, 600);
    contract.add_command(file_exists_check(), 0);
    let mut model = script(json!([
        call("verify", json!({})),
        call(
            "write_file",
            json!({"path": "done.txt", "content": "done\n"})
        ),
        call("finish", json!({"summary": "wrote it"})),
    ]));
    h.start(&mut model, contract, settings());
    let first = user_texts(&model, 0).join("\n");
    assert!(
        first.contains("not passing yet") && first.contains("expected before the work"),
        "{first}"
    );
    assert!(!first.contains("FAILED"), "{first}");
    // Only the failure after the run started working is reported as a failure; the
    // one before is kept as the check not passing yet.
    let actions: Vec<String> = h
        .events(EventKind::Memory)
        .iter()
        .filter_map(|m| m["action"].as_str())
        .filter(|a| a.starts_with("failure_") || *a == "check_not_passing_yet")
        .map(str::to_string)
        .collect();
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert_eq!(actions[0], "check_not_passing_yet");
    assert!(actions[1].starts_with("failure_"), "{actions:?}");
    let verifications = h.events(EventKind::Verification);
    assert_eq!(verifications[0]["trigger"], "start");
    assert_eq!(verifications[0]["passed"], false);
}

#[test]
fn a_selected_game_injects_its_brief_and_scopes_model_notes_to_the_game() {
    let mut h = Harness::new();
    let hash = "ab".repeat(32);
    let game_id = h
        .memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: Some("x86_64".into()),
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    h.memory
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &hash,
            kind: makingrest_memory::ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: makingrest_memory::ReStatus::Confirmed,
            evidence_id: Some("ev_1"),
            run_id: None,
        })
        .unwrap();
    let mut s = settings();
    s.game_id = Some(game_id.clone());
    let mut model = script(json!([
        call(
            "memory_note",
            json!({"kind": "fact", "text": "Player hp is at +0x10.", "topic": "target"})
        ),
        call("finish", json!({"summary": "noted"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("make an aimbot menu", 5, 60),
        s,
    );
    let first = user_texts(&model, 0).join("\n");
    assert!(first.contains("Game memory: demo (demo.exe)"), "{first}");
    assert!(first.contains("player.hp = +0x10 f32"), "{first}");
    let started = h.events(EventKind::RunStarted);
    assert_eq!(started[0]["game_id"], game_id);
    assert_eq!(started[0]["game"], "demo");
    let injections = h.events(EventKind::Memory);
    let game = injections
        .iter()
        .find(|e| e["action"] == "injected" && e["phase"] == "game")
        .expect("game brief injection event");
    assert_eq!(game["game"], "demo");
    assert_eq!(game["target_hash"], hash);
    assert!(game["tokens"].as_u64().unwrap() <= GAME_BRIEF_TOKENS as u64);
    assert_eq!(game["facts"], 1);

    let records = h.memory.records_for_run("run-1").unwrap();
    let note = records
        .iter()
        .find(|r| r.body.note.contains("Player hp is at"))
        .expect("game note record");
    assert_eq!(note.body.scope, Scope::Game(game_id.clone()));
    assert_eq!(note.game_id.as_deref(), Some(game_id.as_str()));
    assert_eq!(note.target_hash.as_deref(), Some(hash.as_str()));
}

#[test]
fn a_workbench_session_target_injects_the_game_brief_on_the_next_request() {
    let mut h = Harness::new();
    let wb_dir = h.dir.path().join("workbench");
    std::fs::create_dir_all(&wb_dir).unwrap();
    let hash = "cd".repeat(32);
    let mut session = makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
    session.set_binary(makingrest_wbcore::BinaryInfo {
        path: "C:\\Games\\Auto\\auto.exe".into(),
        sha256: hash.clone(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
    });
    session.save(&wb_dir.join("session.json")).unwrap();
    let mut s = settings();
    s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
        workbench_dir: Some(wb_dir),
        ..Default::default()
    });
    let mut model = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "x"})),
        call("finish", json!({"summary": "done"})),
    ]));
    h.start(&mut model, GoalContract::new("update the cheat", 5, 60), s);
    let first = user_texts(&model, 0).join("\n");
    assert!(!first.contains("Game memory:"), "{first}");
    let second = user_texts(&model, 1).join("\n");
    assert!(second.contains("Game memory: auto (auto.exe)"), "{second}");
    let game = h
        .events(EventKind::Memory)
        .into_iter()
        .find(|e| e["action"] == "injected" && e["phase"] == "game")
        .expect("game brief injection event");
    assert_eq!(game["target_hash"], hash);
    assert_eq!(game["game"], "auto");
    let profile = h.memory.find_game("auto").unwrap().unwrap();
    assert_eq!(profile.exe_name, "auto.exe");
}

#[test]
fn a_session_engine_updates_the_profile_without_rewriting_the_system_prompt() {
    let mut h = Harness::new();
    h.tools = h
        .tools
        .with_workbench(&makingrest_wbcore::resolve(&Default::default()));
    let wb_dir = h.dir.path().join("workbench");
    std::fs::create_dir_all(&wb_dir).unwrap();
    let hash = "ce".repeat(32);
    let mut session = makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
    session.set_binary(makingrest_wbcore::BinaryInfo {
        path: "C:\\Games\\Managed\\managed.exe".into(),
        sha256: hash.clone(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
    });
    session.engine = makingrest_wbcore::Fact::inferred(makingrest_wbcore::EngineFamily::DotNet);
    session.anti_cheat =
        makingrest_wbcore::Fact::inferred(makingrest_wbcore::AntiCheatClass::Kernel);
    session.save(&wb_dir.join("session.json")).unwrap();
    let mut s = settings();
    s.workbench = Some(makingrest_wbcore::WorkbenchSettings {
        workbench_dir: Some(wb_dir),
        ..Default::default()
    });
    let mut model = script(json!([
        call("write_file", json!({"path": "a.txt", "content": "x"})),
        call("write_file", json!({"path": "b.txt", "content": "y"})),
        call("finish", json!({"summary": "done"})),
    ]));
    h.start(&mut model, GoalContract::new("update the cheat", 6, 60), s);
    let requests = model.requests();
    let sys0 = requests[0].messages[0].text();
    let sys1 = requests[1].messages[0].text();
    assert_eq!(sys0, sys1, "the system prompt stays byte identical");
    assert!(requests[0].tools.iter().any(|t| t.name == "workbench"));
    for later in &requests[1..] {
        assert_eq!(requests[0].tools, later.tools, "the tool list is stable");
    }
    assert!(
        !sys0.contains("Managed .NET target"),
        "the run started with the unknown fallback: {sys0}"
    );
    let first = user_texts(&model, 0).join("\n");
    assert!(!first.contains("Tool profile update"), "{first}");
    let second = user_texts(&model, 1).join("\n");
    assert!(second.contains("Tool profile update"), "{second}");
    assert!(second.contains("dotnet"), "{second}");
    assert!(second.contains("kernel"), "{second}");
    assert!(second.contains("C#/IL"), "{second}");
    let third = user_texts(&model, 2).join("\n");
    assert_eq!(
        third.matches("Tool profile update").count(),
        1,
        "the note is injected once: {third}"
    );

    let profiles: Vec<Value> = h
        .events(EventKind::Memory)
        .into_iter()
        .filter(|e| e["action"] == "profile")
        .cloned()
        .collect();
    assert_eq!(profiles.len(), 1, "{profiles:?}");
    assert_eq!(profiles[0]["phase"], "profile");
    assert_eq!(profiles[0]["engine"], "dotnet");
    assert_eq!(profiles[0]["anti_cheat"], "kernel");
    assert_eq!(profiles[0]["target_kind"], "dotnet");
    let tools = profiles[0]["re_tools"].as_array().unwrap();
    assert_eq!(tools.len(), 14, "{profiles:?}");
    assert!(profiles[0]["note"].as_str().is_some());
    assert!(profiles[0]["tokens"].as_u64().unwrap() > 0);
}

#[test]
fn a_profile_update_survives_compaction_in_the_carry_block() {
    let mut h = Harness::new();
    let wb_dir = h.dir.path().join("workbench");
    std::fs::create_dir_all(&wb_dir).unwrap();
    let hash = "cf".repeat(32);
    let mut session = makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
    session.set_binary(makingrest_wbcore::BinaryInfo {
        path: "C:\\Games\\Managed\\managed.exe".into(),
        sha256: hash.clone(),
        size: 10,
        arch: Some("x86_64".into()),
        image_base: None,
        pe_timestamp: None,
    });
    session.engine =
        makingrest_wbcore::Fact::inferred(makingrest_wbcore::EngineFamily::UnityIl2Cpp);
    session.save(&wb_dir.join("session.json")).unwrap();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "keep the tool profile";
    let mut steps = vec![call("write_file", json!({"path": "a.txt", "content": "x"}))];
    for _ in 0..6 {
        steps.push(call("read_file", json!({"path": "big.txt"})));
    }
    steps.push(call("finish", json!({"summary": "done"})));
    let mut model = script(Value::Array(steps));
    let mut tight = in_run_dir(&h);
    let base = estimate_request(
        &[
            Message::system(supervised_system_prompt(&h.ctx.workdir)),
            Message::user(goal),
        ],
        &[h.tools.specs(), runtime_specs(false)].concat(),
    );
    tight.compact_at_tokens = base + 3_000;
    tight.workbench = Some(makingrest_wbcore::WorkbenchSettings {
        workbench_dir: Some(wb_dir),
        ..Default::default()
    });
    h.start(&mut model, GoalContract::new(goal, 10, 600), tight);
    assert!(!h.events(EventKind::Compaction).is_empty());
    assert!(!model.requests().is_empty(), "model was called");
    let last = user_texts(&model, model.requests().len() - 1).join("\n");
    assert!(
        last.contains("Tool profile:") && last.contains("Tool profile update"),
        "carry lost the profile note: {last}"
    );
    assert!(last.contains("unity_il2cpp"), "{last}");
}

#[test]
fn memory_search_returns_game_facts_before_records() {
    let mut h = Harness::new();
    let hash = "ef".repeat(32);
    let game_id = h
        .memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: None,
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    h.memory
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &hash,
            kind: makingrest_memory::ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: makingrest_memory::ReStatus::Confirmed,
            evidence_id: Some("ev_9"),
            run_id: None,
        })
        .unwrap();
    let mut s = settings();
    s.game_id = Some(game_id);
    let mut model = script(json!([
        call("memory_search", json!({"query": "Player hp"})),
        call("finish", json!({"summary": "searched"})),
    ]));
    h.start(
        &mut model,
        GoalContract::new("find the hp offset", 5, 60),
        s,
    );
    let result = h.events(EventKind::ToolResult)[0]["content"]
        .as_str()
        .unwrap_or("");
    assert!(result.contains("player.hp = +0x10 f32"), "{result}");
    let pull = h
        .events(EventKind::Memory)
        .into_iter()
        .find(|e| e["action"] == "injected" && e["phase"] == "pull")
        .expect("pull injection event");
    assert!(pull["target_facts"].as_u64().unwrap() >= 1, "{pull}");
}

#[test]
fn a_corrupt_binary_db_is_reported_and_does_not_end_the_run() {
    let mut h = Harness::new();
    let target = ReTarget {
        hash: "e2".repeat(32),
        path: "C:\\Games\\Demo\\demo.exe".into(),
        kind: "pe".into(),
        arch: None,
        size: 10,
    };
    let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
    let db = h.dir.path().join("broken.db");
    std::fs::write(&db, b"not a sqlite database").unwrap();
    let mut s = settings();
    s.game_id = link.game_id;
    s.binary_db = Some(db);
    let mut model = script(json!([
        call("memory_search", json!({"query": "player hp"})),
        call("finish", json!({"summary": "searched"})),
    ]));
    h.start(&mut model, GoalContract::new("draw a bar", 5, 60), s);
    assert_eq!(model.requests().len(), 2, "the run went on");
    let failed: Vec<Value> = h
        .events(EventKind::Memory)
        .into_iter()
        .filter(|e| e["action"] == "game_brief_failed")
        .cloned()
        .collect();
    assert_eq!(failed.len(), 1, "reported once: {failed:?}");
    let error = failed[0]["error"].as_str().unwrap();
    assert!(error.contains("could not open binary DB"), "{error}");
    let result = h.events(EventKind::ToolResult)[0]["content"]
        .as_str()
        .unwrap_or("");
    assert!(
        result.contains("target facts could not be read"),
        "{result}"
    );
}

#[test]
fn an_active_launcher_does_not_hide_the_facts_of_another_module() {
    let mut h = Harness::new();
    let probe = |byte: &str, file: &str| {
        let target = ReTarget {
            hash: byte.repeat(32),
            path: format!("C:\\Games\\Demo\\{file}"),
            kind: "pe".into(),
            arch: None,
            size: 10,
        };
        let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
        link.game_id.unwrap()
    };
    let game_id = probe("e1", "client.dll");
    assert_eq!(probe("e0", "demo.exe"), game_id);
    h.memory
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &"e1".repeat(32),
            kind: makingrest_memory::ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10 f32",
            status: makingrest_memory::ReStatus::Confirmed,
            evidence_id: Some("ev_9"),
            run_id: None,
        })
        .unwrap();
    let mut s = settings();
    s.game_id = Some(game_id);
    let mut model = script(json!([
        call("memory_search", json!({"query": "player hp"})),
        call("finish", json!({"summary": "searched"})),
    ]));
    h.start(&mut model, GoalContract::new("draw a bar", 5, 60), s);
    let started = h.events(EventKind::RunStarted)[0].clone();
    assert_eq!(started["target_hash"], "e0".repeat(32), "the launcher");
    let first = user_texts(&model, 0).join("\n");
    let result = h.events(EventKind::ToolResult)[0]["content"]
        .as_str()
        .unwrap_or("");
    for text in [first.as_str(), result] {
        assert!(text.contains("player.hp = +0x10 f32"), "{text}");
        assert!(text.contains("[client.dll e1e1e1e1]"), "{text}");
    }
}

#[test]
fn audit_reasons_and_saved_handles_survive_three_resets_and_a_resume() {
    const REASON: &str = "the server was never started";
    const HANDLE: &str = "rs_3f9a0c12d4e5";
    let mut h = Harness::new();
    let hash = "fb".repeat(32);
    h.memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: None,
                size: 10,
            },
            Some("run-1"),
        )
        .unwrap();
    let saved = h.path("saved.json");
    fs_write(&saved, "{}");
    h.memory
        .re_record_spill(
            HANDLE,
            &saved.display().to_string(),
            "re_decompile pseudocode Player::Update",
            Some(&hash),
            50_000,
        )
        .unwrap();
    let speed = |h: &Harness, status, evidence| {
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: "Player.speed",
                value: "+0xbad",
                status,
                evidence_id: Some(evidence),
                run_id: Some("run-1"),
            })
            .unwrap();
    };
    speed(&h, makingrest_memory::ReStatus::Confirmed, "ev_1");
    let unproven = || {
        let mut reply = audit([
            json!({"id": 1, "met": true, "evidence": ["C1"]}),
            json!({"id": 2, "met": false, "evidence": [], "why": REASON}),
        ]);
        let mut body: Value = serde_json::from_str(reply["text"].as_str().unwrap()).unwrap();
        body["missing"] = json!(["a changelog entry"]);
        reply["text"] = json!(body.to_string());
        reply
    };
    let reset = call(
        "write_file",
        json!({"path": "rd/compact.request", "content": "1"}),
    );
    let mut contract = server_goal();
    contract.max_steps = 6;
    let mut model = script(json!([
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "done"})),
        unproven(),
        reset,
        reset,
        reset,
        call("read_file", json!({"path": "done.txt"})),
    ]));
    let in_dir = in_run_dir(&h);
    let report = h.start(&mut model, contract, in_dir.clone());
    assert_eq!(report.outcome, Outcome::StepBudgetExhausted);

    // Refuted while the run was stopped.
    speed(&h, makingrest_memory::ReStatus::Refuted, "ev_2");
    let mut next = script(json!([
        unproven(),
        reset,
        call("finish", json!({"summary": "done"})),
        audit_passes(),
    ]));
    let events = h.log.events().to_vec();
    let services = Services {
        model: &mut next,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: None,
        planner: None,
        launcher: None,
    };
    resume_run(services, "run-1", &events, in_dir, Some(20), None).unwrap();

    let resets: Vec<String> = h
        .events(EventKind::Compaction)
        .iter()
        .map(|e| e["messages"].to_string())
        .collect();
    assert_eq!(resets.len(), 4);
    for (i, text) in resets.iter().enumerate() {
        assert!(text.contains(REASON), "reset {i}: {text}");
        assert!(text.contains("a changelog entry"), "reset {i}: {text}");
        assert!(text.contains(HANDLE), "reset {i}: {text}");
        assert!(text.contains("Player::Update"), "reset {i}: {text}");
        // Confirmed before the resume, refuted after it.
        assert_eq!(text.contains("+0xbad"), i < 3, "reset {i}: {text}");
    }
    // The resumed conversation keeps what the last reset carried, without the value.
    let resumed = user_texts(&next, 1).join("\n");
    assert!(resumed.contains(REASON), "{resumed}");
    assert!(resumed.contains(HANDLE), "{resumed}");
    for request in next.requests() {
        for message in &request.messages {
            assert!(!message.text().contains("+0xbad"), "{}", message.text());
        }
    }
    let again = resumed.find(GAME_BRIEF_AGAIN).unwrap();
    assert!(
        resumed[again..].contains("offset player.speed (demo.exe)"),
        "{resumed}"
    );
}

#[test]
fn a_resume_takes_old_game_briefs_out_and_leaves_the_rest_alone() {
    const PASTED: &str = "Game memory: my own notes say +0xbad";
    let mut h = Harness::new();
    let hash = "fc".repeat(32);
    let game_id = h
        .memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: None,
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id;
    let offset = |h: &Harness, key: &str, value: &str, status, evidence: &str| {
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key,
                value,
                status,
                evidence_id: Some(evidence),
                run_id: None,
            })
            .unwrap();
    };
    use makingrest_memory::ReStatus::{Confirmed, Refuted};
    offset(&h, "Player.speed", "+0xbad", Confirmed, "ev_1");
    offset(&h, "Player.hp", "+0x10", Confirmed, "ev_1");
    let mut s = settings();
    s.game_id = game_id;
    let goal = format!("draw a bar\n\n{PASTED}");
    let mut first = script(writes(2));
    h.start(&mut first, GoalContract::new(&goal, 2, 600), s.clone());
    assert!(
        user_texts(&first, 1)
            .join("\n")
            .contains("player.speed = +0xbad")
    );

    let resume = |h: &mut Harness, steps: u32| {
        let mut events = h.log.events().to_vec();
        for (i, event) in events
            .iter_mut()
            .filter(|e| e.kind == EventKind::ModelMessage)
            .enumerate()
        {
            event.data["reasoning"] = json!(thought(&format!("thought {i}")));
        }
        let replayed = replay(&events, &Message::system("")).messages;
        // A new file each time: a write that changes nothing is noted as a failure, and
        // the brief would show that.
        let path = format!("resumed-{steps}.txt");
        let step = call("write_file", json!({"path": path, "content": "x"}));
        let mut model = script(json!([step]));
        let services = Services {
            model: &mut model,
            tools: &h.tools,
            ctx: &h.ctx,
            log: &mut h.log,
            tasks: &mut h.tasks,
            memory: &mut h.memory,
            desktop: None,
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        };
        resume_run(services, "run-1", &events, s.clone(), Some(steps), None).unwrap();
        (replayed, model.requests()[0].messages.clone())
    };
    let briefs = |h: &Harness| {
        h.events(EventKind::Memory)
            .iter()
            .filter(|e| e["phase"] == "game")
            .count()
    };

    offset(&h, "Player.speed", "+0xbad", Refuted, "ev_2");
    let mut shown = 0;
    // Each resume reads the log again, which has the old brief to the end.
    for session in 0..3 {
        if session == 2 {
            offset(&h, "Player.hp", "+0x10", Refuted, "ev_3");
            offset(&h, "Player.mana", "+0x20", Confirmed, "ev_3");
        }
        let (replayed, sent) = resume(&mut h, 3 + session);
        assert!(replayed.iter().any(|m| m.text().contains("= +0xbad")));
        for (old, new) in replayed.iter().zip(&sent).skip(1) {
            let brief = old.text().contains("Game memory: demo");
            assert!(old == new || brief, "{old:?}\n{new:?}");
            assert_eq!(old.role, new.role);
        }
        assert!(sent.iter().any(|m| m.reasoning.is_some()));
        assert!(sent[1].text().contains(PASTED), "the person's words stay");
        let rest: Vec<String> = sent[2..].iter().map(Message::text).collect();
        let rest = rest.join("\n");
        assert!(!rest.contains("+0xbad"), "{rest}");
        assert_eq!(rest.matches("Game memory: demo").count(), 1, "{rest}");
        assert_eq!(rest.contains("player.hp = +0x10"), session < 2, "{rest}");
        assert_eq!(rest.contains("player.mana = +0x20"), session == 2);
        // A brief that still holds is not shown a second time.
        let now = briefs(&h);
        assert_eq!(now > shown, session != 1, "session {session}");
        shown = now;
    }
}

/// A model that thinks before every reply, so a test can see the reasoning come back.
struct Thinker(FakeModel);

impl ModelProvider for Thinker {
    fn name(&self) -> &str {
        "thinker"
    }

    fn capabilities(&self) -> makingrest_models::Capabilities {
        self.0.capabilities()
    }

    fn complete(
        &mut self,
        request: &ModelRequest,
    ) -> Result<makingrest_models::ModelResponse, makingrest_models::ModelError> {
        let mut response = self.0.complete(request)?;
        let count = self.0.requests().len();
        response.message = response
            .message
            .with_reasoning(thought(&format!("thought {count}")));
        Ok(response)
    }
}

/// Two games and a second module of the first, each with one offset of its own.
struct Targets {
    demo: String,
    settings: SupervisorSettings,
}

const DEMO: (&str, &str, &str) = ("d1", "C:\\Games\\Demo\\demo.exe", "+0xd1aa");
const ENGINE: (&str, &str, &str) = ("d2", "C:\\Games\\Demo\\engine.dll", "+0xd2aa");
const OTHER: (&str, &str, &str) = ("c1", "C:\\Games\\Other\\other.exe", "+0xc1aa");

fn seed_targets(h: &Harness) -> Targets {
    let mut games = Vec::new();
    for (byte, path, value) in [OTHER, DEMO, ENGINE] {
        let target = ReTarget {
            hash: byte.repeat(32),
            path: path.into(),
            kind: "pe".into(),
            arch: None,
            size: 10,
        };
        let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
        games.push(link.game_id.unwrap());
        h.memory
            .re_note_fact(&makingrest_memory::NewFact {
                target_hash: &target.hash,
                kind: makingrest_memory::ReFactKind::Offset,
                key: &format!("Mod{byte}.hp"),
                value,
                status: makingrest_memory::ReStatus::Confirmed,
                evidence_id: Some("ev_1"),
                run_id: None,
            })
            .unwrap();
    }
    assert_eq!(games[1], games[2], "two modules of one game");
    assert_ne!(games[0], games[1]);
    let mut settings = in_run_dir(h);
    settings.game_id = Some(games[2].clone());
    settings.workbench = Some(makingrest_wbcore::WorkbenchSettings {
        workbench_dir: Some(h.path("wb")),
        ..Default::default()
    });
    Targets {
        demo: games[2].clone(),
        settings,
    }
}

/// A tool call that opens a target in the workbench session, as the workbench would.
fn opens((byte, path, _): (&str, &str, &str)) -> Value {
    let mut session = makingrest_wbcore::WorkbenchSession::new(makingrest_wbcore::Mode::External);
    session.set_binary(makingrest_wbcore::BinaryInfo {
        path: path.into(),
        sha256: byte.repeat(32),
        size: 10,
        arch: None,
        image_base: None,
        pe_timestamp: None,
    });
    let content = serde_json::to_string(&session).unwrap();
    call(
        "write_file",
        json!({"path": "wb/session.json", "content": content}),
    )
}

fn write(path: &str) -> Value {
    call("write_file", json!({"path": path, "content": "x"}))
}

/// Whether a message has game memory the runtime put there.
fn has_brief(message: &Message) -> bool {
    let text = message.text();
    message.role == Role::User
        && !text.contains(PASTED_MEMORY)
        && (text.contains("Game memory: ") || text.starts_with(CARRY_HEADER))
}

const PASTED_MEMORY: &str = "Game memory: my own notes say +0xd1aa";

/// The text of every message with game memory in a request, and a check that nothing
/// else changed since the request before it, reasoning included.
fn game_memory_in(model: &Thinker, request: usize) -> String {
    let requests = model.0.requests();
    let (before, now) = (&requests[request - 1].messages, &requests[request].messages);
    assert!(now.len() > before.len(), "no reset between the two");
    for (old, new) in before.iter().zip(now) {
        assert!(old == new || has_brief(old), "{old:?}\n{new:?}");
        assert_eq!(old.role, new.role);
    }
    let replies = now.iter().filter(|m| m.role == Role::Assistant);
    assert!(replies.clone().count() > 0);
    assert!(replies.clone().all(|m| m.reasoning.is_some()));
    let texts: Vec<String> = now
        .iter()
        .filter(|m| has_brief(m))
        .map(Message::text)
        .collect();
    texts.join("\n\n")
}

#[test]
fn switching_games_mid_run_swaps_the_game_brief() {
    for compacted in [false, true] {
        let mut h = Harness::new();
        let targets = seed_targets(&h);
        let reset = call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"}),
        );
        let mut model = Thinker(script(json!([
            if compacted { reset } else { write("a.txt") },
            person_says("m1", PASTED_MEMORY),
            write("b.txt"),
            opens(OTHER),
            write("c.txt"),
            call("finish", json!({"summary": "done"})),
        ])));
        let goal = GoalContract::new("draw a bar", 8, 600);
        h.start(&mut model, goal, targets.settings);
        assert_eq!(
            h.events(EventKind::Compaction).len(),
            usize::from(compacted)
        );

        let before = game_memory_in(&model, 3);
        assert!(before.contains("Game memory: demo"), "{before}");
        assert!(before.contains(DEMO.2) && before.contains(ENGINE.2));
        // The request right after the switch, and the one after that.
        for request in [4, 5] {
            let now = game_memory_in(&model, request);
            assert!(!now.contains("Game memory: demo"), "{now}");
            assert!(!now.contains(DEMO.2) && !now.contains(ENGINE.2), "{now}");
            assert!(now.contains("Game memory: other (other.exe)"), "{now}");
            assert!(now.contains(OTHER.2), "{now}");
            let said = user_texts(&model.0, request).join("\n");
            assert!(said.contains(PASTED_MEMORY), "the person's words stay");
        }
        let shown: Vec<&Value> = h
            .events(EventKind::Memory)
            .into_iter()
            .filter(|e| e["phase"] == "game")
            .collect();
        assert_eq!(shown.last().unwrap()["game"], "other");
        assert_ne!(shown.last().unwrap()["game_id"], json!(targets.demo));
    }
}

#[cfg(windows)]
#[test]
fn sequential_workbench_calls_carry_the_game_active_at_each_call() {
    let probe = || call("workbench", json!({"command": "target probe"}));
    for has_game in [true, false] {
        let mut h = Harness::new();
        let Targets { demo, mut settings } = seed_targets(&h);
        let profile = makingrest_wbcore::resolve(&Default::default());
        h.tools = h.tools.with_workbench(&profile);
        let helper = h.path("fake-wb.bat");
        std::fs::write(&helper, "@echo off\r\necho game=[%MAKINGREST_GAME_ID%]\r\n").unwrap();
        h.ctx.workbench = Some(makingrest_tools::workbench::context_for(
            helper,
            h.path("state"),
            h.path("wb"),
            None,
            profile,
        ));
        // The run's own context is never the source of the id.
        h.ctx.game_id = Some("stale".into());
        let (replies, expected) = if has_game {
            let other = h.memory.game_for_target(&OTHER.0.repeat(32)).unwrap();
            (
                json!([probe(), opens(OTHER), probe()]),
                vec![demo, other.unwrap().id],
            )
        } else {
            settings.game_id = None;
            settings.workbench = None;
            (json!([probe()]), vec![String::new()])
        };
        let mut replies = replies.as_array().unwrap().clone();
        replies.push(call("finish", json!({"summary": "done"})));
        let goal = GoalContract::new("draw a bar", 8, 600);
        h.start(&mut script(Value::Array(replies)), goal, settings);
        let seen: Vec<String> = h
            .events(EventKind::ToolResult)
            .into_iter()
            .filter(|e| e["name"] == "workbench")
            .map(|e| e["content"].as_str().unwrap().trim().to_string())
            .collect();
        let expected: Vec<String> = expected.iter().map(|id| format!("game=[{id}]")).collect();
        assert_eq!(seen, expected);
    }
}

#[test]
fn switching_modules_mid_run_puts_the_active_one_first_and_keeps_the_others() {
    for compacted in [false, true] {
        let mut h = Harness::new();
        let targets = seed_targets(&h);
        let reset = call(
            "write_file",
            json!({"path": "rd/compact.request", "content": "1"}),
        );
        let mut both = opens(ENGINE);
        let back = opens(DEMO)["tool_calls"][0].clone();
        both["tool_calls"].as_array_mut().unwrap().push(back);
        let mut model = Thinker(script(json!([
            opens(DEMO),
            if compacted { reset } else { write("a.txt") },
            write("b.txt"),
            opens(ENGINE),
            opens(DEMO),
            // There and back within one step.
            both,
            call("finish", json!({"summary": "done"})),
        ])));
        let goal = GoalContract::new("draw a bar", 9, 600);
        h.start(&mut model, goal, targets.settings);
        for (request, active, second) in [
            (3, DEMO, ENGINE),
            (4, ENGINE, DEMO),
            (5, DEMO, ENGINE),
            (6, DEMO, ENGINE),
        ] {
            let now = game_memory_in(&model, request);
            let brief = |hash: &str| format!("target sha256:{}", hash.repeat(6));
            assert!(now.contains(&brief(active.0)), "{request}: {now}");
            assert!(!now.contains(&brief(second.0)), "{request}: {now}");
            // Every copy has both modules, the active one first.
            let copies = now.matches("Game memory: demo").count();
            assert!(copies >= 1, "{now}");
            assert!(copies <= 1 + usize::from(compacted), "{request}: {now}");
            for copy in now.split("Game memory: demo").skip(1) {
                let first = copy.find(active.2).expect("the active module");
                let other = copy.find(second.2).expect("the other module");
                assert!(first < other, "{request}: {copy}");
            }
        }
    }
}

#[test]
fn a_target_an_executor_opens_swaps_the_planner_s_brief_at_once() {
    let mut h = Harness::new();
    let mut s = seed_targets(&h).settings;
    s.model_spec = Some("fake:planner.json".into());
    s.executor_spec = Some("fake:executor.json".into());
    let mut planner = plan_and_delegate();
    let mut executor = script(json!([
        opens(OTHER),
        call("write_file", json!({"path": "done.txt", "content": "yes"})),
        call("finish", json!({"summary": "wrote done.txt"})),
    ]));
    let services = Services {
        model: &mut planner,
        tools: &h.tools,
        ctx: &h.ctx,
        log: &mut h.log,
        tasks: &mut h.tasks,
        memory: &mut h.memory,
        desktop: None,
        judge: None,
        reflector: None,
        stop: None,
        executor: Some(&mut executor),
        planner: None,
        launcher: None,
    };
    let mut contract = GoalContract::new("create done.txt", 20, 600);
    contract.add_command(file_exists_check(), 0);
    start_run(services, "run-1", contract, &[], s).unwrap();
    let memory = |request: usize| {
        let messages = &planner.requests()[request].messages;
        let texts = messages.iter().filter(|m| has_brief(m)).map(Message::text);
        texts.collect::<Vec<_>>().join("\n")
    };
    assert!(memory(1).contains(DEMO.2), "{}", memory(1));
    // The first request after the handoff.
    assert!(memory(2).contains(OTHER.2), "{}", memory(2));
    assert!(!memory(2).contains(DEMO.2), "{}", memory(2));
}

#[test]
fn a_new_target_whose_brief_fails_does_not_leave_the_old_one() {
    let mut h = Harness::new();
    let mut targets = seed_targets(&h);
    targets.settings.binary_db = Some(h.path("broken.db"));
    // With a run directory and no config it would reach the official RestMemory.
    targets.settings.run_dir = None;
    let mut model = Thinker(script(json!([
        call(
            "write_file",
            json!({"path": "broken.db", "content": "not a database"})
        ),
        opens(OTHER),
        write("a.txt"),
        write("b.txt"),
        call("finish", json!({"summary": "done"})),
    ])));
    let goal = GoalContract::new("draw a bar", 8, 600);
    h.start(&mut model, goal, targets.settings);
    assert!(game_memory_in(&model, 1).contains(DEMO.2));
    for request in [2, 3, 4] {
        assert_eq!(game_memory_in(&model, request), "");
    }
    let failed = h
        .events(EventKind::Memory)
        .iter()
        .filter(|e| e["action"] == "game_brief_failed")
        .count();
    assert_eq!(failed, 1, "reported once");
}

#[test]
fn the_time_a_run_was_stopped_is_not_counted_when_its_brief_changed() {
    let mut h = Harness::new();
    let hash = "fd".repeat(32);
    let target = ReTarget {
        hash: hash.clone(),
        path: "C:\\Games\\Demo\\demo.exe".into(),
        kind: "pe".into(),
        arch: None,
        size: 10,
    };
    let link = h.memory.re_upsert_target_linked(&target, None).unwrap();
    let mut s = settings();
    s.game_id = link.game_id;
    let mut model = script(writes(1));
    h.start(&mut model, GoalContract::new("go", 1, 600), s.clone());
    h.memory
        .re_note_fact(&makingrest_memory::NewFact {
            target_hash: &hash,
            kind: makingrest_memory::ReFactKind::Offset,
            key: "Player.hp",
            value: "+0x10",
            status: makingrest_memory::ReStatus::Confirmed,
            evidence_id: Some("ev_1"),
            run_id: None,
        })
        .unwrap();
    let mut model = script(writes(1));
    h.try_resume(&mut model, s).unwrap();
    let events = h.log.events();
    let resumed = events
        .iter()
        .position(|e| e.kind == EventKind::RunResumed)
        .unwrap();
    let shown = events
        .iter()
        .rposition(|e| e.data["phase"] == "game")
        .unwrap();
    assert!(resumed < shown, "{resumed} {shown}");
}

#[test]
fn the_game_brief_survives_compaction_in_the_carry_block() {
    let mut h = Harness::new();
    let hash = "fa".repeat(32);
    let game_id = h
        .memory
        .re_upsert_target_linked(
            &ReTarget {
                hash: hash.clone(),
                path: "C:\\Games\\Demo\\demo.exe".into(),
                kind: "pe".into(),
                arch: None,
                size: 10,
            },
            None,
        )
        .unwrap()
        .game_id
        .unwrap();
    let filler: String = (0..800).map(|i| format!("filler line {i}\n")).collect();
    fs_write(&h.path("big.txt"), &filler);
    let goal = "keep the game memory";
    let mut steps = Vec::new();
    for _ in 0..6 {
        steps.push(call("read_file", json!({"path": "big.txt"})));
    }
    steps.push(call("finish", json!({"summary": "done"})));
    let mut model = script(Value::Array(steps));
    let mut tight = in_run_dir(&h);
    let base = estimate_request(
        &[
            Message::system(supervised_system_prompt(&h.ctx.workdir)),
            Message::user(goal),
        ],
        &[h.tools.specs(), runtime_specs(false)].concat(),
    );
    tight.compact_at_tokens = base + 1_000;
    tight.game_id = Some(game_id);
    h.start(&mut model, GoalContract::new(goal, 8, 600), tight);
    assert!(!h.events(EventKind::Compaction).is_empty());
    let last = user_texts(&model, model.requests().len() - 1).join("\n");
    assert!(
        last.contains("Game memory: demo (demo.exe)"),
        "carry or compaction lost the brief: {last}"
    );
}
