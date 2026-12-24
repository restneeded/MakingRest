//! `makingrest-wb dma probe` help and failure guidance.

use std::process::Command;

fn wb(home: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .args(args)
        .env("MAKINGREST_HOME", home)
        .env_remove("MAKINGREST_FAKE_CARD")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wb {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn probe_help_names_every_failure_code() {
    let home = tempfile::tempdir().unwrap();
    let help = wb(home.path(), &["dma", "probe", "--help"]);
    for text in [
        "CardMissing",
        "LeechCoreLoadFailed",
        "Unsupported",
        "vmm.dll",
    ] {
        assert!(help.contains(text), "`{text}` missing from:\n{help}");
    }
}

#[cfg(windows)]
fn probe(home: &std::path::Path, leechcore: &std::path::Path) -> serde_json::Value {
    let leechcore = leechcore.to_string_lossy();
    let out = wb(home, &["dma", "probe", "--leechcore", &leechcore, "--json"]);
    serde_json::from_str(&out).unwrap()
}

#[cfg(windows)]
#[test]
fn a_library_that_cannot_load_points_at_its_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dir.path().join("leechcore.dll");
    std::fs::write(&dll, b"not a library").unwrap();
    let report = probe(dir.path(), &dll);
    assert_eq!(report["failure"]["code"], "LeechCoreLoadFailed");
    let fix = report["failure"]["fix"].as_str().unwrap();
    assert!(fix.contains("depends on"), "{fix}");
}

/// A stand-in library with the one export the probe looks for.
#[cfg(windows)]
#[test]
fn a_library_that_loads_is_unsupported_not_a_detected_card() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("leechcore.rs");
    std::fs::write(
        &source,
        "#[unsafe(no_mangle)]\npub extern \"C\" fn LcCreate() {}\n",
    )
    .unwrap();
    let dll = dir.path().join("leechcore.dll");
    let built = Command::new("rustc")
        .args(["--edition", "2024", "--crate-type", "cdylib", "-o"])
        .arg(&dll)
        .arg(&source)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(built.success(), "could not build the stand-in library");
    let report = probe(dir.path(), &dll);
    assert_eq!(report["failure"]["code"], "Unsupported");
    assert_eq!(report["state"], "unavailable");
    assert!(report["card"].is_null());
}
