//! Build integration for overlay menu templates: explicit `menu`, the run-pinned
//! `<workbench_dir>/menu.json` fallback, deterministic generated C++, and manifest pins.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wb_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_makingrest-wb"))
}

fn fixture_template() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fixtures")
        .join("menu")
        .join("valid.json")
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
copy /Y "%SystemRoot%\System32\where.exe" "%out%" >nul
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
        Command::new(wb_exe())
            .args([
                "build",
                "--spec",
                spec.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
            ])
            .env("MAKINGREST_HOME", &self.home)
            .env("MAKINGREST_WORKBENCH_DIR", &self.workbench)
            .env("MAKINGREST_CLANG", self.fake_clang())
            .env("MAKINGREST_SYSROOT", self.sysroot())
            .env_remove("MAKINGREST_ROOT")
            .env_remove("MAKINGREST_PAYLOAD_ONLY")
            .output()
            .unwrap()
    }
}

fn spec_dir(env: &Env, with_menu: bool) -> (PathBuf, PathBuf) {
    let dir = env.dir.path().join("cheat");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.cpp"), b"int main() { return 0; }\n").unwrap();
    std::fs::copy(fixture_template(), dir.join("menu.json")).unwrap();
    let spec = dir.join("cheat.toml");
    let menu_line = if with_menu {
        "menu = \"menu.json\"\n"
    } else {
        ""
    };
    std::fs::write(
        &spec,
        format!(
            "mode = \"external\"\narch = \"x64\"\nsources = [\"main.cpp\"]\noutput = \"cheat.exe\"\n{menu_line}"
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
    assert!(header_a.contains("ImGui::Checkbox("));
    assert!(header_a.contains("ImGui::SliderFloat("));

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
    let dir = env.dir.path().join("missing");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.cpp"), b"int main() { return 0; }\n").unwrap();
    let spec = dir.join("cheat.toml");
    std::fs::write(
        &spec,
        "mode = \"external\"\nsources = [\"main.cpp\"]\nmenu = \"not-there.json\"\n",
    )
    .unwrap();
    let out = env.build(&spec, &dir.join("build"));
    assert_eq!(out.status.code(), Some(1));
    let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failure["error"]["code"], "MenuTemplateMissing");
    assert!(failure["error"]["fix"].as_str().unwrap().contains("Menus"));
}
