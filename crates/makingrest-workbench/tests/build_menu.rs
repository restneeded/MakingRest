//! Build integration for overlay menu templates: explicit `menu`, the run-pinned
//! `<workbench_dir>/menu.json` fallback, deterministic generated C++, and manifest pins.
//! Also `menu check` and `menu generate`, which need no cheat or game.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wb_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_makingrest-wb"))
}

fn menu_fixture(file: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("menu")
        .join(file)
}

fn fixture_template() -> PathBuf {
    menu_fixture("valid.json")
}

struct Env {
    dir: tempfile::TempDir,
    home: PathBuf,
    workbench: PathBuf,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let workbench = dir.path().join("workbench");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&workbench).unwrap();
        Self {
            dir,
            home,
            workbench,
        }
    }

    fn fake_clang(&self) -> PathBuf {
        let dir = self.dir.path();
        if cfg!(windows) {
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
if not defined FAKE_CLANG_OUTPUT set "FAKE_CLANG_OUTPUT=%SystemRoot%\System32\where.exe"
copy /Y "%FAKE_CLANG_OUTPUT%" "%out%" >nul
exit /b 0
"#;
            std::fs::write(&cmd, script).unwrap();
            cmd
        } else {
            let sh = dir.join("fake-clang.sh");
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
            sh
        }
    }

    fn sysroot(&self) -> PathBuf {
        let sysroot = self.dir.path().join("sysroot");
        std::fs::create_dir_all(sysroot.join("include")).unwrap();
        std::fs::create_dir_all(sysroot.join("lib")).unwrap();
        sysroot
    }

    fn build(&self, spec: &Path, out: &Path) -> Output {
        self.build_command(spec, out).output().unwrap()
    }

    fn build_command(&self, spec: &Path, out: &Path) -> Command {
        self.command(&[
            "build",
            "--spec",
            spec.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ])
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(wb_exe());
        command
            .args(args)
            .env("MAKINGREST_HOME", &self.home)
            .env("MAKINGREST_WORKBENCH_DIR", &self.workbench)
            .env("MAKINGREST_CLANG", self.fake_clang())
            .env("MAKINGREST_SYSROOT", self.sysroot())
            .env_remove("MAKINGREST_ROOT")
            .env_remove("MAKINGREST_PAYLOAD_ONLY");
        command
    }
}

fn spec_dir(env: &Env, with_menu: bool) -> (PathBuf, PathBuf) {
    let dir = env.dir.path().join("cheat");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.cpp"), b"int main() { return 0; }\n").unwrap();
    std::fs::copy(fixture_template(), dir.join("menu.json")).unwrap();
    let spec = dir.join("cheat.toml");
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
        true,
    )
    .unwrap();
    let menu_line = if with_menu {
        "menu = \"menu.json\"\n"
    } else {
        ""
    };
    std::fs::write(
        &spec,
        format!(
            "mode = \"external\"\ndriver = \"fixture-driver\"\narch = \"x64\"\nsources = [\"main.cpp\"]\noutput = \"cheat.exe\"\n{menu_line}"
        ),
    )
    .unwrap();
    (spec, dir)
}

fn json(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "wb build failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn build_embeds_menu_template_and_manifest_hashes() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, true);
    let out_a = dir.join("build-a");
    let out_b = dir.join("build-b");
    let built_a = json(&env.build(&spec, &out_a));
    let built_b = json(&env.build(&spec, &out_b));
    assert_eq!(built_b["ok"], true);
    assert_eq!(built_a["ok"], true);
    assert_eq!(built_a["menu"]["template_id"], "fixture-valid");
    assert_eq!(built_a["menu"]["template_name"], "Fixture valid");
    assert_eq!(built_a["mode"], "external");

    let header_a = std::fs::read_to_string(out_a.join("generated-menu.hpp")).unwrap();
    let header_b = std::fs::read_to_string(out_b.join("generated-menu.hpp")).unwrap();
    assert_eq!(header_a, header_b, "generated menu must be deterministic");
    assert!(header_a.contains("namespace makingrest_menu"));
    assert!(header_a.contains("Health helper"));
    assert!(header_a.contains("draw_checkbox(\"##enabled\", "));
    assert!(header_a.contains("draw_slider(\"##speed\", "));

    let manifest_path = PathBuf::from(built_a["manifest"].as_str().unwrap());
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let menu = &manifest["menu"];
    assert_eq!(menu["template_id"], "fixture-valid");
    assert_eq!(
        menu["template_sha256"].as_str().unwrap(),
        built_a["menu"]["template_sha256"].as_str().unwrap()
    );
    assert_eq!(menu["template_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        menu["header_sha256"].as_str().unwrap(),
        makingrest_wbcore::menu::sha256_hex(header_a.as_bytes())
    );
    assert_eq!(
        PathBuf::from(menu["header_path"].as_str().unwrap()),
        out_a.join("generated-menu.hpp")
    );

    let args = std::fs::read_to_string(env.dir.path().join("args.txt")).unwrap();
    assert!(args.contains("-DMAKINGREST_MENU"), "{args}");
    // The last build was out_b, so its generated header folder is the one on -I.
    assert!(
        args.contains(&out_b.to_string_lossy().into_owned()),
        "generated header folder must be on the include path: {args}"
    );
}

#[test]
fn build_falls_back_to_the_run_pinned_workbench_menu() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let out = dir.join("build-fallback");
    let built = json(&env.build(&spec, &out));
    assert_eq!(built["menu"], Value::Null);
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(built["manifest"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(manifest.get("menu").is_none(), "{manifest}");

    // A run pins its template into its workbench folder as menu.json.
    std::fs::copy(fixture_template(), env.workbench.join("menu.json")).unwrap();
    let out = dir.join("build-pinned");
    let built = json(&env.build(&spec, &out));
    assert_eq!(built["menu"]["template_id"], "fixture-valid");
    let header = std::fs::read_to_string(out.join("generated-menu.hpp")).unwrap();
    assert!(header.contains("Health helper"));
    let manifest: Value = serde_json::from_str(
        &std::fs::read_to_string(built["manifest"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["menu"]["template_id"], "fixture-valid");
    assert!(
        manifest["commands"][0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "-DMAKINGREST_MENU")
    );
}

#[test]
fn a_missing_explicit_menu_template_is_a_typed_failure() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    std::fs::write(
        &spec,
        format!(
            "{}menu = \"not-there.json\"\n",
            std::fs::read_to_string(&spec).unwrap()
        ),
    )
    .unwrap();
    let out = env.build(&spec, &dir.join("build"));
    assert_eq!(out.status.code(), Some(1));
    let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failure["code"], "MenuTemplateMissing");
    assert!(failure["fix"].as_str().unwrap().contains("Menus"));
}

#[test]
fn non_x64_architectures_are_rejected_before_compilation() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let text = std::fs::read_to_string(&spec)
        .unwrap()
        .replace("arch = \"x64\"", "arch = \"arm64\"");
    std::fs::write(&spec, text).unwrap();
    let out = env.build(&spec, &dir.join("build-arm64"));
    assert!(!out.status.success());
    let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failure["code"], "InvalidArgument");
    assert!(failure["fix"].as_str().unwrap().contains("x64 only"));
}

#[test]
fn an_external_build_requires_a_driver() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let plain = std::fs::read_to_string(&spec)
        .unwrap()
        .replace("driver = \"fixture-driver\"\n", "");
    for driver in ["", "process"] {
        std::fs::write(&spec, format!("{plain}driver = \"{driver}\"\n")).unwrap();
        let out = env.build(&spec, &dir.join("build"));
        assert!(!out.status.success());
        let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(failure["code"], "InvalidArgument");
    }
}

#[test]
fn an_uploaded_driver_adds_its_package_to_the_build() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let package = env.dir.path().join("cracked-package");
    std::fs::create_dir_all(package.join("client")).unwrap();
    std::fs::write(package.join("client/driver.cpp"), "// driver").unwrap();
    std::fs::write(package.join("driver.sys"), "sys").unwrap();
    makingrest_wbcore::runtime_driver::save_user(
        &env.home,
        &makingrest_wbcore::UserRuntimeDriver {
            id: "cracked".into(),
            name: "Cracked".into(),
            adapter: "custom".into(),
            folder: Some(package.display().to_string()),
        },
        false,
    )
    .unwrap();
    std::fs::write(
        &spec,
        std::fs::read_to_string(&spec)
            .unwrap()
            .replace("driver = \"fixture-driver\"", "driver = \"cracked\""),
    )
    .unwrap();
    let built = json(&env.build(&spec, &dir.join("build-custom")));
    let args = built["commands"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(args.contains("-DMAKINGREST_DRIVER_CUSTOM"), "{args}");
    assert!(
        args.contains("client/driver.cpp") || args.contains("client\\driver.cpp"),
        "{args}"
    );
    let uploaded = makingrest_wbcore::runtime_driver::user_files_dir(&env.home, "cracked");
    assert!(args.contains(&uploaded.display().to_string()), "{args}");
}

#[test]
fn a_driver_that_does_not_fit_is_rejected_before_the_toolchain_is_resolved() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let plain = std::fs::read_to_string(&spec)
        .unwrap()
        .replace("driver = \"fixture-driver\"\n", "");
    let empty_root = env.dir.path().join("empty-root");
    std::fs::create_dir_all(&empty_root).unwrap();
    // There is no compiler here, so a driver that passes the check fails on the toolchain.
    let failure = |mode: &str, driver: &str| -> Value {
        let text = plain.replace("\"external\"", &format!("\"{mode}\""));
        std::fs::write(&spec, format!("{text}driver = \"{driver}\"\n")).unwrap();
        let out = env
            .build_command(&spec, &dir.join("build"))
            .env("MAKINGREST_ROOT", &empty_root)
            .env_remove("MAKINGREST_CLANG")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{mode}, driver = {driver:?}");
        let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
        envelope_check::assert_error(&failure);
        failure
    };
    assert_eq!(failure("external", "process")["code"], "InvalidArgument");
    assert_eq!(
        failure("external", "ironshield")["code"],
        "BuildToolMissing"
    );
    for mode in ["internal", "dma"] {
        assert_eq!(failure(mode, "")["code"], "BuildToolMissing", "{mode}");
        let refused = failure(mode, "process");
        assert_eq!(refused["code"], "InvalidArgument", "{mode}");
        let text = refused.to_string();
        assert!(
            text.contains(&format!("does not apply to {mode} builds")),
            "{text}"
        );
    }

    let unknown = failure("external", "Kernel");
    assert_eq!(unknown["code"], "InvalidArgument");
    let text = unknown.to_string();
    assert!(text.contains("`kernel`"), "{text}");
    assert!(text.contains("ironshield"), "{text}");
    assert!(text.contains("ironshield"), "{text}");
}

/// A payload root holding empty stand-ins for every file an overlay build compiles.
fn fake_overlay_payload(env: &Env) -> PathBuf {
    let root = env.dir.path().join("root");
    for file in OVERLAY_SOURCES {
        let path = root.join("payload").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }
    root
}

const OVERLAY_SOURCES: [&str; 7] = [
    "lib/imgui/imgui.cpp",
    "lib/imgui/imgui_draw.cpp",
    "lib/imgui/imgui_tables.cpp",
    "lib/imgui/imgui_widgets.cpp",
    "lib/imgui/backends/imgui_impl_win32.cpp",
    "lib/imgui/backends/imgui_impl_dx11.cpp",
    "templates/overlay-d3d11/overlay_host.cpp",
];

/// The compiler arguments of a build's first command, with `/` as the path separator.
fn compiler_args(built: &Value) -> Vec<String> {
    built["commands"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().replace('\\', "/"))
        .collect()
}

fn count_ending(args: &[String], suffix: &str) -> usize {
    args.iter().filter(|arg| arg.ends_with(suffix)).count()
}

fn includes(args: &[String], suffix: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "-I" && pair[1].ends_with(suffix))
}

#[test]
fn overlay_builds_compile_the_host_and_both_backends() {
    let env = Env::new();
    let root = fake_overlay_payload(&env);
    let build = |spec: &Path, out: &Path| {
        let output = env
            .build_command(spec, out)
            .env("MAKINGREST_ROOT", &root)
            .output()
            .unwrap();
        compiler_args(&json(&output))
    };

    // A menu makes the overlay effective without `overlay = true`.
    let (spec, dir) = spec_dir(&env, true);
    let with_menu = build(&spec, &dir.join("build-menu"));
    assert!(with_menu.contains(&"-DMAKINGREST_MENU".to_string()));

    let (spec, dir) = spec_dir(&env, false);
    let plain_spec = std::fs::read_to_string(&spec).unwrap();
    std::fs::write(&spec, format!("{plain_spec}overlay = true\n")).unwrap();
    let with_overlay = build(&spec, &dir.join("build-overlay"));
    assert!(!with_overlay.contains(&"-DMAKINGREST_MENU".to_string()));

    for args in [&with_menu, &with_overlay] {
        for source in OVERLAY_SOURCES {
            assert_eq!(count_ending(args, source), 1, "{source}: {args:?}");
        }
        for include in [
            "payload/lib/imgui",
            "payload/lib/imgui/backends",
            "payload/templates/overlay-d3d11",
        ] {
            assert!(includes(args, include), "{include}: {args:?}");
        }
        assert!(args.contains(&"-DMAKINGREST_OVERLAY".to_string()));
        for lib in ["-ld3d11", "-ldxgi", "-ld3dcompiler", "-ldwmapi"] {
            assert!(args.contains(&lib.to_string()), "{lib}: {args:?}");
        }
    }

    // A spec that lists its own backend copy must not link the bundled one as well.
    std::fs::write(dir.join("imgui_impl_dx11.cpp"), b"").unwrap();
    std::fs::write(
        &spec,
        plain_spec.replace("[\"main.cpp\"]", "[\"main.cpp\", \"imgui_impl_dx11.cpp\"]")
            + "overlay = true\n",
    )
    .unwrap();
    let own_backend = build(&spec, &dir.join("build-own"));
    assert_eq!(count_ending(&own_backend, "imgui_impl_dx11.cpp"), 1);
    assert_eq!(count_ending(&own_backend, "imgui_impl_win32.cpp"), 1);

    std::fs::write(&spec, plain_spec).unwrap();
    let without = build(&spec, &dir.join("build-none"));
    assert!(!without.contains(&"-DMAKINGREST_OVERLAY".to_string()));
    for source in OVERLAY_SOURCES {
        assert_eq!(count_ending(&without, source), 0, "{source}: {without:?}");
    }
}

const SELF_TEST_SOURCE: &str = "templates/overlay-d3d11/self_test.cpp";

/// Runs the workbench with a fake payload that has the overlay's self-test.
fn run_self_test_command(env: &Env, args: &[&str]) -> Output {
    let root = fake_overlay_payload(env);
    std::fs::write(root.join("payload").join(SELF_TEST_SOURCE), b"").unwrap();
    env.command(args)
        .env("MAKINGREST_ROOT", &root)
        .output()
        .unwrap()
}

#[test]
fn build_self_test_compiles_the_overlay_without_a_spec_or_menu() {
    let env = Env::new();
    // A menu the run pinned must not end up in the self-test.
    std::fs::copy(fixture_template(), env.workbench.join("menu.json")).unwrap();

    let built = json(&run_self_test_command(&env, &["build", "--self-test"]));
    let args = compiler_args(&built);
    assert_eq!(built["mode"], "external");
    assert_eq!(built["menu"], Value::Null);
    assert_eq!(count_ending(&args, SELF_TEST_SOURCE), 1, "{args:?}");
    for source in OVERLAY_SOURCES {
        assert_eq!(count_ending(&args, source), 1, "{source}: {args:?}");
    }
    assert!(includes(&args, "payload/templates/overlay-d3d11"));
    assert!(args.contains(&"-DMAKINGREST_OVERLAY".to_string()));
    assert!(!args.contains(&"-DMAKINGREST_MENU".to_string()));
    let out = env.workbench.join("overlay-self-test");
    for file in ["overlay-self-test.exe", "build-manifest.json"] {
        assert!(out.join(file).is_file(), "{file}");
    }

    let picked = env.dir.path().join("picked");
    let picked_arg = picked.to_str().unwrap();
    json(&run_self_test_command(
        &env,
        &["build", "--self-test", "--out", picked_arg],
    ));
    assert!(picked.join("overlay-self-test.exe").is_file());
}

#[test]
fn ordinary_overlay_builds_leave_the_self_test_out() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, true);
    let out = dir.join("build");
    let args = [
        "build",
        "--spec",
        spec.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];
    let args = compiler_args(&json(&run_self_test_command(&env, &args)));
    assert!(args.contains(&"-DMAKINGREST_OVERLAY".to_string()));
    assert_eq!(count_ending(&args, "self_test.cpp"), 0, "{args:?}");
}

#[test]
fn self_test_arguments_are_checked() {
    let env = Env::new();
    for args in [
        &["build", "--self-test", "--spec", "cheat.toml"][..],
        &["launch", "--self-test", "--exe", "cheat.exe"],
        &["launch", "--self-test", "--spec", "cheat.toml"],
        &["launch", "--self-test", "--manifest", "build-manifest.json"],
    ] {
        let out = env.command(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
        envelope_check::assert_error(&failure);
        assert_eq!(failure["code"], "InvalidArgument", "{args:?}");
    }

    // A payload without the source, and a launch before any build.
    let root = fake_overlay_payload(&env);
    for (args, code) in [
        (["build", "--self-test"], "BuildToolMissing"),
        (["launch", "--self-test"], "BuildManifestMissing"),
    ] {
        let mut command = env.command(&args);
        let out = command.env("MAKINGREST_ROOT", &root).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
        envelope_check::assert_error(&failure);
        assert_eq!(failure["code"], code, "{args:?}");
    }
}

/// The fake compiler's output is a copy of `where.exe`, so this starts nothing visible.
#[cfg(windows)]
#[test]
fn launch_self_test_starts_the_build_and_passes_its_arguments() {
    let env = Env::new();
    let built = json(&run_self_test_command(&env, &["build", "--self-test"]));
    let exe = env
        .workbench
        .join("overlay-self-test/overlay-self-test.exe");
    assert_eq!(built["sha256"], file_sha256(&exe));
    let launched = |args: &[&str]| {
        let launched = json(&env.command(args).output().unwrap());
        assert_eq!(launched["ok"], true);
        assert_eq!(launched["remote"], false);
        assert!(launched["pid"].as_u64().unwrap() > 0);
        assert_eq!(PathBuf::from(launched["exe"].as_str().unwrap()), exe);
        assert_eq!(launched["sha256"], built["sha256"]);
        assert_eq!(launched["build_sha256"], built["sha256"]);
        assert_eq!(launched["matches_build"], true);
        assert_eq!(launched["relaunched"], serde_json::json!([]));
        assert_eq!(launched["already_running"], serde_json::json!([]));
        launched["args"].clone()
    };
    assert_eq!(launched(&["launch", "--self-test"]), serde_json::json!([]));
    assert_eq!(
        launched(&["launch", "--self-test", "--args", "--seconds", "3"]),
        serde_json::json!(["--seconds", "3"])
    );
}

/// A program that kept `launch`'s output open would hold up whoever reads it, and a screenshot
/// could then only be taken after the self-test had closed.
#[cfg(windows)]
#[test]
fn launch_returns_while_the_program_is_still_running() {
    let env = Env::new();
    let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/ping.exe");
    let started = std::time::Instant::now();
    let launched = json(
        &env.command(&["launch", "--exe", ping.to_str().unwrap()])
            .args(["--args", "-n", "30", "127.0.0.1"])
            .output()
            .unwrap(),
    );
    let took = started.elapsed();
    let killed = Command::new("taskkill")
        .args(["/F", "/PID", &launched["pid"].to_string()])
        .output()
        .unwrap();
    assert!(took < std::time::Duration::from_secs(15), "{took:?}");
    assert!(killed.status.success(), "ping had already ended");
}

fn file_sha256(path: &Path) -> String {
    makingrest_wbcore::menu::sha256_hex(&std::fs::read(path).unwrap())
}

#[test]
fn build_reports_and_records_the_hash_of_its_output() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, false);
    let built = json(&env.build(&spec, &dir.join("build")));
    let exe = PathBuf::from(built["exe"].as_str().unwrap());
    assert_eq!(exe, dir.join("build").join("cheat.exe"));
    assert_eq!(built["sha256"], file_sha256(&exe));
    let manifest = std::fs::read_to_string(built["manifest"].as_str().unwrap()).unwrap();
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["artifacts"][0]["sha256"], built["sha256"]);
}

/// Launching for real, with copies of Windows' own console programs as the build output.
#[cfg(windows)]
mod provenance {
    use super::*;
    use serde_json::json as value;

    /// Keeps `ping` running far longer than a test needs.
    const STAY: [&str; 4] = ["--args", "-n", "60", "127.0.0.1"];

    /// Ends a launched program and everything it started, also when the test fails.
    struct Running(Value);

    impl Running {
        fn pid(&self) -> &Value {
            &self.0["pid"]
        }

        fn is_alive(&self) -> bool {
            let pid = self.pid().as_u64().unwrap() as u32;
            makingrest_access::roots::process::is_alive(pid)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let pid = self.pid().to_string();
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid])
                .output();
        }
    }

    fn system(name: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join(name)
    }

    fn build_self_test(env: &Env, program: &str) -> Value {
        let root = fake_overlay_payload(env);
        std::fs::write(root.join("payload").join(SELF_TEST_SOURCE), b"").unwrap();
        json(
            &env.command(&["build", "--self-test"])
                .env("MAKINGREST_ROOT", &root)
                .env("FAKE_CLANG_OUTPUT", system(program))
                .output()
                .unwrap(),
        )
    }

    fn launch(env: &Env, args: &[&str]) -> Running {
        let args = [&["launch"], args].concat();
        Running(json(&env.command(&args).output().unwrap()))
    }

    #[track_caller]
    fn refused(env: &Env, args: &[&str]) -> Value {
        let args = [&["launch"], args].concat();
        let out = env.command(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        envelope_check::assert_failed_result(&report);
        assert_eq!(report["code"], "AlreadyRunning", "{report}");
        report
    }

    #[test]
    fn a_running_self_test_is_reported_and_not_started_twice() {
        let env = Env::new();
        let built = build_self_test(&env, "ping.exe");
        let exe = PathBuf::from(built["exe"].as_str().unwrap());
        let first = launch(&env, &[&["--self-test"][..], &STAY].concat());
        assert_eq!(first.0["sha256"], built["sha256"]);

        // The same build named by its path is the same program.
        for target in [&["--self-test"][..], &["--exe", exe.to_str().unwrap()]] {
            let report = refused(&env, &[target, &STAY].concat());
            assert_eq!(report["sha256"], built["sha256"]);
            let found = report["already_running"].as_array().unwrap();
            assert_eq!(found.len(), 1, "{report}");
            assert_eq!(&found[0]["pid"], first.pid());
            assert!(found[0]["parent_pid"].is_u64());
            assert_eq!(found[0]["sha256"], built["sha256"]);
            let message = report["message"].as_str().unwrap();
            assert!(
                message.contains(&format!("pid {}", first.pid())),
                "{message}"
            );
            assert!(
                message.contains(built["sha256"].as_str().unwrap()),
                "{message}"
            );
        }
        assert!(first.is_alive(), "the running instance must be left alone");

        // A rebuild that moved the running file aside: the old instance keeps its own hash.
        std::fs::rename(&exe, exe.with_file_name("moved-aside.tmp")).unwrap();
        let rebuilt = build_self_test(&env, "where.exe");
        assert_ne!(rebuilt["sha256"], built["sha256"]);
        let report = refused(&env, &["--self-test"]);
        assert_eq!(report["sha256"], rebuilt["sha256"]);
        assert_eq!(&report["already_running"][0]["pid"], first.pid());
        assert_eq!(report["already_running"][0]["sha256"], built["sha256"]);

        let pid = first.pid().as_u64().unwrap() as u32;
        drop(first);
        let started = std::time::Instant::now();
        while makingrest_access::roots::process::is_alive(pid) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let next = launch(&env, &["--self-test"]);
        assert_eq!(next.0["sha256"], rebuilt["sha256"]);
    }

    /// Only a build is refused: a shell or another tool may well run more than once.
    #[test]
    fn a_program_no_build_wrote_starts_again_and_lists_the_other_instance() {
        let env = Env::new();
        let exe = env.dir.path().join("tool.exe");
        std::fs::copy(system("ping.exe"), &exe).unwrap();
        let args = [&["--exe", exe.to_str().unwrap()][..], &STAY].concat();
        let first = launch(&env, &args);
        let second = launch(&env, &args);
        assert_ne!(first.pid(), second.pid());
        assert_eq!(first.0["already_running"], value!([]));
        let found = &second.0["already_running"];
        assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
        assert_eq!(&found[0]["pid"], first.pid());
        assert_eq!(found[0]["sha256"], file_sha256(&exe));
        assert_eq!(second.0["sha256"], file_sha256(&exe));
        assert_eq!(second.0["matches_build"], Value::Null);
    }

    /// An overlay that starts itself again elevated has another pid than the one launched. This
    /// does the same without elevation, which would ask the person.
    #[test]
    fn a_program_that_starts_itself_again_has_both_pids_reported() {
        let env = Env::new();
        let built = build_self_test(&env, "cmd.exe");
        let exe = built["exe"].as_str().unwrap();
        let again = ["--args", "/c", exe, "/c", "ping -n 60 127.0.0.1"];
        let first = launch(&env, &[&["--self-test"][..], &again].concat());
        let copies = first.0["relaunched"].as_array().unwrap();
        assert_eq!(copies.len(), 1, "{}", first.0);
        assert_ne!(&copies[0]["pid"], first.pid());
        assert_eq!(&copies[0]["parent_pid"], first.pid());
        assert_eq!(copies[0]["sha256"], built["sha256"]);

        let report = refused(&env, &["--self-test"]);
        let mut pids: Vec<&Value> = report["already_running"]
            .as_array()
            .unwrap()
            .iter()
            .map(|found| &found["pid"])
            .collect();
        pids.sort_by_key(|pid| pid.as_u64());
        let mut expected = vec![first.pid(), &copies[0]["pid"]];
        expected.sort_by_key(|pid| pid.as_u64());
        assert_eq!(pids, expected);
    }

    #[test]
    fn a_binary_changed_after_its_build_is_reported() {
        let env = Env::new();
        let built = build_self_test(&env, "where.exe");
        let exe = PathBuf::from(built["exe"].as_str().unwrap());
        let mut bytes = std::fs::read(&exe).unwrap();
        bytes.push(0);
        std::fs::write(&exe, bytes).unwrap();
        let launched = launch(&env, &["--self-test"]);
        assert_eq!(launched.0["sha256"], file_sha256(&exe));
        assert_eq!(launched.0["build_sha256"], built["sha256"]);
        assert_eq!(launched.0["matches_build"], false);
    }
}

/// Writes `template` to a file and returns its path.
fn template_file(env: &Env, name: &str, template: &Value) -> String {
    let path = env.dir.path().join(name);
    std::fs::write(&path, template.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

/// A valid template with one slider whose step only earns a warning.
fn template_with_a_warning() -> Value {
    serde_json::json!({
        "schema": 1,
        "id": "warned",
        "name": "Warned",
        "widgets": [{
            "id": "wide-step", "kind": "slider", "label": "Speed",
            "x": 20, "y": 20, "w": 200, "h": 32, "min": 0, "max": 10, "step": 11
        }]
    })
}

#[test]
fn menu_check_passes_the_default_the_fixture_and_the_pinned_template() {
    let env = Env::new();
    let fixture = fixture_template();
    let check = |args: &[&str], id: &str| {
        let report = json(
            &env.command(&[&["menu", "check"], args].concat())
                .output()
                .unwrap(),
        );
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["template"]["id"], id);
        assert_eq!(report["errors"], 0);
        assert_eq!(report["diagnostics"], serde_json::json!([]));
    };
    check(&[], "default");
    check(&["--template", "default"], "default");
    check(&["--template", fixture.to_str().unwrap()], "fixture-valid");

    std::fs::copy(&fixture, env.workbench.join("menu.json")).unwrap();
    check(&[], "fixture-valid");
    check(&["--template", "default"], "default");
}

#[test]
fn menu_check_reports_every_diagnostic_and_fails_only_on_errors() {
    let env = Env::new();
    let mut cases: Vec<Value> = Vec::new();
    for file in ["diagnostics.json", "diagnostics-2.json"] {
        let text = std::fs::read_to_string(menu_fixture(file)).unwrap();
        cases.append(&mut serde_json::from_str(&text).unwrap());
    }
    cases.push(serde_json::json!({
        "name": "only a warning",
        "template": template_with_a_warning(),
        "expect": [{
            "severity": "warning",
            "widget": "wide-step",
            "field": "step",
            "message": "slider `wide-step` step (11) is larger than its whole range 0..10"
        }]
    }));
    for case in &cases {
        let file = template_file(&env, "case.json", &case["template"]);
        let out = env
            .command(&["menu", "check", "--template", &file])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["diagnostics"], case["expect"], "{}", case["name"]);
        let of = |severity: &str| {
            let expected = case["expect"].as_array().unwrap().iter();
            expected.filter(|d| d["severity"] == severity).count()
        };
        assert_eq!(report["errors"], of("error"), "{report}");
        assert_eq!(report["warnings"], of("warning"), "{report}");
        if of("error") == 0 {
            assert_eq!(out.status.code(), Some(0), "{report}");
            assert_eq!(report["ok"], true);
            assert!(report.get("code").is_none(), "{report}");
        } else {
            assert_eq!(out.status.code(), Some(1), "{report}");
            envelope_check::assert_failed_result(&report);
            assert_eq!(report["code"], "MenuTemplateInvalid");
        }
    }
}

#[test]
fn build_lists_menu_warnings_without_failing() {
    let env = Env::new();
    let (spec, dir) = spec_dir(&env, true);
    let clean = json(&env.build(&spec, &dir.join("build-clean")));
    assert_eq!(clean["warnings"], serde_json::json!([]));

    std::fs::write(dir.join("menu.json"), template_with_a_warning().to_string()).unwrap();
    let built = json(&env.build(&spec, &dir.join("build-warned")));
    assert_eq!(built["ok"], true);
    assert_eq!(built["warnings"].as_array().unwrap().len(), 1, "{built}");
    assert_eq!(built["warnings"][0]["severity"], "warning");
    assert_eq!(built["warnings"][0]["widget"], "wide-step");
}

#[test]
fn menu_generate_builds_a_template_with_the_bundled_scaffold() {
    let env = Env::new();
    let root = fake_overlay_payload(&env);
    let scaffold = root.join("payload/templates/external");
    std::fs::create_dir_all(&scaffold).unwrap();
    std::fs::write(scaffold.join("main.cpp"), b"int main() { return 0; }\n").unwrap();
    let generate = |args: &[&str]| {
        env.command(&[&["menu", "generate"], args].concat())
            .env("MAKINGREST_ROOT", &root)
            .output()
            .unwrap()
    };

    let built = json(&generate(&[]));
    let out = env.workbench.join("menu-build");
    assert_eq!(built["menu"]["template_id"], "default");
    let header = std::fs::read_to_string(out.join("generated-menu.hpp")).unwrap();
    assert!(header.contains("Enable aim assist"));
    for file in ["cheat.exe", "build-manifest.json"] {
        assert!(out.join(file).is_file(), "{file}");
    }
    let args = compiler_args(&built);
    assert!(args.contains(&"-DMAKINGREST_MENU".to_string()));
    assert!(args.contains(&"-DMAKINGREST_OVERLAY".to_string()));
    assert_eq!(count_ending(&args, "generated-main.cpp"), 1, "{args:?}");

    // Warnings are shown and do not block; errors are all listed and nothing is written.
    let warned = template_file(&env, "warned.json", &template_with_a_warning());
    let out = env.dir.path().join("picked");
    let picked = out.to_str().unwrap();
    let built = json(&generate(&["--template", &warned, "--out", picked]));
    assert_eq!(built["warnings"][0]["widget"], "wide-step");
    assert!(out.join("cheat.exe").is_file());

    let mut broken = template_with_a_warning();
    broken["name"] = "".into();
    broken["widgets"][0]["max"] = 0.into();
    let broken = template_file(&env, "broken.json", &broken);
    let out = env.dir.path().join("refused");
    let refused = out.to_str().unwrap();
    let failed = generate(&["--template", &broken, "--out", refused]);
    assert_eq!(failed.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    envelope_check::assert_failed_result(&report);
    assert_eq!(report["errors"], 2, "{report}");
    assert!(!out.exists());
}

/// Compiles this checkout's templates with the staged clang, sysroot, and ImGui, and runs
/// the results. The overlay appears on the primary monitor for a moment:
///
/// ```text
/// cargo test -p makingrest-workbench --test build_menu -- --ignored --nocapture
/// ```
#[cfg(windows)]
mod live {
    use super::*;
    use std::process::{ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// `MAKINGREST_ROOT` when set, else a payload staged in this checkout.
    fn staged_payload() -> PathBuf {
        let env_root = std::env::var_os("MAKINGREST_ROOT").map(PathBuf::from);
        env_root
            .into_iter()
            .chain([
                repo().join("target/installer-stage"),
                repo().join("target/release"),
            ])
            .map(|root| root.join("payload"))
            .find(|payload| payload.join("toolchains/llvm/bin/clang++.exe").is_file())
            .expect("no staged toolchain: run scripts/build-payload.ps1 or set MAKINGREST_ROOT")
    }

    fn copy_files(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }

    /// Points `command` at the staged toolchain, with this checkout's templates.
    fn use_staged_toolchain(env: &Env, command: &mut Command) {
        let staged = staged_payload();
        let root = env.dir.path().join("live-root");
        let payload = root.join("payload");
        for dir in ["lib/imgui", "lib/imgui/backends"] {
            copy_files(&staged.join(dir), &payload.join(dir));
        }
        for dir in ["templates/overlay-d3d11", "templates/external"] {
            copy_files(&repo().join("payload").join(dir), &payload.join(dir));
        }
        copy_files(
            &repo().join("payload/templates/external/ironshield"),
            &payload.join("templates/external/ironshield"),
        );
        command
            .env("MAKINGREST_ROOT", &root)
            .env(
                "MAKINGREST_CLANG",
                staged.join("toolchains/llvm/bin/clang++.exe"),
            )
            .env("MAKINGREST_SYSROOT", staged.join("sysroot/win-x64"));
    }

    /// Builds a scaffold from this checkout, with the fixture menu, into `<name>/build`.
    fn build_scaffold(env: &Env, name: &str, main: Option<&Path>) -> PathBuf {
        build_with_menu(env, name, main, &fixture_template(), "")
    }

    /// `define` is an extra macro for every source, ImGui's included.
    fn build_with_menu(
        env: &Env,
        name: &str,
        main: Option<&Path>,
        menu: &Path,
        define: &str,
    ) -> PathBuf {
        let dir = env.dir.path().join(name);
        copy_files(&repo().join("payload/templates").join(name), &dir);
        if !define.is_empty() {
            let spec = dir.join("cheat.toml");
            let text = std::fs::read_to_string(&spec).unwrap();
            let defined = text.replace("defines = [", &format!("defines = [\"{define}\", "));
            assert_ne!(text, defined);
            std::fs::write(spec, defined).unwrap();
        }
        if let Some(main) = main {
            std::fs::copy(main, dir.join("main.cpp")).unwrap();
            // With no sources listed, the build uses the standard scaffold instead of the probe.
            let spec = dir.join("cheat.toml");
            let text = std::fs::read_to_string(&spec).unwrap();
            let custom = text.replace("sources = []", "sources = [\"main.cpp\"]");
            assert_ne!(text, custom);
            std::fs::write(spec, custom).unwrap();
        }
        std::fs::copy(menu, env.workbench.join("menu.json")).unwrap();
        let out = dir.join("build");
        let mut command = env.build_command(&dir.join("cheat.toml"), &out);
        use_staged_toolchain(env, &mut command);
        let built = json(&command.output().unwrap());
        assert!(built["menu"]["template_id"].is_string());
        assert!(compiler_args(&built).contains(&"-DMAKINGREST_OVERLAY".to_string()));
        out
    }

    fn run_overlay(exe: &Path, max_frames: &str) -> ExitStatus {
        run_until_exit(
            exe,
            Command::new(exe).env("MAKINGREST_OVERLAY_MAX_FRAMES", max_frames),
        )
    }

    fn run_until_exit(exe: &Path, command: &mut Command) -> ExitStatus {
        let mut child = command.stdin(Stdio::null()).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{} did not stop", exe.display());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn default_template_checks_and_generates_without_a_cheat() {
        let env = Env::new();
        let checked = json(&env.command(&["menu", "check"]).output().unwrap());
        assert_eq!(checked["template"]["id"], "default");
        let mut command = env.command(&["menu", "generate"]);
        use_staged_toolchain(&env, &mut command);
        let built = json(&command.output().unwrap());
        assert_eq!(built["menu"]["template_id"], "default");
        assert_eq!(built["warnings"], serde_json::json!([]));
        let exe = std::fs::read(env.workbench.join("menu-build/cheat.exe")).unwrap();
        assert!(exe.starts_with(b"MZ"));
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn external_scaffold_links_and_runs_its_overlay_without_a_game() {
        let env = Env::new();
        let out = build_scaffold(&env, "external", None);
        let status = run_overlay(&out.join("cheat.exe"), "5");
        assert_eq!(status.code(), Some(0));
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn overlay_self_test_draws_for_the_time_it_is_given() {
        let env = Env::new();
        let mut command = env.command(&["build", "--self-test"]);
        use_staged_toolchain(&env, &mut command);
        json(&command.output().unwrap());
        let exe = env
            .workbench
            .join("overlay-self-test/overlay-self-test.exe");
        let run = |args: &[&str]| {
            let mut command = Command::new(&exe);
            command
                .args(args)
                .env_remove("MAKINGREST_OVERLAY_MAX_FRAMES");
            run_until_exit(&exe, &mut command).code()
        };

        let started = Instant::now();
        assert_eq!(run(&["--seconds", "2"]), Some(0));
        assert!(started.elapsed() >= Duration::from_secs(2));

        for args in [
            &["--seconds"][..],
            &["--seconds", "0"],
            &["--seconds", "601"],
            &["--seconds", "2x"],
            &["--frames", "2"],
        ] {
            assert_eq!(run(args), Some(2), "{args:?}");
        }
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn internal_scaffold_links_its_dll_and_loader() {
        let env = Env::new();
        let out = build_scaffold(&env, "internal", None);
        assert!(out.join("cheat.dll").is_file());
        assert!(out.join("loader.exe").is_file());
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn dma_scaffold_links() {
        let env = Env::new();
        let out = build_scaffold(&env, "dma", None);
        assert!(out.join("dma-cheat.exe").is_file());
    }

    /// The probe exits 0 only after it has seen visibility, click-through, and scale changes
    /// reach the real window; any other code names the step it stopped at.
    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn overlay_host_applies_visibility_scale_and_click_through() {
        let env = Env::new();
        let probe = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/overlay_probe.cpp");
        let out = build_scaffold(&env, "external", Some(&probe));
        let status = run_overlay(&out.join("cheat.exe"), "600");
        assert_eq!(status.code(), Some(0));
    }

    /// The probe takes the place of the bundled overlay_host.cpp, which it includes, so that it
    /// can say which window is in front without touching the desktop's real focus or keys.
    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn overlay_hotkeys_only_work_while_the_target_or_the_menu_is_in_use() {
        let env = Env::new();
        let dir = env.dir.path().join("focus");
        std::fs::create_dir_all(&dir).unwrap();
        let probe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/overlay_focus_probe.cpp");
        std::fs::copy(probe, dir.join("overlay_host.cpp")).unwrap();
        std::fs::copy(menu_fixture("keybinds.json"), dir.join("menu.json")).unwrap();
        let spec = dir.join("cheat.toml");
        std::fs::write(
            &spec,
            "mode = \"external\"\ndriver = \"fixture-driver\"\nsources = [\"overlay_host.cpp\"]\noutput = \"cheat.exe\"\nmenu = \"menu.json\"\n",
        )
        .unwrap();
        let out = dir.join("build");
        let mut command = env.build_command(&spec, &out);
        use_staged_toolchain(&env, &mut command);
        json(&command.output().unwrap());
        // The limit is far above what the probe needs, and stops one that hangs.
        let status = run_overlay(&out.join("cheat.exe"), "1200");
        assert_eq!(
            status.code(),
            Some(0),
            "the probe printed the check that failed"
        );
    }

    /// The probe prints the check it stopped at. It opens no window.
    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn keybinds_buttons_and_saved_settings_work_when_compiled() {
        let env = Env::new();
        let probe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/menu_state_probe.cpp");
        let menu = menu_fixture("keybinds.json");
        let out = build_with_menu(&env, "external", Some(&probe), &menu, "");
        let output = Command::new(out.join("cheat.exe")).output().unwrap();
        assert!(
            output.status.success(),
            "{:?}\n{}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Every kind of widget, with pages and conditions. The probe opens no window.
    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn every_widget_kind_page_and_condition_works_when_compiled() {
        let env = Env::new();
        let probe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/menu_widgets_probe.cpp");
        let menu = menu_fixture("widgets.json");
        let out = build_with_menu(&env, "external", Some(&probe), &menu, "");
        let output = Command::new(out.join("cheat.exe")).output().unwrap();
        assert!(
            output.status.success(),
            "{:?}\n{}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    const NO_OBSOLETE: &str = "IMGUI_DISABLE_OBSOLETE_FUNCTIONS";

    /// The shared layout cases as C++ tables for `menu_layout_probe.cpp`.
    fn layout_cases() -> String {
        let text = std::fs::read_to_string(menu_fixture("layout.json")).unwrap();
        let fixture: Value = serde_json::from_str(&text).unwrap();
        let numbers = |value: &Value| -> Vec<f64> {
            let list = value.as_array().unwrap().iter();
            list.map(|number| number.as_f64().unwrap()).collect()
        };
        let boxed = |id: &str, part: &str, rect: &Value, color: &Value| {
            let (r, c) = (numbers(rect), numbers(color));
            format!(
                "{{\"{id} {part}\", {:?}f, {:?}f, {:?}f, {:?}f, IM_COL32({}, {}, {}, {})}}",
                r[0], r[1], r[2], r[3], c[0], c[1], c[2], c[3]
            )
        };
        let align = |value: &Value| match value.as_str().unwrap() {
            "left" => "0.0f",
            "center" => "0.5f",
            _ => "1.0f",
        };
        // Values are in the style's text colour, #F2F2F0.
        let ink = serde_json::json!([242, 242, 240, 255]);
        let (mut fills, mut arrows, mut words) = (Vec::new(), Vec::new(), Vec::new());
        let widgets = fixture["template"]["widgets"].as_array().unwrap();
        for (widget, case) in widgets.iter().zip(fixture["widgets"].as_array().unwrap()) {
            let id = case["id"].as_str().unwrap();
            if !case["control"].is_null() {
                fills.push(boxed(id, "control", &case["control"], &case["fill"]));
            }
            if !case["grab"].is_null() {
                fills.push(boxed(id, "grab", &case["grab"], &case["mark"]));
            }
            if widget["kind"] == "checkbox" && widget["default"] == true {
                fills.push(boxed(id, "mark", &case["control"], &case["mark"]));
            }
            if !case["arrow"].is_null() {
                arrows.push(boxed(id, "arrow", &case["arrow"], &case["mark"]));
            }
            if !case["label"].is_null() {
                let word = boxed(id, "label", &case["label"], &case["text"]);
                words.push(format!("{{{word}, {}}}", align(&case["align"])));
            }
            if !case["value"].is_null() {
                let word = boxed(id, "value", &case["value"], &ink);
                words.push(format!("{{{word}, {}}}", align(&case["value_align"])));
            }
        }
        let steps = fixture["steps"].as_array().unwrap().iter().map(|case| {
            let number = |field: &str| case[field].as_f64().unwrap();
            let text = case["text"].as_str().unwrap();
            let places = text
                .split_once('.')
                .map_or(0, |(_, decimals)| decimals.len());
            format!(
                "{{{:?}, {:?}, {:?}, {:?}, {:?}, {places}, \"{text}\"}}",
                number("min"),
                number("max"),
                case["step"].as_f64().unwrap_or(1.0),
                number("raw"),
                number("value")
            )
        });
        let table = |kind: &str, name: &str, rows: Vec<String>| {
            format!(
                "static const {kind} {name}[] = {{\n    {},\n}};\n",
                rows.join(",\n    ")
            )
        };
        [
            table("Box", "kFills", fills),
            table("Box", "kArrows", arrows),
            table("Word", "kWords", words),
            table("Step", "kSteps", steps.collect()),
        ]
        .concat()
    }

    /// Holds what the compiled menu draws, and where its controls react, against the layout
    /// cases the builder is tested with. It opens no window.
    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn compiled_menu_matches_the_shared_layout_without_obsolete_imgui() {
        let env = Env::new();
        let probe =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/menu_layout_probe.cpp");
        let dir = env.dir.path().join("external");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("layout-cases.hpp"), layout_cases()).unwrap();
        let menu = menu_fixture("layout.json");
        let template: Value = serde_json::from_slice(&std::fs::read(menu).unwrap()).unwrap();
        let menu = template_file(&env, "layout-menu.json", &template["template"]);
        let out = build_with_menu(
            &env,
            "external",
            Some(&probe),
            Path::new(&menu),
            NO_OBSOLETE,
        );
        let output = Command::new(out.join("cheat.exe")).output().unwrap();
        assert!(
            output.status.success(),
            "{:?}\n{}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Compiles projection_probe.cpp against this checkout's overlay helpers, with the
    /// recording ImGui stub in place of ImGui, and runs it. The probe prints one line per
    /// check and opens no window.
    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn projection_figure_and_mesh_color_helpers_work_when_compiled() {
        let env = Env::new();
        let staged = staged_payload();
        let support = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support");
        let sysroot = staged.join("sysroot/win-x64");
        let exe = env.dir.path().join("projection_probe.exe");
        let compiled = Command::new(staged.join("toolchains/llvm/bin/clang++.exe"))
            .arg("--target=x86_64-pc-windows-msvc")
            .arg("-std=c++17")
            .arg("-O2")
            .arg("-fuse-ld=lld")
            .arg("-isystem")
            .arg(sysroot.join("include"))
            .arg("-L")
            .arg(sysroot.join("lib"))
            .arg("-I")
            .arg(repo().join("payload/templates/overlay-d3d11"))
            .arg("-I")
            .arg(support.join("imgui_stub"))
            .arg(support.join("projection_probe.cpp"))
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            compiled.status.success(),
            "{}{}",
            String::from_utf8_lossy(&compiled.stdout),
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(&exe).output().unwrap();
        assert!(
            output.status.success(),
            "{:?}\n{}{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Compiles visibility_probe.cpp, which includes this checkout's visibility.hpp by relative
    /// path, and runs it. It opens no window.
    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn visibility_helpers_work_when_compiled() {
        let env = Env::new();
        let staged = staged_payload();
        let sysroot = staged.join("sysroot/win-x64");
        let exe = env.dir.path().join("visibility_probe.exe");
        let mut compile = Command::new(staged.join("toolchains/llvm/bin/clang++.exe"));
        compile
            .args(["--target=x86_64-pc-windows-msvc", "-std=c++17", "-O2"])
            .args(["-Wall", "-Wextra", "-Werror", "-fuse-ld=lld", "-isystem"])
            .arg(sysroot.join("include"))
            .arg("-L")
            .arg(sysroot.join("lib"))
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/visibility_probe.cpp"))
            .arg("-o")
            .arg(&exe);
        for mut step in [compile, Command::new(&exe)] {
            let output = step.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{:?}\n{stdout}{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{stdout}");
        }
    }

    /// Compiles scene_provider_probe.cpp and runs it. It reads fake frames, some from a copy of
    /// itself in place of the workbench, and opens no window.
    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn scene_provider_works_when_compiled() {
        let env = Env::new();
        let staged = staged_payload();
        let sysroot = staged.join("sysroot/win-x64");
        let exe = env.dir.path().join("scene_provider_probe.exe");
        let mut compile = Command::new(staged.join("toolchains/llvm/bin/clang++.exe"));
        compile
            .args(["--target=x86_64-pc-windows-msvc", "-std=c++17", "-O2"])
            .args(["-Wall", "-Wextra", "-Werror", "-fuse-ld=lld", "-isystem"])
            .arg(sysroot.join("include"))
            .arg("-L")
            .arg(sysroot.join("lib"))
            .arg("-I")
            .arg(repo().join("payload/templates/overlay-d3d11"))
            .arg("-isystem")
            .arg(staged.join("lib/imgui"))
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/support/scene_provider_probe.cpp"),
            )
            .arg("-o")
            .arg(&exe);
        for mut step in [compile, Command::new(&exe)] {
            let output = step.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{:?}\n{stdout}{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            );
            print!("{stdout}");
        }
    }

    /// Compiles entity_snapshot_probe.cpp on its own, then with the overlay helpers and the
    /// recording ImGui stub, and runs both. It reads fake memory and opens no window.
    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn runtime_memory_transports_compile() {
        let env = Env::new();
        let staged = staged_payload();
        let sysroot = staged.join("sysroot/win-x64");
        let templates = repo().join("payload/templates/external");
        let support = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support");
        for driver in ["process", "ironshield"] {
            let exe = env.dir.path().join(format!("runtime_memory_{driver}.exe"));
            let mut command = Command::new(staged.join("toolchains/llvm/bin/clang++.exe"));
            command
                .args(["--target=x86_64-pc-windows-msvc", "-std=c++20", "-O2"])
                .args(["-Wall", "-Wextra", "-Werror", "-fuse-ld=lld", "-isystem"])
                .arg(sysroot.join("include"))
                .arg("-L")
                .arg(sysroot.join("lib"))
                .arg("-I")
                .arg(&templates)
                .arg(support.join("runtime_memory_probe.cpp"));
            if driver == "ironshield" {
                command
                    .arg("-DMAKINGREST_DRIVER_IRONSHIELD")
                    .arg(templates.join("ironshield/tvk.cpp"))
                    .arg("-lbcrypt")
                    .arg("-ladvapi32");
            }
            command.arg("-o").arg(&exe);
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{driver}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if driver == "process" {
                let output = Command::new(&exe).output().unwrap();
                assert!(output.status.success(), "{driver} probe failed");
            }
        }
    }

    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn ironshield_build_adds_its_certificate_marker() {
        let env = Env::new();
        let dir = env.dir.path().join("ironshield-build");
        std::fs::create_dir_all(&dir).unwrap();
        let support = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support");
        std::fs::copy(
            support.join("runtime_memory_probe.cpp"),
            dir.join("main.cpp"),
        )
        .unwrap();
        makingrest_wbcore::runtime_driver::save_user(
            &env.home,
            &makingrest_wbcore::UserRuntimeDriver {
                id: "personal-tvk".into(),
                name: "Personal tvk".into(),
                adapter: "ironshield".into(),
                folder: None,
            },
            false,
        )
        .unwrap();
        let spec = dir.join("cheat.toml");
        for driver in ["ironshield", "personal-tvk"] {
            std::fs::write(&spec, format!("mode = \"external\"\nsources = [\"main.cpp\"]\ndriver = \"{driver}\"\noutput = \"cheat.exe\"\n")).unwrap();
            let out = dir.join(format!("build-{driver}"));
            let mut command = env.build_command(&spec, &out);
            use_staged_toolchain(&env, &mut command);
            let built = json(&command.output().unwrap());
            assert_eq!(built["ok"], true);
            let exe = std::fs::read(out.join("cheat.exe")).unwrap();
            let certificate = include_bytes!("../src/build/ironshield_certificate.bin");
            assert!(exe.windows(certificate.len()).any(|w| w == certificate));
            let status = Command::new(out.join("cheat.exe")).status().unwrap();
            assert!(
                status.success(),
                "{driver} known-byte probe failed with {status}"
            );
        }
    }

    #[test]
    #[ignore = "needs the staged clang and sysroot"]
    fn entity_snapshots_work_when_compiled() {
        let env = Env::new();
        let staged = staged_payload();
        let support = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support");
        let sysroot = staged.join("sysroot/win-x64");
        let templates = repo().join("payload/templates");
        for overlay in [false, true] {
            let exe = env.dir.path().join(format!("snapshot_probe_{overlay}.exe"));
            let mut command = Command::new(staged.join("toolchains/llvm/bin/clang++.exe"));
            command
                .args(["--target=x86_64-pc-windows-msvc", "-std=c++17", "-O2"])
                .args(["-Wall", "-Wextra", "-Werror", "-fuse-ld=lld", "-isystem"])
                .arg(sysroot.join("include"))
                .arg("-L")
                .arg(sysroot.join("lib"))
                .arg("-I")
                .arg(templates.join("external"));
            if overlay {
                command
                    .arg("-DMAKINGREST_OVERLAY")
                    .arg("-I")
                    .arg(templates.join("overlay-d3d11"))
                    .arg("-I")
                    .arg(support.join("imgui_stub"));
            }
            command
                .arg(support.join("entity_snapshot_probe.cpp"))
                .arg("-o")
                .arg(&exe);
            for mut step in [command, Command::new(&exe)] {
                let output = step.output().unwrap();
                assert!(
                    output.status.success(),
                    "overlay: {overlay}, {:?}\n{}{}",
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }

    #[test]
    #[ignore = "needs the staged clang, sysroot, and ImGui"]
    fn overlay_renders_a_menu_without_obsolete_imgui() {
        for menu in ["valid.json", "widgets.json"] {
            let env = Env::new();
            let menu = menu_fixture(menu);
            let out = build_with_menu(&env, "external", None, &menu, NO_OBSOLETE);
            let status = run_overlay(&out.join("cheat.exe"), "5");
            assert_eq!(status.code(), Some(0), "{}", menu.display());
        }
    }
}
