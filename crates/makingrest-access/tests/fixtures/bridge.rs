//! A fake memory bridge. It serves 64 bytes at 0x1000 and misbehaves as `mode` says. While
//! it runs it holds a lock on the given file, so a test can tell when it has ended. It
//! writes each request it gets to that file.

use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, Write};
use std::time::Duration;

const BASE: u64 = 0x1000;

pub fn run(mode: &str, lock: Option<&str>) {
    let mut lock = lock.map(|path| {
        let file = File::options().write(true).open(path).unwrap();
        file.lock().unwrap();
        file
    });
    let mut memory: Vec<u8> = match mode {
        "blank" => vec![0; 64],
        "image" => image(),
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
            ("exit", _) => return,
            ("banner", _) => println!("bridge ready"),
            ("endless", _) => {
                // The other side stops reading at its limit and closes the pipe.
                while std::io::stdout().write_all(&[b' '; 1024]).is_ok() {}
                hang();
            }
            _ => {
                let version = if mode == "old-version" { 1 } else { 2 };
                let id = message["id"].as_u64().unwrap() + u64::from(mode == "wrong-id");
                let response = answer(mode, op, request, &mut memory);
                println!(
                    "{}",
                    json!({"version": version, "id": id, "response": response})
                );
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
    let mut item = if op == "modules" {
        json!({"name": "game.exe", "base": BASE, "size": 64, "path": "C:\\game\\game.exe"})
    } else {
        json!({"base": BASE, "size": 64, "protection": "rw", "state": "commit", "kind": "image"})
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
