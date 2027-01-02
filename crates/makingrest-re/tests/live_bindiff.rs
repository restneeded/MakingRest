//! Live check of `re_binary_diff` against the bundled Zword, on two small synthetic builds.

use makingrest_re::{DirectAnalysis, ReConfig, ReToolkit, diff_all};
use serde_json::{Value, json};
use std::path::Path;

const BASE: u64 = 0x1_4000_0000;

fn put32(out: &mut Vec<u8>, values: &[u32]) {
    for value in values {
        out.extend(value.to_le_bytes());
    }
}

/// An x86-64 DLL with one exported function for each named body, and unwind data for all.
fn dll(functions: &[(Option<String>, Vec<u8>)], stamp: u32) -> Vec<u8> {
    let (mut text, mut pdata, mut named) = (Vec::new(), Vec::new(), Vec::new());
    for (name, code) in functions {
        text.resize(text.len().next_multiple_of(16), 0xcc);
        let start = 0x1000 + text.len() as u32;
        text.extend(code);
        put32(&mut pdata, &[start, 0x1000 + text.len() as u32, 0x8000]);
        if let Some(name) = name {
            named.push((name.as_str(), start));
        }
    }
    named.sort();
    let mut xdata = vec![0u8; 16];
    xdata[0] = 1;

    let count = named.len() as u32;
    let (functions_at, names_at) = (0x9000 + 40, 0x9000 + 40 + 4 * count);
    let ordinals_at = names_at + 4 * count;
    let strings_at = ordinals_at + 2 * count;
    let mut strings = b"fixture.dll\0".to_vec();
    let mut edata = Vec::new();
    put32(
        &mut edata,
        &[
            0,
            0,
            0,
            strings_at,
            1,
            count,
            count,
            functions_at,
            names_at,
            ordinals_at,
        ],
    );
    named.iter().for_each(|(_, rva)| put32(&mut edata, &[*rva]));
    for (name, _) in &named {
        put32(&mut edata, &[strings_at + strings.len() as u32]);
        strings.extend(name.as_bytes());
        strings.push(0);
    }
    (0..count as u16).for_each(|i| edata.extend(i.to_le_bytes()));
    edata.extend(strings);

    let sections: [(&[u8; 8], u32, &[u8], u32); 4] = [
        (b".text\0\0\0", 0x1000, &text, 0x6000_0020),
        (b".pdata\0\0", 0x7000, &pdata, 0x4000_0040),
        (b".xdata\0\0", 0x8000, &xdata, 0x4000_0040),
        (b".edata\0\0", 0x9000, &edata, 0x4000_0040),
    ];
    let aligned = |bytes: &[u8]| bytes.len().next_multiple_of(512) as u32;
    let mut out = b"MZ".to_vec();
    out.resize(60, 0);
    put32(&mut out, &[64]);
    out.extend(b"PE\0\0");
    // x86-64, four sections; then an optional header of 240 bytes, and the DLL flags.
    put32(&mut out, &[0x0004_8664, stamp, 0, 0, 0x2022_00f0]);
    put32(
        &mut out,
        &[0x000e_020b, aligned(&text), 0, 0, 0x1000, 0x1000],
    );
    out.extend(BASE.to_le_bytes());
    put32(
        &mut out,
        &[0x1000, 0x200, 6, 0, 6, 0, 0xb000, 0x400, 0, 0x8160_0003],
    );
    for size in [0x10_0000u64, 0x1000, 0x10_0000, 0x1000] {
        out.extend(size.to_le_bytes());
    }
    put32(&mut out, &[0, 16]);
    let mut directories = [0u32; 32];
    directories[..2].copy_from_slice(&[0x9000, edata.len() as u32]);
    directories[6..8].copy_from_slice(&[0x7000, pdata.len() as u32]);
    put32(&mut out, &directories);
    let mut raw = 0x400;
    for (name, rva, data, flags) in sections {
        out.extend(name);
        let size = aligned(data);
        put32(
            &mut out,
            &[data.len() as u32, rva, size, raw, 0, 0, 0, flags],
        );
        raw += size;
    }
    out.resize(0x400, 0);
    for (_, _, data, _) in sections {
        out.extend(data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out
}

/// Arithmetic that differs for each seed, with `extra` in the middle.
fn body(seed: u32, extra: &[u8]) -> Vec<u8> {
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0x89, 0xc8, 0x69, 0xc0];
    put32(&mut code, &[seed * 7919 + 3]);
    code.push(0x05);
    put32(&mut code, &[seed * 104_729 + 11]);
    code.extend(extra);
    code.push(0x35);
    put32(&mut code, &[seed * 31_337 + 5]);
    code.extend([0x48, 0x83, 0xc4, 0x28, 0xc3]);
    code
}

fn builds() -> (Vec<u8>, Vec<u8>) {
    let named = |name: &str, code| (Some(name.to_string()), code);
    let twin = || {
        (
            None,
            vec![0x89, 0xc8, 0x83, 0xc0, 0x07, 0x83, 0xf0, 0x55, 0xc3],
        )
    };
    let keep: Vec<_> = (0..40)
        .map(|i| named(&format!("Keep{i:02}"), body(i + 1, &[])))
        .collect();
    let mut old = keep.clone();
    old.extend([
        named("Damage", body(100, &[])),
        named("OldTick", body(101, &[])),
        named("Removed", body(102, &[])),
        twin(),
        twin(),
        twin(),
    ]);
    let mut new = keep;
    new.extend([
        named(
            "Damage",
            body(100, &[0x85, 0xc9, 0x74, 0x05, 0x2d, 0x10, 0, 0, 0]),
        ),
        named("NewTick", body(101, &[])),
        named(
            "Added",
            vec![
                0x0f, 0xaf, 0xc9, 0x0f, 0xaf, 0xca, 0x89, 0xc8, 0x99, 0xf7, 0xf9, 0x03, 0xc2, 0xc3,
            ],
        ),
        twin(),
        twin(),
    ]);
    (dll(&old, 1), dll(&new, 2))
}

fn kit(dir: &Path, cap: usize) -> ReToolkit {
    let mut cfg = ReConfig::new(dir.join("scratch"));
    cfg.cache_dir = dir.join("cache");
    cfg.max_output_bytes = cap;
    ReToolkit::new(cfg)
}

fn ask(kit: &ReToolkit, dir: &Path, extra: Value) -> Result<Value, String> {
    let mut args = json!({"old_path": "old.dll", "new_path": "new.dll"});
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    let out = kit.call("re_binary_diff", &args, dir, &|| false);
    if out.ok {
        Ok(serde_json::from_str::<Value>(&out.content).unwrap()["result"].clone())
    } else {
        Err(out.content)
    }
}

#[test]
#[ignore = "needs the bundled Zword MCP server"]
fn two_builds_are_compared_in_every_view() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (old, new) = builds();
    std::fs::write(dir.join("old.dll"), &old).unwrap();
    std::fs::write(dir.join("new.dll"), &new).unwrap();
    std::fs::write(dir.join("cut.dll"), &new[..0x300]).unwrap();
    std::fs::write(dir.join("words.txt"), "only words\n".repeat(30)).unwrap();
    let mut other = new.clone();
    other[68..70].copy_from_slice(&0xaa64u16.to_le_bytes());
    std::fs::write(dir.join("arm.dll"), &other).unwrap();
    let kit = kit(dir, 256 * 1024);
    let view = |name: &str| ask(&kit, dir, json!({"view": name})).unwrap();

    let summary = view("summary");
    assert_eq!(summary["status"], "partial", "{summary}");
    assert!(!summary["partial"].as_array().unwrap().is_empty());
    assert!(summary["inferred"].is_array() && summary["observed"].is_string());
    assert_eq!(summary["analysis"], "static");
    assert_eq!(summary["most_changed"][0]["old"]["name"], "Damage");

    let changed = view("changed");
    assert_eq!(changed["total"], 1, "{changed}");
    let damage = &changed["rows"][0];
    assert_eq!(damage["old"]["rva"], "0x1500");
    assert!(damage["similarity"].as_u64().unwrap() < 1000);

    // The renamed function is matched by its code, and every page boundary holds.
    let (mut offset, mut names) = (0, Vec::new());
    loop {
        let page = ask(
            &kit,
            dir,
            json!({"view": "identical", "offset": offset, "limit": 20}),
        )
        .unwrap();
        for row in page["rows"].as_array().unwrap() {
            let name = |side: &str| row[side]["name"].as_str().unwrap().to_string();
            if name("old") == "OldTick" {
                assert_eq!(row["basis"], "exact_code");
            }
            names.push((name("old"), name("new")));
        }
        match page["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert_eq!(names.len(), 41);
    assert!(names.contains(&("OldTick".into(), "NewTick".into())));
    names.sort();
    names.dedup();
    assert_eq!(names.len(), 41);

    let engine = DirectAnalysis::from_config(&ReConfig::new(dir.join("reconcile-scratch")));
    let old_id = makingrest_wbcore::BinaryId::of_bytes(&old).0;
    let new_id = makingrest_wbcore::BinaryId::of_bytes(&new).0;
    let partial = diff_all(
        &engine,
        (&dir.join("old.dll"), &old_id),
        (&dir.join("new.dll"), &new_id),
        &|| false,
    )
    .unwrap_err();
    // Zword reports partial executable-byte discovery even though all matched rows page through.
    assert_eq!(partial.code, "BinaryDiffPartial");

    assert_eq!(view("added")["rows"][0]["name"], "Added");
    assert_eq!(view("removed")["rows"][0]["name"], "Removed");
    let group = view("unmatched")["rows"][0].clone();
    assert_eq!(group["old"].as_array().unwrap().len(), 3);
    assert_eq!(group["new"].as_array().unwrap().len(), 2);

    // A name, an RVA inside the function, and a row's ID all name the same pair.
    for function in [
        &json!("Damage"),
        &json!("0x1504"),
        &damage["old"]["id"],
        &damage["new"]["id"],
    ] {
        let pair = ask(&kit, dir, json!({"view": "pair", "function": function})).unwrap();
        assert_eq!(pair["pair"]["old"]["id"], damage["old"]["id"], "{function}");
        assert_eq!(pair["pair"]["new"]["id"], damage["new"]["id"], "{function}");
        assert!(pair["pseudocode_diff"].is_object(), "{pair}");
    }

    let twin = &group["old"][0]["id"];
    for (extra, code) in [
        (json!({"view": "pair", "function": "Nobody"}), "NotFound"),
        (
            json!({"view": "pair", "function": "Added", "side": "new"}),
            "NotFound",
        ),
        (json!({"view": "pair", "function": twin}), "Ambiguous"),
        (json!({"new_path": "none.dll"}), "NotFound"),
        (json!({"new_path": "cut.dll"}), "CorruptTarget"),
        (json!({"new_path": "words.txt"}), "UnsupportedTarget"),
        (json!({"new_path": "arm.dll"}), "WrongBinary"),
        (json!({"new_sha256": "0000000000000000"}), "WrongBinary"),
    ] {
        let error = ask(&kit, dir, extra.clone()).unwrap_err();
        assert_eq!(
            makingrest_re::classify(&error).code,
            code,
            "{extra}: {error}"
        );
    }

    // A rebuilt file is hashed again, so an old ID no longer fits it.
    std::fs::write(dir.join("new.dll"), &old).unwrap();
    let error = ask(
        &kit,
        dir,
        json!({"view": "pair", "function": damage["new"]["id"]}),
    )
    .unwrap_err();
    assert_eq!(
        makingrest_re::classify(&error).code,
        "WrongBinary",
        "{error}"
    );
}
