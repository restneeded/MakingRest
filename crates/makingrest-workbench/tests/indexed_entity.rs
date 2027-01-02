//! `makingrest-wb mem indexed entity` with a synthetic target on a flat MemProcFS mount.

use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

fn entity(
    home: &Path,
    root: &str,
    mount: &Path,
    layout: &Path,
    [index, serial]: [&str; 2],
) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .args(["mem", "indexed", "entity", "--pid", "1234", "--root", root])
        .arg("--dma-root")
        .arg(mount)
        .arg("--layout")
        .arg(layout)
        .args(["--index", index, "--serial", serial])
        .env("MAKINGREST_HOME", home)
        .env("MAKINGREST_WORKBENCH_DIR", home.join("workbench"))
        .env_remove("MAKINGREST_DMA_ROOT")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
    (out.status.success(), value)
}

fn layout() -> Value {
    json!({
        "array_rva": "0x100",
        "module": "game.exe",
        "stride": "0x20",
        "max_entities": 4,
        "serial_offset": 8,
        "value_offset": "0x10",
        "value_len": 4,
    })
}

#[test]
fn an_entity_is_read_by_a_layout_file() {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid").join("1234");
    std::fs::create_dir_all(&pid).unwrap();
    let mut memory = vec![0; 0x1_1000];
    memory[0x1_0128..0x1_012c].copy_from_slice(&7u32.to_le_bytes());
    memory[0x1_0130..0x1_0134].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    std::fs::write(pid.join("memory.pmem"), memory).unwrap();
    std::fs::write(pid.join("maps.txt"), "0x10000 0x1000 rw private\n").unwrap();
    let module = "game.exe 0x10000 0x1000 C:\\games\\game.exe\n";
    std::fs::write(pid.join("modules.txt"), module).unwrap();
    let file = dir.path().join("layout.json");
    std::fs::write(&file, layout().to_string()).unwrap();

    let (ok, report) = entity(dir.path(), "dma", dir.path(), &file, ["1", "7"]);
    assert!(ok, "{report}");
    assert_eq!(
        (&report["provider"], &report["pid"]),
        (&json!("dma"), &json!(1234))
    );
    assert_eq!(
        report["result"],
        json!({ "index": 1, "serial": 7, "address": "0x10120", "bytes": "deadbeef" })
    );

    let (ok, error) = entity(dir.path(), "dma", dir.path(), &file, ["1", "6"]);
    assert!(!ok);
    assert_eq!(error["code"], "StaleSerial", "{error}");
}

#[test]
fn arguments_are_checked_before_the_target_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, field: &str, value: Value| {
        let mut layout = layout();
        layout[field] = value;
        let file = dir.path().join(name);
        std::fs::write(&file, layout.to_string()).unwrap();
        file
    };
    let good = write("good.json", "stride", json!("0x20"));
    let wide = write("wide.json", "stride", json!("0x8000000000000000"));
    let outside = write("outside.json", "value_offset", json!("0xffffffffffffffff"));
    let gone = dir.path().join("gone.json");
    // There is no such mount, which only an opened target would notice.
    let mount = dir.path().join("none");
    for (layout, entry, root, code) in [
        (&good, ["4", "7"], "dma", "InvalidArgument"),
        (&good, ["1", "0"], "dma", "InvalidArgument"),
        (&wide, ["2", "7"], "dma", "InvalidArgument"),
        (&outside, ["1", "7"], "dma", "IndexedLayoutInvalid"),
        (&gone, ["1", "7"], "dma", "FileReadFailed"),
        (&good, ["1", "7"], "minidump", "IndexedMinidumpUnsupported"),
        (&good, ["1", "7"], "dma", "MountUnavailable"),
    ] {
        let (ok, error) = entity(dir.path(), root, &mount, layout, entry);
        assert!(!ok);
        assert_eq!(error["code"], code, "{entry:?}: {error}");
    }
}
