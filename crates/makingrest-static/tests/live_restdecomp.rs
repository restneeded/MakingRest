//! Checks the native `restdecomp` prototype against the parsers MakingRest already has: `PeFile`
//! for the tables and Capstone for the code. It needs a built `restdecomp` and a binary to read:
//!
//! ```text
//! MAKINGREST_RESTDECOMP=target/restdecomp/restdecomp.exe MAKINGREST_RESTDECOMP_BINARY=<x64 .dll or .exe> \
//!   cargo test -p makingrest-static --test live_restdecomp -- --ignored --nocapture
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

fn restdecomp(args: &[&str]) -> Value {
    let binary = setting("MAKINGREST_RESTDECOMP_BINARY");
    let output = Command::new(setting("MAKINGREST_RESTDECOMP"))
        .arg(args[0])
        .arg(binary)
        .args(&args[1..])
        .output()
        .expect("restdecomp runs");
    assert!(
        output.status.success(),
        "restdecomp {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("restdecomp prints JSON")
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
#[ignore = "needs a built restdecomp and a game binary"]
fn tables_agree_with_the_rust_parser() {
    let pe = PeFile::open(&setting("MAKINGREST_RESTDECOMP_BINARY")).unwrap();

    let info = restdecomp(&["info"]);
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

    // `PeFile` stops at its list cap.
    let exports: Vec<(u64, u64, Option<String>)> = restdecomp(&["exports"])["exports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["rva"].as_u64().unwrap(),
                e["ordinal"].as_u64().unwrap(),
                e["forwarder"].as_str().map(str::to_string),
            )
        })
        .collect();
    let known = pe.export_details();
    assert!(exports.len() >= known.len());
    for (ours, theirs) in exports.iter().zip(&known) {
        assert_eq!(
            ours,
            &(
                theirs.rva as u64,
                theirs.ordinal as u64,
                theirs.forwarder.clone()
            )
        );
    }

    let ours = restdecomp(&["imports"]);
    assert_eq!(imports(&ours, false), pe.imports());
    assert_eq!(imports(&ours, true), pe.delayed_imports());
    println!(
        "{} exports, {} imported DLLs, {} sections agree",
        exports.len(),
        ours["imports"].as_array().unwrap().len(),
        sections.len()
    );
}

/// The numbers in an operand list, and the list with each replaced by `#`. Capstone and restdecomp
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
#[ignore = "needs a built restdecomp and a game binary"]
fn listings_agree_with_capstone() {
    let pe = PeFile::open(&setting("MAKINGREST_RESTDECOMP_BINARY")).unwrap();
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
        let found = restdecomp(&["function", &format!("{start:#x}")]);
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
    println!("{functions} functions, {checked} instructions, {unknown} not named by restdecomp");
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

/// An x64 image that is one section of code at RVA 0x1000.
fn image_of(code: &[u8]) -> Vec<u8> {
    let mut image = vec![0u8; 0x400];
    let mut put = |at: usize, bytes: &[u8]| image[at..at + bytes.len()].copy_from_slice(bytes);
    let size = (code.len() as u32).to_le_bytes();
    put(0, b"MZ");
    put(0x3C, &0x80u32.to_le_bytes());
    put(0x80, b"PE\0\0\x64\x86\x01");
    put(0x94, &240u16.to_le_bytes());
    put(0x96, &0x22u16.to_le_bytes());
    put(0x98, &0x20Bu16.to_le_bytes());
    put(0xB0, &0x1_4000_0000u64.to_le_bytes());
    put(0xD0, &0x7FFF_0000u32.to_le_bytes());
    put(0x188, b".text");
    put(0x190, &size);
    put(0x194, &0x1000u32.to_le_bytes());
    put(0x198, &size);
    put(0x19C, &0x400u32.to_le_bytes());
    put(0x1AC, &0x6000_0020u32.to_le_bytes());
    image.extend_from_slice(code);
    image
}

/// Every opcode behind `0F`, `0F 38` and `0F 3A`, with each prefix, as SSE and as AVX, on a
/// register and on memory. Each is followed by `nop`s up to 16 bytes.
fn every_encoding() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for op in 0..=255u8 {
        for map in 1..=3u8 {
            // These use the register field to choose the instruction.
            let group = match (map, op) {
                (1, 0x01 | 0x0D | 0x18 | 0x1E | 0x71..=0x73 | 0xAE | 0xBA | 0xC7) | (2, 0xF3) => {
                    0..8
                }
                _ => 2..3,
            };
            let mut tails: Vec<Vec<u8>> = Vec::new();
            for reg in group {
                tails.push(vec![0xC1 | reg << 3, 0x12]);
                tails.push(vec![0x44 | reg << 3, 0x98, 0x10, 0x12]);
            }
            for (pp, w) in (0..4u8).flat_map(|pp| [(pp, 0u8), (pp, 1)]) {
                for tail in &tails {
                    let mut sse: Vec<u8> =
                        [&[][..], &[0x66], &[0xF3], &[0xF2]][pp as usize].to_vec();
                    sse.extend((w == 1).then_some(0x48));
                    sse.extend([&[0x0F][..], &[0x0F, 0x38], &[0x0F, 0x3A]][map as usize - 1]);
                    sse.push(op);
                    sse.extend(tail);
                    out.push(sse);
                    for (wide, extra) in [(0u8, 15u8), (0, 10), (1, 15), (1, 10)] {
                        let mut avx =
                            vec![0xC4, 0xE0 | map, w << 7 | extra << 3 | wide << 2 | pp, op];
                        avx.extend(tail);
                        out.push(avx);
                    }
                }
            }
        }
    }
    for one in &mut out {
        one.resize(16, 0x90);
    }
    out
}

/// What Capstone writes differently without meaning anything else: a stray `F2` before a branch is
/// `bnd`, saved processor state is a `ptr` of no size, and `comisd` has a 16-byte operand where
/// the processor reads 8.
fn capstone_spelling(mnemonic: &str, operands: &str) -> (String, String) {
    let name = mnemonic.strip_prefix("bnd ").unwrap_or(mnemonic);
    let operands = operands.strip_prefix("ptr ").unwrap_or(operands);
    let operands = if name == "comisd" {
        operands.replace("xmmword", "qword")
    } else {
        operands.to_string()
    };
    (name.to_string(), operands)
}

#[test]
#[ignore = "needs a built restdecomp"]
fn every_vector_opcode_agrees_with_capstone() {
    let encodings = every_encoding();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("encodings.dll");
    let code = encodings.concat();
    std::fs::write(&file, image_of(&code)).unwrap();
    let output = Command::new(setting("MAKINGREST_RESTDECOMP"))
        .arg("disasm")
        .arg(&file)
        .args(["0x1000", &code.len().to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listing: Value = serde_json::from_slice(&output.stdout).unwrap();
    let ours: BTreeMap<u64, (String, usize)> = listing["instructions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["rva"].as_u64().unwrap(),
                (text(&i["text"]), text(&i["bytes"]).len() / 2),
            )
        })
        .collect();

    let (mut same, mut out_of_step) = (0, 0);
    let mut wrong: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut unnamed: BTreeMap<String, usize> = BTreeMap::new();
    for (n, bytes) in encodings.iter().enumerate() {
        let rva = 0x1000 + n as u64 * 16;
        let Some((mine, len)) = ours.get(&rva) else {
            out_of_step += 1;
            continue;
        };
        // Capstone reads these its own way: the `66` before a near branch as a 16-bit target, the
        // `F2` before a bit scan as part of its opcode, and `66` with REX.W before a bit scan or
        // `movbe` as 16 bits. It rejects fences with a nonzero r/m field and AVX string compares
        // with W set, though the processor ignores both.
        if matches!(
            bytes[..],
            [0x66, 0x0F, 0x80..=0x8F, ..]
                | [0x66, 0x48, 0x0F, 0x80..=0x8F, ..]
                | [0xF2, 0x0F, 0xBC | 0xBD, ..]
                | [0xF2, 0x48, 0x0F, 0xBC | 0xBD, ..]
                | [0x66, 0x48, 0x0F, 0xBC | 0xBD, ..]
                | [0x66, 0x48, 0x0F, 0x38, 0xF0 | 0xF1, ..]
                | [0x0F, 0xAE, 0xC0..=0xFF, ..]
                | [0xC4, 0xE3, 0x80..=0xFF, 0x60..=0x63, ..]
        ) {
            continue;
        }
        let theirs = disasm(bytes, rva, true).unwrap().instructions;
        let hex: String = bytes[..6].iter().map(|b| format!("{b:02x}")).collect();
        let mut differs = |name: &str, theirs: &str| {
            let entry = wrong.entry(name.to_string()).or_default();
            entry.0 += 1;
            entry.1 = format!("{hex}: `{mine}`, Capstone `{theirs}`");
        };
        let Some(theirs) = theirs.first() else {
            if mine != "(unknown)" {
                let mine = mine.split(&[' ', '\n']).next().unwrap().to_string();
                differs(&format!("(invalid) {mine}"), "nothing");
            }
            continue;
        };
        if mine == "(unknown)" {
            *unnamed.entry(theirs.mnemonic.clone()).or_default() += 1;
            continue;
        }
        let (name, operands) = capstone_spelling(&theirs.mnemonic, &theirs.op_str);
        let agrees = *len == theirs.bytes.len() / 2
            && mine
                .strip_prefix(&name)
                .is_some_and(|rest| same_operands(rest.trim_start(), &operands));
        if agrees {
            same += 1
        } else {
            differs(&theirs.mnemonic, &theirs.text)
        }
    }
    println!("{same} encodings agree, {out_of_step} out of step");
    println!("not named: {unnamed:?}");
    for (name, (count, example)) in &wrong {
        println!("{name}: {count}, such as {example}");
    }
    assert!(
        wrong.is_empty(),
        "{} encodings differ",
        wrong.values().map(|w| w.0).sum::<usize>()
    );
}
