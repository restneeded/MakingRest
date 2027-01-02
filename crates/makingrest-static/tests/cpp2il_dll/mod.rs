//! Builds small assemblies shaped like Cpp2IL's `dll_il_recovery` output. The tests of
//! `makingrest-dump` use this file too.

// Each test file that includes this uses a part of it.
#![allow(dead_code)]

pub const VOID: u8 = 0x01;
pub const BOOL: u8 = 0x02;
pub const INT: u8 = 0x08;
pub const FLOAT: u8 = 0x0C;
pub const STRING: u8 = 0x0E;

/// `NoteDecompilerIssue` is always the third method.
const NOTE: u32 = 0x0600_0003;
/// Type rows that come before those of a test: `<Module>` and what Cpp2IL injects.
const FIRST_TYPE: usize = 5;

pub struct Type {
    pub namespace: &'static str,
    pub name: &'static str,
    /// The position of the enclosing type in the list.
    pub outer: Option<usize>,
    pub generics: &'static [&'static str],
    pub methods: Vec<Method>,
}

pub struct Method {
    name: &'static str,
    is_static: bool,
    /// The result and parameters, each as it is in a signature blob.
    types: Vec<Vec<u8>>,
    body: Option<Vec<u8>>,
    token: Option<String>,
    address: Vec<(&'static str, String)>,
}

pub fn ty(namespace: &'static str, name: &'static str, methods: Vec<Method>) -> Type {
    Type {
        namespace,
        name,
        outer: None,
        generics: &[],
        methods,
    }
}

/// An instance method without attributes or a body.
pub fn method(name: &'static str, types: &[&[u8]]) -> Method {
    Method {
        name,
        is_static: false,
        types: types.iter().map(|ty| ty.to_vec()).collect(),
        body: None,
        token: None,
        address: Vec::new(),
    }
}

impl Method {
    pub fn fixed(mut self) -> Self {
        self.is_static = true;
        self
    }

    pub fn body(mut self, il: Vec<u8>) -> Self {
        self.body = Some(il);
        self
    }

    pub fn token(self, token: u32) -> Self {
        self.token_text(&format!("0x{token:X}"))
    }

    pub fn token_text(mut self, text: &str) -> Self {
        self.token = Some(text.to_string());
        self
    }

    pub fn at(mut self, rva: u64, length: u64) -> Self {
        self.address = vec![
            ("RVA", format!("0x{rva:X}")),
            ("Offset", format!("0x{:X}", rva - 0xC00)),
            ("Length", format!("0x{length:X}")),
        ];
        self
    }
}

/// A class of the same assembly in a signature, by its position in the list of types.
pub fn class(position: usize) -> Vec<u8> {
    vec![0x12, ((position + FIRST_TYPE) << 2) as u8]
}

/// `return 1 + 1`, in the long forms that recovered code has.
pub fn recovered() -> Vec<u8> {
    let mut il = vec![0x20, 1, 0, 0, 0, 0x20, 1, 0, 0, 0];
    il.extend([0x58, 0x26, 0x2A]);
    il
}

/// Recovered code with a note that something in it was not translated.
pub fn with_issue() -> Vec<u8> {
    let mut il = vec![0x72, 1, 0, 0, 0x70, 0x28];
    il.extend(NOTE.to_le_bytes());
    il.extend(recovered());
    il
}

/// `throw new Exception("...")`, which is all Cpp2IL writes when recovery fails.
pub fn failed() -> Vec<u8> {
    vec![0x72, 1, 0, 0, 0x70, 0x73, 1, 0, 0, 0x0A, 0x7A]
}

/// `return 0`, as a placeholder has it.
pub fn stub() -> Vec<u8> {
    vec![0x16, 0x2A]
}

/// `return this.field`, which a placeholder and real code both can be.
pub fn getter() -> Vec<u8> {
    vec![0x02, 0x7B, 1, 0, 0, 4, 0x2A]
}

#[derive(Default)]
struct Heaps {
    strings: Vec<u8>,
    blobs: Vec<u8>,
}

impl Heaps {
    fn string(&mut self, text: &str) -> u16 {
        if text.is_empty() {
            return 0;
        }
        let at = self.strings.len() as u16;
        self.strings.extend(text.as_bytes());
        self.strings.push(0);
        at
    }

    fn blob(&mut self, bytes: &[u8]) -> u16 {
        assert!(bytes.len() < 0x80);
        let at = self.blobs.len() as u16;
        self.blobs.push(bytes.len() as u8);
        self.blobs.extend(bytes);
        at
    }
}

/// One table of two-byte columns. A four-byte one is written as its two halves.
#[derive(Default)]
struct Rows {
    count: u32,
    bytes: Vec<u8>,
}

impl Rows {
    fn add(&mut self, cells: &[u16]) {
        self.count += 1;
        self.bytes
            .extend(cells.iter().flat_map(|c| c.to_le_bytes()));
    }
}

fn named_strings(values: &[(&str, String)]) -> Vec<u8> {
    let mut blob = vec![1, 0, values.len() as u8, 0];
    for (name, value) in values {
        blob.extend([0x53, 0x0E]);
        for text in [*name, value.as_str()] {
            blob.push(text.len() as u8);
            blob.extend(text.as_bytes());
        }
    }
    blob
}

/// An assembly with `types` after those Cpp2IL injects, which have the first three method
/// tokens. Without `injected` they are in a namespace that is not Cpp2IL's.
pub fn assembly(name: &str, injected: bool, types: Vec<Type>) -> Vec<u8> {
    const TEXT: u32 = 0x2000;
    let space = if injected { "Cpp2ILInjected" } else { "Other" };
    let own = [
        ty(space, "TokenAttribute", vec![method(".ctor", &[&[VOID]])]),
        ty(space, "AddressAttribute", vec![method(".ctor", &[&[VOID]])]),
        ty(
            space,
            "Cpp2ILHelpers",
            vec![method("NoteDecompilerIssue", &[&[VOID], &[STRING]]).fixed()],
        ),
    ];

    let mut heaps = Heaps {
        strings: vec![0],
        blobs: vec![0],
    };
    // The CLI header is at the start of the section.
    let mut text = vec![0u8; 72];
    let mut tables: Vec<(u8, Rows)> = [0x00, 0x01, 0x02, 0x06, 0x0A, 0x0C, 0x20, 0x23, 0x29, 0x2A]
        .map(|number| (number, Rows::default()))
        .into();
    let mut add = |number: u8, cells: &[u16]| {
        let table = tables.iter_mut().find(|(n, _)| *n == number);
        table.unwrap().1.add(cells);
    };

    let (file, dll) = (heaps.string(name), heaps.string(&format!("{name}.dll")));
    let (system, corlib) = (heaps.string("System"), heaps.string("mscorlib"));
    add(0x00, &[0, dll, 1, 0, 0]);
    add(0x20, &[0, 0, 1, 0, 0, 0, 0, 0, 0, file, 0]);
    add(0x23, &[4, 0, 0, 0, 0, 0, 0, corlib, 0, 0]);
    for class in ["Object", "Exception"] {
        add(0x01, &[1 << 2 | 2, heaps.string(class), system]);
    }
    let constructor = heaps.blob(&[0x20, 1, VOID, STRING]);
    add(0x0A, &[2 << 3 | 1, heaps.string(".ctor"), constructor]);
    add(0x02, &[0, 0, heaps.string("<Module>"), 0, 0, 1, 1]);

    let mut next = 1u16;
    for (at, ty) in own.iter().chain(&types).enumerate() {
        let row = at as u16 + 2;
        let (name, space) = (heaps.string(ty.name), heaps.string(ty.namespace));
        let visibility = if ty.outer.is_some() { 2 } else { 1 };
        add(0x02, &[visibility, 0, name, space, 1 << 2 | 1, 1, next]);
        if let Some(outer) = ty.outer {
            add(0x29, &[row, (outer + FIRST_TYPE) as u16]);
        }
        for (number, param) in ty.generics.iter().enumerate() {
            add(0x2A, &[number as u16, 0, row << 1, heaps.string(param)]);
        }
        for method in &ty.methods {
            let mut rva = 0;
            if let Some(il) = &method.body {
                text.resize(text.len().next_multiple_of(4), 0);
                rva = TEXT + text.len() as u32;
                text.push((il.len() as u8) << 2 | 2);
                text.extend(il);
            }
            let convention = if method.is_static { 0 } else { 0x20 };
            let mut sig = vec![convention, method.types.len() as u8 - 1];
            sig.extend(method.types.concat());
            let flags = match (method.is_static, rva) {
                (true, _) => 0x16,
                // Abstract and virtual.
                (false, 0) => 0x446,
                (false, _) => 0x06,
            };
            let (name, sig) = (heaps.string(method.name), heaps.blob(&sig));
            let (low, high) = (rva as u16, (rva >> 16) as u16);
            add(0x06, &[low, high, 0, flags, name, sig, 1]);
            if let Some(token) = &method.token {
                let value = heaps.blob(&named_strings(&[("Token", token.clone())]));
                add(0x0C, &[next << 5, 1 << 3 | 2, value]);
            }
            if !method.address.is_empty() {
                let value = heaps.blob(&named_strings(&method.address));
                add(0x0C, &[next << 5, 2 << 3 | 2, value]);
            }
            next += 1;
        }
    }

    let mut stream = vec![0, 0, 0, 0, 2, 0, 0, 1];
    tables.retain(|(_, rows)| rows.count > 0);
    let valid = tables.iter().fold(0u64, |bits, (n, _)| bits | 1 << n);
    stream.extend(valid.to_le_bytes());
    stream.extend(0u64.to_le_bytes());
    for (_, rows) in &tables {
        stream.extend(rows.count.to_le_bytes());
    }
    for (_, rows) in &tables {
        stream.extend(&rows.bytes);
    }

    let mut streams = [
        ("#~\0\0", stream),
        ("#Strings\0\0\0\0", heaps.strings),
        ("#GUID\0\0\0", vec![7; 16]),
        ("#Blob\0\0\0", heaps.blobs),
    ];
    let mut metadata = b"BSJB\x01\0\x01\0\0\0\0\0\x0C\0\0\0v4.0.30319\0\0\0\0".to_vec();
    metadata.extend([streams.len() as u8, 0]);
    let headers: usize = streams.iter().map(|(name, _)| 8 + name.len()).sum();
    let mut at = metadata.len() + headers;
    for (name, bytes) in &mut streams {
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        metadata.extend((at as u32).to_le_bytes());
        metadata.extend((bytes.len() as u32).to_le_bytes());
        metadata.extend(name.as_bytes());
        at += bytes.len();
    }
    for (_, bytes) in &streams {
        metadata.extend(bytes);
    }

    text.resize(text.len().next_multiple_of(4), 0);
    let root = TEXT + text.len() as u32;
    let mut put = |at: usize, value: u32| text[at..at + 4].copy_from_slice(&value.to_le_bytes());
    put(0, 72);
    put(4, 2 | 5 << 16);
    put(8, root);
    put(12, metadata.len() as u32);
    put(16, 1);
    text.extend(&metadata);
    let size = text.len() as u32;
    text.resize(text.len().next_multiple_of(0x200), 0);

    let mut pe = vec![0u8; 0x200];
    let mut put = |at: usize, bytes: &[u8]| pe[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, b"MZ");
    put(0x3C, &0x40u32.to_le_bytes());
    put(0x40, b"PE\0\0\x4C\x01\x01\0");
    // The size of the optional header, and that this is a 32-bit DLL.
    put(0x54, &[0xE0, 0, 0x02, 0x21]);
    let optional = 0x58;
    put(optional, &[0x0B, 0x01]);
    for (at, value) in [
        (28, 0x40_0000),
        (32, 0x2000),
        (36, 0x200),
        (56, (TEXT + size).next_multiple_of(0x2000)),
        (60, 0x200),
        (92, 16),
        (96 + 14 * 8, TEXT),
        (96 + 14 * 8 + 4, 72),
    ] {
        put(optional + at, &value.to_le_bytes());
    }
    let section = optional + 0xE0;
    put(section, b".text");
    for (at, value) in [
        (8, size),
        (12, TEXT),
        (16, text.len() as u32),
        (20, 0x200),
        (36, 0x6000_0020),
    ] {
        put(section + at, &value.to_le_bytes());
    }
    pe.extend(text);
    pe
}
