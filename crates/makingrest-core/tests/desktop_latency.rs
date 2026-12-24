//! A fixed menu task on a scripted game window, run through the whole supervisor, to
//! measure what desktop work costs: model turns, time, captures, waits, and text reads,
//! and whether each request starts with the one before it, which prompt caches need.
//!
//! The model is a script, so turns here are the turns a policy takes, not a claim about
//! what a real model chooses. Looking costs a fixed, made up time on every run.
//!
//! `cargo test --release -p makingrest-core --test desktop_latency -- --ignored --nocapture --test-threads 1`

#![cfg(feature = "agent")]

use makingrest_control::{
    Action, Approval, Capture, CaptureTarget, ControlError, Desktop, Frame, Monitor, MonitorChoice,
    Rect, Scope, StopSignal, TextLine, TreeLimits, UiNode, WindowInfo,
};
use makingrest_core::desktop::{DesktopSession, DesktopSettings};
use makingrest_core::stuck::StuckConfig;
use makingrest_core::{
    EventKind, InMemoryEventLog, MemoryCapture, Services, SupervisorSettings, start_run,
};
use makingrest_goal::{GoalContract, TaskStore};
use makingrest_memory::SqliteStore;
use makingrest_models::{
    Anthropic, Capabilities, FakeModel, ModelError, ModelProvider, ModelRequest, ModelResponse,
    OpenAiCompatible, ProviderKind, ProviderSettings, Reasoning, ReasoningFormat,
};
use makingrest_tools::{ToolContext, Toolbox};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

const WINDOW: Rect = Rect {
    x: 0,
    y: 0,
    width: 1280,
    height: 800,
};
const CAPTURE_COST: Duration = Duration::from_millis(12);
const TREE_COST: Duration = Duration::from_millis(12);
/// Reading text costs this much for a whole window and in proportion for a part.
const READ_COST: Duration = Duration::from_millis(40);
const LOADING: Duration = Duration::from_millis(1500);
/// How long the game's background moves once it is joined.
const MOVES: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Scene {
    Title,
    Servers,
    Game,
    Menu,
    Aim,
    Done,
}

#[derive(Default, Clone, Copy, Debug)]
struct Counts {
    captures: u32,
    reads: u32,
    read_pixels: u64,
    trees: u32,
}

struct Game {
    scene: Scene,
    /// Loading shows only a ring of small dots with one lit, as many apps do.
    spinner: bool,
    tree_cost: Duration,
    /// Whether a tree read stops when the caller cannot wait longer, as on Windows.
    tree_stops: bool,
    /// The scene loading ends in, and when it does.
    next: Option<(Scene, Instant)>,
    moving_until: Option<Instant>,
    clicks: u32,
    counts: Counts,
}

#[derive(Clone)]
struct ScriptedDesktop(Rc<RefCell<Game>>);

impl ScriptedDesktop {
    fn new() -> Self {
        Self(Rc::new(RefCell::new(Game {
            scene: Scene::Title,
            spinner: false,
            tree_cost: TREE_COST,
            tree_stops: false,
            next: None,
            moving_until: None,
            clicks: 0,
            counts: Counts::default(),
        })))
    }

    fn lines(scene: Scene) -> &'static [(&'static str, i32, i32)] {
        match scene {
            Scene::Title => &[("PLAY", 100, 200)],
            Scene::Servers => &[("JOIN", 900, 600)],
            Scene::Game => &[("READY", 600, 740)],
            Scene::Menu => &[("AIMBOT", 200, 300)],
            Scene::Aim => &[("AIMBOT", 200, 300), ("ENABLE", 500, 350)],
            Scene::Done => &[("AIMBOT", 200, 300), ("ENABLED", 500, 350)],
        }
    }

    fn place(line: &(&str, i32, i32)) -> Rect {
        Rect::new(line.1, line.2, 160, 32)
    }

    fn ink(text: &str) -> [u8; 4] {
        let sum = text
            .bytes()
            .fold(7u32, |s, b| (s * 31 + u32::from(b)) % 9973);
        [200, (sum % 251) as u8, (sum / 251) as u8, 255]
    }

    fn now(&self) -> Game {
        let mut g = self.0.borrow_mut();
        if let Some((scene, at)) = g.next
            && Instant::now() >= at
        {
            g.scene = scene;
            g.next = None;
            if scene == Scene::Game {
                g.moving_until = Some(at + MOVES);
            }
        }
        Game {
            scene: g.scene,
            spinner: g.spinner,
            tree_cost: g.tree_cost,
            tree_stops: g.tree_stops,
            next: g.next,
            moving_until: g.moving_until,
            clicks: g.clicks,
            counts: g.counts,
        }
    }

    fn draw(&self) -> Frame {
        let g = self.now();
        let mut frame = Frame::solid(WINDOW.width, WINDOW.height, [24, 26, 32, 255]);
        // Something small that every click changes, as a cursor or a log line does.
        frame.fill(
            Rect::new(8 * (g.clicks as i32 % 100), 4, 8, 8),
            [90, 200, 90, 255],
        );
        let moves = g.moving_until.is_some_and(|until| Instant::now() < until);
        if g.next.is_some() || moves {
            let at = (g.counts.captures % 8) as i32;
            if g.spinner && g.next.is_some() {
                const RING: [(i32, i32); 8] = [
                    (0, -20),
                    (14, -14),
                    (20, 0),
                    (14, 14),
                    (0, 20),
                    (-14, 14),
                    (-20, 0),
                    (-14, -14),
                ];
                for (i, (x, y)) in RING.into_iter().enumerate() {
                    let lit = if i as i32 == at { 255 } else { 70 };
                    frame.fill(Rect::new(640 + x, 500 + y, 6, 6), [lit, lit, lit, 255]);
                }
            } else {
                frame.fill(Rect::new(at * 160, 430, 160, 100), [240, 240, 240, 255]);
            }
        }
        if g.next.is_none() {
            for line in Self::lines(g.scene) {
                frame.fill(Self::place(line), Self::ink(line.0));
            }
        }
        frame
    }
}

impl Desktop for ScriptedDesktop {
    fn backend(&self) -> &str {
        "scripted"
    }

    fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
        Ok(vec![Monitor {
            index: 0,
            name: "S1".into(),
            friendly_name: "Scripted".into(),
            id: "s1".into(),
            bounds: WINDOW,
            work_area: WINDOW,
            scale: 1.0,
            primary: true,
        }])
    }

    fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
        Ok(vec![WindowInfo {
            id: 1,
            title: "Game".into(),
            process_id: 11,
            process_name: "game.exe".into(),
            bounds: WINDOW,
            minimized: false,
            foreground: true,
            owner: None,
        }])
    }

    fn window_at(&mut self, _: i32, _: i32) -> Result<Option<u64>, ControlError> {
        Ok(Some(1))
    }

    fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
        Ok(Some(1))
    }

    fn focus(&mut self, _: u64) -> Result<(), ControlError> {
        Ok(())
    }

    fn capture(&mut self, _: &CaptureTarget) -> Result<Capture, ControlError> {
        std::thread::sleep(CAPTURE_COST);
        self.0.borrow_mut().counts.captures += 1;
        Ok(Capture {
            frame: self.draw(),
            area: WINDOW,
            method: "scripted".into(),
        })
    }

    fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
        let scene = self.now().scene;
        let mut g = self.0.borrow_mut();
        match action {
            Action::Click { x, y, .. } => {
                g.clicks += 1;
                let hit = Self::lines(scene)
                    .iter()
                    .find(|l| Self::place(l).contains(*x, *y))
                    .map(|l| l.0);
                if g.next.is_none() {
                    let at = Instant::now() + LOADING;
                    match (scene, hit) {
                        (Scene::Title, Some("PLAY")) => g.next = Some((Scene::Servers, at)),
                        (Scene::Servers, Some("JOIN")) => g.next = Some((Scene::Game, at)),
                        (Scene::Menu, Some("AIMBOT")) => g.scene = Scene::Aim,
                        (Scene::Aim, Some("ENABLE")) => g.scene = Scene::Done,
                        _ => {}
                    }
                }
            }
            Action::Key { .. } if g.scene == Scene::Game => g.scene = Scene::Menu,
            _ => {}
        }
        Ok(())
    }

    fn ui_tree(&mut self, _: u64, _: TreeLimits) -> Result<UiNode, ControlError> {
        let cost = self.0.borrow().tree_cost;
        std::thread::sleep(cost);
        self.0.borrow_mut().counts.trees += 1;
        Ok(UiNode {
            role: "window".into(),
            name: "Game".into(),
            bounds: Some(WINDOW),
            enabled: true,
            ..UiNode::default()
        })
    }

    fn ui_tree_within(
        &mut self,
        window: u64,
        limits: TreeLimits,
        time: Duration,
    ) -> Result<UiNode, ControlError> {
        let (cost, stops) = (self.0.borrow().tree_cost, self.0.borrow().tree_stops);
        if !stops {
            return self.ui_tree(window, limits);
        }
        // The window itself is all this app has, so a read cut short gives as much.
        self.0.borrow_mut().tree_cost = cost.min(time);
        let tree = self.ui_tree(window, limits);
        self.0.borrow_mut().tree_cost = cost;
        tree
    }

    fn read_text(&mut self, frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
        let pixels = u64::from(frame.width) * u64::from(frame.height);
        let whole = u64::from(WINDOW.width) * u64::from(WINDOW.height);
        std::thread::sleep(READ_COST.mul_f64(pixels as f64 / whole as f64));
        {
            let mut g = self.0.borrow_mut();
            g.counts.reads += 1;
            g.counts.read_pixels += pixels;
        }
        let mut found = Vec::new();
        for text in ["PLAY", "JOIN", "READY", "AIMBOT", "ENABLE", "ENABLED"] {
            let ink = Self::ink(text);
            let mut bounds: Option<Rect> = None;
            for y in (0..frame.height).step_by(2) {
                for x in (0..frame.width).step_by(4) {
                    if frame.pixel(x, y) == Some(ink) {
                        let dot = Rect::new(x as i32, y as i32, 4, 2);
                        bounds = Some(bounds.map_or(dot, |b| b.union(&dot)));
                    }
                }
            }
            if let Some(bounds) = bounds {
                found.push(TextLine {
                    text: text.into(),
                    bounds,
                });
            }
        }
        Ok(found)
    }

    fn close_window(&mut self, _: u64) -> Result<(), ControlError> {
        Ok(())
    }
}

/// One request as the two adapters would send it.
struct Sent {
    at: Instant,
    counts: Counts,
    openai: Value,
    claude: Value,
    new_image: bool,
}

/// Plays a script with reasoning on every reply, as reasoning models do, and keeps what
/// each request would be on the wire.
struct Recorder {
    script: FakeModel,
    openai: OpenAiCompatible,
    claude: Anthropic,
    game: ScriptedDesktop,
    sent: Vec<Sent>,
    replied: Vec<Instant>,
}

impl ModelProvider for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }

    fn capabilities(&self) -> Capabilities {
        self.script.capabilities()
    }

    fn require_tool_calls(&mut self, on: bool) {
        self.openai.require_tool_calls(on);
        self.claude.require_tool_calls(on);
    }

    fn complete(&mut self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let at = Instant::now();
        self.sent.push(Sent {
            at,
            counts: self.game.0.borrow().counts,
            openai: self.openai.request_body(request),
            claude: self.claude.request_body(request),
            new_image: request.messages.last().is_some_and(|m| m.has_images()),
        });
        let turn = self.sent.len();
        let reply = self.script.complete(request);
        self.replied.push(Instant::now());
        reply.map(|mut r| {
            r.message = r.message.with_reasoning(Some(Reasoning {
                format: ReasoningFormat::OpenAiCompat,
                text: Some(format!("thought {turn}")),
                blocks: vec![json!({"type": "reasoning.text", "text": format!("thought {turn}")})],
            }));
            r
        })
    }
}

/// How much of the request before is the start of this one: messages that are the same,
/// messages there were, and whether everything outside the messages is the same.
fn shared(before: &Value, now: &Value) -> (usize, usize, bool) {
    let list = |v: &Value| v["messages"].as_array().cloned().unwrap_or_default();
    let rest = |v: &Value| {
        let mut v = v.clone();
        v["messages"] = Value::Null;
        v
    };
    let (a, b) = (list(before), list(now));
    let same = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    (same, a.len(), rest(before) == rest(now))
}

/// The size of a message in tokens, about: a picture counts as 1,075, which is what the
/// recorded runs were charged for one.
fn tokens(message: &Value) -> usize {
    let mut chars = 0;
    let mut pictures = 0;
    let mut walk = vec![message];
    while let Some(v) = walk.pop() {
        match v {
            Value::String(s) if s.len() > 4_000 && !s.contains(' ') => pictures += 1,
            Value::String(s) => chars += s.len(),
            Value::Array(a) => walk.extend(a),
            Value::Object(o) => walk.extend(o.values()),
            _ => {}
        }
    }
    chars / 4 + pictures * 1075
}

fn run(name: &str, steps: Value) -> (Recorder, ScriptedDesktop) {
    run_on(ScriptedDesktop::new(), name, steps)
}

fn run_on(game: ScriptedDesktop, name: &str, steps: Value) -> (Recorder, ScriptedDesktop) {
    let dir = tempfile::tempdir().unwrap();
    let scope = DesktopSettings::new(Scope {
        approvals: vec![Approval::Title("game".into())],
        allow_control: true,
        monitor: MonitorChoice::All,
    });
    let mut desktop = DesktopSession::new(
        Box::new(game.clone()),
        scope.clone(),
        StopSignal::new(),
        dir.path().join("screens"),
        dir.path(),
        true,
    );
    let settings = |kind| ProviderSettings::new("bench", kind, "http://127.0.0.1:9").with_key("x");
    let mut claude = settings(ProviderKind::Anthropic);
    claude.prompt_cache = true;
    let mut model = Recorder {
        script: FakeModel::from_json(&steps.to_string())
            .unwrap()
            .forgetful(),
        openai: OpenAiCompatible::new("m", settings(ProviderKind::OpenAiCompat)),
        claude: Anthropic::new("m", claude),
        game: game.clone(),
        sent: Vec::new(),
        replied: Vec::new(),
    };
    let mut contract = GoalContract::new("turn on the aimbot in the game's menu", 200, 600);
    contract.add_command("exit 1", 0);
    let tools = Toolbox::standard();
    let ctx = ToolContext::new(dir.path().to_path_buf());
    let mut log = InMemoryEventLog::new();
    let mut tasks = TaskStore::in_memory().unwrap();
    let mut memory = SqliteStore::in_memory().unwrap();
    let report = start_run(
        Services {
            model: &mut model,
            tools: &tools,
            ctx: &ctx,
            log: &mut log,
            tasks: &mut tasks,
            memory: &mut memory,
            desktop: Some(&mut desktop),
            judge: None,
            reflector: None,
            stop: None,
            executor: None,
            planner: None,
            launcher: None,
        },
        "run-1",
        contract,
        &[],
        SupervisorSettings {
            project: "bench".into(),
            project_id: None,
            memory: MemoryCapture::default(),
            compact_at_tokens: 256_000,
            disk: Default::default(),
            verify_timeout_secs: 60,
            git_checkpoints: false,
            model_spec: None,
            shell_timeout_secs: 60,
            desktop: Some(scope),
            judge_spec: None,
            context_window: None,
            research: false,
            executor_spec: None,
            executor_max_steps: None,
            executor_of: None,
            stuck: StuckConfig::default(),
            run_dir: None,
            workbench: None,
            game_id: None,
            game_dir: None,
            binary_db: None,
        },
    );
    // The script ends without a finish, which ends the run.
    assert!(report.is_ok());
    let results: Vec<Value> = log
        .events()
        .iter()
        .filter(|e| e.kind == EventKind::ToolResult)
        .map(|e| e.data.clone())
        .collect();
    println!("\n== {name}");
    let mut total = Duration::ZERO;
    for i in 0..model.sent.len().saturating_sub(1) {
        // From one reply to the next request: everything but the model.
        let took = model.sent[i + 1].at - model.replied[i];
        total += took;
        let (a, b) = (model.sent[i].counts, model.sent[i + 1].counts);
        let result = results.get(i);
        let said = result
            .and_then(|r| r["content"].as_str())
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(70)
            .collect::<String>();
        println!(
            "turn {:>2} {:<16} {:>6} ms  captures {:>3}  reads {:>2} ({:>4.1} windows)  trees {:>2}  ok {}  {said}",
            i + 1,
            result.and_then(|r| r["name"].as_str()).unwrap_or("?"),
            took.as_millis(),
            b.captures - a.captures,
            b.reads - a.reads,
            (b.read_pixels - a.read_pixels) as f64
                / (f64::from(WINDOW.width) * f64::from(WINDOW.height)),
            b.trees - a.trees,
            result.is_some_and(|r| r["ok"] == true),
        );
    }
    let last = model.sent.last().unwrap().counts;
    println!(
        "TOTAL turns {}  action time {} ms  captures {}  reads {}  trees {}  ended at {:?}",
        model.sent.len() - 1,
        total.as_millis(),
        last.captures,
        last.reads,
        last.trees,
        game.now().scene,
    );
    (model, game)
}

fn call(name: &str, arguments: Value) -> Value {
    json!({"tool_calls": [{"name": name, "arguments": arguments}]})
}

fn one(tool: &str, arguments: Value) -> Value {
    call(
        "desktop_batch",
        json!({"actions": [{"tool": tool, "arguments": arguments}]}),
    )
}

/// What the recorded runs did: act, wait, and look again, with batches of one.
fn habits() -> Value {
    let look = || call("screenshot", json!({}));
    json!([
        look(),
        call("click", json!({"x": 150, "y": 215})),
        call("wait_for_screen", json!({})),
        look(),
        call("click", json!({"x": 950, "y": 615})),
        call("wait_for_screen", json!({})),
        look(),
        one("press_key", json!({"keys": "insert"})),
        look(),
        one("click", json!({"x": 250, "y": 315})),
        look(),
        one("click", json!({"x": 550, "y": 365})),
        look(),
    ])
}

/// What the tools now teach: batches that wait for what each step brings up.
fn taught() -> Value {
    let step = |tool: &str, arguments: Value| json!({"tool": tool, "arguments": arguments});
    json!([
        call("screenshot", json!({})),
        call(
            "desktop_batch",
            json!({"actions": [
                step("click", json!({"x": 150, "y": 215})),
                step("wait_for_screen", json!({"text": "JOIN"})),
                step("click", json!({"x": 950, "y": 615})),
                step("wait_for_screen", json!({"text": "READY"})),
            ]})
        ),
        call(
            "desktop_batch",
            json!({"actions": [
                step("press_key", json!({"keys": "insert"})),
                step("wait_for_screen", json!({"text": "AIMBOT"})),
                step("click", json!({"x": 250, "y": 315})),
                step("wait_for_screen", json!({"text": "ENABLE"})),
                step("click", json!({"x": 550, "y": 365})),
                step("wait_for_screen", json!({"text": "ENABLED"})),
            ]})
        ),
    ])
}

#[test]
#[ignore = "a benchmark"]
fn menu_task_with_the_recorded_habits() {
    let (_, game) = run("menu task, recorded habits", habits());
    assert_eq!(game.now().scene, Scene::Done);
}

#[test]
#[ignore = "a benchmark"]
fn menu_task_as_the_tools_teach() {
    let (_, game) = run("menu task, batches with waits", taught());
    assert_eq!(game.now().scene, Scene::Done);
}

#[test]
#[ignore = "a benchmark"]
fn still_clicks_and_missed_waits() {
    let still = |i| call("click", json!({"x": 700 + 3 * i, "y": 700}));
    let mut steps = vec![call("screenshot", json!({}))];
    steps.extend((0..5).map(still));
    for timeout in [300, 1000, 3000] {
        steps.push(call(
            "wait_for_screen",
            json!({"text": "NEVER", "timeout_ms": timeout}),
        ));
    }
    run(
        "still clicks, then waits for a text that never comes",
        json!(steps),
    );
}

/// Waits that miss while the window keeps moving, the case that ran to 80.9 seconds.
#[test]
#[ignore = "a benchmark"]
fn missed_waits_on_a_moving_window() {
    let mut steps = vec![
        call("screenshot", json!({})),
        call("click", json!({"x": 150, "y": 215})),
        call("wait_for_screen", json!({})),
        call("click", json!({"x": 950, "y": 615})),
        call("wait_for_screen", json!({})),
    ];
    for timeout in [300, 1000, 3000] {
        steps.push(call("wait_for_screen", json!({"timeout_ms": timeout})));
        steps.push(call(
            "wait_for_screen",
            json!({"text": "NEVER", "timeout_ms": timeout}),
        ));
    }
    run("missed waits on a moving window", json!(steps));
}

/// A window with a small spinner is not still, though little of it changes.
#[test]
#[ignore = "a benchmark"]
fn a_small_spinner() {
    let game = ScriptedDesktop::new();
    game.0.borrow_mut().spinner = true;
    let steps = json!([
        call("screenshot", json!({})),
        call("click", json!({"x": 150, "y": 215})),
        call("wait_for_screen", json!({})),
        call("wait_for_screen", json!({"text": "JOIN"})),
    ]);
    run_on(game, "a loading spinner of 1.5 seconds", steps);
}

/// An app that does not answer takes a second to read, which a wait has to fit in.
#[test]
#[ignore = "a benchmark"]
fn missed_waits_on_a_window_that_does_not_answer() {
    slow_to_answer("missed waits, each tree read taking a second", false);
}

/// The same with a backend that stops reading when it is told to.
#[test]
#[ignore = "a benchmark"]
fn missed_waits_on_a_window_whose_tree_read_can_stop() {
    slow_to_answer("missed waits, tree reads of a second that can stop", true);
}

fn slow_to_answer(name: &str, stops: bool) {
    let game = ScriptedDesktop::new();
    game.0.borrow_mut().tree_cost = Duration::from_millis(1000);
    game.0.borrow_mut().tree_stops = stops;
    let waits = [300, 1000, 3000].map(|ms| {
        call(
            "wait_for_screen",
            json!({"text": "NEVER", "timeout_ms": ms}),
        )
    });
    run_on(game, name, json!(waits));
}

#[test]
#[ignore = "a benchmark"]
fn request_prefixes_over_a_long_desktop_run() {
    // Each click moves something, and every reply shows the window.
    let steps: Vec<Value> = (0..32)
        .map(|i| call("click", json!({"x": 500 + 9 * i, "y": 640 + i})))
        .collect();
    let mut all = vec![call("screenshot", json!({}))];
    all.extend(steps);
    let (model, _) = run("prefixes", json!(all));
    for (which, body) in [
        (
            "openai",
            (|s: &Sent| s.openai.clone()) as fn(&Sent) -> Value,
        ),
        ("claude", |s: &Sent| s.claude.clone()),
    ] {
        println!("\n-- {which}: messages kept from the request before, and tokens to read again");
        let (mut reread, mut whole) = (0, 0);
        for (i, pair) in model.sent.windows(2).enumerate() {
            let (before, now) = (body(&pair[0]), body(&pair[1]));
            let (same, had, rest) = shared(&before, &now);
            let list = now["messages"].as_array().unwrap();
            let fixed = tokens(&now["tools"]) + tokens(&now["system"]);
            let all: usize = list.iter().map(tokens).sum::<usize>() + fixed;
            let kept: usize = list[..same].iter().map(tokens).sum::<usize>() + fixed;
            reread += all - kept;
            whole += all;
            println!(
                "request {:>2}: {same}/{had} kept, rest same {rest}, new image {}, {} of {all} tokens new or changed",
                i + 2,
                pair[1].new_image,
                all - kept,
            );
        }
        println!(
            "{which}: {:.1}% of all prompt tokens could come from a cache",
            100.0 * (whole - reread) as f64 / whole as f64
        );
    }
}
