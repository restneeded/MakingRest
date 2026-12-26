//! Checks the native `mrscan` prototype against the parsers MakingRest already has: `PeFile`
//! for the tables and Capstone for the code. It needs a built `mrscan` and a binary to read:
//!
//! ```text
//! MAKINGREST_MRSCAN=target/mrscan/mrscan.exe MAKINGREST_MRSCAN_BINARY=<x64 .dll or .exe> \
//!   cargo test -p makingrest-static --test live_mrscan -- --ignored --nocapture
//! ```

use makingrest_static::PeFile;
use makingrest_static::disasm::disasm;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

/// Functions compared, spread over the whole image.
const SAMPLE: usize = 400;

fn setting(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")))
}

fn mrscan(args: &[&str]) -> Value {
    let binary = setting("MAKINGREST_MRSCAN_BINARY");
    let output = Command::new(setting("MAKINGREST_MRSCAN"))
        .arg(args[0])
        .arg(binary)
        .args(&args[1..])
        .output()
        .expect("mrscan runs");
    assert!(
        output.status.success(),
        "mrscan {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("mrscan prints JSON")
}

fn text(v: &Value) -> String {
    v.as_str().expect("text").to_string()
}

/// `(dll, functions)` for the imports of one kind.
fn imports(all: &Value, delayed: bool) -> Vec<(String, Vec<String>)> {
    all["imports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["delayed"] == delayed)
        .map(|d| {
            let names = d["functions"].as_array().unwrap();
            (
                text(&d["dll"]),
                names.iter().map(|f| text(&f["name"])).collect(),
            )
        })
        .collect()
}

#[test]
#[ignore = "needs a built mrscan and a game binary"]
fn tables_agree_with_the_rust_parser() {
    let pe = PeFile::open(&setting("MAKINGREST_MRSCAN_BINARY")).unwrap();

    let info = mrscan(&["info"]);
    assert_eq!(info["image_base"].as_u64(), Some(pe.image_base));
    assert_eq!(info["entry_rva"].as_u64(), Some(pe.entry_rva as u64));
    assert_eq!(info["size_of_image"].as_u64(), Some(pe.size_of_image));
    assert_eq!(info["file_size"].as_u64(), Some(pe.image_len()));
    let sections: Vec<(String, u64, u64)> = info["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                text(&s["name"]),
                s["rva"].as_u64().unwrap(),
                s["raw_size"].as_u64().unwrap(),
            )
        })
        .collect();
    let expected: Vec<(String, u64, u64)> = pe
        .sections
        .iter()
        .map(|s| (s.name.clone(), s.rva, s.raw_size))
        .collect();
    assert_eq!(sections, expected);

    // `PeFile` stops at its list cap, and leaves the ordinal base out.
    let exports: Vec<(u64, Option<String>)> = mrscan(&["exports"])["exports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["rva"].as_u64().unwrap(),
                e["forwarder"].as_str().map(str::to_string),
            )
        })
        .collect();
    let known = pe.export_details();
    assert!(exports.len() >= known.len());
    for (ours, theirs) in exports.iter().zip(&known) {
        assert_eq!(ours, &(theirs.rva as u64, theirs.forwarder.clone()));
    }

    let ours = mrscan(&["imports"]);
    assert_eq!(imports(&ours, false), pe.imports());
    // `PeFile` reads x64 delay-load names as 4-byte entries, so it finds only the first of each
    // DLL. Compare that one.
    let firsts = |dlls: Vec<(String, Vec<String>)>| -> Vec<(String, Option<String>)> {
        dlls.into_iter()
            .map(|(dll, names)| (dll, names.into_iter().find(|n| !n.starts_with(['#', '?']))))
            .collect()
    };
    let named = |dlls: Vec<(String, Option<String>)>| -> Vec<(String, Option<String>)> {
        dlls.into_iter()
            .filter(|(_, name)| name.is_some())
            .collect()
    };
    let (ours_first, known_first) = (
        named(firsts(imports(&ours, true))),
        named(firsts(pe.delayed_imports())),
    );
    assert_eq!(ours_first, known_first);
    println!(
        "{} exports, {} imported DLLs, {} sections agree",
        exports.len(),
        ours["imports"].as_array().unwrap().len(),
        sections.len()
    );
}

/// The numbers in an operand list, and the list with each replaced by `#`. Capstone and mrscan
/// may show the same bits as `-1` or `0xffffffff`.
fn shape(operands: &str) -> (String, Vec<u64>) {
    let (mut out, mut numbers) = (String::new(), Vec::new());
    let chars: Vec<char> = operands.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let after_word = i > 0 && chars[i - 1].is_alphanumeric();
        if !chars[i].is_ascii_digit() || after_word {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        let value = match word.strip_prefix("0x") {
            Some(hex) => u64::from_str_radix(hex, 16).unwrap(),
            None => word.parse().unwrap(),
        };
        let negative = out.ends_with('-');
        if negative {
            out.pop();
        }
        numbers.push(if negative {
            value.wrapping_neg()
        } else {
            value
        });
        out.push('#');
    }
    (out, numbers)
}

/// Whether two numbers have the same bits at some operand width, with the rest sign-extended.
fn same_bits(a: u64, b: u64) -> bool {
    let narrow = |v: u64, bits: u32| {
        let high = v >> (bits - 1);
        high == 0 || high == u64::MAX >> (bits - 1) || v >> bits == 0
    };
    a == b
        || [8u32, 16, 32]
            .iter()
            .any(|&bits| narrow(a, bits) && narrow(b, bits) && (a ^ b) & ((1 << bits) - 1) == 0)
}

fn same_operands(a: &str, b: &str) -> bool {
    let ((a, x), (b, y)) = (shape(a), shape(b));
    a == b && x.len() == y.len() && x.iter().zip(&y).all(|(x, y)| same_bits(*x, *y))
}

#[test]
#[ignore = "needs a built mrscan and a game binary"]
fn listings_agree_with_capstone() {
    let pe = PeFile::open(&setting("MAKINGREST_MRSCAN_BINARY")).unwrap();
    let (table, size) = pe.directory(3).expect("an exception table");
    let raw = pe.read_at_rva(table, size as usize).unwrap();
    let starts: Vec<u32> = raw
        .as_chunks::<12>()
        .0
        .iter()
        .map(|e| u32::from_le_bytes(e[..4].try_into().unwrap()))
        .filter(|start| *start != 0)
        .collect();
    let step = (starts.len() / SAMPLE).max(1);

    let (mut checked, mut functions) = (0usize, 0usize);
    let mut unnamed: BTreeMap<String, usize> = BTreeMap::new();
    let mut wrong: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for start in starts.iter().step_by(step) {
        let found = mrscan(&["function", &format!("{start:#x}")]);
        let function = &found["functions"][0];
        functions += 1;
        for line in function["disassembly"].as_array().unwrap() {
            let rva = line["rva"].as_u64().unwrap();
            let (bytes, ours) = (text(&line["bytes"]), text(&line["text"]));
            let code = pe.read_at_rva(rva, 15).unwrap();
            let theirs = disasm(&code, rva, true).unwrap().instructions;
            // Capstone stops at data, such as a jump table inside a function.
            let Some(theirs) = theirs.first() else {
                continue;
            };
            checked += 1;
            let length_differs = theirs.bytes != bytes;
            if ours == "(unknown)" && !length_differs {
                *unnamed.entry(theirs.mnemonic.clone()).or_default() += 1;
                continue;
            }
            let (name, operands) = match ours.strip_prefix(&theirs.mnemonic) {
                Some(rest) => (theirs.mnemonic.as_str(), rest.trim_start()),
                None => ("", ""),
            };
            // Capstone spells out the implied operands of string instructions, and gives
            // `comisd` a 16-byte operand where the processor reads 8.
            let string = theirs.op_str.contains("[rdi]") && operands.is_empty();
            let expected = if name == "comisd" {
                theirs.op_str.replace("xmmword", "qword")
            } else {
                theirs.op_str.clone()
            };
            if length_differs || name.is_empty() || !(string || same_operands(operands, &expected))
            {
                let entry = wrong.entry(theirs.mnemonic.clone()).or_default();
                entry.0 += 1;
                entry.1 = format!("{rva:#x} {bytes}: `{ours}`, Capstone `{}`", theirs.text);
            }
        }
    }
    let unknown: usize = unnamed.values().sum();
    println!("{functions} functions, {checked} instructions, {unknown} not named by mrscan");
    println!("not named: {unnamed:?}");
    for (name, (count, example)) in &wrong {
        println!("{name}: {count}, such as {example}");
    }
    assert!(
        wrong.is_empty(),
        "{} instructions differ",
        wrong.values().map(|w| w.0).sum::<usize>()
    );
    assert!(unknown * 100 <= checked, "more than 1 in 100 not named");
}
