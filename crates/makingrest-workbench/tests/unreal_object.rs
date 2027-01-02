//! `makingrest-wb mem unreal` with a synthetic target on a flat MemProcFS mount.

#[path = "../../makingrest-access/tests/support/unreal_memory.rs"]
mod unreal_memory;

use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use unreal_memory::{chunked, mounted, pooled, write_mount};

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
fn a_session_layout_needs_its_build_and_session() {
    let dir = tempfile::tempdir().unwrap();
    let (memory, game, layout) = mounted();
    write_mount(dir.path(), &memory);
    let build = "ab".repeat(32);
    let other = "cd".repeat(32);
    let plain = dir.path().join("plain.json");
    std::fs::write(&plain, layout.to_string()).unwrap();
    let pinned = dir.path().join("pinned.json");
    let envelope = json!({
        "schema": 2,
        "binary_sha256": build,
        "runtime_session": "launch-1",
        "layout": layout,
    });
    std::fs::write(&pinned, envelope.to_string()).unwrap();
    // There is no such mount, which only an opened target would notice.
    let none = dir.path().join("none");
    let [mount, none, plain, pinned] =
        [dir.path(), &none, &plain, &pinned].map(|path| path.to_str().unwrap());
    let hero = format!("0x{:x}", game.hero);
    let run = |command: &str, mount: &str, layout: &str, pins: &[&str]| {
        let args = [
            "mem",
            "unreal",
            command,
            "--pid",
            "1234",
            "--root",
            "dma",
            "--dma-root",
            mount,
            "--layout",
            layout,
            "--addr",
            &hero,
        ];
        wb(dir.path(), &[&args[..], pins].concat())
    };
    let sha = "--layout-binary-sha256";
    let session = "--layout-runtime-session";
    for command in ["object", "refs"] {
        let (ok, report) = run(command, mount, pinned, &[sha, &build, session, "launch-1"]);
        assert!(ok, "{report}");
        let (ok, unpinned) = run(command, mount, plain, &[]);
        assert!(ok, "{unpinned}");
        assert_eq!(report["result"], unpinned["result"]);

        for (layout, pins, code) in [
            (
                pinned,
                &[sha, other.as_str(), session, "launch-1"][..],
                "UnrealLayoutBuildMismatch",
            ),
            (
                pinned,
                &[sha, &build, session, "launch-2"],
                "UnrealLayoutSessionMismatch",
            ),
            (
                plain,
                &[sha, &build, session, "launch-1"],
                "UnrealLayoutBuildMismatch",
            ),
            (pinned, &[], "UnrealLayoutInvalid"),
            (pinned, &[sha, &build], "InvalidArgument"),
            (pinned, &[session, "launch-1"], "InvalidArgument"),
            (
                pinned,
                &[sha, &build, session, "launch-1"],
                "MountUnavailable",
            ),
        ] {
            let (ok, error) = run(command, none, layout, pins);
            assert!(!ok);
            assert_eq!(error["code"], code, "{pins:?}: {error}");
        }
    }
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

/// `mem unreal list` of the process on a mount.
fn list(home: &Path, mount: &Path, layout: &Path, more: &[&str]) -> (bool, Value) {
    let [mount, layout] = [mount, layout].map(|path| path.to_str().unwrap());
    let args = [
        "mem",
        "unreal",
        "list",
        "--pid",
        "1234",
        "--root",
        "dma",
        "--dma-root",
        mount,
        "--layout",
        layout,
    ];
    wb(home, &[&args[..], more].concat())
}

/// The indexes of the listed objects.
fn indexes(report: &Value) -> Vec<u64> {
    let objects = report["result"]["objects"].as_array().unwrap();
    objects
        .iter()
        .map(|object| object["index"].as_u64().unwrap())
        .collect()
}

#[test]
fn objects_are_listed_with_their_classes_and_outers() {
    let dir = tempfile::tempdir().unwrap();
    let (memory, game, layout) = mounted();
    write_mount(dir.path(), &memory);
    let file = dir.path().join("layout.json");
    std::fs::write(&file, layout.to_string()).unwrap();
    let (ok, report) = list(dir.path(), dir.path(), &file, &[]);
    assert!(ok, "{report}");
    assert_eq!(
        (&report["ok"], &report["provider"], &report["pid"]),
        (&json!(true), &json!("dma"), &json!(1234))
    );
    assert_eq!(report["warning"], Value::Null);
    assert!(report.get("process_start_time").is_some());

    let result = &report["result"];
    let count = memory.objects.len();
    assert_eq!(indexes(&report), (0..count as u64).collect::<Vec<_>>());
    assert_eq!(result["objects_scanned"], count);
    assert_eq!(result["next_offset"], Value::Null);
    assert_eq!(result["complete"], true);
    assert_eq!(
        (&result["gaps"], &result["gap_count"]),
        (&json!([]), &json!(0))
    );
    let hex = |address: u64| json!(format!("0x{address:x}"));
    for (object, address) in result["objects"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&memory.objects)
    {
        assert_eq!(object["address"], hex(*address));
    }
    let at = |address: u64| memory.objects.iter().position(|at| *at == address).unwrap();
    assert_eq!(
        result["objects"][at(game.hero)],
        json!({
            "address": hex(game.hero),
            "index": at(game.hero),
            "name": "Hero",
            "class": {"address": hex(game.actor_class), "name": "Actor"},
            "outer": {
                "address": hex(game.level),
                "index": at(game.level),
                "name": "Main",
                // After the classes of classes and of worlds.
                "class": {"address": hex(memory.objects[2]), "name": "Level"},
            },
        })
    );
    assert_eq!(result["objects"][at(game.world)]["name"], "Arena");
    assert_eq!(result["objects"][at(game.world)]["outer"], Value::Null);
}

/// The objects are the classes Class, World, Level and Actor, then Arena, Main, Hero and Rivalin.
#[test]
fn listed_objects_are_filtered_and_paged_the_same_in_every_layout() {
    let home = tempfile::tempdir().unwrap();
    let (memory, game, layout) = mounted();
    let flat = home.path().join("flat");
    write_mount(&flat, &memory);
    let flat_layout = home.path().join("flat.json");
    std::fs::write(&flat_layout, layout.to_string()).unwrap();

    let (mut memory, _, layout) = mounted();
    memory.chunk(3);
    memory.pool(32);
    let parts = home.path().join("parts");
    write_mount(&parts, &memory);
    let parts_layout = home.path().join("parts.json");
    let layout = pooled(chunked(layout, 3), 32);
    std::fs::write(&parts_layout, layout.to_string()).unwrap();

    let hex = |address: u64| format!("0x{address:x}");
    let [world, level, hero] = [game.world, game.level, game.hero].map(hex);
    let decimal = game.hero.to_string();
    let none = Value::Null;
    for (args, expected, next) in [
        (&[][..], &[0, 1, 2, 3, 4, 5, 6, 7][..], none.clone()),
        (&["--name", "ER"], &[6], none.clone()),
        (&["--class", "actor"], &[6, 7], none.clone()),
        (&["--class", "Act"], &[], none.clone()),
        (&["--package", "arena"], &[5, 6, 7], none.clone()),
        (&["--package", "Main"], &[], none.clone()),
        (&["--outer", "0"], &[0, 1, 2, 3, 4], none.clone()),
        (&["--outer", &world], &[5], none.clone()),
        (&["--outer", &level], &[6, 7], none.clone()),
        (&["--address", &hero], &[6], none.clone()),
        (&["--address", &decimal], &[6], none.clone()),
        (&["--index", "4"], &[4], none.clone()),
        (&["--index", "8"], &[], none.clone()),
        // All of them have to fit.
        (
            &[
                "--name",
                "hero",
                "--class",
                "Actor",
                "--package",
                "Arena",
                "--outer",
                &level,
                "--address",
                &hero,
                "--index",
                "6",
            ],
            &[6],
            none.clone(),
        ),
        (&["--address", &hero, "--index", "7"], &[], none.clone()),
        // An offset is an index, also with a filter.
        (&["--limit", "3"], &[0, 1, 2], json!(3)),
        (&["--offset", "3", "--limit", "3"], &[3, 4, 5], json!(6)),
        (&["--offset", "6", "--limit", "3"], &[6, 7], none.clone()),
        (&["--offset", "8"], &[], none.clone()),
        (&["--class", "Actor", "--limit", "1"], &[6], json!(7)),
        (
            &["--class", "Actor", "--offset", "7", "--limit", "1"],
            &[7],
            none.clone(),
        ),
    ] {
        let (ok, report) = list(home.path(), &flat, &flat_layout, args);
        assert!(ok, "{args:?}: {report}");
        assert_eq!(indexes(&report), expected, "{args:?}");
        assert_eq!(report["result"]["next_offset"], next, "{args:?}");
        assert_eq!(report["result"]["complete"], true, "{args:?}");
        let (ok, other) = list(home.path(), &parts, &parts_layout, args);
        assert!(ok, "{args:?}: {other}");
        assert_eq!(other["result"], report["result"], "{args:?}");
    }
}

#[test]
fn a_listing_with_gaps_has_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let (mut memory, _, layout) = mounted();
    let (table, _) = memory.chunk(3);
    memory.pointer(table, 0);
    write_mount(dir.path(), &memory);
    let file = dir.path().join("layout.json");
    std::fs::write(&file, chunked(layout, 3).to_string()).unwrap();
    let (ok, report) = list(dir.path(), dir.path(), &file, &[]);
    assert!(ok, "{report}");
    assert_eq!(indexes(&report), [3, 4, 5, 6, 7]);
    assert_eq!(report["result"]["complete"], false);
    assert_eq!(report["result"]["gap_count"], 1);
    assert!(report["warning"].as_str().unwrap().contains("`gaps`"));
}

#[test]
fn a_listing_is_checked_before_the_target_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let (memory, _, layout) = mounted();
    write_mount(dir.path(), &memory);
    let [build, other] = ["ab", "cd"].map(|byte| byte.repeat(32));
    let write = |name: &str, layout: &Value| {
        let path = dir.path().join(name);
        std::fs::write(&path, layout.to_string()).unwrap();
        path
    };
    let plain = write("plain.json", &layout);
    let pinned = write(
        "pinned.json",
        &json!({
            "schema": 2,
            "binary_sha256": build,
            "runtime_session": "launch-1",
            "layout": layout,
        }),
    );
    let mut wrong = layout;
    wrong["object"]["outer"] = wrong["object"]["class"].clone();
    let bad = write("bad.json", &wrong);
    let gone = dir.path().join("gone.json");
    // There is no such mount, which only an opened target would notice.
    let none = dir.path().join("none");
    let (sha, session) = ("--layout-binary-sha256", "--layout-runtime-session");
    let pins = [sha, &build, session, "launch-1"];

    let (ok, report) = list(dir.path(), dir.path(), &pinned, &pins);
    assert!(ok, "{report}");
    let (ok, unpinned) = list(dir.path(), dir.path(), &plain, &[]);
    assert!(ok, "{unpinned}");
    assert_eq!(report["result"], unpinned["result"]);

    for (layout, more, code) in [
        (&bad, &[][..], "UnrealLayoutInvalid"),
        (&gone, &[], "FileReadFailed"),
        (&pinned, &[], "UnrealLayoutInvalid"),
        (&pinned, &[sha, &build], "InvalidArgument"),
        (&pinned, &[session, "launch-1"], "InvalidArgument"),
        (
            &pinned,
            &[sha, &other, session, "launch-1"],
            "UnrealLayoutBuildMismatch",
        ),
        (
            &pinned,
            &[sha, &build, session, "launch-2"],
            "UnrealLayoutSessionMismatch",
        ),
        (&plain, &pins, "UnrealLayoutBuildMismatch"),
        (&plain, &["--limit", "0"], "InvalidArgument"),
        (&plain, &["--limit", "1025"], "InvalidArgument"),
        (&plain, &["--offset", "-1"], "InvalidArgument"),
        (&plain, &["--outer", "level"], "InvalidArgument"),
        (&plain, &["--outer", "0x20004"], "InvalidArgument"),
        (&plain, &["--address", "hero"], "InvalidArgument"),
        (&plain, &["--address", "0"], "InvalidArgument"),
        (&plain, &["--address", "0x20004"], "InvalidArgument"),
        (&plain, &["--index", "hero"], "InvalidArgument"),
        (&plain, &["--index", "4294967296"], "InvalidArgument"),
        // With good arguments the target is what is missing.
        (&plain, &["--outer", "0"], "MountUnavailable"),
        (&pinned, &pins, "MountUnavailable"),
    ] {
        let (ok, error) = list(dir.path(), &none, layout, more);
        assert!(!ok, "{more:?}: {error}");
        assert_eq!(error["code"], code, "{more:?}: {error}");
    }

    let plain = plain.to_str().unwrap();
    let args = [
        "mem", "unreal", "list", "--pid", "1234", "--root", "minidump",
    ];
    let (ok, error) = wb(dir.path(), &[&args[..], &["--layout", plain]].concat());
    assert!(!ok);
    assert_eq!(error["code"], "UnrealMinidumpUnsupported");
}
