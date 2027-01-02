//! Roblox runtime CLI reads from a synthetic flat MemProcFS mount.

use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const BASE: usize = 0x1_0000;
const PLAYER: usize = BASE + 0x1000;
const CHARACTER: usize = BASE + 0x2000;
const HUMANOID: usize = BASE + 0x3000;
const ROOT_PART: usize = BASE + 0x4000;
const DATA_MODEL: usize = BASE + 0x5000;
const CAMERA: usize = BASE + 0x6000;
const PARENT: usize = 0x100;
const CLASS: usize = 0x108;
const CFRAME: usize = 0x200;

fn put(memory: &mut [u8], address: usize, value: &[u8]) {
    memory[address..address + value.len()].copy_from_slice(value);
}

fn layout() -> Value {
    json!({
        "module": "game.exe",
        "data_model_rva": DATA_MODEL - BASE,
        "local_player_rva": 8,
        "current_camera_rva": 0x10,
        "generation_rva": 0,
        "character_offset": 0,
        "humanoid_offset": 0,
        "root_part_offset": 0,
        "parent_offset": PARENT,
        "class_offset": CLASS,
        "cframe_offset": CFRAME,
    })
}

fn run(home: &Path, mount: &Path, file: &Path, root: &str, query: &str) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .args(["mem", "roblox", query, "--pid", "1234", "--root", root])
        .arg("--dma-root")
        .arg(mount)
        .arg("--layout")
        .arg(file)
        .env("MAKINGREST_HOME", home)
        .env("MAKINGREST_WORKBENCH_DIR", home.join("workbench"))
        .env_remove("MAKINGREST_DMA_ROOT")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"));
    (out.status.success(), value)
}

#[test]
fn a_character_and_current_camera_are_read_by_a_layout_file() {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid").join("1234");
    std::fs::create_dir_all(&pid).unwrap();
    let mut memory = vec![0; BASE + 0x1_0000];
    put(&mut memory, BASE, &7u64.to_le_bytes());
    put(&mut memory, BASE + 8, &PLAYER.to_le_bytes());
    put(&mut memory, BASE + 0x10, &CAMERA.to_le_bytes());
    put(&mut memory, PLAYER, &CHARACTER.to_le_bytes());
    put(&mut memory, CHARACTER, &HUMANOID.to_le_bytes());
    put(&mut memory, HUMANOID, &ROOT_PART.to_le_bytes());
    put(&mut memory, CHARACTER + PARENT, &DATA_MODEL.to_le_bytes());
    put(&mut memory, ROOT_PART + PARENT, &CHARACTER.to_le_bytes());
    put(&mut memory, CHARACTER + CLASS, &15u32.to_le_bytes());
    for n in 0..16 {
        let value = (n + 1) as f32;
        put(
            &mut memory,
            ROOT_PART + CFRAME + n * 4,
            &value.to_le_bytes(),
        );
        put(&mut memory, CAMERA + CFRAME + n * 4, &value.to_le_bytes());
    }
    std::fs::write(pid.join("memory.pmem"), memory).unwrap();
    std::fs::write(pid.join("maps.txt"), "0x10000 0x10000 rw private\n").unwrap();
    std::fs::write(
        pid.join("modules.txt"),
        "game.exe 0x10000 0x10000 C:\\games\\game.exe\n",
    )
    .unwrap();
    let file = dir.path().join("layout.json");
    std::fs::write(&file, layout().to_string()).unwrap();

    let (ok, report) = run(dir.path(), dir.path(), &file, "dma", "character");
    assert!(ok, "{report}");
    assert_eq!(report["result"]["rig"], "R15");
    assert_eq!(report["result"]["generation"], 7);
    assert_eq!(report["result"]["matrix"][15], 16.0);

    let (ok, report) = run(dir.path(), dir.path(), &file, "dma", "camera");
    assert!(ok, "{report}");
    assert_eq!(report["result"]["generation"], 7);
    assert_eq!(report["result"]["matrix"][0], 1.0);
}

#[test]
fn bad_layouts_and_minidumps_are_refused_before_the_target_is_opened() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("layout.json");
    let mut bad = layout();
    bad["module"] = json!("");
    std::fs::write(&file, bad.to_string()).unwrap();
    let missing = dir.path().join("none");
    let (ok, error) = run(dir.path(), &missing, &file, "dma", "character");
    assert!(!ok);
    assert_eq!(error["code"], "RobloxLayoutInvalid", "{error}");

    std::fs::write(&file, layout().to_string()).unwrap();
    let (ok, error) = run(dir.path(), &missing, &file, "minidump", "camera");
    assert!(!ok);
    assert_eq!(error["code"], "RobloxMinidumpUnsupported", "{error}");
}
