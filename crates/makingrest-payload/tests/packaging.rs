//! What the repository says the release ships. `scripts/test-packaging.ps1` checks the staged
//! files and the built installers.

use makingrest_payload::pins::Pins;
use std::path::{Path, PathBuf};

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn ghidra_and_its_jdk_ship() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let ghidra = &pins.entries["ghidra"];
    assert_eq!(ghidra.entry, "tools/ghidra/support/analyzeHeadless.bat");
    assert_eq!(ghidra.runtime, ["jdk"]);
    assert_eq!(pins.entries["jdk"].entry, "tools/jdk/bin/java.exe");
    for script in [
        "ExportFunction.java",
        "ExportFunctions.java",
        "ExportXrefs.java",
    ] {
        let path = repo("payload/ghidra_scripts/makingrest").join(script);
        assert!(path.is_file(), "{}", path.display());
    }
}

/// RestDecomp is unfinished. It is built and tested apart from what ships.
#[test]
fn nothing_of_restdecomp_ships() {
    let names_it = |text: &str| text.to_ascii_lowercase().contains("restdecomp");

    let mut files = Vec::new();
    files_under(&repo("payload"), &mut files);
    assert!(!files.is_empty());
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy();
        assert!(!names_it(&name), "{} is staged", file.display());
    }

    for path in [
        "payload/pins.toml",
        "NOTICE",
        "crates/makingrest-app/tauri.installer.conf.json",
    ] {
        let text = std::fs::read_to_string(repo(path)).unwrap();
        assert!(!names_it(&text), "{path} names RestDecomp");
    }

    // The staging script may only remove what an older build left behind.
    let staging = std::fs::read_to_string(repo("scripts/build-payload.ps1")).unwrap();
    assert!(!staging.contains("build-restdecomp"));
}
