#[cfg(windows)]
use makingrest_static::{PeFile, direct_call_xrefs, rip_relative_xrefs};
use serde_json::Value;
#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::io::{BufRead, BufReader, Write};
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
#[cfg(windows)]
use std::process::Stdio;
#[cfg(windows)]
use std::process::{Child, ChildStdin};

fn wb_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_makingrest-wb"))
}

#[cfg(windows)]
fn fixture_exe() -> PathBuf {
    let p = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("makingrest-target-fixture.exe");
    if p.is_file() {
        return p;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("debug")
        .join("makingrest-target-fixture.exe")
}

struct Env {
    dir: tempfile::TempDir,
    home: PathBuf,
    workbench: PathBuf,
    db: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let workbench = dir.path().join("wb");
        let db = home.join("binary.db");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&workbench).unwrap();
        Self {
            dir,
            home,
            workbench,
            db,
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(wb_exe());
        cmd.args(args)
            .env("MAKINGREST_HOME", &self.home)
            .env("MAKINGREST_WORKBENCH_DIR", &self.workbench)
            .env("MAKINGREST_DB", &self.db)
            .env("PATH", "");
        cmd
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let out = self.command(args).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn ok_json(&self, args: &[&str]) -> Value {
        let (code, stdout, stderr) = self.run(args);
        assert_eq!(
            code, 0,
            "wb {:?} failed\nstdout:\n{stdout}\nstderr:\n{stderr}",
            args
        );
        serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("bad JSON from {:?}: {e}\n{stdout}", args))
    }
}

#[cfg(windows)]
struct Fixture {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    values: HashMap<String, u64>,
    path: PathBuf,
}

#[cfg(windows)]
impl Fixture {
    fn start() -> Self {
        Self::start_at(fixture_exe())
    }

    fn start_at(path: PathBuf) -> Self {
        assert!(path.is_file(), "fixture exe missing: {}", path.display());
        let mut child = Command::new(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut values = HashMap::new();
        loop {
            let mut line = String::new();
            let n = stdout.read_line(&mut line).unwrap();
            assert!(n > 0, "fixture exited before READY");
            let line = line.trim().to_string();
            if line == "READY" {
                break;
            }
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next()) {
                let parsed = if let Some(hex) = v.strip_prefix("0x") {
                    u64::from_str_radix(hex, 16).unwrap_or(0)
                } else {
                    v.parse().unwrap_or(0)
                };
                values.insert(k.to_string(), parsed);
            }
        }
        Self {
            child,
            stdin,
            stdout,
            values,
            path,
        }
    }

    fn pid(&self) -> u32 {
        self.values["PID"] as u32
    }

    fn command(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        for _ in 0..10 {
            let mut reply = String::new();
            let n = self.stdout.read_line(&mut reply).unwrap();
            assert!(n > 0, "fixture exited during {line}");
            if reply.trim_start().starts_with("OK") {
                return;
            }
        }
        panic!("fixture did not ack {line}");
    }

    fn rva(&self, key: &str) -> String {
        format!("0x{:x}", self.values[key])
    }
}

#[cfg(windows)]
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.stdin.flush();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Stages two payload entries and their pins, and generates the manifest. Returns the install
/// root, the pins file and what `payload manifest` printed.
fn stage_payload(env: &Env) -> (PathBuf, PathBuf, Value) {
    let root = env.dir.path().join("MakingRest");
    let payload_dir = root.join("payload");
    std::fs::create_dir_all(payload_dir.join("bin")).unwrap();
    std::fs::create_dir_all(payload_dir.join("tools/dnspy/bin")).unwrap();
    std::fs::write(payload_dir.join("bin/makingrest-wb.exe"), b"MZ wb").unwrap();
    std::fs::write(
        payload_dir.join("tools/dnspy/bin/dnSpy.Console.exe"),
        b"MZ dnspy",
    )
    .unwrap();
    std::fs::write(payload_dir.join("tools/dnspy/README.txt"), b"dnspy").unwrap();
    let pins = env.dir.path().join("pins.toml");
    std::fs::write(
        &pins,
        r#"
schema = 1
payload_revision = 2
[entries.makingrest-wb]
version = "WB_VERSION"
kind = "file"
path = "bin/makingrest-wb.exe"
entry = "bin/makingrest-wb.exe"
built = true
[entries.dnspy]
version = "12.2"
kind = "tree"
path = "tools/dnspy"
entry = "tools/dnspy/bin/dnSpy.Console.exe"
version = "12.2"
"#
        .replace("version = \"12.2\"\nkind = \"tree\"", "kind = \"tree\"")
        .replace("WB_VERSION", env!("CARGO_PKG_VERSION")),
    )
    .unwrap();
    let manifest = payload_dir.join("manifest.json");
    let out = env.ok_json(&[
        "payload",
        "manifest",
        "--pins",
        pins.to_str().unwrap(),
        "--stage",
        payload_dir.to_str().unwrap(),
        "--out",
        manifest.to_str().unwrap(),
    ]);
    (root, pins, out)
}

#[test]
fn payload_list_reports_every_entry_of_the_installed_manifest() {
    let env = Env::new();
    let (root, _, _) = stage_payload(&env);
    let out = env
        .command(&["payload", "list"])
        .env("MAKINGREST_ROOT", &root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        listed,
        serde_json::json!({
            "root": root,
            "payload_version": concat!(env!("CARGO_PKG_VERSION"), "+payload.2"),
            "entries": [
                {
                    "id": "dnspy",
                    "version": "12.2",
                    "kind": "tree",
                    "path": "tools/dnspy",
                    "entry": "tools/dnspy/bin/dnSpy.Console.exe",
                    "source": "bundle",
                    "bytes": b"MZ dnspy".len() + b"dnspy".len(),
                },
                {
                    "id": "makingrest-wb",
                    "version": env!("CARGO_PKG_VERSION"),
                    "kind": "file",
                    "path": "bin/makingrest-wb.exe",
                    "entry": "bin/makingrest-wb.exe",
                    "source": "bundle",
                    "bytes": b"MZ wb".len(),
                },
            ],
        })
    );
}

#[test]
fn payload_pins_prints_the_pins_file_as_typed_json() {
    use makingrest_payload::manifest::EntryKind;

    let env = Env::new();
    let (_, path, _) = stage_payload(&env);
    let printed = env.ok_json(&["payload", "pins", "--pins", path.to_str().unwrap()]);
    let pins: makingrest_payload::Pins = serde_json::from_value(printed).unwrap();
    assert_eq!(pins, makingrest_payload::Pins::load(&path).unwrap());
    assert_eq!(pins.schema, 1);
    assert_eq!(pins.payload_revision, Some(2));
    assert_eq!(pins.entries.len(), 2);
    let wb = &pins.entries["makingrest-wb"];
    assert_eq!(wb.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(wb.kind, EntryKind::File);
    assert_eq!(wb.path, "bin/makingrest-wb.exe");
    assert!(wb.built);
    let dnspy = &pins.entries["dnspy"];
    assert_eq!(dnspy.version.as_deref(), Some("12.2"));
    assert_eq!(dnspy.kind, EntryKind::Tree);
    assert_eq!(dnspy.entry, "tools/dnspy/bin/dnSpy.Console.exe");
    assert!(!dnspy.built);
}

#[test]
fn session_show_prints_the_saved_session_without_changing_it() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    let image = image_with_code(&SIGNED_CODE);
    std::fs::write(&game, &image).unwrap();
    let created = env.ok_json(&[
        "session",
        "init",
        "--binary",
        game.to_str().unwrap(),
        "--mode",
        "internal",
    ]);
    let path = env.workbench.join("session.json");
    let saved = std::fs::read(&path).unwrap();

    let shown = env.ok_json(&["session", "show"]);
    assert_eq!(shown, created);
    assert_eq!(shown, serde_json::from_slice::<Value>(&saved).unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), saved);

    let session: makingrest_wbcore::WorkbenchSession = serde_json::from_value(shown).unwrap();
    assert_eq!(session.mode, makingrest_wbcore::Mode::Internal);
    assert_eq!(session.root_kind, "file");
    assert!(session.process.is_none());
    let binary = session.binary.unwrap();
    assert_eq!(PathBuf::from(&binary.path), game);
    assert_eq!(
        binary.sha256,
        makingrest_wbcore::BinaryId::of_bytes(&image).0
    );
    assert_eq!(binary.size, image.len() as u64);
    assert_eq!(binary.arch.as_deref(), Some("x64"));
}

/// Runs `target start` for `game`, with `windir` as the folder `explorer.exe` is started from
/// so that the real Steam is never opened.
#[cfg(windows)]
fn target_start(env: &Env, game: &Path, windir: &Path) -> (bool, Value) {
    let out = env
        .command(&["target", "start"])
        .env("MAKINGREST_GAME_DIR", game)
        .env("WINDIR", windir)
        .env_remove("MAKINGREST_RUNTIME_DRIVER")
        .output()
        .unwrap();
    let printed = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    (out.status.success(), printed)
}

#[test]
#[cfg(windows)]
fn target_start_opens_the_steam_app_of_the_selected_game() {
    let env = Env::new();
    let steamapps = env.dir.path().join("steamapps");
    let game = steamapps.join("common").join("Rob Run");
    let windir = env.dir.path().join("windows");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::create_dir_all(&windir).unwrap();
    for (appid, installdir) in [("999999999", "Rob Run"), ("999999998", "Other Game")] {
        std::fs::write(
            steamapps.join(format!("appmanifest_{appid}.acf")),
            format!("\"AppState\"\n{{\n\t\"installdir\" \"{installdir}\"\n}}\n"),
        )
        .unwrap();
    }

    // Without an explorer.exe there, the launch fails: the one below is what gets started.
    let (ok, failure) = target_start(&env, &game, &windir);
    assert!(!ok, "{failure}");
    assert_eq!(failure["code"], "GameLaunchFailed");

    // A program that exits at once, whatever it is given.
    let explorer = windir.join("explorer.exe");
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    std::fs::copy(system.join("System32").join("where.exe"), &explorer).unwrap();
    let (ok, started) = target_start(&env, &game, &windir);
    assert!(ok, "{started}");
    assert_eq!(
        started,
        serde_json::json!({
            "ok": true,
            "provider": "steam",
            "appid": "999999999",
            "uri": "steam://rungameid/999999999",
            "game_dir": game,
        })
    );

    // Its file can be removed once it has exited, and so can the temporary folder.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Err(e) = std::fs::remove_file(&explorer) {
        assert!(std::time::Instant::now() < deadline, "{e}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
#[cfg(windows)]
fn target_start_reports_a_game_that_is_already_running() {
    let env = Env::new();
    let game = env.dir.path().join("game");
    std::fs::create_dir_all(&game).unwrap();
    let exe = game.join("running-game.exe");
    std::fs::copy(fixture_exe(), &exe).unwrap();
    let running = Fixture::start_at(exe);
    let (ok, report) = target_start(&env, &game, env.dir.path());
    assert!(ok, "{report}");
    assert_eq!(
        report,
        serde_json::json!({
            "ok": true,
            "status": "already_running",
            "pid": running.pid(),
            "name": "running-game.exe",
            "game_dir": game,
        })
    );
}

#[test]
fn payload_manifest_resolves_lazily_from_a_temp_install_root() {
    let env = Env::new();
    let (root, _, out) = stage_payload(&env);
    let payload_dir = root.join("payload");
    assert_eq!(out["entries"], 2);
    assert_eq!(
        out["payload_version"],
        concat!(env!("CARGO_PKG_VERSION"), "+payload.2")
    );

    let mut cmd = env.command(&["payload", "path", "dnspy"]);
    cmd.env("MAKINGREST_ROOT", &root);
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        value["path"]
            .as_str()
            .unwrap()
            .ends_with("dnSpy.Console.exe")
    );
    assert!(
        value["root"].as_str().unwrap().ends_with("tools\\dnspy")
            || value["root"].as_str().unwrap().contains("tools/dnspy")
    );

    // Corrupting an unresolved tool does not affect resolving the other, and naming it
    // yields a typed hash mismatch.
    std::fs::write(payload_dir.join("tools/dnspy/README.txt"), b"tampered").unwrap();
    let mut cmd = env.command(&["payload", "verify", "dnspy"]);
    cmd.env("MAKINGREST_ROOT", &root);
    let output = cmd.output().unwrap();
    assert!(!output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["code"], "PayloadHashMismatch");
    assert!(value["fix"].as_str().unwrap().contains("payload verify"));

    let mut cmd = env.command(&["payload", "verify", "makingrest-wb"]);
    cmd.env("MAKINGREST_ROOT", &root);
    let output = cmd.output().unwrap();
    assert!(output.status.success());
}

#[cfg(windows)]
fn edit_saved_process(env: &Env, edit: impl FnOnce(&mut Value)) {
    let path = env.workbench.join("session.json");
    let mut session: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut session["process"]);
    std::fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
}

/// Every command that takes the pid from the session, `mem write` among them.
#[cfg(windows)]
fn assert_saved_pid_refused(env: &Env, rva: &str, code: &str) {
    let module = "makingrest-target-fixture.exe";
    let commands: [&[&str]; 4] = [
        &["mem", "read", "--session", "--module", module, "--rva", rva],
        &[
            "mem",
            "write",
            "--session",
            "--module",
            module,
            "--rva",
            rva,
            "--value",
            "9999",
        ],
        &["static", "sig", "find", "--session", "--pattern", "4D 5A"],
        &["dump", "run", "game", "--engine", "unity"],
    ];
    for args in commands {
        let (exit, stdout, _) = env.run(args);
        assert_eq!(exit, 1, "{args:?}: {stdout}");
        let failure: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(failure["code"], code, "{args:?}: {stdout}");
        let fix = failure["fix"].as_str().unwrap();
        assert!(fix.contains("target probe"), "{fix}");
        assert!(fix.contains("session attach --pid"), "{fix}");
    }
}

#[test]
#[cfg(windows)]
fn a_saved_pid_is_only_trusted_for_the_process_the_session_recorded() {
    let env = Env::new();
    let original = Fixture::start();
    let rva = original.rva("HEALTH_RVA");
    let module = "makingrest-target-fixture.exe";
    env.ok_json(&["session", "init", "--pid", &original.pid().to_string()]);
    let write = |value: &str| {
        env.ok_json(&[
            "mem",
            "write",
            "--session",
            "--module",
            module,
            "--rva",
            &rva,
            "--value",
            value,
        ])
    };
    let read = |target: &[&str]| {
        let mut args = vec!["mem", "read", "--module", module, "--rva", &rva];
        args.extend_from_slice(target);
        env.ok_json(&args)["value"].clone()
    };

    // The recorded process is still running.
    write("4321");
    assert_eq!(read(&["--session"]), 4321);

    // It has exited.
    drop(original);
    assert_saved_pid_refused(&env, &rva, "ProcessNotFound");

    // Its pid now belongs to a new process: the start time on record is the old one.
    let replacement = Fixture::start();
    let new_pid = replacement.pid().to_string();
    edit_saved_process(&env, |process| process["pid"] = replacement.pid().into());
    let untouched = read(&["--pid", &new_pid]);
    assert_saved_pid_refused(&env, &rva, "SessionProcessChanged");
    assert_eq!(read(&["--pid", &new_pid]), untouched);

    // Re-attaching records the new instance.
    env.ok_json(&["session", "attach", "--pid", &new_pid]);
    write("1234");
    assert_eq!(read(&["--session"]), 1234);

    // A record without a start time cannot be checked.
    edit_saved_process(&env, |process| {
        process.as_object_mut().unwrap().remove("start_time");
    });
    assert_saved_pid_refused(&env, &rva, "SessionProcessUnverified");
}

#[test]
#[cfg(windows)]
fn session_memory_commands_work_against_the_fixture_target() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let data_rva = fixture.rva("DATA_RVA");
    let health_rva = fixture.rva("HEALTH_RVA");
    let next_rva = fixture.rva("NEXT_RVA");
    let exe_path = fixture.path.to_string_lossy().into_owned();

    // Target probe reports the process and keeps exit 0 with unknowns.
    let probe = env.ok_json(&["target", "probe", "--pid", &pid, "--json"]);
    assert_eq!(probe["target"]["state"], "ok");
    assert_eq!(probe["target"]["value"]["pid"], fixture.pid());
    assert_eq!(probe["arch"]["state"], "ok");

    // Session init writes the session and records the binary hash.
    let session = env.ok_json(&["session", "init", "--pid", &pid, "--mode", "external"]);
    assert_eq!(session["mode"], "external");
    assert_eq!(session["process"]["pid"], fixture.pid());
    assert_eq!(session["binary"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(session["engine"]["value"], "unknown");
    assert!(env.workbench.join("session.json").is_file());

    // Read, write, pointer chain, struct, regions, modules, scan (no PATH).
    let read = env.ok_json(&[
        "mem",
        "read",
        "--session",
        "--module",
        module,
        "--rva",
        &health_rva,
        "--type",
        "u32",
    ]);
    assert_eq!(read["value"], 100);
    assert_eq!(read["bytes"], 4);
    assert_eq!(read["binary_sha256"], session["binary"]["sha256"]);
    assert_eq!(read["source"]["tool"], "makingrest-wb");

    let health_address = format!(
        "0x{:x}",
        fixture.values["BASE"] + fixture.values["HEALTH_RVA"]
    );
    let (code, stdout, _) = env.run(&[
        "mem",
        "read",
        "--pid",
        &pid,
        "--module",
        module,
        "--addr",
        &health_address,
    ]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "InvalidArgument");

    let (code, stdout, _) = env.run(&[
        "mem",
        "read",
        "--pid",
        &pid,
        "--module",
        module,
        "--rva",
        "0x0",
        "--addr",
        &health_address,
    ]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "InvalidArgument");

    let write = env.ok_json(&[
        "mem",
        "write",
        "--pid",
        &pid,
        "--module",
        module,
        "--rva",
        &health_rva,
        "--type",
        "u32",
        "--value",
        "85",
    ]);
    assert_eq!(write["written"], 4);
    assert_eq!(write["readback"]["value"], 85);
    let read = env.ok_json(&[
        "mem",
        "read",
        "--pid",
        &pid,
        "--module",
        module,
        "--rva",
        &health_rva,
        "--type",
        "u32",
    ]);
    assert_eq!(read["value"], 85);

    let base = format!("{module}+{next_rva}");
    let ptr = env.ok_json(&[
        "mem",
        "ptr",
        "--pid",
        &pid,
        "--base",
        &base,
        "--offsets",
        "0x4",
        "--type",
        "u32",
    ]);
    assert_eq!(ptr["value"], 777);
    assert_eq!(ptr["steps"].as_array().unwrap().len(), 2);

    let layout = "health=0x4:u32,speed=0x8:f32";
    let st = env.ok_json(&[
        "mem", "struct", "--pid", &pid, "--module", module, "--rva", &data_rva, "--layout", layout,
    ]);
    assert_eq!(st["fields"][0]["value"], 85);
    assert_eq!(st["fields"][1]["value"], 12.5);
    assert!(
        env.ok_json(&[
            "mem",
            "struct",
            "--session",
            "--module",
            module,
            "--rva",
            &data_rva,
            "--layout",
            layout
        ])["ok"]
            == true
    );
    let (code, stdout, _) = env.run(&[
        "mem",
        "struct",
        "--pid",
        &pid,
        "--addr",
        "0xffffffffffffffff",
        "--layout",
        "overflow=1:u32",
    ]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "InvalidArgument");

    let regions = env.ok_json(&["mem", "regions", "--pid", &pid]);
    assert!(
        regions["regions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["base"].as_u64().is_some())
    );
    let modules = env.ok_json(&["mem", "modules", "--pid", &pid]);
    assert!(
        modules["modules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["name"] == module)
    );

    let scan = env.ok_json(&[
        "mem",
        "scan",
        "--pid",
        &pid,
        "--module",
        module,
        "--value",
        "0x12345678",
        "--type",
        "u32",
    ]);
    assert_eq!(scan["count"], 1);
    assert_eq!(scan["matches"][0]["rva"], data_rva);

    // Wrong pid is a typed failure with exit 1.
    let (code, stdout, _) = env.run(&[
        "mem",
        "read",
        "--pid",
        "4000000000",
        "--addr",
        "0x1000",
        "--type",
        "u32",
    ]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "ProcessNotFound");

    // Session attach to a different binary is not applicable; attach to the same pid works.
    let attached = env.ok_json(&["session", "attach", "--pid", &pid]);
    assert_eq!(attached["process"]["pid"], fixture.pid());

    // A session hash that differs from the loaded module blocks module-relative reads.
    let session_path = env.workbench.join("session.json");
    let mut stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&session_path).unwrap()).unwrap();
    stored["binary"]["sha256"] = "00".repeat(32).into();
    std::fs::write(
        &session_path,
        serde_json::to_string_pretty(&stored).unwrap(),
    )
    .unwrap();
    let (code, stdout, _) = env.run(&[
        "mem",
        "read",
        "--session",
        "--module",
        module,
        "--rva",
        &health_rva,
        "--type",
        "u32",
    ]);
    assert_eq!(code, 1);
    let changed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(changed["code"], "BinaryChanged");
    assert!(changed["fix"].as_str().unwrap().contains("db carry"));

    // Fixture identity/binary path is readable.
    assert!(Path::new(&exe_path).is_file());

    // Switching a PID-backed session to a different file clears stale process state.
    let other_binary = env.dir.path().join("different.bin");
    std::fs::write(&other_binary, b"a different target").unwrap();
    let switched = env.ok_json(&[
        "session",
        "init",
        "--binary",
        other_binary.to_str().unwrap(),
    ]);
    assert!(switched["process"].is_null());
    assert_eq!(switched["root_kind"], "file");
    assert_ne!(switched["binary"]["sha256"], session["binary"]["sha256"]);
    // Nothing probed or looked up for the old binary carries over.
    for fact in ["engine", "anti_cheat"] {
        assert_eq!(switched[fact]["status"], "inferred", "{fact}");
    }
    let (code, stdout, _) = env.run(&["mem", "read", "--session", "--addr", &health_address]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "SessionNoProcess");

    // Attaching to the original process again makes it a process session once more.
    env.ok_json(&["session", "init", "--binary", &exe_path]);
    let attached = env.ok_json(&["session", "attach", "--pid", &pid]);
    assert_eq!(attached["root_kind"], "process");
    assert_eq!(attached["process"]["pid"].as_u64(), pid.parse().ok());
}

#[test]
#[cfg(windows)]
fn one_batch_read_reports_each_entry_like_a_single_read() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let health_rva = fixture.rva("HEALTH_RVA");
    let speed_address = format!(
        "0x{:x}",
        fixture.values["BASE"] + fixture.values["SPEED_RVA"]
    );
    let session = env.ok_json(&["session", "init", "--pid", &pid]);

    let health = format!("u32:{module}+{health_rva}");
    let speed = format!("f32:{speed_address}");
    let bytes = format!("bytes:{module}+{health_rva}:2");
    let batch = [
        "mem",
        "read",
        "--session",
        "--entry",
        &health,
        "--entry",
        "nope:0x10",
        "--entry",
        &speed,
        "--entry",
        "u32:no-such.dll+0x0",
        "--entry",
        "u32:0x10",
        "--entry",
        &bytes,
    ];
    let report = env.ok_json(&batch);
    assert_eq!(report["ok"], true);
    assert_eq!(report["pid"], fixture.pid());
    assert_eq!(report["count"], 6);
    assert_eq!(report["read"], 3);
    assert_eq!(report["failed"], 3);
    let entries = report["entries"].as_array().unwrap();
    let codes: Vec<_> = entries.iter().map(|e| e["code"].as_str()).collect();
    assert_eq!(
        codes,
        [
            None,
            Some("InvalidArgument"),
            None,
            Some("ModuleNotFound"),
            Some("ReadFailed"),
            None
        ]
    );
    assert_eq!(entries[2]["value"], 12.5);
    assert_eq!(entries[5]["raw_hex"], "6400");

    // The same fields a single read has, apart from those the batch has once.
    let single = env.ok_json(&[
        "mem",
        "read",
        "--session",
        "--module",
        module,
        "--rva",
        &health_rva,
    ]);
    let keys: Vec<&str> = single
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "address",
            "address_ref",
            "binary_sha256",
            "bytes",
            "display",
            "fact_id",
            "module",
            "ok",
            "pid",
            "raw_hex",
            "region",
            "root",
            "source",
            "type",
            "value"
        ]
    );
    for key in keys {
        match key {
            "pid" | "root" => assert_eq!(report[key], single[key], "{key}"),
            "source" => assert_eq!(report[key]["tool"], single[key]["tool"]),
            "fact_id" => assert!(entries[0][key].is_i64() && single[key].is_i64()),
            _ => assert_eq!(entries[0][key], single[key], "{key}"),
        }
    }
    assert_eq!(single["value"], 100);
    assert_eq!(single["binary_sha256"], session["binary"]["sha256"]);

    // An updated module stops the reads relative to it, as it does for a single read.
    let path = env.workbench.join("session.json");
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["binary"]["sha256"] = "00".repeat(32).into();
    std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let report = env.ok_json(&batch);
    assert_eq!(report["entries"][0]["code"], "BinaryChanged");
    assert_eq!(report["entries"][5]["code"], "BinaryChanged");
    assert_eq!(report["entries"][2]["value"], 12.5);

    // Nothing could be read.
    let (exit, stdout, _) = env.run(&["mem", "read", "--pid", &pid, "--entry", "u32:0x10"]);
    assert_eq!(exit, 1, "{stdout}");
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "BatchReadFailed");
    assert_eq!(failure["entries"][0]["code"], "ReadFailed");
}

#[test]
#[cfg(windows)]
fn a_memory_batch_reports_what_the_single_commands_do() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let rva = fixture.rva("HEALTH_RVA");
    let base = format!("{module}+{rva}");
    let layout = "health=0:u32";
    env.ok_json(&["session", "init", "--pid", &pid]);

    let file = env.dir.path().join("ops.json");
    let ops = serde_json::json!([
        {"op": "struct", "module": module, "rva": rva, "layout": layout},
        {"op": "read", "module": module, "rva": rva},
        {"op": "read", "module": "no-such.dll", "rva": 0},
        {"op": "ptr", "base": base},
        {"op": "modules"},
    ]);
    std::fs::write(&file, ops.to_string()).unwrap();
    let batch = [
        "mem",
        "batch",
        "--session",
        "--batch-file",
        file.to_str().unwrap(),
    ];
    let report = env.ok_json(&batch);
    assert_eq!(report["pid"], fixture.pid());
    assert_eq!(report["succeeded"], 4);
    assert_eq!(report["failed"], 1);
    let results = report["results"].as_array().unwrap();
    assert_eq!(results[2]["code"], "ModuleNotFound");
    assert_eq!(results[1]["value"]["value"], 100);

    let singles: [(usize, &[&str]); 4] = [
        (
            0,
            &[
                "struct", "--module", module, "--rva", &rva, "--layout", layout,
            ],
        ),
        (1, &["read", "--module", module, "--rva", &rva]),
        (3, &["ptr", "--base", &base]),
        (4, &["modules"]),
    ];
    for (index, command) in singles {
        let mut args = vec!["mem"];
        args.extend(command);
        args.push("--session");
        let single = env.ok_json(&args);
        // The batch has the target once, and each finding is stored anew.
        for (key, value) in single.as_object().unwrap() {
            match key.as_str() {
                "pid" | "root" => assert_eq!(&report[key], value, "{command:?} {key}"),
                "source" => {}
                "fact_id" => assert!(results[index]["value"][key].is_i64()),
                _ => assert_eq!(&results[index]["value"][key], value, "{command:?} {key}"),
            }
        }
    }

    // A number taken from an earlier result reads what it does when it is written out.
    let linked = serde_json::json!([
        {"id": "first", "op": "read", "module": module, "rva": rva},
        {"op": "struct", "addr": "$first.address", "layout": layout},
        {"op": "read", "module": module, "rva": "$first.module.rva"},
        {"op": "read", "addr": "$first.type"},
    ]);
    std::fs::write(&file, linked.to_string()).unwrap();
    let report = env.ok_json(&batch);
    assert_eq!(report["succeeded"], 3, "{report}");
    let results = report["results"].as_array().unwrap();
    assert_eq!(results[1]["value"]["fields"][0]["value"], 100);
    assert_eq!(
        results[2]["value"]["address"],
        results[0]["value"]["address"]
    );
    assert_eq!(results[3]["code"], "BadReference");
    std::fs::write(&file, ops.to_string()).unwrap();

    // An updated module stops what `mem read` and `mem struct` check against the session.
    let path = env.workbench.join("session.json");
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["binary"]["sha256"] = "00".repeat(32).into();
    std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    let report = env.ok_json(&batch);
    assert_eq!(report["results"][0]["code"], "BinaryChanged");
    assert_eq!(report["results"][1]["code"], "BinaryChanged");
    assert_eq!(report["results"][4]["ok"], true);
}

#[test]
#[cfg(windows)]
fn snapshot_comparisons_say_whether_they_are_of_one_launch() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let session = env.ok_json(&["session", "init", "--pid", &pid]);
    let started = session["process"]["start_time"].as_u64().unwrap();
    for tag in ["before", "after"] {
        let snap = env.ok_json(&[
            "mem", "snap", "--pid", &pid, "--tag", tag, "--module", module,
        ]);
        assert_eq!(snap["process_start_time"].as_u64(), Some(started));
    }
    let diff = ["mem", "diff", "--before", "before", "--after", "after"];
    let plan = [
        "goal", "plan", "--goal", "health", "--before", "before", "--after", "after",
    ];
    let same = env.ok_json(&diff);
    assert_eq!(same["result"]["launch"], "verified");
    assert!(same["warning"].is_null());
    assert_eq!(env.ok_json(&plan)["diff"]["launch"], "verified");

    let path = env.workbench.join("snaps").join("after.json");
    let rewrite = |start_time: Option<u64>| {
        let mut snap: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let fields = snap.as_object_mut().unwrap();
        match start_time {
            Some(time) => fields.insert("process_start_time".into(), time.into()),
            None => fields.remove("process_start_time"),
        };
        std::fs::write(&path, serde_json::to_vec(&snap).unwrap()).unwrap();
    };

    // A later launch that was given the same pid.
    rewrite(Some(started + 1));
    for args in [&diff[..], &plan[..]] {
        let (exit, stdout, _) = env.run(args);
        assert_eq!(exit, 1, "{stdout}");
        let failure: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(failure["code"], "SnapshotLaunchMismatch");
    }

    // A snapshot from before start times were recorded.
    rewrite(None);
    let old = env.ok_json(&diff);
    assert_eq!(old["result"]["launch"], "unverified");
    assert!(
        old["warning"]
            .as_str()
            .unwrap()
            .contains("different launches")
    );
    let planned = env.ok_json(&plan);
    assert_eq!(planned["diff"]["launch"], "unverified");
    assert!(planned["diff"]["warning"].is_string());

    // A DMA pid is on the other machine, so a local process with that number says nothing.
    let mount = env.dir.path().join("mount");
    let pid_dir = mount.join("pid").join(&pid);
    std::fs::create_dir_all(&pid_dir).unwrap();
    std::fs::write(pid_dir.join("memory.pmem"), [0u8; 64]).unwrap();
    std::fs::write(pid_dir.join("maps.txt"), "0x0 0x40 rw private\n").unwrap();
    let dma = env.ok_json(&[
        "mem",
        "snap",
        "--pid",
        &pid,
        "--root",
        "dma",
        "--dma-root",
        mount.to_str().unwrap(),
        "--tag",
        "dma",
    ]);
    assert!(dma["process_start_time"].is_null());
}

#[test]
#[cfg(windows)]
fn snapshots_diff_goal_binding_dump_and_db_commands_work() {
    let env = Env::new();
    let mut fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let health_rva = fixture.rva("HEALTH_RVA");
    env.ok_json(&["session", "init", "--pid", &pid]);

    // Snapshot before, mutate through the fixture's writer, snapshot after.
    let before = env.ok_json(&[
        "mem", "snap", "--pid", &pid, "--tag", "before", "--module", module,
    ]);
    assert!(before["regions"].as_u64().unwrap() >= 1);
    fixture.command("touch");
    let after = env.ok_json(&[
        "mem", "snap", "--pid", &pid, "--tag", "after", "--module", module,
    ]);
    assert!(after["bytes"].as_u64().unwrap() > 0);
    let diff = env.ok_json(&[
        "mem", "diff", "--before", "before", "--after", "after", "--module", module,
    ]);
    let changes = diff["result"]["changes"].as_array().unwrap();
    let health_address = fixture.values["HEALTH_RVA"] + fixture.values["BASE"];
    let health_change = changes
        .iter()
        .find(|c| c["address"].as_u64() == Some(health_address))
        .unwrap_or_else(|| panic!("health change not found in {changes:?}"));
    assert_eq!(health_change["old"], 100);
    assert_eq!(health_change["new"], 99);
    assert_eq!(health_change["delta"], -1);
    assert_eq!(
        health_change["rva"].as_u64(),
        Some(fixture.values["HEALTH_RVA"])
    );

    // Identical snapshots produce NoChange, not false candidates.
    env.ok_json(&[
        "mem", "snap", "--pid", &pid, "--tag", "same", "--module", module,
    ]);
    let same = env.ok_json(&[
        "mem", "diff", "--before", "after", "--after", "same", "--module", module,
    ]);
    assert_eq!(same["result"]["changes"].as_array().unwrap().len(), 0);
    assert!(
        same["result"]["no_change"]["regions_scanned"]
            .as_u64()
            .unwrap()
            >= 1
    );

    // Delta-aware goal planning reports changed addresses with no matching struct as Unbound.
    let unbound = env.ok_json(&[
        "goal", "plan", "--goal", "health", "--before", "before", "--after", "after", "--module",
        module,
    ]);
    assert!(
        unbound["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["class"] == "Unbound")
    );
    assert!(unbound["diff"]["changes"].as_u64().unwrap() >= 1);

    // Import the engine dump, then plan/bind the goal field.
    let dump_file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("dumps")
        .join("zircon-mini.json");
    let imported = env.ok_json(&["dump", "import", "--file", dump_file.to_str().unwrap()]);
    assert_eq!(imported["engine"], "unreal");
    assert_eq!(imported["import"]["fields"], 8);
    let shown = env.ok_json(&["dump", "show"]);
    assert!(shown["count"].as_u64().unwrap() >= 8);

    let plan = env.ok_json(&["goal", "plan", "--goal", "health"]);
    let candidates = plan["candidates"].as_array().unwrap();
    assert_eq!(candidates[0]["class"], "Player");
    assert_eq!(candidates[0]["field"], "health");
    let bind_addr = format!("{module}+{health_rva}");
    let bound = env.ok_json(&[
        "goal",
        "bind",
        "--struct",
        "Player",
        "--field",
        "health",
        "--address",
        &bind_addr,
        "--evidence",
        "before,after",
    ]);
    assert_eq!(bound["fact"]["status"], "confirmed");
    assert_eq!(bound["fact"]["value"]["address"]["module"], module);
    let plan = env.ok_json(&["goal", "plan", "--goal", "health"]);
    assert_eq!(plan["candidates"][0]["bound"], true);
    let delta_plan = env.ok_json(&[
        "goal", "plan", "--goal", "health", "--before", "before", "--after", "after", "--module",
        module,
    ]);
    assert_eq!(delta_plan["candidates"][0]["class"], "Player");
    assert_eq!(delta_plan["candidates"][0]["field"], "health");
    assert_eq!(delta_plan["candidates"][0]["delta"], -1);

    // DB brief/find/explain/export/stats.
    let (code, brief, _) = env.run(&["db", "brief", "--goal", "health", "--max-bytes", "2000"]);
    assert_eq!(code, 0);
    assert!(brief.len() <= 2000);
    assert!(brief.contains("Player::health"), "{brief}");
    assert!(brief.contains("zircon@0.10.0"), "{brief}");
    let found = env.ok_json(&["db", "find", "--kind", "field", "--query", "health"]);
    assert!(found["count"].as_u64().unwrap() >= 1);
    let health_fact = found["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "Player::health")
        .expect("Player::health fact");
    let fact_id = health_fact["id"].as_i64().unwrap().to_string();
    let explained = env.ok_json(&["db", "explain", &fact_id]);
    assert!(!explained["revisions"].as_array().unwrap().is_empty());
    assert_eq!(explained["revisions"][0]["sources"][0]["tool"], "zircon");
    let export = env.dir.path().join("export.jsonl");
    let exported = env.ok_json(&[
        "db",
        "export",
        "--format",
        "jsonl",
        "--out",
        export.to_str().unwrap(),
    ]);
    assert!(exported["facts"].as_u64().unwrap() >= 10);
    let stats = env.ok_json(&["db", "stats"]);
    assert!(stats["facts"].as_u64().unwrap() >= 10);
    assert!(stats["by_kind"]["field"].as_u64().unwrap() >= 8);
    // Import into a fresh DB path via env.
    let imports = env.ok_json(&["db", "import", "--file", export.to_str().unwrap()]);
    assert!(imports["report"]["facts"].as_u64().unwrap() >= 10);
    // Engine fact was recorded by dump import.
    let found_engine = env.ok_json(&["db", "find", "--kind", "engine", "--query", "unreal"]);
    assert_eq!(found_engine["count"], 1);

    // Mode guidance differs and stays short.
    let mode_ext = env.ok_json(&["mode", "show", "--mode", "external"]);
    let mode_dma = env.ok_json(&["mode", "show", "--mode", "dma"]);
    assert_ne!(mode_ext["guidance"], mode_dma["guidance"]);
    assert!(mode_dma["guidance"].as_str().unwrap().contains("DMA mode"));

    // Static inspect on the fixture binary sees a PE.
    let inspect = env.ok_json(&[
        "static",
        "inspect",
        "--binary",
        &fixture.path.to_string_lossy(),
    ]);
    assert_eq!(inspect["inspect"]["arch"], "x64");
    assert!(inspect["inspect"]["sections"].as_array().unwrap().len() >= 3);

    // DMA probe with no card is an exit-0 typed report; with a fake card it is ok.
    let dma = env.ok_json(&["dma", "probe", "--json"]);
    assert_eq!(dma["state"], "unavailable");
    assert_eq!(dma["failure"]["code"], "CardMissing");
    let card = env.dir.path().join("card.json");
    std::fs::write(
        &card,
        r#"{"id":"fpga-1","model":"PCILeech","can_write":true}"#,
    )
    .unwrap();
    let dma = env.ok_json(&[
        "dma",
        "probe",
        "--json",
        "--fake-card",
        card.to_str().unwrap(),
    ]);
    assert_eq!(dma["state"], "ok");
    assert_eq!(dma["card"]["id"], "fpga-1");
}

#[test]
#[cfg(windows)]
fn trace_writer_lists_the_static_references_to_a_module_address() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let rva = fixture.rva("DATA_RVA");
    let trace = env.ok_json(&[
        "mem",
        "trace-writer",
        "--pid",
        &pid,
        "--module",
        module,
        "--rva",
        &rva,
    ]);
    let pe = PeFile::parse(std::fs::read(&fixture.path).unwrap()).unwrap();
    let data = fixture.values["DATA_RVA"];
    let mut expected: Vec<u64> = direct_call_xrefs(&pe, data)
        .into_iter()
        .chain(rip_relative_xrefs(&pe, data))
        .map(|x| x.from_rva)
        .collect();
    expected.sort_unstable();
    expected.dedup();
    let candidates = trace["candidates"].as_array().unwrap().iter();
    let from: Vec<u64> = candidates
        .map(|x| x["from_rva"].as_u64().unwrap())
        .collect();
    assert_eq!(trace["via"], "static_xrefs");
    assert_eq!(from, expected);
    assert_eq!(trace["count"], expected.len());
    assert_eq!(trace["empty"], expected.is_empty());
}

#[test]
#[cfg(windows)]
fn scans_and_diffs_that_match_nothing_say_so_and_still_exit_0() {
    let env = Env::new();
    let mut fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let assert_empty = |out: &Value, empty: bool| {
        assert_eq!(out["ok"], !empty, "{out}");
        assert_eq!(out["empty"], empty, "{out}");
    };

    let scan = |value: &str| {
        env.ok_json(&[
            "mem", "scan", "--pid", &pid, "--module", module, "--type", "u64", "--value", value,
        ])
    };
    let missing = scan("0xfedcba9876543217");
    assert_empty(&missing, true);
    assert_eq!(missing["count"], 0);
    assert_eq!(missing["matches"], serde_json::json!([]));
    assert!(missing["scanned_bytes"].as_u64().unwrap() > 0);
    assert_empty(&scan("0"), false);

    let snap = |tag: &str| {
        env.ok_json(&[
            "mem", "snap", "--pid", &pid, "--tag", tag, "--module", module,
        ])
    };
    let diff = |before: &str, after: &str| {
        env.ok_json(&["mem", "diff", "--before", before, "--after", after])
    };
    snap("one");
    snap("two");
    fixture.command("touch");
    snap("three");
    let same = diff("one", "two");
    assert_empty(&same, true);
    assert_eq!(same["result"]["changes"], serde_json::json!([]));
    assert_empty(&diff("two", "three"), false);

    let trace = |rva: &str| {
        env.ok_json(&[
            "mem",
            "trace-writer",
            "--pid",
            &pid,
            "--module",
            module,
            "--rva",
            rva,
        ])
    };
    // Inside the DOS header, so that nothing refers to it.
    let none = trace("0x3");
    assert_empty(&none, true);
    assert_eq!(none["count"], 0);
    assert!(none["hint"].is_string());
    assert_empty(&trace(&fixture.rva("DATA_RVA")), false);
}

#[cfg(windows)]
fn write_fake_clang(dir: &Path) -> PathBuf {
    let cmd = dir.join("fake-clang.cmd");
    let script = r#"@echo off
setlocal enabledelayedexpansion
echo %* > "%~dp0args.txt"
set "prev="
set "out="
for %%A in (%*) do (
  if "!prev!"=="-o" set "out=%%~A"
  set "prev=%%~A"
)
if "%out%"=="" exit /b 3
copy /Y "%SystemRoot%\System32\where.exe" "%out%" >nul
exit /b 0
"#;
    std::fs::write(&cmd, script).unwrap();
    cmd
}

#[test]
#[cfg(windows)]
fn build_and_local_launch_use_the_configured_toolchain_and_manifest() {
    let env = Env::new();
    let spec_dir = env.dir.path().join("cheat");
    std::fs::create_dir_all(&spec_dir).unwrap();
    std::fs::write(spec_dir.join("main.cpp"), b"int main() { return 0; }\n").unwrap();
    std::fs::write(spec_dir.join("loader.cpp"), b"int main() { return 0; }\n").unwrap();
    let package = env.dir.path().join("fixture-driver");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("driver.txt"), "fixture").unwrap();
    makingrest_wbcore::runtime_driver::save_user(
        &env.home,
        &makingrest_wbcore::UserRuntimeDriver {
            id: "fixture-driver".into(),
            name: "Fixture driver".into(),
            adapter: "custom".into(),
            folder: Some(package.display().to_string()),
        },
        false,
    )
    .unwrap();
    let spec = spec_dir.join("cheat.toml");
    let source = if cfg!(windows) {
        write_fake_clang(env.dir.path())
            .to_string_lossy()
            .into_owned()
    } else {
        // On non-Windows, use a tiny shell wrapper as clang.
        let sh = env.dir.path().join("fake-clang.sh");
        std::fs::write(
            &sh,
            "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/args.txt\"\nprev=''\nout=''\nfor a in \"$@\"; do if [ \"$prev\" = '-o' ]; then out=\"$a\"; fi; prev=\"$a\"; done\n[ -n \"$out\" ] && printf 'fake' > \"$out\"\nexit 0\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = std::fs::metadata(&sh).unwrap().permissions();
            p.set_mode(0o755);
            std::fs::set_permissions(&sh, p).unwrap();
        }
        sh.to_string_lossy().into_owned()
    };
    std::fs::write(
        &spec,
        r#"
mode = "external"
driver = "fixture-driver"
arch = "x64"
sources = ["main.cpp"]
defines = ["MAKINGREST_TEST=1"]
output = "cheat.exe"
"#,
    )
    .unwrap();
    let sysroot = env.dir.path().join("sysroot");
    std::fs::create_dir_all(sysroot.join("include")).unwrap();
    std::fs::create_dir_all(sysroot.join("lib")).unwrap();
    let mut cmd = env.command(&["build", "--spec", spec.to_str().unwrap()]);
    cmd.env("MAKINGREST_CLANG", &source)
        .env("MAKINGREST_SYSROOT", &sysroot);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "build failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let built: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(built["mode"], "external");
    let artifact = &built["artifacts"][0];
    assert_eq!(artifact["role"], "main");
    let exe = PathBuf::from(artifact["path"].as_str().unwrap());
    assert!(exe.is_file(), "artifact missing: {}", exe.display());
    let manifest = PathBuf::from(built["manifest"].as_str().unwrap());
    assert!(manifest.is_file());
    let args_log = std::fs::read_to_string(env.dir.path().join("args.txt")).unwrap();
    assert!(args_log.contains("-isystem"), "{args_log}");
    assert!(
        args_log.contains(&sysroot.join("include").to_string_lossy().into_owned()),
        "{args_log}"
    );
    assert!(args_log.contains("-fuse-ld=lld"), "{args_log}");
    assert!(args_log.contains("-DMAKINGREST_TEST=1"), "{args_log}");
    assert!(args_log.contains("-o"), "{args_log}");

    // Local launch starts the built artifact and returns a pid.
    let launched = env.ok_json(&[
        "launch",
        "--manifest",
        manifest.to_str().unwrap(),
        "--args",
        "/?",
    ]);
    assert_eq!(launched["remote"], false);
    assert!(launched["pid"].as_u64().unwrap() > 0);
    assert_eq!(launched["sha256"], artifact["sha256"]);
    assert_eq!(built["sha256"], artifact["sha256"]);

    // Capture-card launch is a typed manual-launch failure.
    let (code, stdout, _) = env.run(&["launch", "--exe", exe.to_str().unwrap(), "--capture-card"]);
    assert_eq!(code, 1);
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "LaunchUnsupported");
    assert!(failure["fix"].as_str().unwrap().contains("started by hand"));

    // Internal mode builds a DLL and a loader; launch picks the loader.
    let spec_internal = spec_dir.join("internal.toml");
    std::fs::write(
        &spec_internal,
        r#"
mode = "internal"
sources = ["main.cpp"]
loader_sources = ["loader.cpp"]
dll_output = "cheat.dll"
loader_output = "loader.exe"
"#,
    )
    .unwrap();
    let mut cmd = env.command(&[
        "build",
        "--spec",
        spec_internal.to_str().unwrap(),
        "--out",
        spec_dir.join("build-internal").to_str().unwrap(),
    ]);
    cmd.env("MAKINGREST_CLANG", &source)
        .env("MAKINGREST_SYSROOT", &sysroot);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let built: Value = serde_json::from_slice(&out.stdout).unwrap();
    let roles: Vec<&str> = built["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, vec!["dll", "loader"]);
    assert_eq!(built["exe"], built["artifacts"][1]["path"]);
    assert_eq!(built["sha256"], built["artifacts"][1]["sha256"]);
    let manifest_internal = built["manifest"].as_str().unwrap();
    let launched = env.ok_json(&["launch", "--manifest", manifest_internal]);
    assert!(
        launched["exe"].as_str().unwrap().ends_with("loader.exe"),
        "{launched}"
    );
    assert_eq!(launched["sha256"], built["sha256"]);
}

#[test]
#[cfg(windows)]
fn a_dumped_struct_is_read_by_its_instance_fields_and_guesses_stay_unconfirmed() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let data_rva = fixture.rva("DATA_RVA");
    env.ok_json(&["session", "init", "--pid", &pid]);
    let import = |name: &str, text: &str| {
        let path = env.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        env.ok_json(&["dump", "import", "--file", path.to_str().unwrap()])
    };
    let read = |class: &str| {
        env.ok_json(&[
            "mem", "struct", "--pid", &pid, "--module", module, "--rva", &data_rva, "--struct",
            class,
        ])
    };
    let status = |key: &str| {
        let found = env.ok_json(&["db", "find", "--kind", "field", "--query", key]);
        let facts = found["facts"].as_array().unwrap();
        let fact = facts.iter().find(|f| f["key"] == key).unwrap();
        (fact["status"].clone(), fact["value"].clone())
    };

    let imported = import(
        "Game_classes.hpp",
        "// 0x0040 (0x0040 - 0x0000)\nclass UData : public UObject\n{\npublic:\n\
         \tuint32 Magic; // 0x0000(0x0004)(Edit)\n\
         \tuint8 bLow : 1; // 0x0000(0x0001)(BitIndex: 0x00, PropSize: 0x0001 (Edit))\n\
         \tuint8 bHigh : 1; // 0x0000(0x0001)(BitIndex: 0x03, PropSize: 0x0001 (Edit))\n\
         \tint32 Health; // 0x0004(0x0004)(Edit, Net)\n\
         \tstruct FName Name; // 0x0018(0x0010)(Edit)\n};\n",
    );
    assert_eq!(imported["engine"], "unreal");
    assert_eq!(imported["field_count"], 5);
    let data = read("UData");
    assert_eq!(data["confirmed"], 5);
    let field = |name: &str| {
        let fields = data["fields"].as_array().unwrap();
        fields.iter().find(|f| f["name"] == name).unwrap().clone()
    };
    assert_eq!(field("Magic")["value"], 0x1234_5678);
    assert_eq!(field("Health")["value"], 100);
    // The low byte is 0x78, so bit 0 is clear and bit 3 is set.
    assert_eq!(field("bLow")["bit_set"], false);
    assert_eq!(field("bHigh")["bit_set"], true);
    // Only the 16 bytes the struct has are read, not whatever follows.
    assert_eq!(field("Name")["raw_hex"].as_str().unwrap().len(), 32);
    // Confirming an offset keeps what the dump said about the field.
    let (confirmed, value) = status("UData::bHigh");
    assert_eq!(confirmed, "confirmed");
    assert_eq!(value["bit"], 3);
    assert_eq!(value["ty"], "uint8 : 1");

    import(
        "dump.cs",
        "// Namespace: \npublic class Data // TypeDefIndex: 1\n{\n\t// Fields\n\
         \tprivate static Data instance; // 0x0\n\tpublic float speed; // 0x8\n}\n",
    );
    let data = read("Data");
    assert_eq!(data["fields"].as_array().unwrap().len(), 1);
    assert_eq!(data["fields"][0]["value"], 12.5);
    assert_eq!(data["skipped_static"], serde_json::json!(["instance"]));
    assert_eq!(status("Data::instance").0, "observed");

    // dnSpy text has no offsets. Reading at a guess does not make it a fact.
    import(
        "Inventory.cs",
        "public class Inventory\n{\n\tpublic int first;\n\tpublic int second;\n}\n",
    );
    let guessed = read("Inventory");
    assert_eq!(guessed["confirmed"], 0);
    assert_eq!(guessed["fields"][0]["inferred"], true);
    assert_eq!(status("Inventory::second").0, "inferred");
}

#[test]
#[cfg(windows)]
fn an_il2cpp_struct_has_its_inherited_and_generic_fields() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let module = "makingrest-target-fixture.exe";
    let data_rva = fixture.rva("DATA_RVA");
    env.ok_json(&["session", "init", "--pid", &pid]);
    let write = |rva: &str| {
        let path = env.dir.path().join("dump.cs");
        let va = u64::from_str_radix(rva.trim_start_matches("0x"), 16).unwrap() + 0x1_4000_0000;
        let text = format!(
            "// Image 0: Assembly-CSharp.dll - 0\n\n\
             // Namespace: Game\npublic class Body // TypeDefIndex: 0\n{{\n\t// Fields\n\
             \tprotected Body next; // 0x10\n\tprotected Mode mode; // 0x18\n\
             \tprivate static Body first; // 0x0\n\n\t// Methods\n\n\
             \t// RVA: {rva} Offset: 0x400 VA: 0x{va:X}\n\tpublic void Hit() {{ }}\n}}\n\n\
             // Namespace: Game\npublic class Hero : Body // TypeDefIndex: 1\n{{\n\t// Fields\n\
             \tpublic uint checksum; // 0x40\n}}\n\n\
             // Namespace: Game\npublic enum Mode // TypeDefIndex: 2\n{{\n\t// Fields\n\
             \tpublic byte value__; // 0x0\n\tpublic const Mode Idle = 0;\n}}\n\n\
             // Namespace: Game\npublic class Box<T> // TypeDefIndex: 3\n{{\n\t// Fields\n\
             \tprivate T item; // 0x0\n\tprivate byte letter; // 0x0\n}}\n\n\
             // Namespace: UI\npublic class Slot // TypeDefIndex: 4\n{{\n\t// Fields\n\
             \tpublic uint a; // 0x40\n}}\n\n\
             // Namespace: Audio\npublic class Slot // TypeDefIndex: 5\n{{\n\t// Fields\n\
             \tpublic uint b; // 0x40\n}}\n"
        );
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    };
    let writer = fixture.rva("WRITER_RVA");
    let imported = env.ok_json(&["dump", "import", "--file", &write(&writer)]);
    assert_eq!(imported["engine"], "unity_il2cpp");

    let args = |class: &'static str| {
        [
            "mem", "struct", "--pid", &pid, "--module", module, "--rva", &data_rva, "--struct",
            class,
        ]
        .map(str::to_string)
    };
    let read = |class: &'static str| {
        let args = args(class);
        env.ok_json(&args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let status = |key: &str| {
        let found = env.ok_json(&["db", "find", "--kind", "field", "--query", key]);
        let facts = found["facts"].as_array().unwrap();
        let fact = facts.iter().find(|f| f["key"] == key);
        fact.map(|fact| fact["status"].clone())
    };

    let hero = read("Game.Hero");
    assert_eq!(hero["confirmed"], 3, "{hero:#}");
    assert_eq!(hero["skipped_static"], serde_json::json!([]));
    let fields = hero["fields"].as_array().unwrap();
    assert_eq!(fields[0]["name"], "next");
    assert_eq!(fields[0]["type"], "ptr");
    assert_eq!(fields[0]["declared_by"], "Body");
    // The letter `m`, as the enum is a byte.
    assert_eq!(fields[1]["value"], 109);
    assert_eq!(fields[2]["value"], 0xA5A5_5A5Au32);
    assert!(fields[2].get("declared_by").is_none());
    // A field is confirmed where it is declared.
    assert_eq!(status("Body::mode"), Some("confirmed".into()));
    assert_eq!(status("Hero::mode"), None);

    // The offsets of a generic class are worked out for what it is made of, and reading
    // there does not make them facts.
    for (class, offset) in [("Box<Body>", "0x18"), ("Game.Box<int>", "0x14")] {
        let read = read(class);
        assert_eq!(read["confirmed"], 0, "{read:#}");
        assert_eq!(read["fields"][1]["offset"], offset);
        assert_eq!(read["fields"][1]["inferred"], true);
    }
    assert_eq!(status("Box<T>::letter"), Some("inferred".into()));
    let slot = args("Slot");
    let (code, stdout, stderr) = env.run(&slot.iter().map(String::as_str).collect::<Vec<_>>());
    assert_ne!(code, 0);
    let said = stdout + &stderr;
    assert!(
        said.contains("StructAmbiguous") && said.contains("Audio.Slot"),
        "{said}"
    );
}

/// The fixture's data is 0x48 bytes: magic, health, speed, a pointer at 0x10, `makingrest` at
/// 0x18, and UTF-16 `fixture` at 0x28.
#[test]
#[cfg(windows)]
fn an_unreal_struct_is_read_with_its_bases_enums_arrays_and_members() {
    let env = Env::new();
    let fixture = Fixture::start();
    let pid = fixture.pid().to_string();
    let data_rva = fixture.rva("DATA_RVA");
    env.ok_json(&["session", "init", "--pid", &pid]);
    let import = |name: &str, text: &str| {
        let path = env.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        env.ok_json(&["dump", "import", "--file", path.to_str().unwrap()])
    };
    let read = |class: &str| {
        env.ok_json(&[
            "mem",
            "struct",
            "--pid",
            &pid,
            "--module",
            "makingrest-target-fixture.exe",
            "--rva",
            &data_rva,
            "--struct",
            class,
        ])
    };
    let field = |data: &serde_json::Value, name: &str| {
        let fields = data["fields"].as_array().unwrap();
        let found = fields.iter().find(|f| f["name"] == name);
        found
            .unwrap_or_else(|| panic!("no {name} in {data}"))
            .clone()
    };

    // The bytes of the magic number are 78 56 34 12, and health is 100.
    let imported = import(
        "Game_classes.hpp",
        "enum class ETeam : uint8 { Red = 0x12, ETeam_MAX = 0x34, Blue = 0x34, Low = -1 };\n\
         enum class EFlags : uint8\n{\n\tFast = 4,\n\tLoud = 32,\n\tTall = 64,\n};\n\
         enum class EKind : uint8\n{\n\tNone = 0,\n\tBoss = 7,\n};\n\
         struct FPart\n{\n\tuint16 Low; // 0x0000(0x0002)()\n\tETeam Side; // 0x0002(0x0001)()\n\
         \tuint8 bOdd : 1; // 0x0003(0x0001)(BitIndex: 0x01, PropSize: 0x0001 ())\n};\n\
         class APawn : public AActor\n{\npublic:\n\
         \tfloat Speed; // 0x0008(0x0004)(Edit)\n\
         \tclass AActor* Target; // 0x0010(0x0008)(Edit)\n\
         \tTObjectPtr<class AActor> Other; // 0x0010(0x0008)(Edit)\n\
         \tuint16 Text[0x2][0x2]; // 0x0028(0x0008)(Edit)\n\
         \tstruct FPart Parts[0x2]; // 0x0000(0x0008)(Edit)\n};\n",
    );
    assert_eq!(imported["enum_count"], 3);
    // Nothing is known about the base yet, and that is said.
    let alone = read("APawn");
    assert_eq!(alone["missing_base"], "AActor");
    assert_eq!(alone["fields"].as_array().unwrap().len(), 5);

    // The base comes from another header, as in the SDKs of the dumpers.
    import(
        "Engine_classes.hpp",
        "class AActor\n{\npublic:\n\
         \tstruct FPart Part; // 0x0000(0x0004)(Edit)\n\
         \tenum class ETeam Team; // 0x0002(0x0001)(Edit)\n\
         \tTEnumAsByte<EKind> Kind; // 0x0004(0x0001)(Edit)\n\
         \tEFlags Flags; // 0x0004(0x0001)(Edit)\n\
         \tuint8 Mode : 3; // 0x0000(0x0001)(BitIndex: 0x03, PropSize: 0x0001 (Edit))\n\
         \tint32 Health; // 0x0004(0x0004)(Edit, Net)\n\
         \tvoid Hit(float Amount);\n};\n",
    );
    let data = read("APawn");
    assert!(data["missing_base"].is_null(), "{data}");
    assert_eq!(data["fields"].as_array().unwrap().len(), 11);
    assert_eq!(data["confirmed"], 11);

    let health = field(&data, "Health");
    assert_eq!(health["value"], 100);
    assert_eq!(health["declared_by"], "AActor");
    assert!(field(&data, "Speed")["declared_by"].is_null());
    // A name for the end of an enum is not the name of its value.
    assert_eq!(field(&data, "Team")["enum"], "ETeam::Blue");
    assert_eq!(
        field(&data, "Flags")["flags"],
        serde_json::json!(["Fast", "Loud", "Tall"])
    );
    // 100 is no value of this one, so it stays a number.
    assert_eq!(field(&data, "Kind")["value"], 100);
    assert!(field(&data, "Kind")["enum"].is_null());
    assert!(field(&data, "Kind")["flags"].is_null());
    // 0x78 is 01111000, so the three bits from the third on are all set.
    assert_eq!(field(&data, "Mode")["bits"], 7);
    let part = serde_json::json!({"Low": 0x5678, "Side": "ETeam::Blue", "bOdd": true});
    assert_eq!(field(&data, "Part")["members"], part);
    let parts = field(&data, "Parts");
    assert_eq!(parts["length"], 2);
    assert_eq!(parts["elements"][0], part);
    assert_eq!(parts["elements"][1]["Low"], 100);
    assert_eq!(field(&data, "Target")["type"], "ptr");
    assert_eq!(field(&data, "Other")["type"], "ptr");
    let text: Vec<u16> = "fixt".encode_utf16().collect();
    assert_eq!(field(&data, "Text")["elements"], serde_json::json!(text));

    // What was read is confirmed for the class that declares it.
    let found = env.ok_json(&["db", "find", "--kind", "field", "--query", "Health"]);
    let facts = found["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 1, "{found}");
    assert_eq!(facts[0]["key"], "AActor::Health");
    assert_eq!(facts[0]["status"], "confirmed");
    let shown = env.ok_json(&["dump", "show"]);
    let classes = shown["classes"].as_array().unwrap();
    let actor = classes.iter().find(|c| c["key"] == "AActor").unwrap();
    assert_eq!(
        actor["value"]["methods"][0]["signature"],
        "void Hit(float Amount)"
    );
    assert_eq!(shown["enums"].as_array().unwrap().len(), 3);
}

fn record_find_facts(env: &Env) {
    let mut db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
    let id = "1".repeat(64);
    db.upsert_binary(&makingrest_bindb::BinaryRow {
        binary_id: id.clone(),
        path: String::new(),
        size: 0,
        arch: None,
        image_base: None,
        pe_timestamp: None,
        engine: None,
        anti_cheat: None,
        first_seen: 0,
        updated_at: 0,
    })
    .unwrap();
    for (kind, key) in [
        ("field", "Player::health"),
        ("field", "Player::max_health"),
        ("field", "Weapon::ammo"),
        ("address", "health"),
    ] {
        db.record_fact(&makingrest_bindb::FactWrite {
            binary_id: id.clone(),
            kind: kind.into(),
            key: key.into(),
            value: serde_json::json!({"offset": 16}),
            status: makingrest_wbcore::FactStatus::Observed,
            confidence: makingrest_wbcore::Confidence::High,
            source: makingrest_wbcore::Source::helper(None),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
    }
}

#[test]
fn db_find_batch_answers_each_query_in_order_like_a_single_find() {
    let env = Env::new();
    record_find_facts(&env);
    // Different kinds, a repeated entry, no match, an empty query, and no fields at all.
    let batch = r#"[
        {"kind": "field", "query": "HEALTH"},
        {"kind": "address", "query": "health"},
        {"query": "no-such-fact"},
        {"kind": "field", "query": "HEALTH"},
        {"kind": "field", "query": ""},
        {"kind": null, "query": "ammo"},
        {}
    ]"#;
    let singles: [(&[&str], Option<&str>, &str, usize); 7] = [
        (
            &["--kind", "field", "--query", "HEALTH"],
            Some("field"),
            "HEALTH",
            2,
        ),
        (
            &["--kind", "address", "--query", "health"],
            Some("address"),
            "health",
            1,
        ),
        (&["--query", "no-such-fact"], None, "no-such-fact", 0),
        (
            &["--kind", "field", "--query", "HEALTH"],
            Some("field"),
            "HEALTH",
            2,
        ),
        (&["--kind", "field"], Some("field"), "", 3),
        (&["--query", "ammo"], None, "ammo", 1),
        (&[], None, "", 4),
    ];
    let found = env.ok_json(&["db", "find", "--batch", batch]);
    assert_eq!(found["ok"], true);
    let results = found["results"].as_array().unwrap();
    assert_eq!(results.len(), singles.len());
    for (result, (args, kind, query, count)) in results.iter().zip(singles) {
        let single = env.ok_json(&[&["db", "find"], args].concat());
        assert_eq!(result["kind"], serde_json::json!(kind));
        assert_eq!(result["query"], query);
        assert_eq!(result["count"], count, "{args:?}");
        assert_eq!(result["count"], single["count"], "{args:?}");
        assert_eq!(result["facts"], single["facts"], "{args:?}");
    }

    // The same batch from a file, with the mark Windows PowerShell puts before UTF-8.
    let file = env.dir.path().join("batch.json");
    std::fs::write(&file, format!("\u{feff}{batch}")).unwrap();
    let from_file = env.ok_json(&["db", "find", "--batch-file", file.to_str().unwrap()]);
    assert_eq!(from_file, found);

    let none = env.ok_json(&["db", "find", "--batch", "[]"]);
    assert_eq!(none["results"], serde_json::json!([]));
}

#[test]
fn a_malformed_db_find_batch_fails_whole_without_opening_the_db() {
    let env = Env::new();
    let fails = |args: &[&str], exit: i32, code: &str| {
        let (got, stdout, _) = env.run(&[&["db", "find"], args].concat());
        assert_eq!(got, exit, "{args:?}: {stdout}");
        let failure: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(failure["code"], code, "{args:?}: {stdout}");
        assert!(failure.get("results").is_none(), "{args:?}: {stdout}");
        // Opening the DB creates its file.
        assert!(!env.db.exists(), "{args:?} opened the DB");
        failure["message"].as_str().unwrap().to_string()
    };
    for batch in [
        "",
        "[",
        "null",
        r#"{"query": "health"}"#,
        r#"["health"]"#,
        r#"[["field", "health"]]"#,
        r#"[{"query": "health"}] x"#,
    ] {
        fails(&["--batch", batch], 1, "InvalidArgument");
    }
    // A valid entry before the bad one does not run either.
    for bad in [
        r#"{"query": 1}"#,
        r#"{"query": null}"#,
        r#"{"kind": ["field"]}"#,
        r#"{"querry": "health"}"#,
    ] {
        let batch = format!(r#"[{{"query": "health"}}, {bad}]"#);
        let message = fails(&["--batch", &batch], 1, "InvalidArgument");
        assert!(message.contains("batch entry 1"), "{message}");
    }

    let gone = env.dir.path().join("gone.json");
    let gone = gone.to_str().unwrap();
    fails(&["--batch-file", gone], 1, "FileReadFailed");
    for mixed in [
        &["--batch", "[]", "--kind", "field"][..],
        &["--batch", "[]", "--query", ""],
        &["--batch-file", gone, "--query", "x"],
        &["--batch-file", gone, "--batch", "[]"],
    ] {
        fails(mixed, 2, "InvalidArgument");
    }
}

/// A 64-bit image whose only section is executable and holds `code` at RVA 0x1000.
fn image_with_code(code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0u8; 0x400];
    let mut put = |at: usize, data: &[u8]| bytes[at..at + data.len()].copy_from_slice(data);
    put(0, b"MZ");
    put(0x3c, &0x80u32.to_le_bytes());
    put(0x80, b"PE\0\0");
    put(0x84, &0x8664u16.to_le_bytes());
    put(0x86, &1u16.to_le_bytes());
    put(0x94, &0xF0u16.to_le_bytes());
    put(0x98, &0x20bu16.to_le_bytes());
    put(0x98 + 56, &0x2000u32.to_le_bytes());
    put(0x98 + 108, &16u32.to_le_bytes());
    let section = 0x98 + 0xF0;
    put(section, b".text");
    put(section + 8, &0x200u32.to_le_bytes());
    put(section + 12, &0x1000u32.to_le_bytes());
    put(section + 16, &0x200u32.to_le_bytes());
    put(section + 20, &0x200u32.to_le_bytes());
    put(section + 36, &0x6000_0020u32.to_le_bytes());
    put(0x200, code);
    bytes
}

/// `pattern` at each of `offsets` in otherwise empty code.
fn image_with_pattern(pattern: &[u8], offsets: &[usize]) -> Vec<u8> {
    let mut code = vec![0u8; 0x200];
    for at in offsets {
        code[*at..*at + pattern.len()].copy_from_slice(pattern);
    }
    image_with_code(&code)
}

const SIGNED_CODE: [u8; 8] = [0x48, 0x8B, 0x05, 0x11, 0x22, 0x33, 0x44, 0xC3];

/// Writes the first version of a game, starts a session on it and signs its code at `0x1020`.
/// Returns the binary ID.
fn sign_first_version(env: &Env, game: &std::path::Path) -> String {
    std::fs::write(game, image_with_pattern(&SIGNED_CODE, &[0x20])).unwrap();
    let game = game.to_str().unwrap();
    let id = init_binary(env, game);
    let made = env.ok_json(&[
        "static",
        "sig",
        "make",
        "--binary",
        game,
        "--at",
        "0x1020",
        "--len",
        "8",
        "--no-wildcard",
        "--name",
        "health_writer",
    ]);
    assert_eq!(made["binary_id"], id.as_str());
    id
}

fn init_binary(env: &Env, path: &str) -> String {
    let session = env.ok_json(&["session", "init", "--binary", path]);
    session["binary"]["sha256"].as_str().unwrap().to_string()
}

fn signature_of(env: &Env, id: &str, name: &str) -> Option<makingrest_bindb::FactRecord> {
    let db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
    db.find_fact(id, "signature", name).unwrap()
}

#[test]
fn sig_make_batch_stores_every_entry_like_a_single_make() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x20, 0x80])).unwrap();
    let game = game.to_str().unwrap();
    let make =
        |args: &[&str]| env.ok_json(&[&["static", "sig", "make", "--binary", game], args].concat());
    // A hex RVA, a number, and no name.
    let batch = r#"[
        {"at": "0x1020", "len": 8, "name": "first"},
        {"at": 4224, "len": 7, "name": "second"},
        {"at": "0x1024", "len": 4}
    ]"#;
    let made = make(&["--batch", batch]);
    assert_eq!(made["count"], 3);
    let id = made["binary_id"].as_str().unwrap();
    let results = made["results"].as_array().unwrap();
    let singles: [(&str, &[&str]); 3] = [
        (
            "first",
            &["--at", "0x1020", "--len", "8", "--name", "first"],
        ),
        (
            "second",
            &["--at", "0x1080", "--len", "7", "--name", "second"],
        ),
        ("game.exe@0x1024", &["--at", "0x1024", "--len", "4"]),
    ];
    assert_eq!(results.len(), singles.len());
    for (result, (name, args)) in results.iter().zip(singles) {
        assert_eq!(result["name"], name);
        let stored = signature_of(&env, id, name).unwrap();
        assert_eq!(stored.revision, 1);
        let single = make(args);
        for (key, value) in result.as_object().unwrap() {
            assert_eq!(value, &single[key], "{name}: {key}");
        }
        assert_eq!(single["binary_id"], id);
        assert_eq!(single["module_hint"], made["module_hint"]);
        let again = signature_of(&env, id, name).unwrap();
        assert_eq!(again.revision, 2);
        assert_eq!(again.value, stored.value);
    }

    // The same batch from a file, with the mark Windows PowerShell puts before UTF-8.
    let file = env.dir.path().join("batch.json");
    std::fs::write(&file, format!("\u{feff}{batch}")).unwrap();
    let from_file = make(&["--no-wildcard", "--batch-file", file.to_str().unwrap()]);
    assert_eq!(from_file["results"][0]["mask"], "ff".repeat(8));
    assert_eq!(signature_of(&env, id, "first").unwrap().revision, 3);
}

#[test]
fn an_invalid_sig_make_batch_stores_nothing() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x20])).unwrap();
    let game = game.to_str().unwrap();
    let fails = |args: &[&str], exit: i32, code: &str| {
        let (got, stdout, _) =
            env.run(&[&["static", "sig", "make", "--binary", game], args].concat());
        assert_eq!(got, exit, "{args:?}: {stdout}");
        let failure: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(failure["code"], code, "{args:?}: {stdout}");
        // Opening the DB creates its file.
        assert!(!env.db.exists(), "{args:?} opened the DB");
        failure["message"].as_str().unwrap().to_string()
    };

    // A valid entry on either side of the bad ranges, which are all named.
    let message = fails(
        &[
            "--batch",
            r#"[
                {"at": "0x1020", "len": 8, "name": "good"},
                {"at": "0x9000", "len": 8, "name": "far"},
                {"at": "0x11fc", "len": 8, "name": "long"},
                {"at": "0x1028", "len": 8, "name": "also_good"}
            ]"#,
        ],
        1,
        "RvaNotInFile",
    );
    assert!(message.contains("entry 1 (`far`)"), "{message}");
    assert!(message.contains("entry 2 (`long`)"), "{message}");
    assert!(!message.contains("good"), "{message}");

    // The second is a duplicate of the first entry's default name.
    for (bad, name) in [
        (r#"{"at": "0x1028", "len": 8, "name": "a"}"#, "a"),
        (r#"{"at": "0x1020", "len": 4}"#, "game.exe@0x1020"),
    ] {
        let batch = format!(r#"[{{"at": "0x1020", "len": 8, "name": "{name}"}}, {bad}]"#);
        let message = fails(&["--batch", &batch], 1, "InvalidArgument");
        assert!(message.contains("batch entry 1"), "{message}");
        assert!(
            message.contains(&format!("`{name}` is already")),
            "{message}"
        );
    }
    for bad in [
        r#"{"at": "0x1028", "len": 0, "name": "b"}"#,
        r#"{"at": "0x1028", "len": -1, "name": "b"}"#,
        r#"{"at": "xyz", "len": 8, "name": "b"}"#,
        r#"{"at": -1, "len": 8, "name": "b"}"#,
        r#"{"at": "0x1028", "len": 8, "name": " "}"#,
        r#"{"at": "0x1028", "name": "b"}"#,
        r#"{"at": "0x1028", "len": 8, "nmae": "b"}"#,
    ] {
        let batch = format!(r#"[{{"at": "0x1020", "len": 8, "name": "a"}}, {bad}]"#);
        let message = fails(&["--batch", &batch], 1, "InvalidArgument");
        assert!(message.contains("batch entry 1"), "{message}");
    }
    for batch in ["", "[]", "{}", r#"[["0x1020", 8, "a"]]"#] {
        fails(&["--batch", batch], 1, "InvalidArgument");
    }
    let gone = env.dir.path().join("gone.json");
    fails(
        &["--batch-file", gone.to_str().unwrap()],
        1,
        "FileReadFailed",
    );
    for usage in [
        &["--batch", "[]", "--at", "0x1020"][..],
        &["--batch", "[]", "--len", "8"],
        &["--batch", "[]", "--name", "a"],
        &["--batch", "[]", "--batch-file", "x"],
        &["--at", "0x1020"],
        &["--len", "8"],
    ] {
        fails(usage, 2, "InvalidArgument");
    }
}

/// Stores a signature without a file to make it from.
fn store_signature(env: &Env, id: &str, name: &str, bytes: &str, module: &str) {
    let mut db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
    db.record_fact(&makingrest_bindb::FactWrite {
        binary_id: id.into(),
        kind: "signature".into(),
        key: name.into(),
        value: serde_json::json!({
            "bytes": bytes,
            "mask": "ff".repeat(bytes.len() / 2),
            "module_hint": module,
        }),
        status: makingrest_wbcore::FactStatus::Observed,
        confidence: makingrest_wbcore::Confidence::High,
        source: makingrest_wbcore::Source::helper(None),
        evidence: None,
        carried_from: None,
    })
    .unwrap();
}

#[cfg(windows)]
#[test]
fn sig_find_batch_reports_found_and_missing_names_of_a_live_module() {
    let env = Env::new();
    let fixture = Fixture::start();
    let exe = fixture.path.to_str().unwrap();
    let pid = fixture.pid().to_string();
    let batch = serde_json::json!([
        {"at": fixture.rva("DATA_RVA"), "len": 12, "name": "data"},
        {"at": fixture.rva("WRITER_RVA"), "len": 32, "name": "writer"},
    ])
    .to_string();
    let made = env.ok_json(&["static", "sig", "make", "--binary", exe, "--batch", &batch]);
    let id = made["binary_id"].as_str().unwrap();
    let module = made["module_hint"].as_str().unwrap();
    let absent = "9d3c71e25ab8460ff1e87b0592c4d63a";
    store_signature(&env, id, "absent", absent, module);

    let find = ["static", "sig", "find", "--pid", &pid, "--binary", id];
    let names = r#"["writer", "absent", "never_stored", "data"]"#;
    let found = env.ok_json(&[&find[..], &["--batch", names]].concat());
    assert_eq!(found["ok"], true);
    assert_eq!(found["count"], 4);
    assert_eq!(found["found"], 2);
    assert_eq!(found["failed"], 2);
    let results = found["results"].as_array().unwrap();
    for (result, name) in results
        .iter()
        .zip(["writer", "absent", "never_stored", "data"])
    {
        assert_eq!(result["name"], name);
        // Each says what a single find of the name says.
        let (code, stdout, _) = env.run(&[&find[..], &["--name", name]].concat());
        let single: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(result["ok"], code == 0, "{name}: {stdout}");
        for (key, value) in result.as_object().unwrap() {
            if code == 0 || !["name", "pattern"].contains(&key.as_str()) {
                assert_eq!(value, &single[key], "{name}: {key}");
            }
        }
        if code == 0 {
            assert_eq!(found["module"], single["module"]);
        }
    }
    assert_eq!(results[0]["rva"], fixture.rva("WRITER_RVA"));
    assert_eq!(results[3]["rva"], fixture.rva("DATA_RVA"));
    assert_eq!(results[1]["code"], "SignatureNotFound");
    assert_eq!(results[2]["code"], "SignatureNotFound");

    let (code, stdout, _) = env.run(&[&find[..], &["--batch", r#"["absent"]"#]].concat());
    assert_eq!(code, 1, "{stdout}");
    let none: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(none["code"], "BatchFindFailed");
    assert_eq!(none["results"][0]["code"], "SignatureNotFound");
}

#[test]
fn a_sig_find_batch_that_cannot_run_never_opens_the_target() {
    let env = Env::new();
    let id = "1".repeat(64);
    store_signature(&env, &id, "a", "0102", "game.exe");
    store_signature(&env, &id, "b", "0304", "engine.dll");
    // No pid is given, so opening the target would fail for that instead.
    let fails = |args: &[&str], exit: i32, code: &str| {
        let (got, stdout, _) = env.run(&[&["static", "sig", "find"], args].concat());
        assert_eq!(got, exit, "{args:?}: {stdout}");
        let failure: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(failure["code"], code, "{args:?}: {stdout}");
        failure
    };
    let mixed = fails(
        &["--binary", &id, "--batch", r#"["a", "b"]"#],
        1,
        "InvalidArgument",
    );
    let message = mixed["message"].as_str().unwrap();
    assert!(message.contains("game.exe, engine.dll"), "{message}");

    let unstored = fails(
        &["--binary", &id, "--batch", r#"["x", "y"]"#],
        1,
        "BatchFindFailed",
    );
    assert_eq!(unstored["failed"], 2);
    assert_eq!(unstored["results"][1]["name"], "y");
    assert_eq!(unstored["results"][1]["code"], "SignatureNotFound");

    fails(&["--batch", r#"["a"]"#], 1, "SessionMissing");
    for batch in ["", "[]", r#"[1]"#, r#""a""#] {
        fails(&["--binary", &id, "--batch", batch], 1, "InvalidArgument");
    }
    for usage in [["--name", "a"], ["--pattern", "01"], ["--batch-file", "x"]] {
        fails(
            &[&["--batch", r#"["a"]"#], &usage[..]].concat(),
            2,
            "InvalidArgument",
        );
    }
}

#[test]
fn session_init_relocates_a_unique_signature_to_the_updated_binary_once() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    let old = sign_first_version(&env, &game);

    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x80])).unwrap();
    let new = init_binary(&env, game.to_str().unwrap());
    assert_ne!(new, old);
    let carried = signature_of(&env, &new, "health_writer").unwrap();
    assert_eq!(carried.value["anchor_rva"], 0x1080);
    assert_eq!(carried.value["carried_old_rva"], 0x1020);
    assert_eq!(carried.carried_from.as_deref(), Some(old.as_str()));

    // Looking at the same file again adds no revision.
    init_binary(&env, game.to_str().unwrap());
    let again = signature_of(&env, &new, "health_writer").unwrap();
    assert_eq!(again.revision, 1);
}

#[test]
fn session_init_retries_a_relocation_that_did_not_finish() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    sign_first_version(&env, &game);

    // What a failed relocation leaves: the new binary has the path, and no signatures.
    let image = image_with_pattern(&SIGNED_CODE, &[0x80]);
    std::fs::write(&game, &image).unwrap();
    let new = makingrest_wbcore::BinaryId::of_bytes(&image).0;
    makingrest_bindb::BinaryDb::open(&env.db)
        .unwrap()
        .upsert_binary(&makingrest_bindb::BinaryRow {
            binary_id: new.clone(),
            path: game.to_string_lossy().into_owned(),
            size: image.len() as u64,
            arch: None,
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: 0,
            updated_at: 0,
        })
        .unwrap();
    for _ in 0..2 {
        assert_eq!(init_binary(&env, game.to_str().unwrap()), new);
        let carried = signature_of(&env, &new, "health_writer").unwrap();
        assert_eq!(carried.value["anchor_rva"], 0x1080);
        assert_eq!(carried.revision, 1);
    }
}

#[test]
fn session_init_keeps_a_signature_already_made_on_the_updated_binary() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    sign_first_version(&env, &game);

    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x80])).unwrap();
    env.ok_json(&[
        "static",
        "sig",
        "make",
        "--binary",
        game.to_str().unwrap(),
        "--at",
        "0x1040",
        "--len",
        "8",
        "--no-wildcard",
        "--name",
        "health_writer",
    ]);
    let new = init_binary(&env, game.to_str().unwrap());
    let kept = signature_of(&env, &new, "health_writer").unwrap();
    assert_eq!(kept.value["anchor_rva"], 0x1040);
    assert_eq!(kept.revision, 1);
}

#[test]
fn session_init_never_relocates_an_ambiguous_or_missing_signature() {
    for offsets in [&[0x40, 0x80][..], &[]] {
        let env = Env::new();
        let game = env.dir.path().join("game.exe");
        let old = sign_first_version(&env, &game);

        std::fs::write(&game, image_with_pattern(&SIGNED_CODE, offsets)).unwrap();
        let new = init_binary(&env, game.to_str().unwrap());
        assert_ne!(new, old);
        let db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
        assert!(db.facts(&new).unwrap().is_empty(), "{offsets:?}");
        let kept = signature_of(&env, &old, "health_writer").unwrap();
        assert_eq!(kept.stale, offsets.is_empty(), "{offsets:?}");
    }
}

#[test]
fn an_updated_binary_keeps_the_visual_roles_its_signatures_locate() {
    for (offsets, kept) in [(&[0x80][..], true), (&[0x40, 0x80], false), (&[], false)] {
        let env = Env::new();
        let game = env.dir.path().join("game.exe");
        let old = sign_first_version(&env, &game);
        let batch = r#"[{"role": "view_matrix", "kind": "signature", "key": "health_writer",
            "ty": "f32[16]", "operand": 3, "next": 7, "evidence": "read-1"}]"#;
        // The displacement 0x44332211 counts from 0x1027.
        let bound = env.ok_json(&["goal", "visual-bind", "--batch", batch]);
        assert_eq!(bound["binary_id"], old.as_str());
        assert_eq!(bound["visual"]["roles"][0]["at"], "game.exe+0x44333238");

        std::fs::write(&game, image_with_pattern(&SIGNED_CODE, offsets)).unwrap();
        // Asking about the new file is enough to bring the roles to it.
        let game = game.to_str().unwrap();
        let status = env.ok_json(&["goal", "visual-status", "--binary", game]);
        assert_ne!(status["binary_id"], old.as_str());
        assert_eq!(status["status"], "INCOMPLETE");
        assert_eq!(status["invalid"], serde_json::json!([]));
        let missing = status["missing"].as_array().unwrap();
        assert_eq!(missing.contains(&"view_matrix".into()), !kept, "{status}");
        if kept {
            let role = &status["roles"][0];
            assert_eq!(role["at"], "game.exe+0x44333298");
            assert_eq!(role["carried_from"], old.as_str());
        }
    }
}

#[test]
fn session_init_never_relocates_signatures_from_an_unrelated_path() {
    let env = Env::new();
    let old = sign_first_version(&env, &env.dir.path().join("game.exe"));

    // The same file name in another folder, with code the signature matches once.
    let folder = env.dir.path().join("other");
    std::fs::create_dir_all(&folder).unwrap();
    let other = folder.join("game.exe");
    std::fs::write(&other, image_with_pattern(&SIGNED_CODE, &[0x80])).unwrap();

    // A relative path is stored whole, so it is not taken for the same name elsewhere.
    for dir in [env.dir.path(), folder.as_path()] {
        let out = env
            .command(&["session", "init", "--binary", "game.exe"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let new = init_binary(&env, other.to_str().unwrap());
    assert_ne!(new, old);
    let db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
    assert!(db.facts(&new).unwrap().is_empty());
    assert!(!signature_of(&env, &old, "health_writer").unwrap().stale);
}

#[test]
fn a_binary_path_argument_relocates_signatures_before_facts_are_read() {
    let env = Env::new();
    let game = env.dir.path().join("game.exe");
    let old = sign_first_version(&env, &game);
    let brief = |path: &std::path::Path| {
        let out = env
            .command(&["db", "brief", "--binary", path.to_str().unwrap()])
            .current_dir(env.dir.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let id_of = |path: &std::path::Path| makingrest_wbcore::BinaryId::of_file(path).unwrap().0;

    // The same code at another path is another program.
    let other = env.dir.path().join("other.exe");
    std::fs::write(&other, image_with_pattern(&SIGNED_CODE, &[0x60])).unwrap();
    assert!(!brief(&other).contains("health_writer"));
    assert!(signature_of(&env, &id_of(&other), "health_writer").is_none());

    // Two matches: nothing is carried.
    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x40, 0x80])).unwrap();
    assert!(!brief(&game).contains("health_writer"));
    assert!(signature_of(&env, &id_of(&game), "health_writer").is_none());

    // One match: the first read already has it, also through a relative path, and the
    // second adds no revision.
    std::fs::write(&game, image_with_pattern(&SIGNED_CODE, &[0x80])).unwrap();
    for _ in 0..2 {
        let text = brief(std::path::Path::new("game.exe"));
        assert!(text.contains("health_writer"), "{text}");
    }
    let carried = signature_of(&env, &id_of(&game), "health_writer").unwrap();
    assert_eq!(carried.value["anchor_rva"], 0x1080);
    assert_eq!(carried.carried_from.as_deref(), Some(old.as_str()));
    assert_eq!(carried.revision, 1);
}

#[test]
#[cfg(windows)]
fn a_module_lookup_relocates_signatures_of_the_file_before_the_update() {
    let env = Env::new();
    let fixture = Fixture::start();
    let entry = makingrest_static::PeFile::open(&fixture.path)
        .unwrap()
        .entry_rva as u64;
    let sig =
        makingrest_static::signature::make_signature_from_file(&fixture.path, entry, 128, false)
            .unwrap();
    let (bytes, mask) = makingrest_static::signature::signature_to_hex(&sig);

    // An older version of the fixture at the same path, and another program elsewhere.
    let old = "1".repeat(64);
    let unrelated = "2".repeat(64);
    let mut db = makingrest_bindb::BinaryDb::open(&env.db).unwrap();
    for (id, path, name) in [
        (&old, fixture.path.clone(), "entry"),
        (&unrelated, env.dir.path().join("other.exe"), "elsewhere"),
    ] {
        db.upsert_binary(&makingrest_bindb::BinaryRow {
            binary_id: id.clone(),
            path: path.to_string_lossy().into_owned(),
            size: 0,
            arch: None,
            image_base: None,
            pe_timestamp: None,
            engine: None,
            anti_cheat: None,
            first_seen: 0,
            updated_at: 0,
        })
        .unwrap();
        db.record_fact(&makingrest_bindb::FactWrite {
            binary_id: id.clone(),
            kind: "signature".into(),
            key: name.into(),
            value: serde_json::json!({"bytes": bytes, "mask": mask, "anchor_rva": 1}),
            status: makingrest_wbcore::FactStatus::Observed,
            confidence: makingrest_wbcore::Confidence::High,
            source: makingrest_wbcore::Source::helper(None),
            evidence: None,
            carried_from: None,
        })
        .unwrap();
    }
    drop(db);

    let pid = fixture.pid().to_string();
    let rva = fixture.rva("HEALTH_RVA");
    let read = || {
        env.ok_json(&[
            "mem",
            "read",
            "--pid",
            &pid,
            "--module",
            "makingrest-target-fixture.exe",
            "--rva",
            &rva,
            "--type",
            "u32",
        ])
    };
    let new = read()["binary_sha256"].as_str().unwrap().to_string();
    read();
    let carried = signature_of(&env, &new, "entry").unwrap();
    assert_eq!(carried.value["anchor_rva"], entry);
    assert_eq!(carried.carried_from.as_deref(), Some(old.as_str()));
    assert_eq!(carried.revision, 1);
    assert!(signature_of(&env, &new, "elsewhere").is_none());
}

/// The fixture, and the arguments that watch its probe cell. `probe-start` makes it change.
#[cfg(all(windows, target_arch = "x86_64"))]
fn probed_fixture() -> (Fixture, Vec<String>) {
    let fixture = Fixture::start();
    let rva = fixture.values["PROBE_CELL"] - fixture.values["BASE"];
    let args = [
        "mem",
        "native",
        "watch",
        "--pid",
        &fixture.pid().to_string(),
        "--module",
        "makingrest-target-fixture.exe",
        "--rva",
        &format!("0x{rva:x}"),
    ]
    .map(String::from);
    (fixture, args.to_vec())
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn assert_still_counting(env: &Env, fixture: &mut Fixture) {
    let pid = fixture.pid().to_string();
    let cell = format!("0x{:x}", fixture.values["PROBE_CELL"]);
    let read = || env.ok_json(&["mem", "read", "--pid", &pid, "--addr", &cell])["value"].clone();
    let before = read();
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_ne!(read(), before);
    assert_eq!(fixture.child.try_wait().unwrap(), None);
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn native_watch_reports_both_objects_and_lets_the_target_go() {
    let env = Env::new();
    let (mut fixture, args) = probed_fixture();
    fixture.command("probe-start");
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.extend(["--ttl-ms", "5000", "--max-hits", "20"]);
    let report = env.ok_json(&args);
    assert_eq!(report["ok"], true, "{report}");
    let result = &report["result"];
    assert_eq!(result["stop"]["reason"], "hit_limit");
    assert_eq!(result["detached"], true);
    let totals = &result["totals"];
    assert_eq!(totals["kept"], 20);
    // Hits that were already waiting when the watch ended are counted, not hidden.
    assert_eq!(
        totals["hits"].as_u64().unwrap(),
        20 + totals["dropped_by_probe"].as_u64().unwrap()
    );
    assert_eq!(result["events"].as_array().unwrap().len(), 20);
    let mut seen: Vec<(String, f64)> = result["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|context| {
            assert_eq!(context["instruction"]["bytes"], "f041830001");
            assert!(context["callers"][0]["rva"].is_string());
            (
                context["this"].as_str().unwrap().to_string(),
                context["registers"]["xmm_f32"]["xmm1"].as_f64().unwrap(),
            )
        })
        .collect();
    let mut expected = vec![
        (fixture.rva("PROBE_A"), 1.5),
        (fixture.rva("PROBE_B"), -2.25),
    ];
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(seen, expected);
    assert_still_counting(&env, &mut fixture);
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn native_watch_that_cannot_attach_leaves_reading_alone() {
    use makingrest_access::native_probe::WindowsProbe;
    use makingrest_access::{NativeAccess, NativeProbe, NativeWatchPlan};

    let env = Env::new();
    let (mut fixture, args) = probed_fixture();
    fixture.command("probe-start");
    let cell = fixture.values["PROBE_CELL"];
    let ttl = std::time::Duration::from_secs(1);
    let plan = NativeWatchPlan::new(cell, 4, NativeAccess::Write, ttl, 1).unwrap();
    // Only one debugger can be attached.
    let mut other = WindowsProbe::new(fixture.pid());
    other.attach(&plan).unwrap();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (exit, stdout, _) = env.run(&args);
    let pid = fixture.pid().to_string();
    let read = env.ok_json(&[
        "mem",
        "read",
        "--pid",
        &pid,
        "--addr",
        &format!("0x{cell:x}"),
    ]);
    other.detach().unwrap();
    assert_eq!(exit, 1, "{stdout}");
    let failure: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(failure["code"], "NativeAttachUnavailable", "{failure}");
    assert_eq!(read["ok"], true);
    assert_still_counting(&env, &mut fixture);
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn an_interrupted_native_watch_detaches_first() {
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    use windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP;

    let env = Env::new();
    let (mut fixture, args) = probed_fixture();
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.extend(["--ttl-ms", "10000", "--max-hits", "10000"]);
    let child = env
        .command(&args)
        .creation_flags(CREATE_NEW_PROCESS_GROUP.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    // Only the group of the child gets it.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, child.id()) }.unwrap();
    let out = child.wait_with_output().unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["result"]["stop"]["reason"], "cancelled", "{report}");
    assert_eq!(report["result"]["detached"], true);
    // A watchpoint left behind would end the target at the first write.
    fixture.command("probe-start");
    assert_still_counting(&env, &mut fixture);
}

/// The arguments that probe the function which changes the cell of the fixture.
#[cfg(all(windows, target_arch = "x86_64"))]
fn entry_probe_args(fixture: &Fixture) -> Vec<String> {
    let rva = fixture.values["PROBE_ACCESS"] - fixture.values["BASE"];
    [
        "mem",
        "native",
        "probe",
        "--pid",
        &fixture.pid().to_string(),
        "--module",
        "makingrest-target-fixture.exe",
        "--rva",
        &format!("0x{rva:x}"),
    ]
    .map(String::from)
    .to_vec()
}

/// An installation whose Frida is a script that fails to attach.
#[cfg(all(windows, target_arch = "x86_64"))]
fn stage_failing_frida(env: &Env) -> PathBuf {
    let root = env.dir.path().join("MakingRest");
    let payload = root.join("payload");
    std::fs::create_dir_all(payload.join("tools/frida")).unwrap();
    std::fs::write(
        payload.join("tools/frida/frida-inject.cmd"),
        "@echo off\r\necho no luck 1>&2\r\nexit /b 4\r\n",
    )
    .unwrap();
    let pins = env.dir.path().join("pins.toml");
    std::fs::write(
        &pins,
        r#"
schema = 1
payload_revision = 2
[entries.frida]
version = "17.32.1"
kind = "tree"
path = "tools/frida"
entry = "tools/frida/frida-inject.cmd"
"#,
    )
    .unwrap();
    env.ok_json(&[
        "payload",
        "manifest",
        "--pins",
        pins.to_str().unwrap(),
        "--stage",
        payload.to_str().unwrap(),
        "--out",
        payload.join("manifest.json").to_str().unwrap(),
    ]);
    root
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn a_native_probe_that_cannot_start_leaves_reading_alone() {
    let env = Env::new();
    let mut fixture = Fixture::start();
    fixture.command("probe-start");
    let args = entry_probe_args(&fixture);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let fails = |root: &std::path::Path, more: &[&str]| -> Value {
        let out = env
            .command(&[&args[..], more].concat())
            .env("MAKINGREST_ROOT", root)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let missing = fails(&env.dir.path().join("nowhere"), &[]);
    assert!(
        missing["code"].as_str().unwrap().contains("Payload"),
        "{missing}"
    );
    let root = stage_failing_frida(&env);
    let refused = fails(&root, &[]);
    assert_eq!(refused["code"], "NativeAttachUnavailable", "{refused}");
    assert!(refused["message"].as_str().unwrap().contains("no luck"));
    for caps in [["--ttl-ms", "10001"], ["--max-hits", "0"]] {
        assert_eq!(fails(&root, &caps)["code"], "InvalidArgument");
    }
    assert_still_counting(&env, &mut fixture);
}

/// `MAKINGREST_TEST_FRIDA_ROOT=<install root> cargo test -p makingrest-workbench --test cli -- --ignored native_probe`.
#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
#[ignore = "needs an installed payload with Frida"]
fn native_probe_reports_both_callers_and_lets_the_target_go() {
    let root = std::env::var_os("MAKINGREST_TEST_FRIDA_ROOT").expect("MAKINGREST_TEST_FRIDA_ROOT");
    let env = Env::new();
    let mut fixture = Fixture::start();
    fixture.command("probe-start");
    let args = entry_probe_args(&fixture);
    let mut args: Vec<&str> = args.iter().map(String::as_str).collect();
    args.extend(["--ttl-ms", "5000", "--max-hits", "40"]);
    let out = env
        .command(&args)
        .env("MAKINGREST_ROOT", root)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    let result = &report["result"];
    assert_eq!(result["stop"]["reason"], "hit_limit");
    assert_eq!(result["detached"], true);
    assert_eq!(result["totals"]["kept"], 40);
    let mut seen: Vec<(String, f64)> = result["contexts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|context| {
            assert_eq!(context["instruction"]["bytes"], "f041830001");
            assert!(context["callers"][0]["rva"].is_string());
            (
                context["this"].as_str().unwrap().to_string(),
                context["registers"]["xmm_f32"]["xmm1"].as_f64().unwrap(),
            )
        })
        .collect();
    let mut expected = vec![
        (fixture.rva("PROBE_A"), 1.5),
        (fixture.rva("PROBE_B"), -2.25),
    ];
    seen.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(seen, expected);
    assert_still_counting(&env, &mut fixture);
}
