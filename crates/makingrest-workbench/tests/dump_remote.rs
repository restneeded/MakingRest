//! `dump run` in a DMA run: the game's IL2CPP or Mono files are copied from the paired machine,
//! here an agent on loopback, and dumped from the copies. `static`, `session init` and
//! `mem trace-writer` read such copies too.
#![cfg(windows)]

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::sources_for;
use makingrest_control::FakeDesktop;
use makingrest_remote::{AgentServer, AgentServerConfig, BindMode, TlsIdentity, pair_now};
use makingrest_wbcore::menu::sha256_hex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const DUMP: &str = r#"
// Image 0: Assembly-CSharp.dll - 0

// Namespace: 
public class Player // TypeDefIndex: 0
{
	// Fields
	private int health; // 0x10
}
"#;

/// Stands in for the bundled dumper: records what it was given and writes a fixed dump.
const DUMPER: &str = "@echo off\r\n\
    >\"%~3\\args.txt\" echo %~1\r\n\
    >>\"%~3\\args.txt\" echo %~2\r\n\
    copy /y \"%~dp0sample.txt\" \"%~3\\dump.cs\" >nul\r\n";

struct Env {
    dir: tempfile::TempDir,
    endpoint: String,
}

impl Env {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn command(&self, wb: &str, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"));
        command
            .args(args)
            .env("MAKINGREST_HOME", self.path("home"))
            .env("MAKINGREST_WORKBENCH_DIR", self.path(wb))
            .env("MAKINGREST_DB", self.path(wb).join("binary.db"))
            .env("MAKINGREST_ROOT", self.path("root"))
            .env_remove("MAKINGREST_RUN_ID");
        command
    }

    /// `dump run` in a DMA run that declared `exe` and `dir`, with its files under `wb`.
    fn dump(&self, wb: &str, exe: &Path, dir: Option<&Path>, args: &[&str]) -> (i32, Value) {
        let args = [&["dump", "run"], args].concat();
        self.dma(wb, exe, dir, &args)
    }

    /// Any command in a DMA run that declared `exe` and `dir`.
    fn dma(&self, wb: &str, exe: &Path, dir: Option<&Path>, args: &[&str]) -> (i32, Value) {
        let mut command = self.command(wb, args);
        command
            .env("MAKINGREST_MODE", "dma")
            .env("MAKINGREST_REMOTE_ENDPOINT", &self.endpoint)
            .env("MAKINGREST_REMOTE_TARGET_EXE", exe)
            .env_remove("MAKINGREST_REMOTE_GAME_DIR");
        if let Some(dir) = dir {
            command.env("MAKINGREST_REMOTE_GAME_DIR", dir);
        }
        run(&mut command)
    }

    /// Stages the stand-in dumper as the only bundled tool, so using any other fails.
    fn stage_dumper(&self) {
        let payload = self.path("root").join("payload");
        let tool = payload.join("tools").join("il2cppdumper");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::write(tool.join("dumper.cmd"), DUMPER).unwrap();
        std::fs::write(tool.join("sample.txt"), DUMP).unwrap();
        let pins = self.path("pins.toml");
        std::fs::write(
            &pins,
            r#"
schema = 1
payload_revision = 1
[entries.il2cppdumper]
version = "1.0"
kind = "tree"
path = "tools/il2cppdumper"
entry = "tools/il2cppdumper/dumper.cmd"
"#,
        )
        .unwrap();
        let mut command = self.command("stage", &["payload", "manifest", "--pins"]);
        command
            .arg(&pins)
            .arg("--stage")
            .arg(&payload)
            .arg("--out")
            .arg(payload.join("manifest.json"));
        let (exit, value) = run(&mut command);
        assert_eq!(exit, 0, "{value}");
    }
}

fn run(command: &mut Command) -> (i32, Value) {
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("{command:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    (output.status.code().unwrap_or(-1), value)
}

/// Where the copies and the dump of `exe` belong.
fn key(exe: &Path) -> String {
    sha256_hex(exe.to_str().unwrap().to_lowercase().as_bytes())[..16].to_string()
}

/// A Unity game's folder, whose program does nothing.
struct Game {
    dir: PathBuf,
    exe: PathBuf,
    metadata: PathBuf,
}

impl Game {
    fn new(dir: PathBuf) -> Self {
        let metadata = dir
            .join(r"Fixture Game_Data\il2cpp_data\Metadata")
            .join("global-metadata.dat");
        std::fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let exe = dir.join("Fixture Game.exe");
        std::fs::copy(PathBuf::from(system).join(r"System32\where.exe"), &exe).unwrap();
        std::fs::write(dir.join("GameAssembly.dll"), b"game library").unwrap();
        std::fs::write(&metadata, b"game metadata").unwrap();
        Self { dir, exe, metadata }
    }
}

fn dumps_the_copied_files(env: &Env, game: &Game) {
    let il2cpp = ["game", "--engine", "unity_il2cpp"];
    let (exit, value) = env.dump("wb", &game.exe, Some(&game.dir), &il2cpp);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["status"], "dumped");
    // The facts belong to the program's hash, as they do for a local game.
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    assert_eq!(value["binary_id"], json!(sha256));
    assert!(value["facts_written"].as_u64().unwrap() > 0, "{value}");

    let key = key(&game.exe);
    let files = env.path("wb").join("target-files").join(&key);
    let assembly = files.join("GameAssembly.dll");
    let metadata = files.join(r"Fixture Game_Data\il2cpp_data\Metadata\global-metadata.dat");
    for (copy, original) in [
        (&files.join("Fixture Game.exe"), &game.exe),
        (&assembly, &game.dir.join("GameAssembly.dll")),
        (&metadata, &game.metadata),
    ] {
        assert!(
            std::fs::read(copy).unwrap() == std::fs::read(original).unwrap(),
            "{}",
            copy.display()
        );
    }

    // The dumper was given the copies, not the game's own files.
    let out_dir = env.path("wb").join("dumps").join(format!("il2cpp-{key}"));
    assert_eq!(value["output"], json!(out_dir.join("dump.cs")));
    let args = std::fs::read_to_string(out_dir.join("args.txt")).unwrap();
    let args: Vec<PathBuf> = args.lines().map(PathBuf::from).collect();
    assert_eq!(args, [assembly.clone(), metadata]);

    // An import stores the engine for the program's hash, so it need not be named again. An
    // updated library is copied again though the program is the same.
    let mut import = env.command("wb", &["dump", "import", "--file"]);
    import.arg(out_dir.join("dump.cs"));
    import.arg("--binary").arg(files.join("Fixture Game.exe"));
    let (exit, value) = run(&mut import);
    assert_eq!(exit, 0, "{value}");
    std::fs::write(game.dir.join("GameAssembly.dll"), b"updated library").unwrap();
    let (exit, value) = env.dump("wb", &game.exe, None, &["game"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["status"], "dumped");
    assert_eq!(std::fs::read(&assembly).unwrap(), b"updated library");
}

/// A pid in a DMA run belongs to the paired machine, even if a process here has it too.
fn ignores_local_processes(env: &Env, game: &Game) {
    let pid = std::process::id().to_string();
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    for args in [
        vec![pid.as_str(), "--engine", "unity_il2cpp"],
        vec!["game", "--pid", &pid, "--engine", "unity_il2cpp"],
    ] {
        let (exit, value) = env.dump("wb-pid", &game.exe, Some(&game.dir), &args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        assert_eq!(value["binary_id"], json!(sha256), "{args:?}");
        let output = PathBuf::from(value["output"].as_str().unwrap());
        let folder = output.parent().unwrap().file_name().unwrap();
        assert_eq!(
            folder.to_str().unwrap(),
            format!("il2cpp-{}", key(&game.exe))
        );
    }
}

fn an_engine_it_cannot_dump_is_not_guessed(env: &Env, game: &Game) {
    let (exit, value) = env.dump("wb-engine", &game.exe, Some(&game.dir), &["game"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["status"], "engine_unknown");
    let args = ["game", "--engine", "unreal"];
    let (exit, value) = env.dump("wb-engine", &game.exe, Some(&game.dir), &args);
    assert_eq!((exit, &value["code"]), (1, &json!("DumpUnavailable")));
    assert!(!env.path("wb-engine").join("dumps").exists());
}

fn a_refused_copy_keeps_its_code_and_runs_no_dumper(env: &Env, game: &Game) {
    let args = ["game", "--engine", "unity_il2cpp"];
    let no_metadata = Game::new(env.path("games").join("No Metadata"));
    std::fs::remove_file(&no_metadata.metadata).unwrap();
    for (wb, exe, dir, code) in [
        (
            "wb-missing",
            &no_metadata.exe,
            &no_metadata.dir,
            "BadTargetPath",
        ),
        ("wb-outside", &no_metadata.exe, &game.dir, "OutsideTarget"),
    ] {
        let (exit, value) = env.dump(wb, exe, Some(dir), &args);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
        assert!(!env.path(wb).join("dumps").exists(), "{code}");
    }
}

/// Makes `game` a Mono game, and returns its Managed folder.
fn stage_managed(game: &Game) -> PathBuf {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps/unity-mono");
    let managed = game.dir.join(r"Fixture Game_Data\Managed");
    std::fs::create_dir_all(&managed).unwrap();
    for name in ["Assembly-CSharp.dll", "UnityEngine.CoreModule.dll"] {
        std::fs::copy(fixtures.join(name), managed.join(name)).unwrap();
    }
    managed
}

fn dumps_a_mono_game_from_its_assemblies(env: &Env) {
    let game = Game::new(env.path("games").join("Mono"));
    let managed = stage_managed(&game);
    let optional = "Assembly-CSharp-firstpass.dll";
    std::fs::copy(managed.join("Assembly-CSharp.dll"), managed.join(optional)).unwrap();
    let args = ["game", "--engine", "unity_mono"];
    let (exit, value) = env.dump("wb-mono", &game.exe, Some(&game.dir), &args);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["status"], "dumped");
    assert_eq!(value["engine"], "unity_mono");
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    assert_eq!(value["binary_id"], json!(sha256));

    let files = env.path("wb-mono").join("target-files");
    let copies = files
        .join(key(&game.exe))
        .join(r"Fixture Game_Data\Managed");
    assert_eq!(value["output"], json!(copies.join("Assembly-CSharp.dll")));
    for name in [
        "Assembly-CSharp.dll",
        "UnityEngine.CoreModule.dll",
        optional,
    ] {
        assert!(
            std::fs::read(copies.join(name)).unwrap() == std::fs::read(managed.join(name)).unwrap(),
            "{name}"
        );
    }
    assert!(!env.path("wb-mono").join("dumps").exists(), "no dumper ran");

    // The offsets are the ones a dump of the game's own folder has.
    let model = makingrest_dump::import_file(&managed.join("Assembly-CSharp.dll")).unwrap();
    assert_eq!(model.find_field("Player", "alive").unwrap().offset, 0x48);
    let mut expected = BinaryDb::open_in_memory().unwrap();
    makingrest_dump::apply_to_db(&mut expected, &sha256, &model, None).unwrap();
    let fields = |db: &BinaryDb| -> Vec<_> {
        let facts = db.facts_of_kind(&sha256, "field").unwrap();
        facts
            .into_iter()
            .map(|f| (f.key, f.value, f.status))
            .collect()
    };
    let stored = BinaryDb::open(&env.path("wb-mono").join("binary.db")).unwrap();
    assert!(!fields(&stored).is_empty());
    assert_eq!(fields(&stored), fields(&expected));

    // An assembly the game no longer has does not stay behind.
    std::fs::remove_file(managed.join(optional)).unwrap();
    let (exit, value) = env.dump("wb-mono", &game.exe, Some(&game.dir), &args);
    assert_eq!(exit, 0, "{value}");
    assert!(!copies.join(optional).exists());
}

/// Without Unity's assemblies there would be a dump, but one with no offsets.
fn a_mono_game_without_unity_assemblies_is_refused(env: &Env) {
    let game = Game::new(env.path("games").join("No Unity"));
    let managed = stage_managed(&game);
    let args = ["game", "--engine", "unity_mono"];
    let (exit, value) = env.dump("wb-had-unity", &game.exe, Some(&game.dir), &args);
    assert_eq!(exit, 0, "{value}");
    std::fs::remove_file(managed.join("UnityEngine.CoreModule.dll")).unwrap();
    // A copy from an earlier dump does not stand in for the missing file.
    for wb in ["wb-no-unity", "wb-had-unity"] {
        let (exit, value) = env.dump(wb, &game.exe, Some(&game.dir), &args);
        assert_eq!((exit, &value["code"]), (1, &json!("DumpUnavailable")));
        let message = value["message"].as_str().unwrap();
        assert!(message.contains("UnityEngine.CoreModule.dll"), "{message}");
    }
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    let db = BinaryDb::open(&env.path("wb-no-unity").join("binary.db")).unwrap();
    assert!(db.facts_of_kind(&sha256, "field").unwrap().is_empty());
}

/// Something the disassembled code calls or jumps to, which therefore has a reference.
fn called_rva(disasm: &Value, base: u64) -> String {
    let instructions = disasm["report"]["instructions"].as_array().unwrap();
    let called = instructions
        .iter()
        .filter(|i| ["call", "jmp"].contains(&i["mnemonic"].as_str().unwrap()))
        .find_map(|i| i["op_str"].as_str()?.strip_prefix("0x"))
        .unwrap_or_else(|| panic!("no direct call in {disasm}"));
    format!("0x{:x}", u64::from_str_radix(called, 16).unwrap() - base)
}

/// A path that is no file here names one in the game's folder, and the output is the same as
/// for the file itself.
fn static_commands_read_a_copy(env: &Env, game: &Game) {
    let name = "Fixture Game.exe";
    let original = game.exe.to_str().unwrap();
    let remote = |args: &[&str]| {
        let args = [&["static"], args, &["--binary", name]].concat();
        let (exit, value) = env.dma("wb-static", &game.exe, Some(&game.dir), &args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    };
    let local = |args: &[&str]| {
        let args = [&["static"], args, &["--binary", original]].concat();
        let (exit, value) = run(&mut env.command("wb-static-local", &args));
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    };

    let mut copied = remote(&["inspect"]);
    let mut expected = local(&["inspect"]);
    let files = env.path("wb-static").join("target-files");
    let copy = files.join(key(&game.exe)).join(name);
    assert_eq!(copied["inspect"]["path"].take(), json!(copy));
    assert_eq!(expected["inspect"]["path"].take(), json!(original));
    assert_eq!(copied, expected);
    assert_eq!(
        std::fs::read(&copy).unwrap(),
        std::fs::read(&game.exe).unwrap()
    );

    let entry = expected["inspect"]["entry_rva"].as_u64().unwrap();
    let base = expected["inspect"]["image_base"].as_u64().unwrap();
    let at = format!("0x{entry:x}");
    let args = ["disasm", "--rva", &at, "--len", "32"];
    let disasm = local(&args);
    assert_eq!(remote(&args), disasm);

    let to = called_rva(&disasm, base);
    let args = ["xrefs", "--to", &to];
    let xrefs = local(&args);
    assert!(xrefs["count"].as_u64().unwrap() > 0, "{xrefs}");
    assert_eq!(remote(&args), xrefs);
}

/// Signatures belong to the hash of the file on the paired machine, and say it came from
/// there and not from the copy.
fn signatures_name_the_remote_file(env: &Env, game: &Game) {
    let wb = "wb-sig";
    let name = "Fixture Game.exe";
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    let args = ["static", "inspect", "--binary", name];
    let (_, value) = env.dma(wb, &game.exe, Some(&game.dir), &args);
    let entry = value["inspect"]["entry_rva"].as_u64().unwrap();
    let at = format!("0x{entry:x}");
    let batch = json!([{"at": at, "len": 16, "name": "batched"}]).to_string();
    let single = ["--at", &at, "--len", "16", "--name", "single"];
    for extra in [&single[..], &["--batch", &batch]] {
        let args = [&["static", "sig", "make", "--binary", name], extra].concat();
        let (exit, value) = env.dma(wb, &game.exe, Some(&game.dir), &args);
        assert_eq!(exit, 0, "{value}");
        assert_eq!(value["binary_id"], json!(sha256));
        assert_eq!(value["module_hint"], name);
    }

    let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
    let evidence = format!("static sig make at {} + {at}", game.exe.display());
    let mut values = Vec::new();
    for name in ["single", "batched"] {
        let fact = db.find_fact(&sha256, "signature", name).unwrap().unwrap();
        let sources = sources_for(db.conn(), fact.id, fact.revision).unwrap();
        let stored: Vec<_> = sources.iter().map(|s| s.evidence.as_deref()).collect();
        assert_eq!(stored, [Some(evidence.as_str())]);
        values.push(fact.value);
    }
    assert_eq!(values[0], values[1]);
    // No stored row points at the copy.
    for row in db.binaries().unwrap() {
        assert_eq!((row.binary_id, row.path), (sha256.clone(), String::new()));
    }
}

fn static_commands_keep_the_code_of_a_refused_file(env: &Env, game: &Game) {
    std::fs::write(game.dir.join("Content.pak"), b"game content").unwrap();
    let elsewhere = env.path("games").join("elsewhere.dll");
    let commands = [
        &["inspect"][..],
        &["disasm", "--rva", "0x1000", "--len", "16"],
        &["xrefs", "--to", "0x1000"],
        &["sig", "make", "--at", "0x1000", "--len", "16"],
        &["sig", "make", "--batch", r#"[{"at": 4096, "len": 16}]"#],
    ];
    for (binary, code) in [
        (r"..\other.dll", "OutsideTarget"),
        (elsewhere.to_str().unwrap(), "OutsideTarget"),
        ("Content.pak", "TargetFileTypeRefused"),
    ] {
        for command in commands {
            let args = [&["static"], command, &["--binary", binary]].concat();
            let (exit, value) = env.dma("wb-refused", &game.exe, Some(&game.dir), &args);
            assert_eq!(
                (exit, &value["code"]),
                (1, &json!(code)),
                "{args:?}: {value}"
            );
        }
    }
    let copies = env.path("wb-refused").join("target-files");
    assert!(!copies.join(key(&game.exe)).join("Content.pak").exists());
}

/// Writes a stand-in for a MemProcFS mount with the process 4242 and these modules, each a
/// name, a base and a path. A path with no folder is no file here, so it is the paired
/// machine's.
fn mount(env: &Env, modules: &[(&str, u64, &str)]) -> String {
    let mount = env.path("mount");
    let process = mount.join("pid").join("4242");
    std::fs::create_dir_all(&process).unwrap();
    std::fs::write(process.join("memory.pmem"), [7u8; 0x2000]).unwrap();
    std::fs::write(process.join("maps.txt"), "0x1000 0x1000 r image\n").unwrap();
    let lines = modules
        .iter()
        .map(|(name, base, path)| format!("{name} 0x{base:x} 0x100000 {path}\n"));
    std::fs::write(process.join("modules.txt"), lines.collect::<String>()).unwrap();
    mount.to_str().unwrap().to_string()
}

/// A `mem` command on the process of `mount`.
fn mem(env: &Env, wb: &str, game: &Game, mount: &str, args: &[&str]) -> (i32, Value) {
    let target = ["--pid", "4242", "--root", "dma", "--dma-root", mount];
    let args = [&["mem"], args, &target].concat();
    env.dma(wb, &game.exe, Some(&game.dir), &args)
}

/// The session and its row are those of the file itself, and nothing names the copy.
fn a_session_is_on_the_remote_file(env: &Env, game: &Game) {
    let wb = "wb-session";
    let name = "Fixture Game.exe";
    let original = game.exe.to_str().unwrap();
    let args = ["session", "init", "--binary", name];
    let (exit, session) = env.dma(wb, &game.exe, Some(&game.dir), &args);
    assert_eq!(exit, 0, "{session}");
    let args = ["session", "init", "--binary", original];
    let (exit, expected) = run(&mut env.command("wb-session-local", &args));
    assert_eq!(exit, 0, "{expected}");
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    assert_eq!(session["binary"]["sha256"], json!(sha256));
    assert_eq!(session["binary"]["path"], json!(original));
    assert_eq!(session["binary"], expected["binary"]);
    assert_eq!(session["root_kind"], "file");
    let copies = env.path(wb).join("target-files").join(key(&game.exe));
    assert!(copies.join(name).is_file());

    let row = |wb: &str| {
        let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
        let mut rows = db.binaries().unwrap();
        assert_eq!(rows.len(), 1);
        let row = rows.remove(0);
        (row.binary_id, row.path, row.size, row.arch, row.image_base)
    };
    assert_eq!(row(wb), row("wb-session-local"));

    // What is read in the program's module belongs to that hash.
    let mount = mount(env, &[("Game", 0x1000, name)]);
    let args = ["read", "--module", name, "--rva", "0x10", "--type", "u8"];
    let (exit, value) = mem(env, wb, game, &mount, &args);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["value"], 7);
    assert_eq!(value["binary_sha256"], json!(sha256));
}

fn trace_writer_reads_a_copy_of_the_module(env: &Env, game: &Game) {
    let wb = "wb-trace";
    let module = game.dir.join("Engine.dll");
    std::fs::copy(&game.exe, &module).unwrap();
    let local = |args: &[&str]| {
        let args = [&["static"], args, &["--binary", module.to_str().unwrap()]].concat();
        let (exit, value) = run(&mut env.command("wb-trace-local", &args));
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    };
    let inspect = local(&["inspect"]);
    let entry = inspect["inspect"]["entry_rva"].as_u64().unwrap();
    let base = inspect["inspect"]["image_base"].as_u64().unwrap();
    let at = format!("0x{entry:x}");
    let disasm = local(&["disasm", "--rva", &at, "--len", "32"]);
    let rva = called_rva(&disasm, base);
    let xrefs = local(&["xrefs", "--to", &rva]);

    // The module's name is not the file's, so the session's binary cannot stand in for it.
    let mount = mount(env, &[("Engine", 0x100000, "Engine.dll")]);
    let args = ["trace-writer", "--module", "Engine.dll", "--rva", &rva];
    let trace = || mem(env, wb, game, &mount, &args);
    let from = |list: &Value| -> Vec<u64> {
        let list = list.as_array().unwrap().iter();
        list.map(|x| x["from_rva"].as_u64().unwrap()).collect()
    };
    let (exit, value) = trace();
    assert_eq!(exit, 0, "{value}");
    assert!(!from(&value["candidates"]).is_empty(), "{value}");
    assert_eq!(from(&value["candidates"]), from(&xrefs["xrefs"]));
    let copies = env.path(wb).join("target-files").join(key(&game.exe));
    assert!(copies.join("Engine.dll").is_file());

    // Once a session is on the module, an updated file is not taken for it.
    let init = ["session", "init", "--binary", "Engine.dll"];
    let (exit, value) = env.dma(wb, &game.exe, Some(&game.dir), &init);
    assert_eq!(exit, 0, "{value}");
    let (exit, value) = trace();
    assert_eq!(exit, 0, "{value}");
    let mut updated = std::fs::read(&module).unwrap();
    updated.push(0);
    std::fs::write(&module, updated).unwrap();
    let (exit, value) = trace();
    assert_eq!((exit, &value["code"]), (1, &json!("BinaryChanged")));
}

fn sessions_and_modules_keep_the_code_of_a_refused_file(env: &Env, game: &Game) {
    let wb = "wb-refused-session";
    std::fs::write(game.dir.join("Content.pak"), b"game content").unwrap();
    let elsewhere = env.path("games").join("elsewhere.dll");
    for (path, code) in [
        (r"..\other.dll", "OutsideTarget"),
        (elsewhere.to_str().unwrap(), "OutsideTarget"),
        ("Content.pak", "TargetFileTypeRefused"),
        ("Missing.dll", "BadTargetPath"),
    ] {
        let args = ["session", "init", "--binary", path];
        let (exit, value) = env.dma(wb, &game.exe, Some(&game.dir), &args);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{path}: {value}");

        let mount = mount(env, &[("Module", 0x100000, path)]);
        let args = ["trace-writer", "--module", "Module", "--rva", "0x1000"];
        let (exit, value) = mem(env, wb, game, &mount, &args);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{path}: {value}");
    }
    assert!(!env.path(wb).join("session.json").exists());
}

/// The only test in this file, because it sets this process's `MAKINGREST_HOME`.
#[test]
fn a_dma_run_dumps_the_declared_game_from_copies_of_its_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    // SAFETY: nothing else in this process is running yet.
    unsafe { std::env::set_var("MAKINGREST_HOME", &home) };

    let agent = dir.path().join("agent");
    let config = AgentServerConfig {
        bind: BindMode::Loopback,
        port: 0,
        auto_confirm: true,
        staging_root: dir.path().join("staging"),
        pairing_path: agent.join("pairing.json"),
        log_path: agent.join("agent.log"),
        ..AgentServerConfig::new(TlsIdentity::generate("makingrest-agent").unwrap())
    };
    let (mut server, addr) =
        AgentServer::bind(config, Box::new(FakeDesktop::new(Vec::new()))).unwrap();
    let env = Env {
        dir,
        endpoint: format!("127.0.0.1:{}", addr.port()),
    };
    env.stage_dumper();
    let game = Game::new(env.path("games").join("Fixture Game"));

    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            /// Lets the agent end when an assertion fails here too.
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
            let _stop = Stop(&stop);
            pair_now(&env.endpoint).unwrap();
            dumps_the_copied_files(&env, &game);
            ignores_local_processes(&env, &game);
            an_engine_it_cannot_dump_is_not_guessed(&env, &game);
            a_refused_copy_keeps_its_code_and_runs_no_dumper(&env, &game);
            dumps_a_mono_game_from_its_assemblies(&env);
            a_mono_game_without_unity_assemblies_is_refused(&env);
            static_commands_read_a_copy(&env, &game);
            signatures_name_the_remote_file(&env, &game);
            static_commands_keep_the_code_of_a_refused_file(&env, &game);
            a_session_is_on_the_remote_file(&env, &game);
            trace_writer_reads_a_copy_of_the_module(&env, &game);
            sessions_and_modules_keep_the_code_of_a_refused_file(&env, &game);
        });
        server.serve_until(&stop);
        client.join().unwrap();
    });
}
