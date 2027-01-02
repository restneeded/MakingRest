//! `makingrest-wb mem unreal` with a synthetic target on a flat MemProcFS mount.

#[path = "../../makingrest-access/tests/support/unreal_memory.rs"]
mod unreal_memory;

use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use unreal_memory::{mounted, write_mount};

fn wb(home: &Path, args: &[&str]) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .args(args)
        .env("MAKINGREST_HOME", home)
        .env("MAKINGREST_WORKBENCH_DIR", home.join("workbench"))
        .env_remove("MAKINGREST_DMA_ROOT")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}: {text}"));
    (out.status.success(), value)
}

#[test]
fn objects_and_references_are_read_by_a_layout_file() {
    let dir = tempfile::tempdir().unwrap();
    let (memory, game, layout) = mounted();
    write_mount(dir.path(), &memory);
    let file = dir.path().join("layout.json");
    std::fs::write(&file, layout.to_string()).unwrap();
    let (mount, file) = (dir.path().to_str().unwrap(), file.to_str().unwrap());
    let hero = format!("0x{:x}", game.hero);
    let target = [
        "--pid",
        "1234",
        "--root",
        "dma",
        "--dma-root",
        mount,
        "--layout",
        file,
        "--addr",
        &hero,
    ];

    let (ok, report) = wb(
        dir.path(),
        &[&["mem", "unreal", "object"], &target[..]].concat(),
    );
    assert!(ok, "{report}");
    assert_eq!(
        (&report["provider"], &report["pid"]),
        (&json!("dma"), &json!(1234))
    );
    assert_eq!(report["warning"], Value::Null);
    assert_eq!(report["result"]["name"], "Hero");
    assert_eq!(report["result"]["class"]["name"], "Actor");

    let page = ["--limit", "1", "--offset", "1"];
    let (ok, report) = wb(
        dir.path(),
        &[&["mem", "unreal", "refs"], &target[..], &page].concat(),
    );
    assert!(ok, "{report}");
    assert_eq!(report["result"]["ancestry"]["world"]["name"], "Arena");
    assert_eq!(report["result"]["incoming"]["total"], 3);
    assert_eq!(report["result"]["incoming"]["next_offset"], 2);
}

#[test]
fn arguments_are_checked_before_the_target_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let (_, _, layout) = mounted();
    let good = dir.path().join("good.json");
    std::fs::write(&good, layout.to_string()).unwrap();
    let mut wrong = layout;
    wrong["object"]["outer"] = wrong["object"]["class"].clone();
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, wrong.to_string()).unwrap();
    let gone = dir.path().join("gone.json");
    let [good, bad, gone] = [&good, &bad, &gone].map(|path| path.to_str().unwrap());
    // There is no such mount, which only an opened target would notice.
    let mount = dir.path().join("none");
    let mount = mount.to_str().unwrap();
    for command in ["object", "refs"] {
        for (layout, address, limit, root, code) in [
            (bad, "0x20000", "1", "dma", "UnrealLayoutInvalid"),
            (gone, "0x20000", "1", "dma", "FileReadFailed"),
            (good, "0x20004", "1", "dma", "InvalidArgument"),
            (good, "0x20000", "0", "dma", "InvalidArgument"),
            (good, "0x20000", "1025", "dma", "InvalidArgument"),
            (
                good,
                "0x20000",
                "1",
                "minidump",
                "UnrealMinidumpUnsupported",
            ),
            (good, "0x20000", "1", "dma", "MountUnavailable"),
        ] {
            let args = [
                "mem",
                "unreal",
                command,
                "--pid",
                "1234",
                "--root",
                root,
                "--dma-root",
                mount,
                "--layout",
                layout,
                "--addr",
                address,
                "--limit",
                limit,
            ];
            let (ok, error) = wb(dir.path(), &args);
            assert!(!ok);
            assert_eq!(error["code"], code, "{args:?}: {error}");
        }
    }
}
