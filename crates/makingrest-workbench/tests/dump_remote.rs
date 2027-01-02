//! `dump run` in a DMA run: the game's IL2CPP or Mono files are copied from the paired machine,
//! here an agent on loopback, and dumped from the copies. An Unreal game is dumped from a copy
//! of its MemProcFS minidump. Other commands that read a binary or
//! need its hash use such copies too.
#![cfg(windows)]

#[path = "../../makingrest-static/tests/cpp2il_dll/mod.rs"]
mod cpp2il_dll;

use makingrest_bindb::BinaryDb;
use makingrest_bindb::facts::sources_for;
use makingrest_control::FakeDesktop;
use makingrest_remote::{AgentServer, AgentServerConfig, BindMode, TlsIdentity, pair_now};
use makingrest_static::{PeFile, direct_call_xrefs, disasm, rip_relative_xrefs};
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

	// Methods

	// RVA: 0x1200 Offset: 0x600 VA: 0x180001200
	public void Hit(float amount) { }
}
"#;

/// Stands in for Cpp2IL: logs how it was run, writes a fixed assembly, and then fails for a
/// library that says `broken`.
const CPP2IL: &str = "@echo off\r\n\
    echo cwd %cd%\r\n\
    dir /b\r\n\
    echo args %*\r\n\
    copy /y \"%~dp0sample.bin\" \"%~2\\Assembly-CSharp.dll\" >nul\r\n\
    findstr broken \"%~8\" >nul && exit /b 1\r\n\
    exit /b 0\r\n";

/// Stands in for the bundled dumper: records what it was given and writes a fixed dump.
const DUMPER: &str = "@echo off\r\n\
    >\"%~3\\args.txt\" echo %~1\r\n\
    >>\"%~3\\args.txt\" echo %~2\r\n\
    copy /y \"%~dp0sample.txt\" \"%~3\\dump.cs\" >nul\r\n";

/// Stands in for Zircon run as `dump --dump <minidump> --script --defaults -o <out>`. It fails
/// when the minidump says so, and otherwise records its arguments and writes a fixed dump.
const ZIRCON: &str = "@echo off\r\n\
    findstr /c:\"no engine\" \"%~3\" >nul && (echo no object array 1>&2 & exit /b 3)\r\n\
    >\"%~7.args\" echo %1 %2 %4 %5 %6\r\n\
    >>\"%~7.args\" echo %~3\r\n\
    copy /y \"%~dp0sample.json\" \"%~7\" >nul\r\n";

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

    /// Stages the stand-in dumpers as the only bundled tools, so using any other fails.
    fn stage_dumper(&self) {
        let payload = self.path("root").join("payload");
        let tool = payload.join("tools").join("il2cppdumper");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::write(tool.join("dumper.cmd"), DUMPER).unwrap();
        std::fs::write(tool.join("sample.txt"), DUMP).unwrap();
        let tool = payload.join("tools").join("cpp2il");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::write(tool.join("cpp2il.cmd"), CPP2IL).unwrap();
        std::fs::write(tool.join("sample.bin"), recovered_game()).unwrap();
        let tool = payload.join("tools").join("zircon");
        std::fs::create_dir_all(&tool).unwrap();
        std::fs::write(tool.join("zircon.cmd"), ZIRCON).unwrap();
        std::fs::copy(zircon_sample(), tool.join("sample.json")).unwrap();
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
[entries.cpp2il]
version = "1.0"
kind = "tree"
path = "tools/cpp2il"
entry = "tools/cpp2il/cpp2il.cmd"
[entries.zircon]
version = "1.0"
kind = "tree"
path = "tools/zircon"
entry = "tools/zircon/zircon.cmd"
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

fn zircon_sample() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dumps/zircon-mini.json")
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

/// What Cpp2IL recovers of the game that `DUMP` is a dump of.
fn recovered_game() -> Vec<u8> {
    use cpp2il_dll::{FLOAT, VOID, assembly, method, recovered, ty};
    let hit = method("Hit", &[&[VOID], &[FLOAT]])
        .token(0x0600_0001)
        .at(0x1200, 0x40)
        .body(recovered());
    assembly("Assembly-CSharp", true, vec![ty("", "Player", vec![hit])])
}

/// Writes a library whose version resource names `version` of Unity.
fn write_unity_player(game: &Game, version: &str) {
    let utf16 =
        |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let mut bytes = std::fs::read(&game.exe).unwrap();
    let old = utf16("WinBuild.160101");
    let new = utf16(&format!("{version:<15}"));
    assert_eq!(old.len(), new.len());
    let at = bytes.windows(old.len()).position(|w| w == old);
    let at = at.expect("where.exe has a version resource");
    bytes[at..at + old.len()].copy_from_slice(&new);
    std::fs::write(game.dir.join("UnityPlayer.dll"), bytes).unwrap();
}

fn recovers_method_bodies_after_the_dump(env: &Env) {
    let wb = "wb-recovery";
    let game = Game::new(env.path("games").join("Recovery"));
    let sha256 = sha256_hex(&std::fs::read(&game.exe).unwrap());
    let dump = || {
        let args = ["game", "--engine", "unity_il2cpp"];
        let (exit, value) = env.dump(wb, &game.exe, Some(&game.dir), &args);
        // The dump is complete whatever becomes of the recovery.
        assert_eq!(exit, 0, "{value}");
        assert_eq!(
            (&value["ok"], &value["status"]),
            (&json!(true), &json!("dumped"))
        );
        assert!(Path::new(value["output"].as_str().unwrap()).is_file());
        let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
        assert!(!db.facts_of_kind(&sha256, "field").unwrap().is_empty());
        let outcomes = ["recovery", "recovery_skipped", "recovery_error"];
        let given = outcomes.iter().filter(|name| !value[**name].is_null());
        assert_eq!(given.count(), 1, "{value}");
        value
    };
    let key = key(&game.exe);
    let out_dir = env.path(wb).join("dumps").join(format!("il2cpp-{key}"));
    let (map, log) = (
        out_dir.join("recovered-map.json"),
        out_dir.join("cpp2il.log"),
    );
    let cache = env.path(wb).join("dumps").join("cpp2il");
    let entries = || std::fs::read_dir(&cache).map_or(0, |dir| dir.count());

    // Without the version of Unity, Cpp2IL is not run.
    let value = dump();
    assert_eq!(value["recovery_skipped"]["stage"], "unity_version");
    assert!(!map.exists() && !log.exists() && entries() == 0);

    write_unity_player(&game, "2021.3.16f1");
    let value = dump();
    let recovery = &value["recovery"];
    assert_eq!(recovery["cached"], false, "{value}");
    assert_eq!(recovery["map"], json!(map));
    assert_eq!(recovery["assembly_count"], 1);
    let stored: Value = serde_json::from_slice(&std::fs::read(&map).unwrap()).unwrap();
    assert_eq!(stored["summary"], recovery["summary"]);
    assert_eq!(stored["methods"][0]["name"], "Hit", "{stored}");
    // What finds the assemblies again from the game's library.
    let library = std::fs::read(game.dir.join("GameAssembly.dll")).unwrap();
    assert_eq!(stored["origin"]["library_sha256"], sha256_hex(&library));
    let entry = Path::new(recovery["assemblies"].as_str().unwrap()).parent();
    let cache_key = stored["origin"]["cache_key"].as_str().unwrap();
    assert_eq!(entry.unwrap(), cache.join(cache_key));
    let text = std::fs::read_to_string(&log).unwrap();
    let files = env.path(wb).join("target-files").join(&key);
    for part in [
        "--output-as dll_il_recovery --use-processor attributeinjector".to_string(),
        "--force-unity-version 2021.3.16f1".to_string(),
        files.join("GameAssembly.dll").display().to_string(),
    ] {
        assert!(text.contains(&part), "{part}: {text}");
    }
    // It ran in an empty folder of its own in the cache, which is gone.
    let mut lines = text.lines();
    let cwd = lines.next().unwrap().strip_prefix("cwd ").unwrap();
    assert!(Path::new(cwd).starts_with(&cache), "{cwd}");
    assert!(lines.next().unwrap().starts_with("args "), "{text}");
    assert!(!Path::new(cwd).exists());
    assert_eq!(entries(), 1);

    // The same files are not recovered again, so there is no new log.
    let value = dump();
    assert_eq!(value["recovery"]["cached"], true, "{value}");
    assert_eq!(value["recovery"]["summary"], stored["summary"]);
    assert!(map.exists() && !log.exists());

    // A result that lost a file is made again.
    let assemblies = PathBuf::from(value["recovery"]["assemblies"].as_str().unwrap());
    std::fs::remove_file(assemblies.join("Assembly-CSharp.dll")).unwrap();
    assert_eq!(dump()["recovery"]["cached"], false);

    // So is one for another version of Unity or an updated game.
    write_unity_player(&game, "2021.3.17f1");
    assert_eq!(dump()["recovery"]["cached"], false);
    std::fs::write(&game.metadata, b"updated metadata").unwrap();
    assert_eq!(dump()["recovery"]["cached"], false);
    assert_eq!(entries(), 3);

    // A failure leaves no map of an earlier dump, and is not stored though it wrote a file.
    std::fs::write(game.dir.join("GameAssembly.dll"), b"broken library").unwrap();
    for _ in 0..2 {
        let value = dump();
        let error = &value["recovery_error"];
        assert_eq!(error["stage"], "run", "{value}");
        assert_eq!(error["code"], "RecoveryToolFailed");
        assert_eq!(error["log"], json!(log));
        assert!(log.is_file() && !map.exists());
        assert_eq!(entries(), 3);
    }

    // So is a payload without Cpp2IL.
    let tool = env.path("root").join(r"payload\tools\cpp2il");
    let away = env.path("cpp2il-away");
    std::fs::rename(&tool, &away).unwrap();
    let value = dump();
    std::fs::rename(&away, &tool).unwrap();
    assert_eq!(value["recovery_error"]["stage"], "payload", "{value}");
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
    let args = ["game", "--engine", "godot"];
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

/// Something the code at `entry` calls or jumps to, which therefore has a reference.
fn called_rva(pe: &PeFile, entry: u64) -> u64 {
    let code = pe.bytes_at_rva(entry, 32).unwrap();
    let report = disasm(code, pe.image_base + entry, pe.arch == "x64").unwrap();
    let called = report
        .instructions
        .iter()
        .filter(|i| ["call", "jmp"].contains(&i.mnemonic.as_str()))
        .find_map(|i| i.op_str.strip_prefix("0x"))
        .unwrap_or_else(|| panic!("no direct call in {report:?}"));
    u64::from_str_radix(called, 16).unwrap() - pe.image_base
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
    let args = ["static", "inspect", "--binary", module.to_str().unwrap()];
    let (exit, inspect) = run(&mut env.command("wb-trace-local", &args));
    assert_eq!(exit, 0, "{inspect}");
    let entry = inspect["inspect"]["entry_rva"].as_u64().unwrap();
    let pe = PeFile::parse(std::fs::read(&module).unwrap()).unwrap();
    let called = called_rva(&pe, entry);
    let rva = format!("0x{called:x}");
    let mut expected: Vec<u64> = direct_call_xrefs(&pe, called)
        .into_iter()
        .chain(rip_relative_xrefs(&pe, called))
        .map(|x| x.from_rva)
        .collect();
    expected.sort_unstable();
    expected.dedup();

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
    assert_eq!(from(&value["candidates"]), expected);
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

/// Changes a file as an update of the game would, and returns its new hash. Its code stays.
fn update(file: &Path) -> String {
    let mut bytes = std::fs::read(file).unwrap();
    bytes.push(0);
    std::fs::write(file, &bytes).unwrap();
    sha256_hex(&bytes)
}

fn hash(file: &Path) -> String {
    sha256_hex(&std::fs::read(file).unwrap())
}

/// Every command that takes `--binary` finds the facts of the file on the paired machine by
/// its hash, and signatures follow an update of it.
fn binary_arguments_name_the_remote_file(env: &Env) {
    let wb = "wb-binary";
    let game = Game::new(env.path("games").join("Binary"));
    let name = "Plugin.dll";
    let plugin = game.dir.join(name);
    std::fs::copy(&game.exe, &plugin).unwrap();
    let old = hash(&plugin);
    let ok = |args: &[&str]| {
        let (exit, value) = env.dma(wb, &game.exe, Some(&game.dir), args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    };

    let dump = env.path("binary-dump.cs");
    std::fs::write(&dump, DUMP).unwrap();
    let dump = dump.to_str().unwrap();
    let value = ok(&["dump", "import", "--file", dump, "--binary", name]);
    assert_eq!(value["binary_id"], json!(old));
    let copy = env
        .path(wb)
        .join("target-files")
        .join(key(&game.exe))
        .join(name);
    let copied = std::fs::metadata(&copy).unwrap().modified().unwrap();
    let value = ok(&["dump", "show", "--binary", name]);
    assert_eq!(value["binary_id"], json!(old));
    assert_eq!(value["count"], 1, "{value}");
    let value = ok(&["dump", "refs", "Player", "--binary", name]);
    assert_eq!(value["binary_id"], json!(old));
    // An unchanged file is not copied again.
    let now = std::fs::metadata(&copy).unwrap().modified().unwrap();
    assert_eq!(now, copied);

    let bind = |evidence: &str| {
        let args = ["goal", "bind", "--struct", "Player", "--field", "health"];
        let rest = ["--address", "Plugin.dll+0x10", "--evidence", evidence];
        ok(&[&args[..], &rest, &["--binary", name]].concat())
    };
    assert_eq!(bind("before")["binary_id"], json!(old));
    let value = ok(&["goal", "plan", "--goal", "health", "--binary", name]);
    assert_eq!(value["binary_id"], json!(old));
    assert!(value["count"].as_u64().unwrap() > 0, "{value}");
    ok(&["goal", "visual-status", "--binary", name]);
    let mut brief = env.command(wb, &["db", "brief", "--binary", name]);
    brief
        .env("MAKINGREST_MODE", "dma")
        .env("MAKINGREST_REMOTE_ENDPOINT", &env.endpoint)
        .env("MAKINGREST_REMOTE_TARGET_EXE", &game.exe)
        .env("MAKINGREST_REMOTE_GAME_DIR", &game.dir);
    let brief = brief.output().unwrap();
    assert!(brief.status.success());
    let brief = String::from_utf8(brief.stdout).unwrap();
    assert!(brief.contains("health"), "{brief}");

    // The session stores the path that the update is recognized by.
    ok(&["session", "init", "--binary", name]);
    let inspect = ok(&["static", "inspect", "--binary", name]);
    let entry = inspect["inspect"]["entry_rva"].as_u64().unwrap();
    let at = format!("0x{entry:x}");
    let make = ["static", "sig", "make", "--binary", name, "--at", &at];
    ok(&[&make[..], &["--len", "24", "--name", "entry"]].concat());
    std::fs::remove_file(env.path(wb).join("session.json")).unwrap();
    let new = update(&plugin);

    // The module's whole range is scanned, and holds the code the signature was made from.
    let mount = mount(env, &[("Plugin", 0x1000, name)]);
    let pe = makingrest_static::PeFile::parse(std::fs::read(&plugin).unwrap()).unwrap();
    let mut memory = vec![0u8; 0x101000];
    memory[0x1100..0x1140].copy_from_slice(pe.bytes_at_rva(entry, 0x40).unwrap());
    let process = Path::new(&mount).join("pid").join("4242");
    std::fs::write(process.join("memory.pmem"), memory).unwrap();
    std::fs::write(process.join("maps.txt"), "0x1000 0x1000 rx image\n").unwrap();
    let find = ["static", "sig", "find", "--name", "entry", "--binary", name];
    let target = ["--module", name, "--pid", "4242", "--root", "dma"];
    let value = ok(&[&find[..], &target, &["--dma-root", &mount]].concat());
    assert_eq!(value["binary_id"], json!(new));
    assert_eq!(value["rva"], "0x100");
    assert_eq!(bind("after")["binary_id"], json!(new));

    let value = ok(&["db", "stale", "--binary", name]);
    for fact in value["facts"].as_array().unwrap() {
        assert_eq!(fact["binary_id"], json!(new));
    }
    let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
    let fact = db.find_fact(&new, "signature", "entry").unwrap().unwrap();
    assert_eq!(
        fact.value["anchor_rva"].as_u64(),
        Some(entry),
        "{}",
        fact.value
    );
    let rows = db.binaries().unwrap();
    let row = rows.iter().find(|r| r.binary_id == new).unwrap();
    assert_eq!(row.path, plugin.to_str().unwrap());
    assert!(!db.export_jsonl().unwrap().contains("target-files"));
}

/// Either side of a carry can be on the paired machine, whose path is the one stored.
fn carries_to_and_from_the_remote_file(env: &Env) {
    let wb = "wb-carry";
    let game = Game::new(env.path("games").join("Carry"));
    let name = "Plugin.dll";
    let plugin = game.dir.join(name);
    std::fs::copy(&game.exe, &plugin).unwrap();
    let first = hash(&plugin);
    let dma = |args: &[&str]| env.dma(wb, &game.exe, Some(&game.dir), args);
    let ok = |args: &[&str]| {
        let (exit, value) = dma(args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        value
    };
    let inspect = ok(&["static", "inspect", "--binary", name]);
    let at = format!("0x{:x}", inspect["inspect"]["entry_rva"].as_u64().unwrap());
    let make = ["static", "sig", "make", "--binary", name, "--at", &at];
    ok(&[&make[..], &["--len", "24", "--name", "entry"]].concat());
    let dump = env.path("carry-dump.cs");
    std::fs::write(&dump, DUMP).unwrap();
    let dump = dump.to_str().unwrap();

    let second = update(&plugin);
    let value = ok(&[
        "db",
        "carry",
        "--from",
        &first,
        "--to",
        name,
        "--new-dump",
        dump,
    ]);
    assert_eq!(
        (&value["from"], &value["to"]),
        (&json!(first), &json!(second))
    );
    assert_eq!(value["report"]["carried"].as_array().unwrap().len(), 1);
    let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
    let rows = db.binaries().unwrap();
    let row = rows.iter().find(|r| r.binary_id == second).unwrap();
    assert_eq!(row.path, plugin.to_str().unwrap());

    let local = env.path("carried.dll");
    std::fs::copy(&plugin, &local).unwrap();
    let third = update(&local);
    let local = local.to_str().unwrap();
    let value = ok(&["db", "carry", "--from", name, "--to", local]);
    assert_eq!(
        (&value["from"], &value["to"]),
        (&json!(second), &json!(third))
    );
    assert_eq!(value["report"]["carried"].as_array().unwrap().len(), 1);
    assert!(
        db.find_fact(&third, "signature", "entry")
            .unwrap()
            .is_some()
    );
    assert!(!db.export_jsonl().unwrap().contains("target-files"));

    for (path, code) in [
        (r"..\other.dll", "OutsideTarget"),
        ("Missing.dll", "BadTargetPath"),
    ] {
        for args in [
            ["db", "carry", "--from", &first, "--to", path].as_slice(),
            &["db", "carry", "--from", path, "--to", local],
            &["dump", "show", "--binary", path],
        ] {
            let (exit, value) = dma(args);
            assert_eq!((exit, &value["code"]), (1, &json!(code)), "{args:?}");
        }
    }
}

/// What is read in a module belongs to the module's own file, not to the session's.
fn a_finding_belongs_to_the_file_of_its_module(env: &Env) {
    let wb = "wb-module";
    let game = Game::new(env.path("games").join("Module"));
    let plugin = game.dir.join("Plugin.dll");
    std::fs::copy(&game.exe, &plugin).unwrap();
    let old = update(&plugin);
    let program = hash(&game.exe);
    let init = |name: &str| {
        let args = ["session", "init", "--binary", name];
        let (exit, value) = env.dma(wb, &game.exe, Some(&game.dir), &args);
        assert_eq!(exit, 0, "{value}");
    };
    init("Fixture Game.exe");
    let mount = mount(env, &[("Plugin", 0x1000, "Plugin.dll")]);
    let by_rva = ["--module", "Plugin.dll", "--rva", "0x10", "--type", "u8"];
    let by_address = ["--addr", "0x1010", "--type", "u8"];
    let read = |at: &[&str]| mem(env, wb, &game, &mount, &[&["read"], at].concat());
    let batch = || {
        let args = ["read", "--entry", "u8:Plugin.dll+0x10"];
        mem(env, wb, &game, &mount, &args).1["entries"][0].take()
    };
    let belongs_to = |sha256: Value| {
        for (exit, value) in [read(&by_rva), read(&by_address), (0, batch())] {
            assert_eq!(exit, 0, "{value}");
            assert_eq!(value["value"], 7, "{value}");
            assert_eq!(value["binary_sha256"], sha256, "{value}");
            assert_eq!(value["fact_id"].is_null(), sha256.is_null(), "{value}");
        }
    };
    belongs_to(json!(old));
    let new = update(&plugin);
    belongs_to(json!(new));

    // An unknown file is not taken for the session's.
    let kept = std::fs::read(&plugin).unwrap();
    std::fs::remove_file(&plugin).unwrap();
    belongs_to(Value::Null);
    let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
    assert!(db.facts_of_kind(&program, "finding").unwrap().is_empty());
    std::fs::write(&plugin, kept).unwrap();

    // The session's own module is refused once its file was updated.
    init("Plugin.dll");
    belongs_to(json!(new));
    let newest = update(&plugin);
    let (exit, value) = read(&by_rva);
    assert_eq!((exit, &value["code"]), (1, &json!("BinaryChanged")));
    let value = batch();
    assert_eq!(value["code"], "BinaryChanged", "{value}");
    // A bare address names no module to refuse, so the finding goes to the new file.
    let (exit, value) = read(&by_address);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["binary_sha256"], json!(newest));
}

/// The known bytes come from a copy when the session's binary is on the paired machine. The
/// process read here is this one, whose program is put in the game's folder.
fn known_bytes_come_from_a_copy(env: &Env) {
    let wb = "wb-known";
    let game = Game::new(env.path("games").join("Known"));
    let program = std::env::current_exe().unwrap();
    let name = program.file_name().unwrap().to_str().unwrap();
    let remote = game.dir.join(name);
    std::fs::copy(&program, &remote).unwrap();
    // The header of the program where the DMA target has it loaded.
    let mount = env.path("mount");
    let process = mount.join("pid").join("4242");
    std::fs::create_dir_all(&process).unwrap();
    let mut memory = vec![0; 0x1000];
    memory.extend(&std::fs::read(&remote).unwrap()[..0x1000]);
    std::fs::write(process.join("memory.pmem"), memory).unwrap();
    std::fs::write(
        process.join("modules.txt"),
        format!("{name} 0x1000 0x1000\n"),
    )
    .unwrap();
    let dma = |args: &[&str]| {
        let mut command = env.command(wb, args);
        command
            .env("MAKINGREST_MODE", "dma")
            .env("MAKINGREST_DMA_ROOT", &mount)
            .env("MAKINGREST_REMOTE_ENDPOINT", &env.endpoint)
            .env("MAKINGREST_REMOTE_TARGET_EXE", &remote)
            .env("MAKINGREST_REMOTE_GAME_DIR", &game.dir);
        run(&mut command)
    };
    let (exit, value) = dma(&["session", "init", "--pid", "4242"]);
    assert_eq!(exit, 0, "{value}");
    // A full path would be a file here, because the agent shares this machine.
    let file = env.path(wb).join("session.json");
    let mut session: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    session["binary"]["path"] = json!(name);
    std::fs::write(&file, session.to_string()).unwrap();

    let (exit, value) = dma(&["backend", "probe"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["known_bytes"]["source"], json!(name), "{value}");
    assert_eq!(value["status"], "validated", "{value}");
    let copies = env.path(wb).join("target-files").join(key(&remote));
    assert!(copies.join(name).is_file());

    update(&remote);
    let (exit, value) = dma(&["backend", "probe"]);
    assert_eq!((exit, &value["code"]), (1, &json!("BinaryChanged")));
    std::fs::remove_file(&remote).unwrap();
    let (exit, value) = dma(&["session", "attach", "--pid", "4242"]);
    assert_eq!((exit, &value["code"]), (1, &json!("BadTargetPath")));
}

/// An Unreal game is dumped from the memory that MemProcFS sees, and its facts belong to the
/// program's hash.
fn dumps_an_unreal_game_from_its_memory(env: &Env) {
    let wb = "wb-unreal";
    let game = Game::new(env.path("games").join("Unreal"));
    let mount = mount(env, &[("Game", 0x1000, "Fixture Game.exe")]);
    let process = Path::new(&mount).join("pid").join("4242");
    let program = std::fs::read(&game.exe).unwrap();
    let load = |program: &[u8]| {
        let memory = [&[0; 0x1000], &program[..0x1000]].concat();
        std::fs::write(process.join("memory.pmem"), memory).unwrap();
    };
    load(&program);
    let dma = |args: &[&str]| {
        let mut command = env.command(wb, args);
        command
            .env("MAKINGREST_MODE", "dma")
            .env("MAKINGREST_DMA_ROOT", &mount)
            .env("MAKINGREST_REMOTE_ENDPOINT", &env.endpoint)
            .env("MAKINGREST_REMOTE_TARGET_EXE", &game.exe)
            .env("MAKINGREST_REMOTE_GAME_DIR", &game.dir);
        run(&mut command)
    };
    let dump = |args: &[&str]| dma(&[&["dump", "run"], args, &["--engine", "unreal"]].concat());
    let refused = |args: &[&str], code: &str| {
        let (exit, value) = dump(args);
        assert_eq!(
            (exit, &value["code"]),
            (1, &json!(code)),
            "{args:?}: {value}"
        );
        value
    };
    let dumps = env.path(wb).join("dumps");
    let key = key(&game.exe);
    let copy = dumps.join(format!("zircon-{key}.dmp"));
    let out = dumps.join(format!("zircon-{key}.json"));
    let sha256 = hash(&game.exe);
    let facts = || {
        let db = BinaryDb::open(&env.path(wb).join("binary.db")).unwrap();
        db.facts_of_kind(&sha256, "field").unwrap().len()
    };

    // Without a pid or a session there is no process to dump, and this machine's are not it.
    refused(&["game"], "InvalidArgument");
    refused(&[&std::process::id().to_string()], "ProcessNotFound");
    // Nor is another program's process dumped as this one.
    load(&[0; 0x1000]);
    refused(&["4242"], "KnownBytesMismatch");
    load(&program);

    refused(&["4242"], "MinidumpMissing");
    let source = process.join("minidump").join("minidump.dmp");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, b"not a minidump").unwrap();
    refused(&["4242"], "MinidumpInvalid");
    assert!(!copy.exists() && !out.exists());
    assert_eq!(facts(), 0);

    let minidump = b"MDMP the game's memory";
    std::fs::write(&source, minidump).unwrap();
    let dumped = |args: &[&str]| {
        let (exit, value) = dump(args);
        assert_eq!(exit, 0, "{args:?}: {value}");
        assert_eq!(value["status"], "dumped");
        assert_eq!(value["engine"], "unreal");
        assert_eq!(value["binary_id"], json!(sha256));
        assert_eq!(value["output"], json!(out));
        assert!(value["facts_written"].as_u64().unwrap() > 0, "{value}");
        assert_eq!(std::fs::read(&copy).unwrap(), minidump);
        // Zircon was given the copy, not a pid that means nothing here.
        let args = std::fs::read_to_string(dumps.join(format!("zircon-{key}.json.args"))).unwrap();
        let lines: Vec<_> = args.lines().map(str::trim_end).collect();
        let expected = ["dump --dump --script --defaults -o", copy.to_str().unwrap()];
        assert_eq!(lines, expected);
        std::fs::remove_file(&copy).unwrap();
    };
    dumped(&["4242"]);
    dumped(&["game", "--pid", "4242"]);
    assert!(facts() > 0);
    // The session's process is used when none is named.
    let (exit, value) = dma(&["session", "init", "--pid", "4242"]);
    assert_eq!(exit, 0, "{value}");
    dumped(&["game"]);

    // A dump that failed leaves no output of an earlier one.
    std::fs::write(&source, b"MDMP no engine").unwrap();
    let value = refused(&["game"], "DumpToolFailed");
    let log = dumps.join(format!("zircon-{key}.log"));
    let message = value["message"].as_str().unwrap();
    assert!(message.contains(log.to_str().unwrap()), "{message}");
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("no object array"), "{log}");
    assert!(!out.exists());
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
            recovers_method_bodies_after_the_dump(&env);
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
            binary_arguments_name_the_remote_file(&env);
            carries_to_and_from_the_remote_file(&env);
            a_finding_belongs_to_the_file_of_its_module(&env);
            known_bytes_come_from_a_copy(&env);
            dumps_an_unreal_game_from_its_memory(&env);
        });
        server.serve_until(&stop);
        client.join().unwrap();
    });
}
