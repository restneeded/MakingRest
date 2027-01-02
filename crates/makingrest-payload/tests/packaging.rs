//! What the repository says the release ships. `scripts/test-packaging.ps1` checks the staged
//! files and the built installers.

use makingrest_payload::manifest::EntrySource;
use makingrest_payload::pins::Pins;
use std::path::{Path, PathBuf};

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

#[test]
fn dnspyex_ships() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let dnspyex = &pins.entries["dnspyex"];
    assert_eq!(dnspyex.entry, "tools/dnspyex/dnSpy.Console.exe");
    assert_eq!(dnspyex.source, Some(EntrySource::Bundle));
}

/// Its release has no `dll_il_recovery`, so the repository has to hold all that a build needs.
#[test]
fn cpp2il_ships_from_pinned_source() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let cpp2il = &pins.entries["cpp2il"];
    assert_eq!(cpp2il.path, "tools/cpp2il");
    assert_eq!(cpp2il.entry, "tools/cpp2il/Cpp2IL.exe");
    assert_eq!(cpp2il.source, Some(EntrySource::Bundle));
    assert!(cpp2il.built);
    let read = |path: &str| std::fs::read_to_string(repo(path)).unwrap();

    let url = cpp2il.url.as_deref().unwrap();
    let commit = url.rsplit('/').next().unwrap();
    assert_eq!(commit.len(), 40, "{url}");
    assert!(commit.bytes().all(|b| b.is_ascii_hexdigit()), "{url}");
    let version = cpp2il.version.as_deref().unwrap();
    assert!(version.ends_with(&commit[..8]), "{version}");
    assert_eq!(cpp2il.sha256.as_ref().unwrap().len(), 64);

    for project in [
        "Cpp2IL",
        "Cpp2IL.Core",
        "LibCpp2IL",
        "StableNameDotNet",
        "WasmDisassembler",
    ] {
        let lock = read(&format!("scripts/cpp2il/{project}.lock.json"));
        assert!(lock.contains("\"dependencies\""), "{project}");
    }
    assert!(read("scripts/build-payload.ps1").contains("'build-cpp2il.ps1'"));
    let license = read("payload/licenses/upstream/cpp2il-LICENSE.txt");
    assert!(license.starts_with("MIT License"));
    assert!(read("NOTICE").contains("Cpp2IL"));
}

#[test]
fn unitypy_ships_from_pinned_source() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let unitypy = &pins.entries["unitypy"];
    assert_eq!(unitypy.path, "tools/unitypy");
    assert_eq!(unitypy.entry, "tools/unitypy/python.exe");
    assert_eq!(unitypy.source, Some(EntrySource::Bundle));
    assert!(unitypy.built);
    let read = |path: &str| std::fs::read_to_string(repo(path)).unwrap();

    let url = unitypy.url.as_deref().unwrap();
    let commit = url.rsplit('/').next().unwrap().trim_end_matches(".zip");
    assert_eq!(commit.len(), 40, "{url}");
    assert!(commit.bytes().all(|b| b.is_ascii_hexdigit()), "{url}");
    let version = unitypy.version.as_deref().unwrap();
    assert!(version.ends_with(&commit[..8]), "{version}");
    assert_eq!(unitypy.sha256.as_ref().unwrap().len(), 64);

    // The decoder says which UnityPy it is, and that is stored with every import.
    let script = read("scripts/unitypy/unity_assets.py");
    assert!(script.contains(&format!("UNITYPY = \"{commit}\"")));
    assert!(read("scripts/build-payload.ps1").contains("'build-unitypy.ps1'"));
    let license = read("payload/licenses/upstream/unitypy-lz4-LICENSE.txt");
    assert!(license.contains("Yann Collet"));
    assert!(read("NOTICE").contains("UnityPy"));
}

#[test]
fn renderdoc_ships_with_a_reader_of_the_same_commit() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let renderdoc = &pins.entries["renderdoc"];
    assert_eq!(renderdoc.path, "tools/renderdoc");
    assert_eq!(renderdoc.entry, "tools/renderdoc/render_capture.exe");
    assert_eq!(renderdoc.source, Some(EntrySource::Bundle));
    assert!(renderdoc.built);
    assert_eq!(renderdoc.sha256.as_ref().unwrap().len(), 64);
    let read = |path: &str| std::fs::read_to_string(repo(path)).unwrap();

    let version = renderdoc.version.as_deref().unwrap();
    let (release, commit) = version.split_once('-').unwrap();
    let url = renderdoc.url.as_deref().unwrap();
    assert!(url.contains(release), "{version}");
    let script = read("scripts/build-renderdoc.ps1");
    assert!(script.contains(&format!("$commit = '{commit}")));
    let reader = read("scripts/renderdoc/render_capture.cpp");
    assert!(reader.contains(&format!("VERSION = \"{release}\"")));
    assert!(read("scripts/build-payload.ps1").contains("'build-renderdoc.ps1'"));
    assert!(read("NOTICE").contains("RenderDoc"));
}

#[test]
fn zword_ships() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let zword = &pins.entries["zword"];
    assert_eq!(zword.path, "tools/zword");
    assert_eq!(zword.entry, "tools/zword/zword-mcp.exe");
    assert_eq!(zword.source, Some(EntrySource::Bundle));
    // The archive holds one versioned folder, which is not part of the entry path.
    assert_eq!(zword.strip, Some(1));
}
