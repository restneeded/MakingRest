use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_static::pe::PeFile;
use makingrest_static::signature::{make_signature, scan_live, signature_to_hex};
use makingrest_static::{call_xrefs, disasm, find_unique, inspect, parse_pattern};
use makingrest_wbcore::TypedFailure;

/// Builds a minimal PE32+ image with a `.text` (code + a call and a unique pattern) and a
/// `.rdata` (one import descriptor for KERNEL32!GetProcAddress).
fn synthetic_pe() -> Vec<u8> {
    let mut bytes = vec![0u8; 0x600];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    bytes[0x80..0x84].copy_from_slice(b"PE\0\0");
    let coff = 0x84;
    bytes[coff..coff + 2].copy_from_slice(&0x8664u16.to_le_bytes()); // machine x64
    bytes[coff + 2..coff + 4].copy_from_slice(&2u16.to_le_bytes()); // sections
    bytes[coff + 4..coff + 8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    bytes[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes()); // optional size
    bytes[coff + 18..coff + 20].copy_from_slice(&0x0022u16.to_le_bytes());
    let opt = coff + 20; // 0x98
    bytes[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    bytes[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // entry
    bytes[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes());
    bytes[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
    bytes[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
    bytes[opt + 56..opt + 60].copy_from_slice(&0x3000u32.to_le_bytes());
    bytes[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
    bytes[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
    // Data directory 1 (import): RVA 0x2000, size 0x28.
    let dirs = opt + 112;
    bytes[dirs + 8..dirs + 12].copy_from_slice(&0x2000u32.to_le_bytes());
    bytes[dirs + 12..dirs + 16].copy_from_slice(&0x28u32.to_le_bytes());

    // Section table.
    let sec = opt + 0xF0;
    let mut write_section = |index: usize, name: &[u8], rva: u32, raw: u32, chars: u32| {
        let off = sec + index * 40;
        bytes[off..off + name.len()].copy_from_slice(name);
        bytes[off + 8..off + 12].copy_from_slice(&0x200u32.to_le_bytes());
        bytes[off + 12..off + 16].copy_from_slice(&rva.to_le_bytes());
        bytes[off + 16..off + 20].copy_from_slice(&0x200u32.to_le_bytes());
        bytes[off + 20..off + 24].copy_from_slice(&raw.to_le_bytes());
        bytes[off + 36..off + 40].copy_from_slice(&chars.to_le_bytes());
    };
    write_section(0, b".text", 0x1000, 0x200, 0x6000_0020);
    write_section(1, b".rdata", 0x2000, 0x400, 0x4000_0040);

    // .text at file 0x200 (RVA 0x1000).
    let text = 0x200usize;
    // RVA 0x1000: mov [rsp+8], rbx
    bytes[text..text + 5].copy_from_slice(&[0x48, 0x89, 0x5c, 0x24, 0x08]);
    // RVA 0x1010: call 0x1030  (E8 rel32 = 0x1030 - 0x1015 = 0x1B)
    bytes[text + 0x10] = 0xE8;
    bytes[text + 0x11..text + 0x15].copy_from_slice(&0x1Bu32.to_le_bytes());
    // RVA 0x1030: 48 8B 05 <disp32> 8B 0D <disp32> C3
    bytes[text + 0x30..text + 0x3E].copy_from_slice(&[
        0x48, 0x8B, 0x05, 0x11, 0x22, 0x33, 0x44, 0x8B, 0x0D, 0x78, 0x56, 0x34, 0x12, 0xC3,
    ]);

    // .rdata at file 0x400 (RVA 0x2000).
    let rdata = 0x400usize;
    // Import descriptor 0 at 0x2000.
    bytes[rdata..rdata + 4].copy_from_slice(&0x2060u32.to_le_bytes()); // OriginalFirstThunk
    bytes[rdata + 12..rdata + 16].copy_from_slice(&0x2040u32.to_le_bytes()); // Name
    bytes[rdata + 16..rdata + 20].copy_from_slice(&0x2060u32.to_le_bytes()); // FirstThunk
    // Name at 0x2040.
    let name = b"KERNEL32.dll\0";
    bytes[0x440..0x440 + name.len()].copy_from_slice(name);
    // Thunk at 0x2060: hint/name RVA 0x2080, then 0.
    bytes[0x460..0x468].copy_from_slice(&0x2080u64.to_le_bytes());
    // Hint/name at 0x2080: hint 0, "GetProcAddress\0".
    let hint = b"GetProcAddress\0";
    bytes[0x482..0x482 + hint.len()].copy_from_slice(hint);
    bytes
}

struct ModuleRoot {
    base: u64,
    memory: Vec<u8>,
    modules: Vec<ModuleInfo>,
}

impl MemoryAccess for ModuleRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: Some(1),
            writable: false,
            detail: None,
        }
    }
    fn regions(&self) -> Result<Vec<Region>, TypedFailure> {
        Ok(vec![Region {
            base: self.base,
            size: self.memory.len() as u64,
            protection: "r".into(),
            state: "commit".into(),
            kind: "image".into(),
        }])
    }
    fn modules(&self) -> Result<Vec<ModuleInfo>, TypedFailure> {
        Ok(self.modules.clone())
    }
    fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, TypedFailure> {
        let start = addr.saturating_sub(self.base) as usize;
        if start >= self.memory.len() {
            return Err(TypedFailure::read_failed(addr, len, "out of range"));
        }
        let end = (start + len).min(self.memory.len());
        Ok(self.memory[start..end].to_vec())
    }
    fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), TypedFailure> {
        let _ = (addr, bytes);
        Err(TypedFailure::new("ReadOnly", "fake root", "none"))
    }
}

#[test]
fn inspect_reads_headers_sections_imports_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.exe");
    let bytes = synthetic_pe();
    std::fs::write(&path, &bytes).unwrap();
    let report = inspect(&path).unwrap();
    assert_eq!(report.arch, "x64");
    assert_eq!(report.machine, 0x8664);
    assert!(!report.is_dll);
    assert_eq!(report.timestamp, 0x1234_5678);
    assert_eq!(report.image_base, 0x1_4000_0000);
    assert_eq!(report.entry_rva, 0x1000);
    assert_eq!(report.sections.len(), 2);
    let text = &report.sections[0];
    assert_eq!(text.name, ".text");
    assert_eq!(text.rva, 0x1000);
    assert!(text.executable && text.readable && !text.writable);
    assert_eq!(report.imports.len(), 1);
    assert_eq!(report.imports[0].dll, "KERNEL32.dll");
    assert_eq!(report.imports[0].functions, vec!["GetProcAddress"]);
    assert_eq!(
        report.sha256,
        makingrest_wbcore::BinaryId::of_file(&path).unwrap().0
    );
}

#[test]
fn disassembly_xrefs_and_signatures_work_on_the_fixture() {
    let bytes = synthetic_pe();
    let pe = PeFile::parse(bytes.clone()).unwrap();
    let code = pe.bytes_at_rva(0x1000, 5).unwrap();
    let dis = disasm(code, pe.image_base + 0x1000, true).unwrap();
    assert_eq!(dis.instructions[0].mnemonic, "mov");
    assert_eq!(dis.instructions[0].bytes, "48895c2408");

    // The direct call at 0x1010 targets 0x1030.
    let refs = call_xrefs(&pe, 0x1030);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].from_rva, 0x1010);
    assert_eq!(refs[0].kind, "call");
    assert!(call_xrefs(&pe, 0x1000).is_empty());

    // Make a wildcarded signature at 0x1030 and find it uniquely in .text.
    let body = pe.bytes_at_rva(0x1030, 14).unwrap();
    let sig = make_signature(body, true);
    assert_eq!(sig.mask[3..7], [0, 0, 0, 0]);
    assert_eq!(sig.mask[9..13], [0, 0, 0, 0]);
    assert_eq!(sig.mask[13], 0xFF);
    let text = pe.section_by_name(".text").unwrap();
    let raw_text = pe.bytes_at_rva(text.rva, text.raw_size as usize).unwrap();
    let pos = find_unique(raw_text, &sig).unwrap();
    assert_eq!(0x1000 + pos as u64, 0x1030);
    let (hex_bytes, hex_mask) = signature_to_hex(&sig);
    assert_eq!(hex_bytes.len(), 28);
    assert_eq!(hex_mask.len(), 28);

    // Ambiguous pattern is a typed error.
    let short = parse_pattern("8B").unwrap();
    assert_eq!(
        find_unique(raw_text, &short).unwrap_err().code,
        "SignatureAmbiguous"
    );
    let none = parse_pattern("DE AD BE EF").unwrap();
    assert_eq!(
        find_unique(raw_text, &none).unwrap_err().code,
        "SignatureNotFound"
    );
}

#[test]
fn live_signature_scan_resolves_module_rva() {
    let bytes = synthetic_pe();
    let pe = PeFile::parse(bytes.clone()).unwrap();
    let body = pe.bytes_at_rva(0x1030, 14).unwrap();
    let sig = make_signature(body, true);
    let base = 0x1_4000_0000u64;
    // Place the .text section at its virtual address in a fake module.
    let mut memory = vec![0u8; 0x2000];
    let text = pe.section_by_name(".text").unwrap();
    let raw = pe.bytes_at_rva(text.rva, text.raw_size as usize).unwrap();
    memory[0x1000..0x1000 + raw.len()].copy_from_slice(raw);
    let root = ModuleRoot {
        base,
        memory,
        modules: vec![ModuleInfo {
            name: "fixture.exe".into(),
            base,
            size: 0x2000,
            path: "fixture.exe".into(),
        }],
    };
    let rva = scan_live(&root, "fixture.exe", &sig).unwrap();
    assert_eq!(rva, 0x1030);
    let err = scan_live(&root, "missing.exe", &sig).unwrap_err();
    assert_eq!(err.code, "ModuleNotFound");
    let none = parse_pattern("DE AD BE EF").unwrap();
    assert_eq!(
        scan_live(&root, "fixture.exe", &none).unwrap_err().code,
        "SignatureNotFound"
    );
}

#[test]
fn a_non_pe_file_is_a_typed_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.txt");
    std::fs::write(&path, b"hello").unwrap();
    let err = inspect(&path).unwrap_err();
    assert_eq!(err.code, "InvalidPe");
}

/// The same image with a delay-load directory: two DLLs whose name tables have several entries.
/// `base` is 0 for descriptors that hold RVAs, and the image base for those that hold addresses.
fn with_delay_imports(base: u64) -> Vec<u8> {
    let mut bytes = synthetic_pe();
    let mut put = |rva: usize, data: &[u8]| {
        let at = rva - 0x2000 + 0x400;
        bytes[at..at + data.len()].copy_from_slice(data);
    };
    let field = |rva: u32| rva.wrapping_add(base as u32).to_le_bytes();
    for (at, name, names) in [(0x20a0, 0x2100, 0x2120), (0x20c0, 0x2110, 0x2148)] {
        put(at, &u32::from(base == 0).to_le_bytes());
        put(at + 4, &field(name));
        put(at + 12, &field(names));
        put(at + 16, &field(names));
    }
    put(0x2100, b"first.dll\0");
    put(0x2110, b"second.dll\0");
    let name = |rva: u64| (rva + base).to_le_bytes();
    put(0x2120, &name(0x2160));
    put(0x2128, &name(0x2170));
    put(0x2130, &(1u64 << 63 | 7).to_le_bytes());
    put(0x2138, &name(0x2180));
    put(0x2148, &name(0x2170));
    put(0x2150, &name(0x2160));
    put(0x2162, b"Alpha\0");
    put(0x2172, b"Beta\0");
    put(0x2182, b"Gamma\0");
    // Data directory 13.
    let dir = 0x98 + 112 + 13 * 8;
    bytes[dir..dir + 4].copy_from_slice(&0x20a0u32.to_le_bytes());
    bytes[dir + 4..dir + 8].copy_from_slice(&0x60u32.to_le_bytes());
    bytes
}

#[test]
fn every_function_of_a_delay_loaded_dll_is_read() {
    let dir = tempfile::tempdir().unwrap();
    for base in [0, 0x1_4000_0000] {
        let path = dir.path().join(format!("delay-{base:x}.dll"));
        std::fs::write(&path, with_delay_imports(base)).unwrap();
        let found = PeFile::open(&path).unwrap().delayed_imports();
        let found: Vec<(&str, Vec<&str>)> = found
            .iter()
            .map(|(dll, names)| (dll.as_str(), names.iter().map(String::as_str).collect()))
            .collect();
        assert_eq!(
            found,
            [
                ("first.dll", vec!["Alpha", "Beta", "#7", "Gamma"]),
                ("second.dll", vec!["Beta", "Alpha"]),
            ],
            "image base {base:#x} in the descriptors"
        );
    }
}
