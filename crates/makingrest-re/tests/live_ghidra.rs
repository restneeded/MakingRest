//! Live Ghidra smoke test: persistent project reuse, the function index, batch xrefs,
//! and decompilation. Skipped unless asked for, since it needs the bundled Ghidra/JDK:
//!
//! ```text
//! cargo test -p makingrest-re --test live_ghidra -- --ignored --nocapture
//! ```

use makingrest_re::backends::AnalysisTools;
use makingrest_re::{Analysis, DecompileRequest, DirectAnalysis, DotnetAnalysis, TraceRequest};
use makingrest_static::ghidra::GhidraSession;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn never() -> bool {
    false
}

/// Checks these at the same time, as most of each is a wait for Ghidra. How many of those run
/// together is up to the limit in `makingrest-static`.
fn at_once<T: Send>(items: impl IntoIterator<Item = T>, check: impl Fn(T) + Sync) {
    let check = &check;
    std::thread::scope(|scope| {
        for item in items {
            scope.spawn(move || check(item));
        }
    });
}

fn payload_tools() -> Option<(AnalysisTools, PathBuf)> {
    let payload = makingrest_payload::Payload::discover().ok()?;
    let mut tools = AnalysisTools::detect(None);
    // It would answer for these x64 files before Ghidra.
    tools.restdecomp = None;
    let repo_scripts =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../payload/ghidra_scripts/makingrest");
    if repo_scripts.is_dir() {
        tools.script_dir = Some(repo_scripts);
    }
    tools.ghidra.as_ref()?;
    Some((tools, payload.payload_dir().to_path_buf()))
}

#[test]
#[ignore = "needs the bundled Ghidra and JDK in the installed payload"]
fn ghidra_cache_index_xrefs_and_decompile_reuse_one_project() {
    let Some((tools, _payload_dir)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let system = std::env::var_os("SystemRoot").map(PathBuf::from);
    let binary = system
        .map(|r| r.join("System32").join("version.dll"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/re-toolpack/bin/game.dll")
        });
    // Not a fixed folder, which another run of these tests would delete.
    let dir = tempfile::Builder::new()
        .prefix("makingrest-live-ghidra-")
        .tempdir()
        .unwrap();
    let cache = dir.path().join("cache");
    let tool = tools.ghidra_tool().expect("ghidra tool");
    eprintln!("ghidra headless: {}", tool.headless.display());
    eprintln!("scripts: {}", tool.script_dir.display());
    eprintln!("binary: {}", binary.display());
    eprintln!("cache: {}", cache.display());
    let session = Arc::new(GhidraSession::new(
        tool,
        &cache,
        Duration::from_secs(300),
        Duration::from_secs(120),
        Duration::from_secs(180),
    ));

    let index = session.ensure_index(&binary).unwrap_or_else(|e| {
        let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
        let log = cache.join("ghidra-v2").join(sha).join("ghidra.log");
        eprintln!("{e:?}");
        if let Ok(text) = std::fs::read_to_string(&log) {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(80);
            eprintln!("--- ghidra.log tail ---\n{}", lines[start..].join("\n"));
        }
        panic!("ensure_index failed");
    });
    assert!(!index.functions.is_empty(), "index has functions");
    let names: Vec<&str> = index
        .functions
        .iter()
        .filter(|f| !f.name.starts_with("FUN_") && !f.name.starts_with("LAB_"))
        .take(8)
        .map(|f| f.name.as_str())
        .collect();
    eprintln!(
        "index: {} functions, {} named; sample {names:?}",
        index.functions.len(),
        index
            .functions
            .iter()
            .filter(|f| !f.name.starts_with("FUN_"))
            .count()
    );
    let again = session.ensure_index(&binary).expect("index again");
    assert_eq!(again.functions.len(), index.functions.len());
    assert_eq!(session.counters().analysis_runs, 1, "one import");
    assert_eq!(session.counters().cache_hits, 1, "second index reads disk");

    // Prefer a real export so decompilation has a named target.
    let pe = makingrest_static::PeFile::open(&binary).unwrap();
    let export = pe
        .export_details()
        .into_iter()
        .find(|e| e.forwarder.is_none() && e.rva != 0)
        .expect("an export");
    eprintln!("decompiling {} at {:#x}", export.name, export.rva);
    let func = session
        .decompile(&binary, export.rva as u64)
        .expect("decompile");
    assert!(
        func.pseudo_c
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty()),
        "pseudocode non-empty for {}",
        export.name
    );
    eprintln!(
        "pseudocode bytes: {}",
        func.pseudo_c.as_ref().unwrap().len()
    );
    let mut expected_cache_hits = 1;
    if func.end_rva.is_some_and(|end| end > export.rva as u64 + 1) {
        let interior = session
            .decompile(&binary, export.rva as u64 + 1)
            .expect("interior address uses containing function cache");
        assert_eq!(interior.entry_rva, func.entry_rva);
        expected_cache_hits += 1;
        assert_eq!(
            session.counters().cache_hits,
            expected_cache_hits,
            "interior address shares the entry cache"
        );
    }
    let func2 = session
        .decompile(&binary, export.rva as u64)
        .expect("cached decompile");
    assert_eq!(func2.name, func.name);
    expected_cache_hits += 1;
    assert_eq!(
        session.counters().cache_hits,
        expected_cache_hits,
        "per-function cache"
    );

    let xrefs = session.xrefs(&binary, &[export.rva as u64]).expect("xrefs");
    eprintln!("xrefs rows: {}", xrefs.len());

    // Several targets in one run, through the real batch launcher.
    let targets: Vec<u64> = pe
        .export_details()
        .into_iter()
        .filter(|e| e.forwarder.is_none() && e.rva != 0 && e.rva != export.rva)
        .map(|e| e.rva as u64)
        .take(2)
        .collect();
    assert_eq!(targets.len(), 2);
    let batch = session.xrefs(&binary, &targets).expect("batch xrefs");
    for target in &targets {
        assert!(batch.iter().any(|r| r.to_rva == *target), "{batch:?}");
    }
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let work = cache.join("ghidra-v2").join(sha);
    assert!(!work.join(format!("{:#x}", targets[1])).exists());

    // Trace and router paths through DirectAnalysis.
    let ghidra = makingrest_re::GhidraAnalysis::new(session.clone());
    let dotnet = DotnetAnalysis::new(tools.dnspy.clone(), &cache, Duration::from_secs(60));
    let engine = DirectAnalysis::with_parts(tools.clone(), Some(ghidra), dotnet);
    let graph = engine
        .trace(
            &TraceRequest {
                path: binary.clone(),
                mode: "call_graph".into(),
                start: Some(format!("{:#x}", export.rva)),
                direction: Some("callees".into()),
                depth: Some(1),
                ..TraceRequest::default()
            },
            &never,
        )
        .expect("call graph");
    eprintln!(
        "call graph keys: {}",
        graph["nodes"].as_array().map_or(0, Vec::len)
    );
    let feature = engine
        .trace(
            &TraceRequest {
                path: binary.clone(),
                mode: "feature".into(),
                query: Some(export.name.clone()),
                ..TraceRequest::default()
            },
            &never,
        )
        .expect("feature");
    assert!(
        !feature["matches"].as_array().unwrap().is_empty(),
        "{feature}"
    );
    let pseudo = engine
        .decompile(
            &DecompileRequest {
                path: binary.clone(),
                address: Some(pe.image_base + export.rva as u64),
                function: None,
                view: "pseudocode".into(),
                limit: None,
            },
            &never,
        )
        .expect("decompile via engine");
    assert!(pseudo["pseudocode"].as_str().is_some_and(|s| !s.is_empty()));
    let callers = engine
        .decompile(
            &DecompileRequest {
                path: binary.clone(),
                address: Some(export.rva as u64),
                function: None,
                view: "callers".into(),
                limit: None,
            },
            &never,
        )
        .expect("callers");
    eprintln!("callers: {}", callers["count"]);
    let counters = engine.counters();
    eprintln!("counters: {counters:?}");
    assert!(counters.cache_hits >= 2);
    let _ = json!({});
}

/// Builds `fixtures/rtti.cpp`, a stripped C++ module, with the bundled clang.
fn build_rtti_fixture(payload: &Path, out: &Path) {
    let clang = payload.join("toolchains/llvm/bin/clang++.exe");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rtti.cpp");
    let built = std::process::Command::new(&clang)
        .args(["--target=x86_64-pc-windows-msvc", "-O2", "-frtti"])
        .args(["-fno-exceptions", "-nostdlib", "-shared", "-fuse-ld=lld"])
        .args(["-Xlinker", "/entry:_DllMainCRTStartup"])
        .args(["-Xlinker", "/opt:noicf", "-o"])
        .arg(out)
        .arg(&source)
        .output()
        .unwrap_or_else(|e| panic!("{}: {e}", clang.display()));
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn rtti_gives_virtual_methods_their_class_in_index_and_pseudocode() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    // Ghidra refuses a project under a folder whose name starts with a dot.
    let dir = tempfile::Builder::new()
        .prefix("makingrest-rtti-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("rtti.dll");
    build_rtti_fixture(&payload, &binary);
    let session = Arc::new(GhidraSession::new(
        tools.ghidra_tool().expect("ghidra tool"),
        dir.path().join("cache"),
        Duration::from_secs(300),
        Duration::from_secs(120),
        Duration::from_secs(180),
    ));
    let index = session.ensure_index(&binary).expect("index");
    let names: Vec<&str> = index.functions.iter().map(|f| f.name.as_str()).collect();
    // Without the RTTI pass every one of these is `FUN_<address>`. `Player` inherits
    // slot 1, so it stays with `Entity`, and its `Listener` table is 0x18 bytes in.
    for method in [
        "Entity::vfunc_0",
        "Entity::vfunc_1",
        "Entity::vfunc_2",
        "Listener::vfunc_0",
        "Player::vfunc_0",
        "Player::vfunc_2",
        "Player::vfunc_0_at_0x18",
    ] {
        assert!(names.contains(&method), "{method} in {names:?}");
    }
    assert!(!names.contains(&"Player::vfunc_1"), "{names:?}");
    assert!(!names.iter().any(|n| n.starts_with("FUN_")), "{names:?}");

    let engine = DirectAnalysis::with_parts(
        tools.clone(),
        Some(makingrest_re::GhidraAnalysis::new(session.clone())),
        DotnetAnalysis::new(None, dir.path(), Duration::from_secs(1)),
    );
    let pseudocode = |function: &str| {
        let out = engine
            .decompile(
                &DecompileRequest {
                    path: binary.clone(),
                    address: None,
                    function: Some(function.into()),
                    view: "pseudocode".into(),
                    limit: None,
                },
                &never,
            )
            .unwrap_or_else(|e| panic!("{function}: {e}"));
        assert_eq!(out["function"], function, "{out}");
        let code = out["pseudocode"].as_str().unwrap().to_string();
        eprintln!("{code}");
        assert!(!code.contains("FUN_"), "{code}");
        assert!(!code.contains("undefined"), "{code}");
        code
    };
    let damage = pseudocode("Player::vfunc_0");
    assert!(damage.contains("Player::vfunc_0(Player *this,"), "{damage}");
    assert!(
        damage.contains("Entity::vfunc_0((Entity *)this,"),
        "{damage}"
    );
    // `this` would be wrong here: the pointer is to the `Listener` inside a `Player`.
    let event = pseudocode("Player::vfunc_0_at_0x18");
    assert!(!event.contains("Player *this"), "{event}");
    assert!(event.contains("ADJ(base_0x18)->field_0x"), "{event}");
    let frame = pseudocode("RunFrame");
    assert!(frame.contains("PTR_Player_vftable_"), "{frame}");
    assert!(frame.contains("PTR_Listener_vftable_"), "{frame}");
}

/// One build of `fixtures/objects.cpp` and what its ABI makes of the classes in it.
struct ObjectBuild {
    target: &'static str,
    compile: &'static [&'static str],
    /// The linker is started directly, since the payload has no library for these targets.
    link: &'static [&'static str],
    file: &'static str,
    /// Where `Player` keeps its `Listener`.
    listener: &'static str,
    /// Fields of `Entity`: health and armor.
    health: &'static str,
    armor: &'static str,
    /// The field `Player` adds.
    score: &'static str,
}

const ELF: &[&str] = &["-fPIC", "-fvisibility=hidden"];

const OBJECT_BUILDS: [ObjectBuild; 6] = [
    ObjectBuild {
        target: "i686-pc-windows-msvc",
        compile: &[],
        link: &[
            "-flavor",
            "link",
            "/dll",
            "/entry:_DllMainCRTStartup@12",
            "/opt:noicf",
            "/safeseh:no",
        ],
        file: "msvc32.dll",
        listener: "0x28",
        health: "0x10",
        armor: "0x14",
        score: "0x30",
    },
    ObjectBuild {
        target: "x86_64-pc-windows-msvc",
        compile: &[],
        link: &[
            "-flavor",
            "link",
            "/dll",
            "/entry:_DllMainCRTStartup",
            "/opt:noicf",
        ],
        file: "msvc64.dll",
        listener: "0x28",
        health: "0x10",
        armor: "0x14",
        score: "0x38",
    },
    ObjectBuild {
        target: "x86_64-unknown-linux-gnu",
        compile: ELF,
        link: &["-flavor", "gnu", "-m", "elf_x86_64", "-shared", "-s"],
        file: "elf64.so",
        listener: "0x28",
        health: "0x10",
        armor: "0x14",
        score: "0x34",
    },
    // The C++ runtime is another library, so only relocations name its vtables.
    ObjectBuild {
        target: "x86_64-unknown-linux-gnu",
        compile: &["-fPIC", "-fvisibility=hidden", "-DDYNAMIC_RUNTIME"],
        link: &["-flavor", "gnu", "-m", "elf_x86_64", "-shared", "-s"],
        file: "elf64-dynamic.so",
        listener: "0x28",
        health: "0x10",
        armor: "0x14",
        score: "0x34",
    },
    // Passes `this` on the stack.
    ObjectBuild {
        target: "i686-unknown-linux-gnu",
        compile: ELF,
        link: &["-flavor", "gnu", "-m", "elf_i386", "-shared", "-s"],
        file: "elf32.so",
        listener: "0x20",
        health: "0xc",
        armor: "0x10",
        score: "0x28",
    },
    ObjectBuild {
        target: "i686-w64-mingw32",
        compile: &[],
        link: &[
            "-flavor",
            "gnu",
            "-m",
            "i386pe",
            "-shared",
            "-s",
            "-e",
            "__DllMainCRTStartup@12",
        ],
        // GCC's rules put `Listener` in the padding at the end of `Entity`.
        file: "mingw32.dll",
        listener: "0x24",
        health: "0x10",
        armor: "0x14",
        score: "0x2c",
    },
];

fn run_tool(command: &mut std::process::Command) {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}"));
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl ObjectBuild {
    fn build(&self, payload: &Path, dir: &Path) -> PathBuf {
        // Linked in twice, for two unrelated classes with one name.
        let units = [("first.o", None), ("second.o", Some("-DSECOND_UNIT"))];
        self.build_from(payload, dir, "objects.cpp", &units)
    }

    fn build_from(
        &self,
        payload: &Path,
        dir: &Path,
        source: &str,
        units: &[(&str, Option<&str>)],
    ) -> PathBuf {
        let bin = payload.join("toolchains/llvm/bin");
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(source);
        let out = dir.join(self.file);
        let mut link = std::process::Command::new(bin.join("lld-link.exe"));
        link.args(self.link);
        if self.link[1] == "link" {
            link.arg(format!("/out:{}", out.display()));
        } else {
            link.arg("-o").arg(&out);
        }
        for (unit, define) in units {
            let object = dir.join(unit);
            run_tool(
                std::process::Command::new(bin.join("clang++.exe"))
                    .arg(format!("--target={}", self.target))
                    .args(["-c", "-O2", "-frtti", "-fno-exceptions", "-std=c++17"])
                    .args(self.compile)
                    .args(define)
                    .arg("-o")
                    .arg(&object)
                    .arg(&source),
            );
            link.arg(object);
        }
        run_tool(&mut link);
        out
    }

    fn check(&self, tools: &AnalysisTools, payload: &Path) {
        eprintln!("--- {} ---", self.file);
        let dir = tempfile::Builder::new()
            .prefix("makingrest-objects-")
            .tempdir()
            .unwrap();
        let binary = self.build(payload, dir.path());
        let timeout = Duration::from_secs(300);
        let session = GhidraSession::new(
            tools.ghidra_tool().expect("ghidra tool"),
            dir.path().join("cache"),
            timeout,
            timeout,
            timeout,
        );
        let index = session.ensure_index(&binary).expect("index");
        let names: Vec<&str> = index.functions.iter().map(|f| f.name.as_str()).collect();
        let event = format!("Game::Player::vfunc_0_at_{}", self.listener);
        for method in [
            "Game::Entity::vfunc_0",
            "Game::Entity::vfunc_1",
            "Game::Entity::vfunc_2",
            "Game::Listener::vfunc_0",
            "Game::Player::vfunc_0",
            "Game::Player::vfunc_2",
            "Game::Monster::vfunc_0",
            &event,
        ] {
            assert!(names.contains(&method), "{method} in {names:?}");
        }
        // Two classes have this name, so neither gets anything.
        assert!(!names.iter().any(|n| n.contains("Widget::")), "{names:?}");

        let code = |name: &str| {
            let rva = index.by_name(name).expect(name).entry_rva;
            let code = session.decompile(&binary, rva).unwrap().pseudo_c.unwrap();
            eprintln!("{code}");
            code
        };
        let field = |offset: &str| format!("this->field_{offset}");

        let damage = code("Game::Entity::vfunc_0");
        assert!(damage.contains("(Entity *this,int param_"), "{damage}");
        assert!(damage.contains(&field(self.health)), "{damage}");
        assert!(damage.contains(&field(self.armor)), "{damage}");
        assert!(!damage.contains("*(int *)("), "{damage}");

        // A float argument, which 32-bit Windows analysis used to lose `this` over.
        let moved = code("Game::Entity::vfunc_2");
        assert!(moved.contains("(Entity *this,float param_"), "{moved}");

        let player = code("Game::Player::vfunc_0");
        assert!(player.contains("(Player *this,"), "{player}");
        assert!(player.contains(&field(self.score)), "{player}");
        assert!(
            player.contains("Entity::vfunc_0((Entity *)this,"),
            "{player}"
        );
        // A class derived from `Player` may override this one.
        assert!(player.contains("this->vftable->vfunc_1)(this,"), "{player}");

        // The pointer is to the `Listener` inside a `Player`, and fields count from its start.
        let event = code(&event);
        assert!(!event.contains("Player *this"), "{event}");
        assert!(
            event.contains(&format!("ADJ(base_{})", self.listener)),
            "{event}"
        );

        // Returned through a hidden pointer. The Itanium ABI passes that one first.
        let bounds = code("Game::Entity::vfunc_3");
        if self.target.ends_with("msvc") {
            assert!(bounds.contains("(Entity *this,"), "{bounds}");
        } else if self.file == "elf32.so" {
            assert!(!bounds.contains("Entity *this"), "{bounds}");
        } else {
            assert!(bounds.contains(" *result,Entity *this,"), "{bounds}");
        }
        self.check_objects(&index);

        // Whichever object is picked, `Think` is the one of `Entity`, but `TakeDamage` is not.
        // One of the objects only gets its table from its constructor, at run time.
        for caller in ["RunFrame", "RunMonster"] {
            let calls = code(caller);
            assert!(calls.contains("Entity::vfunc_1("), "{calls}");
            assert!(calls.contains("->vftable->vfunc_0)("), "{calls}");
            assert!(!calls.contains("Entity::vfunc_0("), "{calls}");
            assert!(!calls.contains("Player::vfunc_0("), "{calls}");
            assert!(!calls.contains("Monster::vfunc_0("), "{calls}");
        }
        let any = code("RunAny");
        assert!(!any.contains("vfunc_"), "{any}");
        let widget = code("DrawWidget");
        assert!(!widget.contains("Widget::"), "{widget}");

        // A resolved call is a caller like any other.
        let think = index.by_name("Game::Entity::vfunc_1").unwrap().entry_rva;
        let from = session.xrefs(&binary, &[think]).unwrap();
        for caller in ["RunFrame", "RunMonster"] {
            let f = index.by_name(caller).unwrap();
            assert!(
                from.iter().any(|x| {
                    x.kind == "call" && (f.entry_rva..f.end_rva.unwrap()).contains(&x.from_rva)
                }),
                "{caller} in {from:?}"
            );
            assert!(f.callees.contains(&think), "{caller}: {:?}", f.callees);
        }

        if self.file == "msvc32.dll" {
            // COM style: `this` is an ordinary argument, so __thiscall would be wrong.
            let com = code("Game::Component::vfunc_0");
            assert!(!com.contains("__thiscall"), "{com}");
        }
        if ["msvc64.dll", "elf64.so"].contains(&self.file) {
            // From the constructor, over two calls, to the destructor.
            let heap = code("FireHeap");
            assert!(heap.contains("Cannon *this;"), "{heap}");
            assert!(!heap.contains("(**(code **)"), "{heap}");
            let made = code("FireMade");
            assert!(made.contains("Laser *this;"), "{made}");
        }
    }

    /// What is known about objects that are not `this`, all of which the index shows.
    fn check_objects(&self, index: &makingrest_static::ghidra::GhidraIndex) {
        let microsoft = self.target.ends_with("msvc");
        // Itanium tables start with two destructors where the Microsoft ones have one.
        let [delete, fire, reload] = if microsoft { [0, 1, 2] } else { [1, 2, 3] };
        let rva = |class: &str, slot: i32| {
            let name = format!("Game::{class}::vfunc_{slot}");
            index.by_name(&name).expect(&name).entry_rva
        };
        let calls = |caller: &str| index.by_name(caller).expect(caller).callees.clone();
        // Everything the functions that `caller` calls call themselves.
        let inner = |caller: &str| -> Vec<u64> {
            let callees = calls(caller);
            let called = index
                .functions
                .iter()
                .filter(|f| callees.contains(&f.entry_rva));
            called.flat_map(|f| f.callees.clone()).collect()
        };
        let fires = ["Weapon", "Laser", "Cannon"].map(|class| rva(class, fire));

        // The constructor shows the class of an object on the heap, as does a function that
        // returns one.
        let heap = calls("FireHeap");
        assert!(heap.contains(&rva("Cannon", fire)), "{heap:?}");
        assert!(heap.contains(&rva("Cannon", delete)), "{heap:?}");
        for class in ["Weapon", "Laser"] {
            assert!(!heap.contains(&rva(class, fire)), "{class}: {heap:?}");
            assert!(!heap.contains(&rva(class, delete)), "{class}: {heap:?}");
        }
        let made = calls("FireMade");
        assert!(made.contains(&rva("Laser", fire)), "{made:?}");

        // This compiler passes arguments of static functions to its own rules there, which
        // Ghidra does not show.
        if self.file != "elf32.so" {
            assert!(heap.contains(&rva("Weapon", reload)), "{heap:?}");
            for caller in ["ShootNew", "ShootMade"] {
                let shoot = inner(caller);
                assert!(shoot.contains(&rva("Laser", fire)), "{caller}: {shoot:?}");
            }
            for caller in ["ServiceLaser", "ServiceCannon"] {
                let service = inner(caller);
                assert!(
                    service.contains(&rva("Weapon", reload)),
                    "{caller}: {service:?}"
                );
            }
            let turn = calls("TurnMount");
            assert!(turn.contains(&rva("Turret", 0)), "{turn:?}");
        }
        // Two classes, and a function whose address is known outside: neither is certain.
        for caller in ["ServiceLaser", "ServiceCannon", "CallHooked"] {
            let unsure = inner(caller);
            assert!(
                !fires.iter().any(|f| unsure.contains(f)),
                "{caller}: {unsure:?}"
            );
        }

        let signature = |name: &str| {
            let f = index.by_name(name).expect(name);
            f.signature.clone().unwrap()
        };
        for class in ["Weapon", "Laser"] {
            let made = signature(&format!("Game::{class}::{class}"));
            assert!(made.contains(&format!("({class} * this, ")), "{made}");
            if microsoft {
                assert!(made.starts_with(&format!("{class} * ")), "{made}");
            }
        }
        for class in ["Laser", "Cannon"] {
            let gone = signature(&format!("Game::{class}::~{class}"));
            assert!(gone.ends_with(&format!("({class} * this)")), "{gone}");
        }
        // A struct that starts with a `Turret` stores its table just like a constructor.
        let turret = index.by_name("Game::Turret::Turret");
        assert!(turret.is_none(), "{turret:?}");

        // What one override returns, all of them do.
        for class in ["Entity", "Player", "Monster"] {
            let damage = signature(&format!("Game::{class}::vfunc_0"));
            let known = ["int ", "undefined4 "];
            assert!(known.iter().any(|t| damage.starts_with(t)), "{damage}");
        }
        for class in ["Entity", "Player"] {
            let speed = signature(&format!("Game::{class}::vfunc_2"));
            assert!(speed.starts_with("float "), "{speed}");
        }
        // A register it only passes on by accident is no argument.
        let think = signature("Game::Entity::vfunc_1");
        assert_eq!(think.matches(", ").count(), 1, "{think}");
    }
}

/// Class layout and virtual calls, for the Microsoft and the Itanium ABI in 32 and 64 bit.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn classes_get_typed_this_fields_and_resolved_virtual_calls() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    at_once(&OBJECT_BUILDS, |build| {
        build.check(&tools, &payload);
    });
}

/// Games on the Source engine describe the members of their classes and ask for interfaces by
/// name. What that proves about `client.dll` of Garry's Mod has to show in the pseudocode.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn source_engine_members_and_interfaces_get_their_names() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let builds = OBJECT_BUILDS.iter().filter(|b| b.file.starts_with("msvc"));
    at_once(builds, |build| {
        eprintln!("--- {} ---", build.file);
        let dir = tempfile::Builder::new()
            .prefix("makingrest-source-")
            .tempdir()
            .unwrap();
        // Makes clang push arguments one by one, as MSVC does.
        let units = [("source.o", Some("-Os"))];
        let binary = build.build_from(&payload, dir.path(), "source_engine.cpp", &units);
        let timeout = Duration::from_secs(300);
        let session = GhidraSession::new(
            tools.ghidra_tool().expect("ghidra tool"),
            dir.path().join("cache"),
            timeout,
            timeout,
            timeout,
        );
        let index = session.ensure_index(&binary).expect("index");
        let code = |name: &str| {
            let rva = index.by_name(name).expect(name).entry_rva;
            let code = session.decompile(&binary, rva).unwrap().pseudo_c.unwrap();
            eprintln!("{code}");
            // Members of members come as `(this->m_vecOrigin).z`.
            code.replace(['(', ')'], "")
        };
        let shows = |code: &str, names: &[&str]| {
            for name in names {
                assert!(code.contains(name), "{name} in {code}");
            }
        };

        // A networked member, and one only the description for prediction has.
        let damage = code("C_Entity::vfunc_2");
        shows(&damage, &["this->m_iHealth", "this->m_bAlive"]);
        // The program does not name this one.
        shows(&damage, &["this->field_0x"]);
        let think = code("C_Entity::vfunc_3");
        shows(&think, &["this->m_flSpeed", "this->m_vecOrigin.z"]);

        // An argument of a type without a size must not hide those after it, nor keep the
        // classes from getting their types.
        let trade = code("C_Entity::vfunc_4");
        shows(&trade, &["this->m_iHealth - param_1", "*param_"]);
        assert!(!trade.contains("in_stack_"), "{trade}");

        // Members of the base, of groups, of arrays, and of objects inside the object.
        let damage = code("C_Player::vfunc_2");
        shows(
            &damage,
            &[
                "this->m_iHealth",
                "this->m_iAmmo[3]",
                "this->m_Local.m_iHideHUD",
                "this->m_Shared.m_nMode",
                "this->m_hWeapon",
            ],
        );
        assert!(!damage.contains("field_0x"), "{damage}");
        let think = code("C_Player::vfunc_3");
        shows(
            &think,
            &[
                "this->m_Local.m_flFallVelocity",
                "this->m_Shared.m_flCharge",
            ],
        );

        // The first table is about another object, the second about another class.
        for (method, wrong) in [
            ("C_RulesProxy::vfunc_2", "m_iRound"),
            ("C_Monster::vfunc_2", "m_rage"),
        ] {
            let code = code(method);
            assert!(!code.contains(wrong), "{code}");
            shows(&code, &["this->field_0x"]);
        }

        let engine = code("AskEngine");
        // The arguments of the trace are plain globals, which nothing in the program names.
        shows(
            &engine,
            &[
                "g_VEngineClient015->vftable->GetScreenSize",
                "g_VEngineClient015->vftable->Con_IsVisible",
                "g_VEngineClient015->vftable->ClientCmd",
                "g_EngineTraceClient003->vftable->GetPointContents",
                "g_VEngineClient015->vftable->GetPlayerForUserID",
            ],
        );
        assert!(!engine.contains("code *"), "{engine}");
        // The second table of the object is that of another base.
        let second = if build.file == "msvc32.dll" {
            "g_VFileSystem022->vftable_0x4->"
        } else {
            "g_VFileSystem022->vftable_0x8->"
        };
        shows(
            &code("AskFiles"),
            &[
                "g_VFileSystem022->vftable->Connect",
                &format!("{second}Open"),
                &format!("{second}Size"),
            ],
        );
        // Two globals hold this one. Branches of the engine disagree on its later methods.
        let input = code("AskInput");
        shows(&input, &["->vftable->vfunc_10", "->vftable->vfunc_16"]);
        assert_eq!(input.matches("g_InputSystemVersion001_").count(), 2);
        shows(
            &code("AskSurface"),
            &[
                "g_VGUI_Surface030->vftable->Init",
                "g_VGUI_Surface030->vftable->vfunc_150",
            ],
        );
        // One of these can hold something else, and nobody knows what the next was given. The
        // last only has a name.
        let others = code("AskOthers");
        for wrong in ["g_VModelInfoClient006", "g_VDebugOverlay003", "vftable"] {
            assert!(!others.contains(wrong), "{others}");
        }
        shows(&others, &["g_VMadeUpByThisMod003"]);

        // Console variables and commands have the name they are registered with.
        shows(
            &code("ReadVariables"),
            &[
                "cl_drawhud.m_pParent->m_nValue",
                "cl_scale.m_pParent->m_fValue",
            ],
        );
        let twins = code("ReadTwins");
        assert_eq!(twins.matches("sv_twin_").count(), 2, "{twins}");
        shows(
            &code("ReadCommands"),
            &["plus_attack_command.m_bRegistered", "reload_command."],
        );
        // What this one is called depends on what runs.
        let either = code("ReadEither");
        assert!(!either.contains("cl_"), "{either}");
    });
}

/// Games on Unreal Engine come without RTTI, but register their types from tables. Every layout
/// those have had must give the same names.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn unreal_properties_functions_classes_and_enums_get_their_names() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let build = ObjectBuild {
        compile: &["-fno-rtti"],
        file: "unreal.dll",
        ..OBJECT_BUILDS[1]
    };
    let layouts = ["-DUE_LAYOUT=1", "-DUE_LAYOUT=2", "-DUE_LAYOUT=3"];
    at_once(layouts, |layout| {
        eprintln!("--- {layout} ---");
        let dir = tempfile::Builder::new()
            .prefix("makingrest-unreal-")
            .tempdir()
            .unwrap();
        let units = [("unreal.o", Some(layout))];
        let binary = build.build_from(&payload, dir.path(), "unreal_engine.cpp", &units);
        let timeout = Duration::from_secs(300);
        let session = GhidraSession::new(
            tools.ghidra_tool().expect("ghidra tool"),
            dir.path().join("cache"),
            timeout,
            timeout,
            timeout,
        );
        let index = session.ensure_index(&binary).expect("index");
        let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
        let log = dir.path().join("cache/ghidra-v2").join(sha);
        let log = std::fs::read_to_string(log.join("ghidra.log")).unwrap();
        for line in log.lines().filter(|l| l.contains("Unreal")) {
            eprintln!("{line}");
        }
        let names: Vec<&str> = index.functions.iter().map(|f| f.name.as_str()).collect();
        let code = |name: &str| {
            let rva = index
                .by_name(name)
                .unwrap_or_else(|| panic!("{name} in {names:?}"))
                .entry_rva;
            let code = session.decompile(&binary, rva).unwrap().pseudo_c.unwrap();
            eprintln!("{code}");
            code
        };
        let shows = |code: &str, parts: &[&str]| {
            // Members of members come as `(this->Location).Y`.
            let plain = code.replace(['(', ')'], "");
            for part in parts {
                assert!(plain.contains(part), "{part} in {code}");
            }
        };

        // Script functions have an object of their class, and what they return.
        let health = code("AActor::execSetHealth");
        assert!(
            health.contains("(AActor *Context,FFrame *Stack,"),
            "{health}"
        );
        assert!(
            health.contains("void AActor::SetHealth(float Value)"),
            "{health}"
        );
        shows(
            &health,
            &["Context->Health", "Context->bCanBeDamaged", "Stack->Locals"],
        );
        let team = code("AActor::execGetTeam");
        assert!(team.contains("ETeam *Result"), "{team}");
        shows(&team, &["Context->Team", "Context->bHidden", "Stack->Code"]);
        // Any object can be given to a static one.
        let find = code("AActor::execFindActor");
        assert!(find.contains("(UObject *Context,"), "{find}");
        assert!(
            find.contains("static AActor* AActor::FindActor(FName ActorName)"),
            "{find}"
        );
        // Properties of the class and of the one it derives from.
        let speed = code("APawn::execGetSpeed");
        shows(&speed, &["Context->MaxSpeed", "Context->Health"]);
        // The linker made one function of two, so neither name is right.
        for wrong in ["AActor::execReload", "APawn::execRefill"] {
            assert!(!names.contains(&wrong), "{names:?}");
        }

        // Virtual methods, with bits, enums, arrays and structs inside the object.
        let count = code("AActor::vfunc_1");
        shows(
            &count,
            &["AActor *this", "this->Ammo[2]", "this->bCanBeDamaged"],
        );
        let hit = code("AActor::vfunc_2");
        shows(
            &hit,
            &["this->Health", "this->Team != Blue", "this->bAlive"],
        );
        let hit = code("APawn::vfunc_2");
        shows(
            &hit,
            &[
                "APawn *this",
                "this->LastDamage.Amount",
                "this->LastDamage.Push.Z",
                "this->Weapon->Rounds",
                "this->Health",
            ],
        );
        let speed = code("APawn::vfunc_3");
        shows(&speed, &["this->MaxSpeed", "this->Location.Y"]);
        shows(
            &code("APawn::vfunc_1"),
            &["this->LastDamage.Hits", "this->Owner->Ammo[1]"],
        );
        shows(
            &code("AWeapon::vfunc_2"),
            &["this->Rounds", "this->Mood = MOOD_Angry"],
        );
        shows(
            &code("UObject::vfunc_0"),
            &["this->ObjectFlags", "this->InternalIndex"],
        );
        // It has the methods of its base and none of its own.
        assert!(!names.iter().any(|n| n.starts_with("UData::vfunc")));

        // What the fields are before anything changes them.
        shows(
            &code("APawn::APawn"),
            &[
                "APawn * __thiscall APawn::APawnAPawn *this",
                "this->MaxSpeed = ",
                "this->Weapon = ",
            ],
        );

        for name in [
            "AActor::AActor",
            "APawn::StaticClass",
            "Z_Construct_UClass_AActor",
            "Z_Construct_UEnum_ETeam",
            "Z_Construct_UFunction_AActor_SetHealth",
            "Z_Construct_UScriptStruct_FHeavyDamage",
        ] {
            assert!(names.contains(&name), "{name} in {names:?}");
        }
        // Two structs have this name.
        assert!(!names.iter().any(|n| n.contains("FSlot")), "{names:?}");
        assert!(!hit.contains("FSlot"), "{hit}");
    });
}

/// Builds `fixtures/names.cpp` against the runtime DLLs with the bundled clang and sysroot.
fn build_names_fixture(payload: &Path, out: &Path, flags: &[&str]) {
    let mut all = vec![
        "-fno-exceptions",
        "-nostdlib",
        "-D_MT",
        "-D_DLL",
        "-lmsvcrt",
        "-lvcruntime",
        "-lucrt",
        "-lkernel32",
    ];
    all.extend(flags);
    build_windows_fixture(payload, "names.cpp", out, &all);
}

fn build_windows_fixture(payload: &Path, source: &str, out: &Path, flags: &[&str]) {
    let llvm = payload.join("toolchains/llvm");
    let sysroot = payload.join("sysroot/win-x64");
    let builtin = std::fs::read_dir(llvm.join("lib/clang"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("include");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(source);
    let built = std::process::Command::new(llvm.join("bin/clang++.exe"))
        .args(["--target=x86_64-pc-windows-msvc", "-O2"])
        .args(["-fuse-ld=lld", "-nostdinc"])
        .arg("-isystem")
        .arg(sysroot.join("include"))
        .arg("-isystem")
        .arg(builtin)
        .arg("-L")
        .arg(sysroot.join("lib"))
        .args(flags)
        .arg("-o")
        .arg(out)
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
}

/// The functions in a linker map, by RVA: every name each has, and whether it is from a
/// library rather than from the program itself.
fn linker_map(path: &Path) -> std::collections::HashMap<u64, (Vec<String>, bool)> {
    let text = std::fs::read_to_string(path).unwrap();
    let base = text
        .split("Preferred load address is ")
        .nth(1)
        .and_then(|rest| u64::from_str_radix(rest.split_whitespace().next()?, 16).ok())
        .expect("load address");
    let mut functions = std::collections::HashMap::new();
    for line in text.lines() {
        // `0001:000005dc  atexit  00000001400015dc  libcmt:utility.obj`
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.len() < 4 || words[2].len() != 16 || !words[0].contains(':') {
            continue;
        }
        if let Ok(address) = u64::from_str_radix(words[2], 16) {
            let entry = functions
                .entry(address.wrapping_sub(base))
                .or_insert((Vec::new(), false));
            entry.0.push(words[1].to_string());
            entry.1 |= words[words.len() - 1].contains(':');
        }
    }
    functions
}

/// The last part of a C++ name, without template arguments: `run` of `A<B::C>::run<int>`.
fn method_name(name: &str) -> String {
    let mut depth = 0;
    let mut plain = String::new();
    for c in name.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    plain.rsplit("::").next().unwrap().to_string()
}

/// The C runtime is code inside the program here, and only its bytes say what it is. The
/// linker's map says whether that was read right.
fn check_runtime_names(
    index: &makingrest_static::ghidra::GhidraIndex,
    map: &std::collections::HashMap<u64, (Vec<String>, bool)>,
) {
    let mut right = 0;
    let mut wrong = Vec::new();
    for f in &index.functions {
        let (truth, library) = map
            .get(&f.entry_rva)
            .unwrap_or_else(|| panic!("{} is not in the map", f.name));
        // Names of plain C functions are the same in the map, and C++ ones with such a name
        // have it inside the mangled one. A wrapper of an import has the name of that.
        let is_true = |t: &String| {
            *t == f.name
                || t.starts_with(&format!("?{}@", f.name))
                || *t == format!("__acrt_{}", f.name)
        };
        let plain = f
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'));
        let by_address = f.name.contains("FUN_") || f.name.contains("_1400");
        // The entry point, and functions the load configuration points to.
        let by_ghidra = f.name == "entry" || f.name.starts_with("_guard_");
        // Not from a signature: a slot of a class, a part of a function, a jump to another.
        let by_structure = f.name.contains("::vfunc_")
            || f.name.starts_with("Unwind@")
            || f.name.starts_with("thunk_");
        let is_wrong = if f.name.contains("FID_conflict") {
            true
        } else if !library {
            !f.name.starts_with("FUN_") && f.name != "main"
        } else if plain && !by_address && !by_ghidra && !f.name.starts_with("thunk_") {
            let ok = truth.iter().any(is_true);
            right += usize::from(ok);
            !ok
        } else if !plain && !by_address && !by_structure {
            // The mangled name has the last part as it is, and `operator()` as `?R`.
            let method = method_name(&f.name);
            let method = match method.trim_start_matches('~') {
                "operator()" => "?R",
                other => other,
            };
            !truth.iter().any(|t| t.contains(method))
        } else {
            false
        };
        if is_wrong {
            wrong.push(format!("{truth:?} was named {}", f.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    eprintln!("{right} runtime functions have the name in the linker map");
    assert!(right >= 60, "only {right} runtime functions were named");
    for name in ["atexit", "_onexit", "__scrt_common_main_seh"] {
        assert!(index.by_name(name).is_some(), "no {name}");
    }
    // With the types of the library's own headers.
    for (name, prototype) in [
        ("_onexit", "_onexit_t __cdecl _onexit(_onexit_t _Func)"),
        ("fflush", "int __cdecl fflush(FILE * _File)"),
    ] {
        let function = index.by_name(name).unwrap_or_else(|| panic!("no {name}"));
        assert_eq!(function.signature.as_deref(), Some(prototype));
    }
}

/// `ExportFunctions.java` from before the signatures were shipped, and the program as its
/// analysis without them would have left it: with no names but its own.
fn write_scripts_without_signatures(current: &Path, out: &Path) {
    write_version_2_scripts(current, out);
    let path = out.join("ExportFunctions.java");
    let text = std::fs::read_to_string(&path).unwrap();
    let start = "        Address base = currentProgram.getImageBase();\n";
    let text = text.replace("\r\n", "\n");
    assert!(text.contains(start));
    let undo = r#"        for (Function f : currentProgram.getFunctionManager().getFunctions(true)) {
            for (ghidra.program.model.symbol.Symbol s : currentProgram.getSymbolTable().getSymbols(f.getEntryPoint())) {
                if (!s.equals(f.getSymbol()) && s.getSource() == SourceType.ANALYSIS) s.delete();
            }
            // Exception data names these, not signatures.
            if (f.getName().startsWith("Unwind@")) continue;
            if (f.isThunk() || f.getSymbol().getSource() != SourceType.ANALYSIS) continue;
            f.setName(null, SourceType.DEFAULT);
            f.setParentNamespace(currentProgram.getGlobalNamespace());
            f.setSignatureSource(SourceType.DEFAULT);
            f.setComment(null);
        }
        currentProgram.getBookmarkManager().removeBookmarks("Analysis");
"#;
    std::fs::write(&path, text.replacen(start, &format!("{undo}{start}"), 1)).unwrap();
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn runtime_functions_linked_into_a_program_are_named_by_signature() {
    let Some((mut tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let signatures = payload.join("tools/ghidra/Ghidra/Features/FunctionID/data");
    assert!(
        signatures.join("vs2019_x64.fidbf").is_file(),
        "the payload is from before it had function ID databases; stage it again"
    );
    let dir = tempfile::Builder::new()
        .prefix("makingrest-runtime-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("runtime.exe");
    let map = dir.path().join("runtime.map");
    let map_flag = format!("-Wl,/map:{}", map.display());
    build_windows_fixture(&payload, "runtime.cpp", &binary, &[&map_flag]);
    let map = linker_map(&map);
    let timeout = Duration::from_secs(300);
    let current = tools.script_dir.clone().expect("scripts");
    let session =
        |tool| GhidraSession::new(tool, dir.path().join("cache"), timeout, timeout, timeout);

    // A project from before, in which the runtime is as unknown as the program.
    let old_scripts = dir.path().join("old-scripts");
    write_scripts_without_signatures(&current, &old_scripts);
    tools.script_dir = Some(old_scripts);
    let old = session(tools.ghidra_tool().expect("ghidra tool"));
    // It writes version 2, which this version refuses to read.
    assert!(old.ensure_index(&binary).is_err());
    let work = std::fs::read_dir(dir.path().join("cache/ghidra-v2"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let before = std::fs::read_to_string(work.join("functions.json")).unwrap();
    assert!(!before.contains("\"_onexit\""), "{before}");
    let unknown_before = before.matches("\"name\":\"FUN_").count();
    let meta = work.join("meta.json");
    let text = std::fs::read_to_string(&meta).unwrap();
    let version = format!(
        "\"cache_version\":{}",
        makingrest_static::ghidra::GHIDRA_CACHE_VERSION
    );
    let compact: serde_json::Value = serde_json::from_str(&text).unwrap();
    let compact = compact.to_string();
    assert!(compact.contains(&version), "{compact}");
    std::fs::write(&meta, compact.replace(&version, "\"cache_version\":2")).unwrap();

    // Opened again it gains the names, without a new import.
    tools.script_dir = Some(current);
    let upgraded = session(tools.ghidra_tool().expect("ghidra tool"));
    let index = upgraded.ensure_index(&binary).expect("upgraded index");
    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(!log.contains("IMPORTING"), "{log}");
    check_runtime_names(&index, &map);
    let unknown = index
        .functions
        .iter()
        .filter(|f| f.name.starts_with("FUN_"))
        .count();
    eprintln!(
        "FUN_ {unknown_before} -> {unknown} of {}",
        index.functions.len()
    );

    // A new import gives the same names.
    std::fs::remove_dir_all(dir.path().join("cache")).unwrap();
    let fresh = session(tools.ghidra_tool().expect("ghidra tool"));
    let fresh_index = fresh.ensure_index(&binary).expect("index");
    check_runtime_names(&fresh_index, &map);
    check_upgraded_names(&index, &fresh_index);

    // With the prototype of the library's own header.
    let rva = fresh_index.by_name("atexit").unwrap().entry_rva;
    let code = fresh.decompile(&binary, rva).unwrap().pseudo_c.unwrap();
    eprintln!("{code}");
    assert!(code.contains("int __cdecl atexit("), "{code}");
}

/// The scripts as they work in a Ghidra that has no signatures newer than Visual Studio 2019,
/// which is what it ships with.
fn write_scripts_with_older_signatures(current: &Path, out: &Path) {
    write_version_2_scripts(current, out);
    // As they are now, for this once.
    std::fs::copy(
        current.join("ExportFunctions.java"),
        out.join("ExportFunctions.java"),
    )
    .unwrap();
    // Set directly, as Ghidra would remember a database that its own method turns off.
    std::fs::write(
        out.join("OlderSignatures.java"),
        r#"public class OlderSignatures extends ghidra.app.script.GhidraScript {
    public void run() throws Exception {
        for (var file : ghidra.feature.fid.db.FidFileManager.getInstance().getFidFiles()) {
            if (!file.getName().startsWith("vs2022")) continue;
            var active = file.getClass().getDeclaredField("isActive");
            active.setAccessible(true);
            active.setBoolean(file, false);
            println("without " + file.getName());
        }
    }
}
"#,
    )
    .unwrap();
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn functions_new_in_visual_studio_2022_are_named_and_older_projects_gain_them() {
    let Some((mut tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    assert!(
        payload
            .join("tools/ghidra/Ghidra/Features/FunctionID/data/vs2022_x64.fidbf")
            .is_file(),
        "the payload is from before it had the Visual Studio 2022 database; stage it again"
    );
    let dir = tempfile::Builder::new()
        .prefix("makingrest-runtime-2022-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("runtime.exe");
    let map = dir.path().join("runtime.map");
    let map_flag = format!("-Wl,/map:{}", map.display());
    build_windows_fixture(&payload, "runtime.cpp", &binary, &[&map_flag]);
    let map = linker_map(&map);
    let timeout = Duration::from_secs(300);
    let current = tools.script_dir.clone().expect("scripts");
    let session =
        |tool| GhidraSession::new(tool, dir.path().join("cache"), timeout, timeout, timeout);

    // A project whose names are from the older signatures.
    let older_scripts = dir.path().join("older-scripts");
    write_scripts_with_older_signatures(&current, &older_scripts);
    tools.script_dir = Some(older_scripts);
    let mut older = tools.ghidra_tool().expect("ghidra tool");
    // The script has to run before the analysis does.
    let launcher = dir.path().join("older.bat");
    std::fs::write(
        &launcher,
        format!(
            "@call \"{}\" %* -preScript OlderSignatures.java\r\n",
            older.headless.display()
        ),
    )
    .unwrap();
    older.headless = launcher;
    let before = session(older).ensure_index(&binary).expect("older index");
    check_runtime_names(&before, &map);
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let work = dir.path().join("cache/ghidra-v2").join(sha);
    let previous = makingrest_static::ghidra::GHIDRA_CACHE_VERSION - 1;
    for name in ["meta.json", "functions.json"] {
        let path = work.join(name);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["cache_version"] = json!(previous);
        std::fs::write(path, value.to_string()).unwrap();
    }

    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(log.contains("without vs2022_x64"), "{log}");

    // Opened again it gains the new ones, without a new import, and loses none.
    tools.script_dir = Some(current);
    let upgraded = session(tools.ghidra_tool().expect("ghidra tool"));
    let index = upgraded.ensure_index(&binary).expect("upgraded index");
    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(
        log.contains("-process") && !log.contains("-import"),
        "{log}"
    );
    check_runtime_names(&index, &map);
    let name_in = |index: &makingrest_static::ghidra::GhidraIndex, rva: u64| {
        let found = index.functions.iter().find(|f| f.entry_rva == rva);
        found.map(|f| f.name.clone()).unwrap_or_default()
    };
    let (mut gained, mut lost) = (Vec::new(), Vec::new());
    for f in &before.functions {
        let now = name_in(&index, f.entry_rva);
        if f.name.starts_with("FUN_") && !now.starts_with("FUN_") {
            gained.push(now);
        } else if now.contains("FUN_") && !f.name.contains("FUN_") {
            lost.push(f.name.clone());
        }
    }
    eprintln!(
        "{} of {} gained a name",
        gained.len(),
        index.functions.len()
    );
    assert!(lost.is_empty(), "{lost:?}");
    assert!(gained.len() >= 200, "only {}: {gained:?}", gained.len());
    // What `printf`, `free`, and the start of a program do, all of it changed since 2019.
    for name in [
        "__stdio_common_vsprintf",
        "_free_base",
        "_initterm",
        "__C_specific_handler",
        "__scrt_initialize_crt",
    ] {
        assert!(gained.iter().any(|n| n == name), "no {name}: {gained:?}");
    }

    std::fs::remove_dir_all(dir.path().join("cache")).unwrap();
    let fresh = session(tools.ghidra_tool().expect("ghidra tool"));
    let fresh_index = fresh.ensure_index(&binary).expect("index");
    check_runtime_names(&fresh_index, &map);
    check_upgraded_names(&index, &fresh_index);
}

/// An old project ends up with the names of a new one. A few functions can be told only while
/// Ghidra first analyzes a program, before it leaves out code that turns out to be unreachable.
/// And a few are found last of all, by what they are passed to, so only the next time are they
/// compared with the signatures.
fn check_upgraded_names(
    upgraded: &makingrest_static::ghidra::GhidraIndex,
    fresh: &makingrest_static::ghidra::GhidraIndex,
) {
    let mut only_fresh = Vec::new();
    let mut only_upgraded = Vec::new();
    for f in &fresh.functions {
        let same = upgraded
            .functions
            .iter()
            .find(|o| o.entry_rva == f.entry_rva);
        let Some(old) = same.filter(|o| o.name != f.name) else {
            continue;
        };
        if f.name.contains("FUN_") || f.name.starts_with("TopLevelExceptionFilter_") {
            only_upgraded.push(&old.name);
            continue;
        }
        let by_address = old.name.contains("FUN_") || old.name.contains("_1400");
        assert!(by_address, "upgraded {}, new {}", old.name, f.name);
        only_fresh.push(&f.name);
    }
    eprintln!("only in a new project: {only_fresh:?}");
    eprintln!("only in an upgraded one: {only_upgraded:?}");
    assert!(only_fresh.len() <= 8, "{only_fresh:?}");
    assert!(only_upgraded.len() <= 8, "{only_upgraded:?}");
}

/// A build of `fixtures/runtime_mingw.cpp` without symbols, and those of the same build with
/// them: every name of each function, by RVA. 32-bit ones have a `_` before them.
struct MinGwBuild {
    binary: PathBuf,
    names: std::collections::HashMap<u64, Vec<String>>,
    /// Whether it starts like any program does, by the runtime's own code.
    has_startup: bool,
}

/// What a fixture is linked with. The libraries are not in the payload, only in the download
/// cache of `build-function-ids.ps1`, which makes the signatures of them.
struct MinGwToolchain {
    linker: PathBuf,
    /// Where the linker looks for libraries, in this order.
    libraries: Vec<PathBuf>,
    startup: Option<PathBuf>,
}

/// The strings in `function-id-libraries.ps1`, which pins the libraries.
fn pinned_strings() -> Vec<String> {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/function-id-libraries.ps1");
    let script = std::fs::read_to_string(script).unwrap();
    script.split('\'').map(String::from).collect()
}

fn cached(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cache = std::env::var_os("MAKINGREST_PAYLOAD_CACHE")
        .map_or_else(|| root.join("target/payload-cache"), PathBuf::from);
    let path = cache.join(name);
    assert!(
        path.exists(),
        "{} is missing; run scripts/build-function-ids.ps1 -LibrariesOnly, or set \
         MAKINGREST_PAYLOAD_CACHE to the cache it is in",
        path.display()
    );
    path
}

/// Unpacks the files with these names, or all of them. The tar of Windows Server 2022 cannot
/// read these archives on its own, and hangs with the xz it finds in the PATH.
fn unpack(archive: &str, names: &[&str], to: &Path) {
    let installed = PathBuf::from(std::env::var_os("ProgramFiles").unwrap()).join("7-Zip/7z.exe");
    let program = if installed.exists() {
        installed
    } else {
        PathBuf::from("7z.exe")
    };
    let extract = |archive: &Path, names: &[&str]| {
        let mut out = std::ffi::OsString::from("-o");
        out.push(to);
        run_tool(
            std::process::Command::new(&program)
                .args(["x", "-y", "-r"])
                .arg(out)
                .arg(archive)
                .args(names),
        );
    };
    let archive = cached(archive);
    if archive.extension().is_some_and(|e| e == "xz") {
        extract(&archive, &[]);
        let tar = to.join(archive.file_stem().unwrap());
        extract(&tar, names);
        std::fs::remove_file(tar).unwrap();
    } else {
        extract(&archive, names);
    }
}

impl MinGwToolchain {
    /// The newest one that comes with Rust, GCC 14.
    fn of_rust(dir: &Path, arch: &str) -> Self {
        let pins = pinned_strings();
        let archive = pins
            .iter()
            .rfind(|pin| pin.starts_with("rust-mingw-") && pin.contains(arch))
            .expect("a MinGW archive for the architecture");
        unpack(archive, &[], dir);
        let unpacked = dir
            .join(archive.strip_suffix(".tar.xz").unwrap())
            .join("rust-mingw/lib/rustlib")
            .join(format!("{arch}-pc-windows-gnu"));
        Self {
            linker: unpacked.join("bin/self-contained/ld.exe"),
            libraries: vec![unpacked.join("lib/self-contained")],
            startup: None,
        }
    }

    /// GCC 15 and 16, of MSYS2 and of mingw-builds: every one there are signatures of. All of
    /// them have the linker of the newest, as a GCC 16 program that an older one links crashes.
    fn current(dir: &Path, arch: &str) -> Vec<(String, Self)> {
        let pins = pinned_strings();
        let root = if arch == "i686" { "mingw32" } else { "mingw64" };
        let mut found = Vec::new();
        for pin in &pins {
            if let Some((_, path)) = pin.split_once("/git-for-windows/") {
                let parts: Vec<&str> = path.split('/').collect();
                if (parts[2] == "mingw32") != (arch == "i686") {
                    continue;
                }
                let folder = cached(&format!("{}-{}", parts[0], &parts[1][..12]));
                let startup = Some(folder.join("crt2.o"));
                found.push((parts[1][..12].to_string(), vec![folder], startup));
            } else if pin.starts_with(&format!("{arch}-")) && pin.ends_with(".7z") {
                let version = pin.split('-').nth(1).unwrap();
                let unpacked = dir.join(version);
                unpack(pin, &["lib*.a", "crt2.o", "ld.exe", "*.dll"], &unpacked);
                let (root, target) = (unpacked.join(root), format!("{arch}-w64-mingw32"));
                let libraries = root.join(&target).join("lib");
                let startup = Some(libraries.join("crt2.o"));
                let gcc = root.join("lib/gcc").join(&target).join(version);
                found.push((version.to_string(), vec![gcc, libraries], startup));
            }
        }
        assert_eq!(found.len(), 4, "the libraries for {arch}");
        let newest = found.last().unwrap();
        let linker = dir.join(&newest.0).join(root).join("bin/ld.exe");
        let imports = newest.1[1].clone();
        let toolchain = |(name, mut libraries, startup): (String, Vec<PathBuf>, _)| {
            // Those of the system are not among the files of MSYS2.
            libraries.push(imports.clone());
            let linker = linker.clone();
            (
                name,
                Self {
                    linker,
                    libraries,
                    startup,
                },
            )
        };
        found.into_iter().map(toolchain).collect()
    }

    fn build(&self, payload: &Path, dir: &Path, arch: &str) -> MinGwBuild {
        let object = dir.join("runtime.o");
        run_tool(
            std::process::Command::new(payload.join("toolchains/llvm/bin/clang++.exe"))
                .arg(format!("--target={arch}-w64-windows-gnu"))
                .args(["-O2", "-std=c++17", "-nostdinc", "-c", "-o"])
                .arg(&object)
                .args(self.startup.is_some().then_some("-DHAS_STARTUP"))
                .arg(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtime_mingw.cpp"),
                ),
        );
        let (emulation, entry) = match arch {
            "i686" => ("i386pe", "_mainCRTStartup"),
            _ => ("i386pep", "mainCRTStartup"),
        };
        let link = |out: &str, flags: &[&str]| {
            let out = dir.join(out);
            let mut command = std::process::Command::new(&self.linker);
            command
                .args(["-Bstatic", "-m", emulation, "-e", entry, "-o"])
                .arg(&out)
                .args(flags)
                .args(&self.startup)
                .arg(&object);
            for folder in &self.libraries {
                command.arg("-L").arg(folder);
            }
            run_tool(command.arg("--start-group").args([
                "-lstdc++",
                "-lgcc",
                "-lgcc_eh",
                "-lmingw32",
                "-lmingwex",
                "-lmsvcrt",
                "-lpthread",
                "-lkernel32",
                "-luser32",
                "-ladvapi32",
                "--end-group",
            ]));
            out
        };
        let names = coff_functions(&std::fs::read(link("named.exe", &[])).unwrap());
        assert!(names.len() > 1000, "{} functions", names.len());
        let binary = link("runtime.exe", &["-s"]);
        assert!(coff_functions(&std::fs::read(&binary).unwrap()).is_empty());
        MinGwBuild {
            binary,
            names,
            has_startup: self.startup.is_some(),
        }
    }
}

/// The names in the symbol table that a linker other than Microsoft's leaves in a program,
/// for what is in its first section, the code.
fn coff_functions(exe: &[u8]) -> std::collections::HashMap<u64, Vec<String>> {
    let u16_at = |at: usize| u16::from_le_bytes(exe[at..at + 2].try_into().unwrap());
    let u32_at = |at: usize| u32::from_le_bytes(exe[at..at + 4].try_into().unwrap()) as usize;
    let text = |at: usize, most: usize| {
        let bytes = &exe[at..exe.len().min(at + most)];
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let coff = u32_at(0x3c) + 4;
    let (symbols, count) = (u32_at(coff + 8), u32_at(coff + 12));
    let first_section = coff + 20 + usize::from(u16_at(coff + 16));
    assert_eq!(text(first_section, 8), ".text");
    let code = u32_at(first_section + 12);
    let mut functions = std::collections::HashMap::<u64, Vec<String>>::new();
    let mut i = 0;
    while i < count {
        let at = symbols + i * 18;
        i += 1 + usize::from(exe[at + 17]);
        let is_static_or_global = matches!(exe[at + 16], 2 | 3);
        if u16_at(at + 12) != 1 || !is_static_or_global {
            continue;
        }
        let name = match u32_at(at) {
            0 => text(symbols + count * 18 + u32_at(at + 4), 4096),
            _ => text(at, 8),
        };
        if !name.starts_with('.') {
            let rva = (code + u32_at(at + 8)) as u64;
            functions.entry(rva).or_default().push(name);
        }
    }
    functions
}

/// Whether a constructor is that of `std::wstring`, which is `std::basic_string<wchar_t>` to the
/// linker, or of another such short name. Some of those have a code of two letters.
fn is_stream_typedef(name: &str, mangled: &str) -> bool {
    let is_lifecycle = ["C1", "C2", "D0", "D1", "D2"]
        .iter()
        .any(|kind| mangled.contains(kind));
    let class = name.trim_start_matches("basic_").trim_start_matches('w');
    let codes: &[&str] = match class {
        "string" => &["Ss", "Sb"],
        "istream" => &["Si"],
        "ostream" => &["So"],
        "iostream" => &["Sd"],
        _ => &[],
    };
    is_lifecycle
        && (mangled.contains(&format!("basic_{class}"))
            || codes.iter().any(|code| mangled.contains(code)))
}

/// The names of runtime functions are those the linker had for them, and what is not of the
/// runtime has none.
fn check_mingw_names(
    index: &makingrest_static::ghidra::GhidraIndex,
    build: &MinGwBuild,
    at_least: usize,
) {
    let (mut right, mut wrong) = (0, Vec::new());
    for f in &index.functions {
        let Some(truth) = build.names.get(&f.entry_rva) else {
            continue;
        };
        let own = truth.iter().any(|t| {
            let c_name = t.trim_start_matches('_');
            t.contains("N4game")
                || ["main", "_main"].contains(&t.as_str())
                || c_name == "atexit" && !build.has_startup
                || c_name == "mainCRTStartup"
        });
        if own {
            assert!(
                f.name.starts_with("FUN_") || ["entry", "main"].contains(&f.name.as_str()),
                "{truth:?} is the program's own, and was named {}",
                f.name
            );
            continue;
        }
        assert!(!f.name.contains("FID_conflict"), "{truth:?}: {}", f.name);
        // Not from a signature: a slot of a class, a part of a function, and a jump, which is
        // called what it goes to.
        let is_jump =
            f.end_rva.is_some_and(|end| end - f.entry_rva <= 8) || f.name.contains("thunk_");
        if is_jump
            || f.name.contains("FUN_")
            || f.name.contains("vfunc_")
            || f.name.starts_with("Unwind@")
            || f.name.starts_with("switchD_")
            || f.name.starts_with("tls_callback")
        {
            continue;
        }
        // Named by what it is passed to, not by a signature.
        if f.name.starts_with("TopLevelExceptionFilter_") {
            assert!(truth.iter().any(|t| t.contains("exception_")), "{truth:?}");
            continue;
        }
        // The part of a function for what is rare has its parameters in the name.
        let name = match f.name.split_once("_[clone_") {
            Some((whole, _)) => whole.split('(').next().unwrap(),
            None => &f.name,
        };
        let method = method_name(name).replace("[abi:cxx11]", "");
        // One of several with the same name has its address after it.
        let method = match method.rsplit_once('_') {
            Some((name, at)) if at.len() >= 8 && u64::from_str_radix(at, 16).is_ok() => name,
            _ => &method,
        };
        let method = method.trim_start_matches(['~', '_']);
        let is_true = |t: &String| {
            let t = t.trim_start_matches('_');
            // `operator` is a code of two letters in a mangled name.
            let is_mangled = t.starts_with('Z');
            t == method
                || is_mangled
                    && (t.contains(method)
                        || method.starts_with("operator")
                        || is_stream_typedef(method, t))
        };
        if truth.iter().any(is_true) {
            right += 1;
        } else {
            wrong.push(format!("{truth:?} was named {}", f.name));
        }
    }
    eprintln!("{right} right, {} wrong: {wrong:#?}", wrong.len());
    assert!(
        right >= at_least,
        "only {right} runtime functions were named"
    );
    // Two functions with the same code, of which the signatures have only one.
    assert!(wrong.len() <= 1, "{wrong:#?}");
}

/// Reads the pseudocode of a function of the fixture that only calls the runtime.
fn check_mingw_calls(session: &GhidraSession, build: &MinGwBuild) {
    let label = build
        .names
        .iter()
        .find(|(_, names)| names[0].contains("MakeLabel"));
    let code = session.decompile(&build.binary, *label.unwrap().0);
    let code = code.unwrap().pseudo_c.unwrap();
    eprintln!("{code}");
    assert!(code.contains("__mingw_snprintf("), "{code}");
}

/// The scripts from before there were MinGW signatures, when every program had those of Visual
/// C++, or from before there were those of current versions of GCC.
fn write_older_mingw_scripts(current: &Path, out: &Path, has_mingw: bool) {
    write_version_2_scripts(current, out);
    std::fs::copy(
        current.join("ExportFunctions.java"),
        out.join("ExportFunctions.java"),
    )
    .unwrap();
    let path = out.join("RuntimeFunctions.java");
    let text = std::fs::read_to_string(&path).unwrap();
    let (now, then) = if has_mingw {
        (
            "if (!file.getName().startsWith(minGw ? \"vs\" : MINGW)) continue;",
            "if (!file.getName().matches(minGw ? \"(vs|mingw16).*\" : \"mingw.*\")) continue;",
        )
    } else {
        ("boolean minGw = isMinGw(script);", "boolean minGw = false;")
    };
    assert_eq!(text.matches(now).count(), 1);
    std::fs::write(&path, text.replace(now, then)).unwrap();
}

/// A project that `write_older_mingw_scripts` made has the names of a new one once it is opened
/// again, without a new import. Returns the index of the new one.
fn check_mingw_upgrade(
    tools: &mut AnalysisTools,
    build: &MinGwBuild,
    dir: &Path,
    has_mingw: bool,
    at_least: usize,
) -> makingrest_static::ghidra::GhidraIndex {
    let timeout = Duration::from_secs(300);
    let current = tools.script_dir.clone().expect("scripts");
    let session = |tool| GhidraSession::new(tool, dir.join("cache"), timeout, timeout, timeout);
    let named = |index: &makingrest_static::ghidra::GhidraIndex| {
        let functions = index.functions.iter();
        functions.filter(|f| !f.name.contains("FUN_")).count()
    };

    let older_scripts = dir.join("older-scripts");
    write_older_mingw_scripts(&current, &older_scripts, has_mingw);
    tools.script_dir = Some(older_scripts);
    let older = session(tools.ghidra_tool().expect("ghidra tool"));
    let before = older.ensure_index(&build.binary).expect("older index");
    let sha = makingrest_wbcore::BinaryId::of_file(&build.binary)
        .unwrap()
        .0;
    let work = dir.join("cache/ghidra-v2").join(sha);
    for name in ["meta.json", "functions.json"] {
        let path = work.join(name);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["cache_version"] = json!(makingrest_static::ghidra::GHIDRA_CACHE_VERSION - 1);
        std::fs::write(path, value.to_string()).unwrap();
    }

    tools.script_dir = Some(current);
    let upgraded = session(tools.ghidra_tool().expect("ghidra tool"));
    let index = upgraded
        .ensure_index(&build.binary)
        .expect("upgraded index");
    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(
        log.contains("-process") && !log.contains("-import"),
        "{log}"
    );
    eprintln!("{} names, before {}", named(&index), named(&before));
    assert!(named(&index) > named(&before) + 500);
    check_mingw_names(&index, build, at_least);
    check_mingw_calls(&upgraded, build);

    std::fs::remove_dir_all(dir.join("cache")).unwrap();
    let fresh = session(tools.ghidra_tool().expect("ghidra tool"));
    let fresh_index = fresh.ensure_index(&build.binary).expect("index");
    check_mingw_names(&fresh_index, build, at_least);
    check_upgraded_names(&index, &fresh_index);
    fresh_index
}

fn mingw_signatures(payload: &Path, arch: &str) -> bool {
    let data = payload.join("tools/ghidra/Ghidra/Features/FunctionID/data");
    data.join(format!("mingw16_{arch}.fidbf")).is_file()
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn mingw_runtime_functions_are_named_and_older_projects_gain_them() {
    let Some((mut tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    assert!(
        mingw_signatures(&payload, "x64"),
        "the payload is from before it had these MinGW databases; stage it again"
    );
    let dir = tempfile::Builder::new()
        .prefix("makingrest-mingw64-")
        .tempdir()
        .unwrap();
    let toolchain = MinGwToolchain::of_rust(dir.path(), "x86_64");
    let build = toolchain.build(&payload, dir.path(), "x86_64");
    let fresh_index = check_mingw_upgrade(&mut tools, &build, dir.path(), false, 1500);
    // The runtime of C, of GCC, of threads, and of C++.
    for name in [
        "__mingw_snprintf",
        "__strtod",
        "__gdtoa",
        "_pei386_runtime_relocator",
        "pthread_mutex_lock",
        "_Unwind_RaiseException",
        "__cxa_demangle",
        "std::ios_base::Init::Init",
    ] {
        assert!(fresh_index.by_name(name).is_some(), "no {name}");
    }
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn mingw_runtime_functions_are_named_in_a_32_bit_program() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    assert!(
        mingw_signatures(&payload, "x86"),
        "the payload is from before it had these MinGW databases; stage it again"
    );
    let dir = tempfile::Builder::new()
        .prefix("makingrest-mingw32-")
        .tempdir()
        .unwrap();
    let toolchain = MinGwToolchain::of_rust(dir.path(), "i686");
    let build = toolchain.build(&payload, dir.path(), "i686");
    let timeout = Duration::from_secs(300);
    let session = GhidraSession::new(
        tools.ghidra_tool().expect("ghidra tool"),
        dir.path().join("cache"),
        timeout,
        timeout,
        timeout,
    );
    let index = session.ensure_index(&build.binary).expect("index");
    check_mingw_names(&index, &build, 700);
    check_mingw_calls(&session, &build);
    for name in [
        "___mingw_snprintf",
        "___strtod",
        "___gdtoa",
        "_pthread_mutex_lock",
        "___cxa_demangle",
        "std::string::append",
    ] {
        assert!(index.by_name(name).is_some(), "no {name}");
    }
}

/// Programs of GCC 15 and 16, as MSYS2 and mingw-builds make them.
fn check_current_gcc(arch: &str, at_least: usize, expected: &[&str]) {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    assert!(
        mingw_signatures(&payload, if arch == "i686" { "x86" } else { "x64" }),
        "the payload is from before it had these MinGW databases; stage it again"
    );
    let dir = tempfile::Builder::new()
        .prefix("makingrest-gcc-")
        .tempdir()
        .unwrap();
    let timeout = Duration::from_secs(300);
    let toolchains = MinGwToolchain::current(dir.path(), arch).into_iter();
    at_once(toolchains.enumerate(), |(i, (name, toolchain))| {
        let mut tools = tools.clone();
        eprintln!("--- {arch} {name} ---");
        let dir = dir.path().join(format!("build-{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        let build = toolchain.build(&payload, &dir, arch);
        let index = if i == 0 {
            check_mingw_upgrade(&mut tools, &build, &dir, true, at_least)
        } else {
            let tool = tools.ghidra_tool().expect("ghidra tool");
            let session = GhidraSession::new(tool, dir.join("cache"), timeout, timeout, timeout);
            let index = session.ensure_index(&build.binary).expect("index");
            check_mingw_names(&index, &build, at_least);
            check_mingw_calls(&session, &build);
            index
        };
        for name in expected {
            assert!(index.by_name(name).is_some(), "no {name}");
        }
    });
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn current_gcc_runtime_functions_are_named_and_older_projects_gain_them() {
    check_current_gcc("x86_64", 1500, &["__mingw_snprintf"]);
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn current_gcc_runtime_functions_are_named_in_a_32_bit_program() {
    check_current_gcc("i686", 700, &["___mingw_snprintf"]);
}

/// The index of a build of `fixtures/names.cpp`, and a way to read its pseudocode.
struct Named {
    index: makingrest_static::ghidra::GhidraIndex,
    engine: DirectAnalysis,
    binary: PathBuf,
    dir: tempfile::TempDir,
}

impl Named {
    fn build(flags: &[&str]) -> Option<Self> {
        let (tools, payload) = payload_tools()?;
        let dir = tempfile::Builder::new()
            .prefix("makingrest-names-")
            .tempdir()
            .unwrap();
        let binary = dir.path().join("names.exe");
        build_names_fixture(&payload, &binary, flags);
        let timeout = Duration::from_secs(300);
        let tool = tools.ghidra_tool().expect("ghidra tool");
        let session = GhidraSession::new(tool, dir.path().join("cache"), timeout, timeout, timeout);
        let index = session.ensure_index(&binary).expect("index");
        let engine = DirectAnalysis::with_parts(
            tools,
            Some(makingrest_re::GhidraAnalysis::new(Arc::new(session))),
            DotnetAnalysis::new(None, dir.path(), Duration::from_secs(1)),
        );
        Some(Self {
            index,
            engine,
            binary,
            dir,
        })
    }

    fn log(&self) -> String {
        let sha = makingrest_wbcore::BinaryId::of_file(&self.binary)
            .unwrap()
            .0;
        let log = self.dir.path().join("cache/ghidra-v2").join(sha);
        std::fs::read_to_string(log.join("ghidra.log")).unwrap()
    }

    /// The one function whose name is `prefix` and an address, or `prefix` alone.
    fn only(&self, prefix: &str) -> &str {
        let mut found = self.index.functions.iter().filter(|f| {
            f.name.strip_prefix(prefix).is_some_and(|rest| {
                rest.is_empty()
                    || rest.strip_prefix('_').is_some_and(|address| {
                        address.len() > 4 && address.bytes().all(|b| b.is_ascii_hexdigit())
                    })
            })
        });
        let name = &found.next().unwrap_or_else(|| panic!("no {prefix}")).name;
        assert!(found.next().is_none(), "more than one {prefix}");
        name
    }

    fn pseudocode(&self, function: &str) -> (String, String) {
        let out = self
            .engine
            .decompile(
                &DecompileRequest {
                    path: self.binary.clone(),
                    address: None,
                    function: Some(function.into()),
                    view: "pseudocode".into(),
                    limit: None,
                },
                &never,
            )
            .unwrap_or_else(|e| panic!("{function}: {e}"));
        let code = out["pseudocode"].as_str().unwrap().to_string();
        eprintln!("{code}");
        (out["signature"].as_str().unwrap().to_string(), code)
    }
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn functions_are_named_and_typed_by_proof_without_rtti() {
    let Some(built) = Named::build(&["-fno-rtti"]) else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let names: Vec<&str> = built
        .index
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    eprintln!("{names:?}");
    assert!(
        built.log().contains("named 0 virtual methods from RTTI"),
        "there is RTTI"
    );
    for name in ["main", "Score", "Score_0", "__security_init_cookie"] {
        built.only(name);
    }
    // Only the API it is given to shows that this is a function at all.
    let worker = built.only("StartAddress").to_string();
    // The program's handler and that of the runtime both are one, so each has an address.
    let handlers = names
        .iter()
        .filter(|n| n.starts_with("TopLevelExceptionFilter_"));
    assert_eq!(handlers.count(), 2, "{names:?}");
    // Two exports share a body, and a thread function is also called directly. Neither has
    // one proven name.
    for wrong in ["FirstName_0", "SecondName_0"] {
        assert!(!names.contains(&wrong), "{names:?}");
    }

    let (signature, code) = built.pseudocode("main");
    assert_eq!(signature, "int main(int argc,char **argv)");
    assert!(code.contains(&format!(",{worker},")), "{code}");
    let shared = code
        .lines()
        .filter(|l| l.contains("CreateThread("))
        .find(|l| l.contains("FUN_"));
    assert!(shared.is_some(), "{code}");
    let (signature, _) = built.pseudocode(&worker);
    assert!(
        signature.contains(&format!("DWORD {worker}(LPVOID lpThreadParameter)")),
        "{signature}"
    );

    // Its callers read a whole register, so the truth value it returns is an `int`.
    let (_, code) = built.pseudocode("CountTicks");
    assert!(
        !code.contains("CONCAT") && !code.contains("extraout"),
        "{code}"
    );
    // It sets one byte, and the rest of the register is junk.
    let (signature, code) = built.pseudocode("IsPaused");
    assert_eq!(signature, "bool IsPaused(void)");
    assert!(
        !code.contains("CONCAT") && !code.contains("in_RAX"),
        "{code}"
    );
    for function in ["SetPair", "SumPair"] {
        let (_, code) = built.pseudocode(function);
        assert!(!code.contains("overlap"), "{code}");
        assert!(!code.contains("_DAT_"), "{code}");
    }
}

/// Games are this large, and Ghidra's own analysis then leaves every prototype out.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn callees_in_a_large_program_get_their_own_prototypes() {
    let Some(built) = Named::build(&["-fno-rtti", "-DLARGE"]) else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    // It only passes its arguments on, so their types and the result's are the callee's.
    let (signature, code) = built.pseudocode("Middle");
    assert_eq!(signature, "float Middle(float param_1,float param_2)");
    assert!(!code.contains("(float)FUN_"), "{code}");
    let (_, code) = built.pseudocode("CountTicks");
    assert!(
        !code.contains("CONCAT") && !code.contains("extraout"),
        "{code}"
    );
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn constructors_get_their_class_and_virtual_methods_keep_theirs() {
    let Some(built) = Named::build(&["-frtti", "-DCLASSES"]) else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let names: Vec<&str> = built
        .index
        .functions
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    eprintln!("{names:?}");
    for name in [
        "Weapon::Weapon",
        "operator_new",
        "Weapon::vfunc_0",
        "Rifle::vfunc_0",
    ] {
        built.only(name);
    }
    // Overloads would share a name, so each has its address.
    let rifles: Vec<&&str> = names
        .iter()
        .filter(|n| n.starts_with("Rifle::Rifle_"))
        .collect();
    assert_eq!(rifles.len(), 2, "{names:?}");
    // The destructor stores the table of `Weapon` too, and must not pass for a constructor.
    let weapons = names.iter().filter(|n| n.starts_with("Weapon::Weapon"));
    assert_eq!(weapons.count(), 1, "{names:?}");
    let (signature, code) = built.pseudocode(rifles[0]);
    assert!(signature.contains("(Rifle *this,"), "{signature}");
    assert!(code.contains("Weapon::Weapon((Weapon *)this,"), "{code}");
}

/// A struct whose first member is a class stores the table of that class when it is made, but
/// is not one.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn constructors_are_named_from_their_owning_class_not_its_first_member() {
    let maps = tempfile::tempdir().unwrap();
    let map = maps.path().join("names.map");
    let map_flag = format!("-Wl,/map:{}", map.display());
    let Some(built) = Named::build(&["-frtti", "-DCLASSES", &map_flag]) else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    // The linker knows whose constructor is where.
    let map = linker_map(&map);
    let named = |mangled: &str| -> Vec<&str> {
        let found: Vec<&str> = built
            .index
            .functions
            .iter()
            .filter(|f| {
                map.get(&f.entry_rva)
                    .is_some_and(|(names, _)| names.iter().any(|n| n.starts_with(mangled)))
            })
            .map(|f| f.name.as_str())
            .collect();
        eprintln!("{mangled}: {found:?}");
        found
    };
    assert_eq!(named("??0Vehicle@@"), ["Vehicle::Vehicle"]);
    assert_eq!(named("??0Turret@@"), ["Turret::Turret"]);
    for container in ["Mount", "Bracket", "Buoy"] {
        let names = named(&format!("??0{container}@@"));
        assert_eq!(names.len(), 1, "{container}: {names:?}");
        assert!(names[0].starts_with("FUN_"), "{container}: {names:?}");
    }
    for name in ["Turret::Turret_", "Vehicle::Turret", "Beacon::Beacon"] {
        let wrong = built
            .index
            .functions
            .iter()
            .find(|f| f.name.starts_with(name));
        assert!(wrong.is_none(), "{wrong:?}");
    }
    let (signature, _) = built.pseudocode("Vehicle::Vehicle");
    assert!(signature.contains("(Vehicle *this,"), "{signature}");
}

/// An upgrade of MakingRest puts other scripts in the same folder, with files that may be
/// older than the classes Ghidra compiled from the ones before.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn an_edited_script_runs_even_when_its_file_is_older() {
    let Some((mut tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("makingrest-edited-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("rtti.dll");
    build_rtti_fixture(&payload, &binary);
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    for file in std::fs::read_dir(tools.script_dir.as_ref().unwrap()).unwrap() {
        let file = file.unwrap().path();
        std::fs::copy(&file, scripts.join(file.file_name().unwrap())).unwrap();
    }
    let script = scripts.join("ExportXrefs.java");
    let original = std::fs::read_to_string(&script).unwrap();
    let start = "String[] args = getScriptArgs();";
    assert_eq!(original.matches(start).count(), 1);
    let release = |version: &str| {
        let text = original.replace(start, &format!("println(\"EDITION {version}\"); {start}"));
        std::fs::write(&script, text).unwrap();
        let file = std::fs::File::options().write(true).open(&script).unwrap();
        let last_year = std::time::SystemTime::now() - Duration::from_secs(365 * 24 * 60 * 60);
        file.set_modified(last_year).unwrap();
    };
    tools.script_dir = Some(scripts.clone());
    let cache = dir.path().join("cache");
    let timeout = Duration::from_secs(300);
    let tool = tools.ghidra_tool().expect("ghidra tool");
    let session = GhidraSession::new(tool, &cache, timeout, timeout, timeout);
    release("one");
    let index = session.ensure_index(&binary).expect("index");
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let log = cache.join("ghidra-v2").join(sha).join("ghidra.log");
    // Each asks about another function, as the answers are kept.
    let ran = |function: usize| {
        let rva = index.functions[function].entry_rva;
        session.xrefs(&binary, &[rva]).expect("xrefs");
        let log = std::fs::read_to_string(&log).unwrap();
        let edition = log.split("> EDITION ").nth(1).expect("the script ran");
        edition.split_whitespace().next().unwrap().to_string()
    };
    assert_eq!(ran(0), "one");
    release("two");
    assert_eq!(ran(1), "two");
}

/// Ghidra 12.2 can wait for itself forever when several threads change functions, which
/// `OneWorker.java` explains. That is too rare to wait for in a test, so this one counts them.
#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn only_one_thread_changes_functions_during_analysis() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("makingrest-workers-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("names.exe");
    build_names_fixture(&payload, &binary, &["-frtti", "-DCLASSES"]);
    let tool = tools.ghidra_tool().expect("ghidra tool");
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    for file in std::fs::read_dir(&tool.script_dir).unwrap() {
        let file = file.unwrap().path();
        std::fs::copy(&file, scripts.join(file.file_name().unwrap())).unwrap();
    }
    let probe = "tests/fixtures/WorkerProbe.java";
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join(probe),
        scripts.join("WorkerProbe.java"),
    )
    .unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let import = binary.to_str().unwrap();
    let index = dir.path().join("functions.json");
    let workers = |args: &[&str]| -> Vec<usize> {
        let mut command = std::process::Command::new("cmd.exe");
        command.arg("/C").arg(&tool.headless).arg(&project);
        command.arg("workers").args(args);
        command.args(["-postScript", "WorkerProbe.java", "-scriptPath"]);
        command.arg(&scripts);
        if let Some(java) = &tool.java_home {
            command.env("JAVA_HOME", java);
        }
        let output = command.output().unwrap();
        let log = String::from_utf8_lossy(&output.stdout);
        let found = log.split("> WORKERS ").nth(1).unwrap_or_else(|| {
            panic!("{log}{}", String::from_utf8_lossy(&output.stderr));
        });
        eprintln!("{args:?}: {}", found.lines().next().unwrap());
        let numbers = found.split_whitespace().take(3);
        numbers.map(|n| n.parse().unwrap()).collect()
    };

    // Left alone it has as many as there are processors, so the probe does see them.
    let alone = workers(&["-import", import, "-readOnly"]);
    assert!(alone[2] > 100, "{alone:?}");
    if std::thread::available_parallelism().unwrap().get() > 2 {
        assert!(alone[0] > 1, "{alone:?}");
    }
    let new = workers(&["-import", import, "-preScript", "SelectSignatures.java"]);
    assert_eq!(new[..2], [1, 1], "a new program");
    let opened = workers(&[
        "-process",
        "names.exe",
        "-noanalysis",
        "-postScript",
        "ExportFunctions.java",
        index.to_str().unwrap(),
        "name-methods",
    ]);
    assert_eq!(opened[..2], [1, 1], "a project from an earlier run");
}
/// The index script as version 2 of the cache had it: no names from RTTI.
fn write_version_2_scripts(current: &Path, out: &Path) {
    std::fs::create_dir_all(out).unwrap();
    // The script does not compile without the classes it uses.
    for file in std::fs::read_dir(current).unwrap() {
        let file = file.unwrap().path();
        std::fs::copy(&file, out.join(file.file_name().unwrap())).unwrap();
    }
    let text = std::fs::read_to_string(current.join("ExportFunctions.java")).unwrap();
    let version = format!(
        r#"\"cache_version\":{},"#,
        makingrest_static::ghidra::GHIDRA_CACHE_VERSION
    );
    let naming = r#"args[1].equals("name-methods")"#;
    assert!(text.contains(&version) && text.contains(naming));
    let old = text
        .replace(&version, r#"\"cache_version\":2,"#)
        .replace(naming, "false");
    std::fs::write(out.join("ExportFunctions.java"), old).unwrap();
}

#[test]
#[ignore = "needs the bundled Ghidra, JDK, and clang in the installed payload"]
fn an_old_project_gains_class_names_without_a_new_analysis() {
    let Some((tools, payload)) = payload_tools() else {
        eprintln!("no bundled Ghidra found; skipping");
        return;
    };
    let dir = tempfile::Builder::new()
        .prefix("makingrest-upgrade-")
        .tempdir()
        .unwrap();
    let binary = dir.path().join("rtti.dll");
    build_rtti_fixture(&payload, &binary);
    let current = tools.ghidra_tool().expect("ghidra tool");
    let mut old = current.clone();
    old.script_dir = dir.path().join("scripts");
    write_version_2_scripts(&current.script_dir, &old.script_dir);
    let cache = dir.path().join("cache");
    let session = |tool| {
        let timeout = Duration::from_secs(300);
        GhidraSession::new(tool, &cache, timeout, timeout, timeout)
    };
    // The import works; only its index is refused, for being version 2.
    session(old).ensure_index(&binary).unwrap_err();
    let sha = makingrest_wbcore::BinaryId::of_file(&binary).unwrap().0;
    let work = cache.join("ghidra-v2").join(sha);
    let index = std::fs::read_to_string(work.join("functions.json")).unwrap();
    assert!(index.contains("FUN_1800011b0"), "{index}");
    assert!(!index.contains("vfunc_"), "{index}");
    let mut meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(work.join("meta.json")).unwrap()).unwrap();
    meta["cache_version"] = json!(2);
    std::fs::write(work.join("meta.json"), meta.to_string()).unwrap();

    let upgraded = session(current);
    let index = upgraded.ensure_index(&binary).expect("upgrade");
    let method = index.by_name("Player::vfunc_0").expect("a class name");
    let log = std::fs::read_to_string(work.join("ghidra.log")).unwrap();
    assert!(
        log.contains("-process") && !log.contains("-import"),
        "{log}"
    );
    assert!(!log.contains("ANALYZING all memory"), "{log}");
    // A separate, read-only run sees the names, so they were saved in the project.
    let function = upgraded.decompile(&binary, method.entry_rva).unwrap();
    let code = function.pseudo_c.unwrap();
    assert!(code.contains("Player::vfunc_0(Player *this,"), "{code}");
    assert!(code.contains("Entity::vfunc_0("), "{code}");
    assert!(code.contains("this->field_0x"), "{code}");
    assert_eq!(upgraded.counters().analysis_runs, 2, "upgrade, decompile");
}

#[test]
#[ignore = "needs the bundled dnSpyEx and a .NET assembly"]
fn dnspy_cache_builds_and_serves_types_and_csharp() {
    let Some((tools, _)) = payload_tools() else {
        eprintln!("no payload; skipping");
        return;
    };
    let dnspy = tools.dnspy.clone().expect("dnspy path");
    let binary = PathBuf::from(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\mscorlib.dll");
    if !binary.is_file() {
        eprintln!("no mscorlib.dll; skipping");
        return;
    }
    let cache = tempfile::tempdir().unwrap();
    let analysis = DotnetAnalysis::new(Some(dnspy), cache.path(), Duration::from_secs(300));
    let types = analysis
        .inspect_types(&binary, Some("System.String"), 5)
        .expect("types");
    eprintln!("types: {}", types["types"].as_array().map_or(0, Vec::len));
    assert!(!types["types"].as_array().unwrap().is_empty(), "{types}");
    let pseudo = analysis
        .decompile(&binary, "System.String.Trim", "pseudocode")
        .expect("pseudocode");
    assert!(pseudo["pseudocode"].as_str().is_some());
    eprintln!(
        "pseudo sample: {}",
        pseudo["pseudocode"]
            .as_str()
            .unwrap()
            .chars()
            .take(200)
            .collect::<String>()
    );
}
