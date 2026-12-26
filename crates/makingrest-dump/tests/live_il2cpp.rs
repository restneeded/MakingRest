//! Reads what Il2CppDumper wrote for a real game. Skipped unless asked for:
//!
//! ```text
//! $env:MAKINGREST_IL2CPP_DUMP = "<folder with dump.cs, il2cpp.h and script.json>"
//! cargo test -p makingrest-dump --test live_il2cpp -- --ignored --nocapture
//! ```

use makingrest_dump::il2cpp::plan::ghidra_plan;
use makingrest_dump::il2cpp::{Kind, Types};
use makingrest_dump::import_file;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

#[test]
#[ignore = "needs the output of Il2CppDumper for a real game"]
fn a_real_dump_is_read_whole_and_its_own_offsets_agree_with_the_guesses() {
    let Some(dir) = std::env::var_os("MAKINGREST_IL2CPP_DUMP").map(PathBuf::from) else {
        eprintln!("MAKINGREST_IL2CPP_DUMP is not set; skipping");
        return;
    };
    let text = std::fs::read_to_string(dir.join("dump.cs")).unwrap();
    let start = Instant::now();
    let model = import_file(&dir.join("dump.cs")).unwrap();
    eprintln!("read in {:?}", start.elapsed());
    let meta = model.il2cpp.as_ref().unwrap();

    // Nothing the dumper wrote is lost on the way.
    let declared = text.lines().filter(|l| l.contains("// TypeDefIndex: "));
    assert_eq!(meta.types.len(), declared.count());
    let written = text.lines().filter(|l| l.starts_with("\t// RVA: 0x"));
    let methods = model.classes.iter().flat_map(|c| &c.methods);
    let with_code = methods.filter(|m| m.rva.is_some()).count();
    eprintln!(
        "{with_code} methods with code, {} groups of instances",
        meta.instances.len()
    );
    assert!(with_code * 100 >= written.count() * 99);
    let names: HashSet<&str> = meta.types.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names.len(), meta.types.len(), "names are unique");

    let open = meta.types.iter().filter(|t| t.namespace.is_none()).count();
    let guessed = meta.types.iter().filter(|t| t.parent_inferred).count();
    eprintln!(
        "{} types, {open} without a namespace, {guessed} with an uncertain base, statics at {:?}, {} globals",
        meta.types.len(),
        meta.static_fields_offset,
        meta.globals.len()
    );
    for ty in meta.types.iter().filter(|t| t.parent_inferred).take(8) {
        eprintln!("  uncertain: {} : {:?}", ty.name, ty.parent);
    }

    let start = Instant::now();
    let plan = ghidra_plan(&model).unwrap();
    let lines = |letter: &str| plan.lines().filter(|l| l.starts_with(letter)).count();
    let (typed, named, shared) = (lines("M\t"), lines("N\t"), lines("X\t"));
    eprintln!(
        "{} KB for Ghidra in {:?}: {typed} functions with a signature, {named} with a name, {shared} shared, {} structures, {} variables",
        plan.len() / 1024,
        start.elapsed(),
        lines("S\t"),
        lines("G\t")
    );
    assert!(typed > named, "most methods get their types");
    if let Some(out) = std::env::var_os("MAKINGREST_IL2CPP_PLAN") {
        std::fs::write(out, &plan).unwrap();
    }

    // A class behind a generic base starts where the base ends, which the dump states.
    let types = Types::of_model(&model).unwrap();
    let (mut right, mut wrong, mut unknown) = (0, 0, 0);
    let mut sized = (0, 0);
    for class in &model.classes {
        let (at, _) = types.find(&class.name).unwrap();
        let ty = types.get(at);
        let layout = types.layout(at, &[]);
        if ty.kind != Kind::Class || !ty.params().is_empty() {
            continue;
        }
        let Some(first) = layout.fields.iter().position(|s| s.class == class.name) else {
            continue;
        };
        let (Some(own), Some(base)) = (layout.fields[first].offset, first.checked_sub(1)) else {
            continue;
        };
        let last = &layout.fields[base];
        if !last.inferred {
            // The size of the last field of an ordinary base, checked the same way.
            if let (Some(offset), Some(shape)) = (last.offset, types.shape(&last.ty)) {
                sized.0 += 1;

                let end = offset + shape.size;
                sized.1 += usize::from(end.next_multiple_of(8) == own);
            }
            continue;
        }
        match last.offset {
            Some(offset) if last.size > 0 => {
                if (offset + last.size).next_multiple_of(8) == own {
                    right += 1;
                } else {
                    wrong += 1;
                    if wrong <= 10 {
                        eprintln!("  {} starts at {own:#x} behind {last:?}", class.name);
                    }
                }
            }
            _ => unknown += 1,
        }
    }
    eprintln!("generic bases: {right} as computed, {wrong} not, {unknown} left open");
    eprintln!("ordinary bases: {} of {} sizes fit", sized.1, sized.0);
    assert!(
        right > 0 && wrong * 20 <= right,
        "{right} right, {wrong} wrong"
    );
    assert!(sized.1 * 100 >= sized.0 * 99, "{sized:?}");
}
