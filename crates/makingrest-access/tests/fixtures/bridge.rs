//! A fake memory bridge. It serves 64 bytes at 0x1000 and misbehaves as `mode` says. While
//! it runs it holds a lock on the given file, so a test can tell when it has ended. It
//! writes each request it gets to that file.

use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, Write};
use std::time::Duration;

const BASE: u64 = 0x1000;
/// How much the `large` modes serve instead of 64 bytes.
const LARGE: usize = 10_000;
/// The managed object of the `managed` modes, which has its one field at 0x10.
const OBJECT: u64 = BASE + 0x1_0000;

pub fn run(mode: &str, lock: Option<&str>) {
    let mut lock = lock.map(|path| {
        let file = File::options().write(true).open(path).unwrap();
        file.lock().unwrap();
        file
    });
    let mut memory: Vec<u8> = match mode {
        "blank" => vec![0; 64],
        "image" => image(),
        "managed" | "managed-exits" => managed(),
        _ if mode.starts_with("scene") => scene(mode),
        "large" | "large-gap" => (0..LARGE).map(|i| (i % 251) as u8).collect(),
        _ => (0..64).collect(),
    };
    for line in std::io::stdin().lock().lines() {
        let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let request = &message["request"];
        let op = request["op"].as_str().unwrap();
        if let Some(file) = &mut lock {
            writeln!(file, "{op}").unwrap();
        }
        match (mode, op) {
            ("hang-hello", _) | ("hang-read", "read") => hang(),
            ("exit", _) | ("exit-read", "read") => return,
            ("banner", _) => println!("bridge ready"),
            ("endless", _) => {
                // The other side stops reading at its limit and closes the pipe.
                while std::io::stdout().write_all(&[b' '; 1024]).is_ok() {}
                hang();
            }
            _ => {
                let mut ends = false;
                let version = if mode == "old-version" { 1 } else { 2 };
                let id = message["id"].as_u64().unwrap() + u64::from(mode == "wrong-id");
                let response = answer(mode, op, request, &mut memory);
                // After the first read of the entity's position, it moves or all memory is gone.
                if op == "read" && request["address"] == BASE + 0x130 {
                    match mode {
                        "scene" => {}
                        "scene-ends" => memory.clear(),
                        _ if mode.starts_with("scene") => {
                            memory[0x130..0x134].copy_from_slice(&0f32.to_le_bytes());
                            // The entity that is not in memory leaves the list.
                            if mode == "scene-tears" {
                                memory[0x88..0x90].fill(0);
                            }
                        }
                        _ => {}
                    }
                }
                // The field of the managed object counts its reads.
                if op == "read"
                    && mode.starts_with("managed")
                    && request["address"] == OBJECT + 0x10
                {
                    memory[0x1_0010] += 1;
                    ends = mode == "managed-exits";
                }
                println!(
                    "{}",
                    json!({"version": version, "id": id, "response": response})
                );
                if ends {
                    return;
                }
            }
        }
    }
    if mode == "stubborn" {
        hang();
    }
    drop(lock);
}

/// The start of a PE executable, with its PE header at 64.
fn image() -> Vec<u8> {
    let mut image = vec![0; 128];
    image[..2].copy_from_slice(b"MZ");
    image[60] = 64;
    image[64..68].copy_from_slice(b"PE\0\0");
    image[68..88].fill(7);
    image
}

/// The image with a perspective camera at 0x140, a pointer at 0x60 to an entity list, and two
/// entities. The first has its position at 0x30, and the second is not in memory. The `healthy`
/// and `hidden` scenes have only the first, which is behind the camera when it is hidden.
fn scene(mode: &str) -> Vec<u8> {
    let mut memory = image();
    memory.resize(0x200, 0);
    let mut put = |at: usize, bytes: &[u8]| memory[at..at + bytes.len()].copy_from_slice(bytes);
    for element in [0, 5, 10, 14] {
        put(0x140 + element * 4, &1f32.to_le_bytes());
    }
    put(0x60, &(BASE + 0x80).to_le_bytes());
    put(0x80, &(BASE + 0x100).to_le_bytes());
    if !matches!(mode, "scene-healthy" | "scene-hidden") {
        put(0x88, &0x9000u64.to_le_bytes());
    }
    let depth = if mode == "scene-hidden" { -2.0 } else { 2.0 };
    for (axis, value) in [1f32, 1.0, depth].into_iter().enumerate() {
        put(0x130 + axis * 4, &value.to_le_bytes());
    }
    memory
}

/// An object of a class `Unit` without a parent, whose field `health` is an `int`.
fn managed() -> Vec<u8> {
    let mut memory = vec![0; 0x1_0800];
    let [class, names, field, ty] = [0x100, 0x280, 0x2c0, 0x300].map(|at| OBJECT + at);
    let mut put = |at: u64, bytes: &[u8]| {
        let at = (at - BASE) as usize;
        memory[at..at + bytes.len()].copy_from_slice(bytes);
    };
    for (at, pointer) in [
        (OBJECT, class),
        (class + 0x10, names),
        (class + 0x18, names + 0x10),
        (class + 0x80, field),
        (field, names + 0x20),
        (field + 8, ty),
        (field + 0x10, class),
    ] {
        put(at, &pointer.to_le_bytes());
    }
    put(class + 0x11a, &1u16.to_le_bytes());
    put(names, b"Unit\0");
    put(names + 0x10, b"Game\0");
    put(names + 0x20, b"health\0");
    put(field + 0x18, &0x10i32.to_le_bytes());
    put(ty + 8, &(0x08u32 << 16).to_le_bytes());
    memory
}

/// Long enough to fail a test, short enough not to stay behind for good.
fn hang() {
    std::thread::sleep(Duration::from_secs(60));
}

fn answer(mode: &str, op: &str, request: &Value, memory: &mut [u8]) -> Value {
    let failed = json!({"result": "error", "kind": "failed", "message": "not mapped"});
    if op == "hello" {
        return match mode {
            "refuse" => failed,
            _ => json!({
                "result": "ready",
                "writable": mode != "read-only",
                "modules": !matches!(mode, "no-lists" | "regions-only"),
                "regions": !matches!(mode, "no-lists" | "modules-only"),
            }),
        };
    }
    if op == "modules" || op == "regions" {
        return list(mode, op);
    }
    if op == "read_batch" {
        let mut data = String::new();
        for read in request["reads"].as_array().unwrap() {
            let one = answer(mode, "read", read, memory);
            let Some(bytes) = one["data"].as_str() else {
                return one;
            };
            data.push_str(bytes);
        }
        return json!({"result": "data", "data": data});
    }
    // The bridge and its driver service run, but reads of the target do not work.
    if mode == "service-only" {
        return failed;
    }
    let data: Vec<u8> = request["data"]
        .as_str()
        .unwrap_or_default()
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let len = request["len"].as_u64().map_or(data.len(), |n| n as usize);
    let done = if mode == "short" { len - 1 } else { len };
    let start = request["address"].as_u64().unwrap().checked_sub(BASE);
    let Some(target) = start.and_then(|start| memory.get_mut(start as usize..)?.get_mut(..len))
    else {
        return failed;
    };
    // One byte in the middle cannot be read.
    let start = start.unwrap() as usize;
    if mode == "large-gap" && (start..start + len).contains(&(LARGE / 2)) {
        return failed;
    }
    if op == "write" {
        target[..done].copy_from_slice(&data[..done]);
        return json!({"result": "written", "len": done});
    }
    let hex: String = target[..done].iter().map(|b| format!("{b:02x}")).collect();
    json!({"result": "data", "data": hex})
}

/// The module or region list. Being asked for one it did not offer ends the fake.
fn list(mode: &str, op: &str) -> Value {
    let offered = match mode {
        "no-lists" => false,
        "modules-only" => op == "modules",
        "regions-only" => op == "regions",
        _ => true,
    };
    assert!(offered, "asked for {op}");
    let size = match mode {
        "large" | "large-gap" => LARGE,
        _ if mode.starts_with("scene") => 0x200,
        _ => 64,
    };
    let mut item = if op == "modules" {
        json!({"name": "game.exe", "base": BASE, "size": size, "path": "C:\\game\\game.exe"})
    } else {
        json!({"base": BASE, "size": size, "protection": "rw", "state": "commit", "kind": "image"})
    };
    let count = match mode {
        "list-fails" => {
            return json!({"result": "error", "kind": "failed", "message": "process ended"});
        }
        "list-unsupported" => {
            return json!({"result": "error", "kind": "unsupported", "message": "not here"});
        }
        "list-empty" => 0,
        "list-bad" => {
            item["size"] = json!(0);
            1
        }
        "list-huge" => 1000,
        _ => 1,
    };
    let items = vec![item; count];
    json!({"result": op, op: items})
}
