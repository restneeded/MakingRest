//! .NET metadata (ECMA-335) read straight from an assembly: types, members, IL references,
//! and the field offsets Unity's Mono gives each class.
//!
//! The offsets follow `mono_class_layout_fields`. They need the assemblies the game ships
//! beside the one being read, because a class starts where its base class ends. An offset
//! that cannot be known, such as one after a field of an open type parameter, is `None`.

pub mod cpp2il;

use crate::pe::{PeFile, PeSection};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const TYPE_REF: u8 = 0x01;
const TYPE_DEF: u8 = 0x02;
const FIELD_PTR: u8 = 0x03;
const FIELD: u8 = 0x04;
const METHOD_PTR: u8 = 0x05;
const METHOD: u8 = 0x06;
const PARAM: u8 = 0x08;
const INTERFACE_IMPL: u8 = 0x09;
const MEMBER_REF: u8 = 0x0A;
const CONSTANT: u8 = 0x0B;
const CUSTOM_ATTRIBUTE: u8 = 0x0C;
const CLASS_LAYOUT: u8 = 0x0F;
const FIELD_LAYOUT: u8 = 0x10;
const PROPERTY_MAP: u8 = 0x15;
const PROPERTY: u8 = 0x17;
const METHOD_SEMANTICS: u8 = 0x18;
const MODULE_REF: u8 = 0x1A;
const TYPE_SPEC: u8 = 0x1B;
const IMPL_MAP: u8 = 0x1C;
const ASSEMBLY: u8 = 0x20;
const ASSEMBLY_REF: u8 = 0x23;
const EXPORTED_TYPE: u8 = 0x27;
const NESTED_CLASS: u8 = 0x29;
const GENERIC_PARAM: u8 = 0x2A;
const METHOD_SPEC: u8 = 0x2B;

/// Marks an unused tag of a coded index.
const NONE: u8 = 0xFF;
/// How deep signatures, base classes, and value types may nest.
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy)]
enum Col {
    U16,
    U32,
    Str,
    Guid,
    Blob,
    Row(u8),
    Coded(u32, &'static [u8]),
}

const TYPE_DEF_OR_REF: Col = Col::Coded(2, &[TYPE_DEF, TYPE_REF, TYPE_SPEC]);
const HAS_CONSTANT: Col = Col::Coded(2, &[FIELD, PARAM, PROPERTY]);
const HAS_CUSTOM_ATTRIBUTE: Col = Col::Coded(
    5,
    &[
        METHOD,
        FIELD,
        TYPE_REF,
        TYPE_DEF,
        PARAM,
        INTERFACE_IMPL,
        MEMBER_REF,
        0x00,
        0x0E,
        PROPERTY,
        0x14,
        0x11,
        MODULE_REF,
        TYPE_SPEC,
        ASSEMBLY,
        ASSEMBLY_REF,
        0x26,
        EXPORTED_TYPE,
        0x28,
        GENERIC_PARAM,
        0x2C,
        METHOD_SPEC,
    ],
);
const HAS_FIELD_MARSHAL: Col = Col::Coded(1, &[FIELD, PARAM]);
const HAS_DECL_SECURITY: Col = Col::Coded(2, &[TYPE_DEF, METHOD, ASSEMBLY]);
const MEMBER_REF_PARENT: Col = Col::Coded(3, &[TYPE_DEF, TYPE_REF, MODULE_REF, METHOD, TYPE_SPEC]);
const HAS_SEMANTICS: Col = Col::Coded(1, &[0x14, PROPERTY]);
const METHOD_DEF_OR_REF: Col = Col::Coded(1, &[METHOD, MEMBER_REF]);
const MEMBER_FORWARDED: Col = Col::Coded(1, &[FIELD, METHOD]);
const IMPLEMENTATION: Col = Col::Coded(2, &[0x26, ASSEMBLY_REF, EXPORTED_TYPE]);
const CUSTOM_ATTRIBUTE_TYPE: Col = Col::Coded(3, &[NONE, NONE, METHOD, MEMBER_REF, NONE]);
const RESOLUTION_SCOPE: Col = Col::Coded(2, &[0x00, MODULE_REF, ASSEMBLY_REF, TYPE_REF]);
const TYPE_OR_METHOD_DEF: Col = Col::Coded(1, &[TYPE_DEF, METHOD]);

/// The columns of every metadata table, by table number.
const SCHEMA: [&[Col]; 45] = [
    &[Col::U16, Col::Str, Col::Guid, Col::Guid, Col::Guid],
    &[RESOLUTION_SCOPE, Col::Str, Col::Str],
    &[
        Col::U32,
        Col::Str,
        Col::Str,
        TYPE_DEF_OR_REF,
        Col::Row(FIELD),
        Col::Row(METHOD),
    ],
    &[Col::Row(FIELD)],
    &[Col::U16, Col::Str, Col::Blob],
    &[Col::Row(METHOD)],
    &[
        Col::U32,
        Col::U16,
        Col::U16,
        Col::Str,
        Col::Blob,
        Col::Row(PARAM),
    ],
    &[Col::Row(PARAM)],
    &[Col::U16, Col::U16, Col::Str],
    &[Col::Row(TYPE_DEF), TYPE_DEF_OR_REF],
    &[MEMBER_REF_PARENT, Col::Str, Col::Blob],
    &[Col::U16, HAS_CONSTANT, Col::Blob],
    &[HAS_CUSTOM_ATTRIBUTE, CUSTOM_ATTRIBUTE_TYPE, Col::Blob],
    &[HAS_FIELD_MARSHAL, Col::Blob],
    &[Col::U16, HAS_DECL_SECURITY, Col::Blob],
    &[Col::U16, Col::U32, Col::Row(TYPE_DEF)],
    &[Col::U32, Col::Row(FIELD)],
    &[Col::Blob],
    &[Col::Row(TYPE_DEF), Col::Row(0x14)],
    &[Col::Row(0x14)],
    &[Col::U16, Col::Str, TYPE_DEF_OR_REF],
    &[Col::Row(TYPE_DEF), Col::Row(PROPERTY)],
    &[Col::Row(PROPERTY)],
    &[Col::U16, Col::Str, Col::Blob],
    &[Col::U16, Col::Row(METHOD), HAS_SEMANTICS],
    &[Col::Row(TYPE_DEF), METHOD_DEF_OR_REF, METHOD_DEF_OR_REF],
    &[Col::Str],
    &[Col::Blob],
    &[Col::U16, MEMBER_FORWARDED, Col::Str, Col::Row(MODULE_REF)],
    &[Col::U32, Col::Row(FIELD)],
    &[Col::U32, Col::U32],
    &[Col::U32],
    &[
        Col::U32,
        Col::U16,
        Col::U16,
        Col::U16,
        Col::U16,
        Col::U32,
        Col::Blob,
        Col::Str,
        Col::Str,
    ],
    &[Col::U32],
    &[Col::U32, Col::U32, Col::U32],
    &[
        Col::U16,
        Col::U16,
        Col::U16,
        Col::U16,
        Col::U32,
        Col::Blob,
        Col::Str,
        Col::Str,
        Col::Blob,
    ],
    &[Col::U32, Col::Row(ASSEMBLY_REF)],
    &[Col::U32, Col::U32, Col::U32, Col::Row(ASSEMBLY_REF)],
    &[Col::U32, Col::Str, Col::Blob],
    &[Col::U32, Col::U32, Col::Str, Col::Str, IMPLEMENTATION],
    &[Col::U32, Col::U32, Col::Str, IMPLEMENTATION],
    &[Col::Row(TYPE_DEF), Col::Row(TYPE_DEF)],
    &[Col::U16, Col::U16, TYPE_OR_METHOD_DEF, Col::Str],
    &[METHOD_DEF_OR_REF, Col::Blob],
    &[Col::Row(GENERIC_PARAM), TYPE_DEF_OR_REF],
];

#[derive(Clone, Default)]
struct Table {
    rows: u32,
    start: usize,
    row_size: usize,
    /// The offset in the row and the width of each column.
    cols: Vec<(usize, usize)>,
}

fn token(table: u8, row: u32) -> u32 {
    u32::from(table) << 24 | row
}

fn table_of(token: u32) -> u8 {
    (token >> 24) as u8
}

fn row_of(token: u32) -> u32 {
    token & 0x00FF_FFFF
}

fn le(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .rev()
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// One assembly file and the lookups that layouts and names need.
struct Image {
    data: Vec<u8>,
    sections: Vec<PeSection>,
    /// The file ranges of the heaps.
    strings: (usize, usize),
    blobs: (usize, usize),
    tables: Vec<Table>,
    name: String,
    /// Top-level types by namespace and name.
    top_level: HashMap<(String, String), u32>,
    nested: HashMap<(u32, String), u32>,
    enclosing: HashMap<u32, u32>,
    /// Packing and size of types that declare them.
    class_layout: HashMap<u32, (u32, u32)>,
    field_layout: HashMap<u32, u32>,
    generic_params: HashMap<u32, Vec<String>>,
    /// Static fields that each thread or context has its own copy of, by row.
    thread_static: HashSet<u32>,
}

impl Image {
    fn open(path: &Path) -> Result<Self, String> {
        let pe = PeFile::open(path)?;
        let (cli, _) = pe
            .directory(14)
            .ok_or_else(|| format!("{} is not a .NET assembly", path.display()))?;
        let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut image = Image {
            data,
            sections: pe.sections.clone(),
            strings: (0, 0),
            blobs: (0, 0),
            tables: vec![Table::default(); 64],
            name: String::new(),
            top_level: HashMap::new(),
            nested: HashMap::new(),
            enclosing: HashMap::new(),
            class_layout: HashMap::new(),
            field_layout: HashMap::new(),
            generic_params: HashMap::new(),
            thread_static: HashSet::new(),
        };
        image
            .read_metadata(cli)
            .ok_or_else(|| format!("{} has unreadable .NET metadata", path.display()))?;
        image.index();
        Ok(image)
    }

    fn offset(&self, rva: u32) -> Option<usize> {
        let rva = u64::from(rva);
        let section = self.sections.iter().find(|s| s.contains_rva(rva))?;
        let into = rva - section.rva;
        (into < section.raw_size).then_some((into + section.raw_offset) as usize)
    }

    fn num(&self, at: usize, len: usize) -> Option<u64> {
        Some(le(self.data.get(at..at.checked_add(len)?)?))
    }

    fn read_metadata(&mut self, cli_rva: u32) -> Option<()> {
        let cli = self.offset(cli_rva)?;
        let root = self.offset(self.num(cli + 8, 4)? as u32)?;
        if self.data.get(root..root + 4)? != b"BSJB" {
            return None;
        }
        let version = self.num(root + 12, 4)? as usize;
        let mut at = root.checked_add(16)?.checked_add(version)?;
        let streams = self.num(at + 2, 2)?;
        at += 4;
        let mut rows = None;
        for _ in 0..streams {
            let start = root.checked_add(self.num(at, 4)? as usize)?;
            let size = self.num(at + 4, 4)? as usize;
            at += 8;
            let name = self.data.get(at..at + 32.min(self.data.len() - at))?;
            let len = name.iter().position(|b| *b == 0)?;
            match &name[..len] {
                b"#~" | b"#-" => rows = Some(start),
                b"#Strings" => self.strings = (start, size),
                b"#Blob" => self.blobs = (start, size),
                _ => {}
            }
            at += (len + 4) & !3;
        }
        let rows = rows?;
        let heaps = self.num(rows + 6, 1)?;
        let valid = self.num(rows + 8, 8)?;
        let mut at = rows + 24;
        for table in 0..64 {
            if valid >> table & 1 == 1 {
                self.tables[table].rows = self.num(at, 4)? as u32;
                at += 4;
            }
        }
        // An undocumented flag for four extra bytes, which obfuscators set.
        if heaps & 0x40 != 0 {
            at += 4;
        }
        let counts: Vec<u32> = self.tables.iter().map(|t| t.rows).collect();
        let heap = |bit: u64| if heaps & bit != 0 { 4 } else { 2 };
        let width = |col: Col| match col {
            Col::U16 => 2,
            Col::U32 => 4,
            Col::Str => heap(1),
            Col::Guid => heap(2),
            Col::Blob => heap(4),
            Col::Row(table) => {
                // The pointer tables of an uncompressed image stand in for their targets.
                let count = match table {
                    FIELD | METHOD | PARAM | 0x14 | PROPERTY => {
                        counts[table as usize].max(counts[table as usize - 1])
                    }
                    _ => counts[table as usize],
                };
                if count > 0xFFFF { 4 } else { 2 }
            }
            Col::Coded(bits, tables) => {
                let most = tables
                    .iter()
                    .filter(|t| **t != NONE)
                    .map(|t| counts[*t as usize])
                    .max()
                    .unwrap_or(0);
                if most >= 1 << (16 - bits) { 4 } else { 2 }
            }
        };
        for (number, table) in self.tables.iter_mut().enumerate() {
            if table.rows == 0 {
                continue;
            }
            let mut offset = 0;
            for col in *SCHEMA.get(number)? {
                let size = width(*col);
                table.cols.push((offset, size));
                offset += size;
            }
            table.row_size = offset;
            table.start = at;
            at = at.checked_add(offset.checked_mul(table.rows as usize)?)?;
        }
        (at <= self.data.len()).then_some(())
    }

    fn rows(&self, table: u8) -> u32 {
        self.tables[table as usize].rows
    }

    /// A column of a row, which counts from 1. 0 when there is no such row.
    fn cell(&self, table: u8, row: u32, col: usize) -> u32 {
        let t = &self.tables[table as usize];
        if row == 0 || row > t.rows {
            return 0;
        }
        let (offset, width) = t.cols[col];
        self.num(t.start + (row as usize - 1) * t.row_size + offset, width)
            .unwrap_or(0) as u32
    }

    /// A coded index column as a token. 0 when it points nowhere.
    fn coded(&self, table: u8, row: u32, col: usize) -> u32 {
        let Col::Coded(bits, tables) = SCHEMA[table as usize][col] else {
            return 0;
        };
        let value = self.cell(table, row, col);
        match tables.get((value & ((1 << bits) - 1)) as usize) {
            Some(table) if *table != NONE && value >> bits != 0 => token(*table, value >> bits),
            _ => 0,
        }
    }

    fn string(&self, table: u8, row: u32, col: usize) -> String {
        let at = self.cell(table, row, col) as usize;
        let (start, size) = self.strings;
        let heap = start
            .checked_add(size)
            .and_then(|end| self.data.get(start..end))
            .and_then(|heap| heap.get(at..))
            .unwrap_or_default();
        let end = heap.iter().position(|b| *b == 0).unwrap_or(heap.len());
        String::from_utf8_lossy(&heap[..end]).into_owned()
    }

    fn blob(&self, table: u8, row: u32, col: usize) -> &[u8] {
        let at = self.cell(table, row, col) as usize;
        let (start, size) = self.blobs;
        let heap = start
            .checked_add(size)
            .and_then(|end| self.data.get(start..end))
            .and_then(|heap| heap.get(at..))
            .unwrap_or_default();
        let mut cursor = Cursor { bytes: heap, at: 0 };
        let len = cursor.compressed().unwrap_or(0) as usize;
        heap.get(cursor.at..cursor.at + len).unwrap_or_default()
    }

    /// The rows of a child table that a type owns, such as its fields.
    fn owned(&self, table: u8, row: u32, col: usize, child: u8, pointer: u8) -> Vec<u32> {
        let through = self.rows(pointer) > 0;
        let last = self.rows(if through { pointer } else { child });
        let start = self.cell(table, row, col).max(1);
        let end = if row < self.rows(table) {
            self.cell(table, row + 1, col)
        } else {
            last + 1
        };
        (start..end.min(last + 1))
            .map(|at| {
                if through {
                    self.cell(pointer, at, 0)
                } else {
                    at
                }
            })
            .collect()
    }

    fn fields(&self, type_row: u32) -> Vec<u32> {
        self.owned(TYPE_DEF, type_row, 4, FIELD, FIELD_PTR)
    }

    fn methods(&self, type_row: u32) -> Vec<u32> {
        self.owned(TYPE_DEF, type_row, 5, METHOD, METHOD_PTR)
    }

    /// The type whose field (column 4) or method (column 5) list holds a row.
    fn owner_of(&self, col: usize, member: u32) -> Option<u32> {
        let (pointer, child) = if col == 4 {
            (FIELD_PTR, FIELD)
        } else {
            (METHOD_PTR, METHOD)
        };
        if self.rows(pointer) > 0 {
            return (1..=self.rows(TYPE_DEF)).find(|row| {
                self.owned(TYPE_DEF, *row, col, child, pointer)
                    .contains(&member)
            });
        }
        // The lists are in order, and an empty one starts where the next does.
        let (mut low, mut high) = (1, self.rows(TYPE_DEF) + 1);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.cell(TYPE_DEF, middle, col) <= member {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        (low > 1).then(|| low - 1)
    }

    fn method_owner(&self, method_row: u32) -> Option<u32> {
        self.owner_of(5, method_row)
    }

    fn index(&mut self) {
        self.name = self.string(ASSEMBLY, 1, 7);
        for row in 1..=self.rows(NESTED_CLASS) {
            let inner = self.cell(NESTED_CLASS, row, 0);
            let outer = self.cell(NESTED_CLASS, row, 1);
            self.enclosing.insert(inner, outer);
        }
        for row in 1..=self.rows(TYPE_DEF) {
            let name = self.string(TYPE_DEF, row, 1);
            match self.enclosing.get(&row) {
                Some(outer) => self.nested.insert((*outer, name), row),
                None => {
                    let namespace = self.string(TYPE_DEF, row, 2);
                    self.top_level.insert((namespace, name), row)
                }
            };
        }
        for row in 1..=self.rows(CLASS_LAYOUT) {
            let layout = (
                self.cell(CLASS_LAYOUT, row, 0),
                self.cell(CLASS_LAYOUT, row, 1),
            );
            self.class_layout
                .insert(self.cell(CLASS_LAYOUT, row, 2), layout);
        }
        for row in 1..=self.rows(FIELD_LAYOUT) {
            self.field_layout.insert(
                self.cell(FIELD_LAYOUT, row, 1),
                self.cell(FIELD_LAYOUT, row, 0),
            );
        }
        // Sorted by owner and then by position.
        for row in 1..=self.rows(GENERIC_PARAM) {
            let owner = self.coded(GENERIC_PARAM, row, 2);
            let name = self.string(GENERIC_PARAM, row, 3);
            self.generic_params.entry(owner).or_default().push(name);
        }
        self.thread_static = thread_statics(self);
    }

    /// The namespace of a type and its name after those of the types around it.
    fn names(&self, type_token: u32) -> (String, Vec<String>) {
        let mut names = Vec::new();
        let mut at = type_token;
        for _ in 0..MAX_DEPTH {
            let (table, row) = (table_of(at), row_of(at));
            // Both tables have the name in column 1 and the namespace in column 2.
            names.insert(0, self.string(table, row, 1));
            let outer = match table {
                TYPE_DEF => self.enclosing.get(&row).map(|r| token(TYPE_DEF, *r)),
                _ => Some(self.coded(TYPE_REF, row, 0)).filter(|t| table_of(*t) == TYPE_REF),
            };
            match outer {
                Some(outer) => at = outer,
                None => return (self.string(table, row, 2), names),
            }
        }
        (String::new(), names)
    }

    fn is_named(&self, type_token: u32, namespace: &str, name: &str) -> bool {
        matches!(table_of(type_token), TYPE_DEF | TYPE_REF) && {
            let (ns, names) = self.names(type_token);
            ns == namespace && names.len() == 1 && names[0] == name
        }
    }

    /// The IL of a method.
    fn body(&self, method_row: u32) -> Option<&[u8]> {
        let rva = self.cell(METHOD, method_row, 0);
        // Native and runtime methods have no IL behind their RVA.
        if rva == 0 || self.cell(METHOD, method_row, 1) & 3 != 0 {
            return None;
        }
        let at = self.offset(rva)?;
        let first = self.num(at, 1)? as usize;
        let (start, len) = if first & 3 == 2 {
            (at + 1, first >> 2)
        } else {
            let header = (self.num(at, 2)? as usize >> 12) * 4;
            (at + header, self.num(at + 4, 4)? as usize)
        };
        self.data.get(start..start.checked_add(len)?)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn u8(&mut self) -> Option<u8> {
        let byte = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn compressed(&mut self) -> Option<u32> {
        let first = u32::from(self.u8()?);
        if first & 0x80 == 0 {
            return Some(first);
        }
        let second = u32::from(self.u8()?);
        if first & 0x40 == 0 {
            return Some((first & 0x3F) << 8 | second);
        }
        let (third, fourth) = (u32::from(self.u8()?), u32::from(self.u8()?));
        Some((first & 0x1F) << 24 | second << 16 | third << 8 | fourth)
    }

    fn type_token(&mut self) -> Option<u32> {
        let value = self.compressed()?;
        let table = *[TYPE_DEF, TYPE_REF, TYPE_SPEC].get((value & 3) as usize)?;
        Some(token(table, value >> 2))
    }

    /// Reads a type. `image` is the assembly its tokens belong to.
    fn ty(&mut self, image: usize, depth: usize) -> Option<Sig> {
        if depth > MAX_DEPTH {
            return None;
        }
        let element = self.u8()?;
        Some(match element {
            0x01..=0x0E | 0x16 | 0x18 | 0x19 | 0x1C => Sig::Primitive(element),
            0x0F => Sig::Pointer(Box::new(self.ty(image, depth + 1)?)),
            0x10 => Sig::ByRef(Box::new(self.ty(image, depth + 1)?)),
            0x11 | 0x12 => Sig::Named {
                image,
                token: self.type_token()?,
                value: element == 0x11,
                args: Vec::new(),
            },
            0x13 => Sig::Var(self.compressed()?),
            0x1E => Sig::MethodVar(self.compressed()?),
            0x14 => {
                let item = self.ty(image, depth + 1)?;
                let rank = self.compressed()?;
                // The sizes and then the lower bounds.
                for _ in 0..2 {
                    for _ in 0..self.compressed()? {
                        self.compressed()?;
                    }
                }
                Sig::Array(Box::new(item), rank)
            }
            0x15 => {
                let value = self.u8()? == 0x11;
                let token = self.type_token()?;
                let count = self.compressed()?;
                let args = (0..count)
                    .map(|_| self.ty(image, depth + 1))
                    .collect::<Option<_>>()?;
                Sig::Named {
                    image,
                    token,
                    value,
                    args,
                }
            }
            0x1B => {
                self.method(image, depth + 1)?;
                Sig::Function
            }
            0x1D => Sig::Array(Box::new(self.ty(image, depth + 1)?), 1),
            // A custom modifier says something about the type that follows it.
            0x1F | 0x20 => {
                self.type_token()?;
                self.ty(image, depth + 1)?
            }
            0x41 | 0x45 => self.ty(image, depth + 1)?,
            _ => return None,
        })
    }

    fn method(&mut self, image: usize, depth: usize) -> Option<MethodSig> {
        let convention = self.u8()?;
        if convention & 0x10 != 0 {
            self.compressed()?;
        }
        let count = self.compressed()?;
        let returns = self.ty(image, depth)?;
        let params = (0..count)
            .map(|_| self.ty(image, depth))
            .collect::<Option<_>>()?;
        Some(MethodSig { returns, params })
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Sig {
    Primitive(u8),
    Named {
        image: usize,
        token: u32,
        value: bool,
        args: Vec<Sig>,
    },
    Array(Box<Sig>, u32),
    Pointer(Box<Sig>),
    ByRef(Box<Sig>),
    /// A type parameter of the class.
    Var(u32),
    /// A type parameter of the method.
    MethodVar(u32),
    Function,
}

impl Sig {
    /// Puts type arguments in place of the class's type parameters.
    fn with_args(&self, with: &[Sig]) -> Sig {
        if with.is_empty() {
            return self.clone();
        }
        match self {
            Sig::Var(at) => with.get(*at as usize).cloned().unwrap_or(self.clone()),
            Sig::Named {
                image,
                token,
                value,
                args,
            } => Sig::Named {
                image: *image,
                token: *token,
                value: *value,
                args: args.iter().map(|arg| arg.with_args(with)).collect(),
            },
            Sig::Array(item, rank) => Sig::Array(Box::new(item.with_args(with)), *rank),
            Sig::Pointer(to) => Sig::Pointer(Box::new(to.with_args(with))),
            Sig::ByRef(to) => Sig::ByRef(Box::new(to.with_args(with))),
            other => other.clone(),
        }
    }
}

struct MethodSig {
    returns: Sig,
    params: Vec<Sig>,
}

/// Whether a type holds references the collector must see. Mono puts those fields first.
#[derive(Clone, Copy, PartialEq, Debug)]
enum References {
    No,
    Yes,
    /// It depends on a type argument, or the type is in an assembly that is not there.
    Unknown,
}

/// What a field of some type takes up.
struct Measure {
    size: Option<u32>,
    align: u32,
    references: References,
}

/// The layout of a class, with offsets that include the object header.
#[derive(Clone)]
struct Layout {
    size: Option<u32>,
    align: u32,
    references: References,
    /// The offset and size of each field by its row.
    fields: HashMap<u32, (Option<u32>, Option<u32>)>,
}

impl Layout {
    fn unknown() -> Self {
        Layout {
            size: None,
            align: 1,
            references: References::Unknown,
            fields: HashMap::new(),
        }
    }
}

/// The assembly, row, and type arguments of a class, and whether this is its static storage.
type LayoutKey = (usize, u32, String, bool);

/// A type name and its namespace. The name includes the types around it and type
/// arguments: `Pool<TKey, TValue>.Entry`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeName {
    pub namespace: String,
    pub name: String,
}

impl TypeName {
    pub fn full(&self) -> String {
        if self.namespace.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.namespace, self.name)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    Class,
    Struct,
    Interface,
    Enum,
    Delegate,
}

impl TypeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TypeKind::Class => "class",
            TypeKind::Struct => "struct",
            TypeKind::Interface => "interface",
            TypeKind::Enum => "enum",
            TypeKind::Delegate => "delegate",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClrType {
    pub token: u32,
    pub name: TypeName,
    pub kind: TypeKind,
    pub base: Option<TypeName>,
    pub interfaces: Vec<TypeName>,
    /// Bytes an instance takes: with its header for a class, without one for a struct.
    pub size: Option<u32>,
    /// The layout the source asked for with `[StructLayout]`, where the metadata shows it.
    pub layout: Option<String>,
    pub fields: Vec<ClrField>,
    pub methods: Vec<ClrMethod>,
    pub properties: Vec<ClrProperty>,
    /// The base class and interfaces that are in this assembly, as indexes into its types.
    base_index: Option<usize>,
    interface_indexes: Vec<usize>,
}

impl ClrType {
    /// Whether the compiler made this type, as it does for lambdas and coroutines.
    pub fn is_generated(&self) -> bool {
        self.name.name.starts_with('<') || self.name.name.contains(".<")
    }
}

#[derive(Clone, Debug)]
pub struct ClrField {
    pub token: u32,
    pub name: String,
    pub ty: String,
    pub access: &'static str,
    pub is_static: bool,
    /// A constant has a value in the metadata and no storage.
    pub constant: Option<String>,
    pub is_readonly: bool,
    /// From the start of the object, header included, or of the struct. For a static field
    /// it is from the start of the class's static storage.
    pub offset: Option<u32>,
    pub size: Option<u32>,
}

impl ClrField {
    pub fn is_const(&self) -> bool {
        self.constant.is_some()
    }

    pub fn signature(&self) -> String {
        let mut text = self.access.to_string();
        if self.is_const() {
            text.push_str(" const");
        } else if self.is_static {
            text.push_str(" static");
        }
        if self.is_readonly {
            text.push_str(" readonly");
        }
        format!("{text} {} {}", self.ty, self.name)
    }
}

#[derive(Clone, Debug)]
pub struct ClrMethod {
    pub token: u32,
    pub name: String,
    pub signature: String,
    pub is_static: bool,
    pub is_virtual: bool,
    pub params: usize,
    /// Where the IL is in the assembly file. Not the address of the compiled code.
    pub rva: Option<u32>,
    /// The library and entry point of a P/Invoke.
    pub import: Option<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct ClrProperty {
    pub name: String,
    pub signature: String,
}

/// What an instruction does with a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UseKind {
    Call,
    New,
    /// The method is taken as a delegate.
    Delegate,
    Read,
    Write,
    /// The field is passed by reference.
    Address,
}

impl UseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            UseKind::Call => "call",
            UseKind::New => "new",
            UseKind::Delegate => "delegate",
            UseKind::Read => "read",
            UseKind::Write => "write",
            UseKind::Address => "address",
        }
    }

    pub fn is_field(self) -> bool {
        matches!(self, UseKind::Read | UseKind::Write | UseKind::Address)
    }
}

/// A method call or field access in a method body.
#[derive(Clone, Debug)]
pub struct MemberUse {
    pub kind: UseKind,
    pub il_offset: u32,
    pub owner: TypeName,
    pub name: String,
    /// What a generic method is called with, such as `<Player>`. Empty for any other member.
    pub type_args: String,
    /// The type of a field, or the parameter types of a method.
    pub ty: String,
    /// The definition's token when it is in this assembly.
    pub definition: Option<u32>,
    pub is_static: bool,
    pub offset: Option<u32>,
}

impl MemberUse {
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.owner.full(), self.name)
    }
}

/// An assembly and those it refers to in the same folder.
pub struct ClrAssembly {
    dir: PathBuf,
    pointer: u32,
    /// Whether Unity's Mono loads this assembly. Other runtimes lay classes out differently.
    unity_mono: bool,
    images: Mutex<Vec<Arc<Image>>>,
    by_name: Mutex<HashMap<String, Option<usize>>>,
    layouts: Mutex<HashMap<LayoutKey, Arc<Layout>>>,
    types: Vec<ClrType>,
}

impl std::fmt::Debug for ClrAssembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClrAssembly")
            .field("dir", &self.dir)
            .field("types", &self.types.len())
            .finish()
    }
}

/// The type parameters in scope when a signature is written out.
#[derive(Default)]
struct Scope<'a> {
    class: &'a [String],
    method: &'a [String],
}

impl ClrAssembly {
    pub fn open(path: &Path) -> Result<Self, String> {
        let image = Image::open(path)?;
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut assembly = ClrAssembly {
            pointer: pointer_size(&dir),
            unity_mono: is_unity_mono(&dir),
            dir,
            by_name: Mutex::new(HashMap::from([(image.name.to_ascii_lowercase(), Some(0))])),
            images: Mutex::new(vec![Arc::new(image)]),
            layouts: Mutex::default(),
            types: Vec::new(),
        };
        assembly.types = assembly.read_types();
        Ok(assembly)
    }

    /// The types this assembly defines, in metadata order.
    pub fn types(&self) -> &[ClrType] {
        &self.types
    }

    /// Whether the offsets are known to follow Unity's Mono. Without it there are none.
    pub fn is_unity_mono(&self) -> bool {
        self.unity_mono
    }

    /// The bytes before the first field of an object.
    pub fn header_size(&self) -> u32 {
        self.pointer * 2
    }

    /// The method with this token and the type it is in.
    pub fn method(&self, method: u32) -> Option<(&ClrType, &ClrMethod)> {
        // Types own their methods in order, so the owner is the last that starts at or
        // before this one. Uncompressed metadata can break that, so search then.
        let find = |ty: &'_ ClrType| ty.methods.iter().position(|m| m.token == method);
        let after = self
            .types
            .partition_point(|t| t.methods.first().is_none_or(|m| m.token <= method));
        let near = self.types[..after]
            .iter()
            .rev()
            .find(|t| !t.methods.is_empty());
        near.into_iter()
            .chain(&self.types)
            .find_map(|ty| find(ty).map(|at| (ty, &ty.methods[at])))
    }

    /// The base classes of a type that are in this assembly, nearest first.
    pub fn bases<'a>(&'a self, ty: &'a ClrType) -> Vec<&'a ClrType> {
        let mut out: Vec<&ClrType> = Vec::new();
        let mut at = ty.base_index;
        while let Some(base) = at.and_then(|index| self.types.get(index)) {
            if base.token == ty.token || out.iter().any(|seen| seen.token == base.token) {
                break;
            }
            out.push(base);
            at = base.base_index;
        }
        out
    }

    /// The instance fields a type gets from its base classes, with the class each is
    /// declared in. The nearest base comes first, wherever it is defined.
    pub fn inherited_fields(&self, ty: &ClrType) -> Vec<(TypeName, ClrField)> {
        let mut out = Vec::new();
        let (mut image, mut row) = (0, row_of(ty.token));
        let mut args: Vec<Sig> = Vec::new();
        for _ in 0..MAX_DEPTH {
            let Some(Sig::Named {
                image: next,
                token,
                args: next_args,
                ..
            }) = self.base_sig(image, row).map(|sig| sig.with_args(&args))
            else {
                break;
            };
            let Some((base_image, base_row)) = self.resolve(next, token) else {
                break;
            };
            let sig = Sig::Named {
                image: next,
                token,
                value: false,
                args: next_args.clone(),
            };
            (image, row, args) = (base_image, base_row, next_args);
            let source = self.image(image);
            let scope_names = source
                .generic_params
                .get(&token_def(row))
                .cloned()
                .unwrap_or_default();
            let scope = Scope {
                class: &scope_names,
                method: &[],
            };
            let name = self.name_of(&sig, &scope);
            let layout = self.layout(image, row, &args, 0);
            for field in source.fields(row) {
                if source.cell(FIELD, field, 0) & 0x10 == 0 {
                    let field = self.read_field(&source, image, field, &args, &scope, &layout, 0);
                    out.push((name.clone(), field));
                }
            }
        }
        out
    }

    /// The methods in this assembly that a call may name to reach `method`: the ones it
    /// overrides in base classes and the interface methods it implements.
    pub fn declarations(&self, method: u32) -> Vec<u32> {
        let Some((ty, target)) = self.method(method) else {
            return Vec::new();
        };
        if !target.is_virtual {
            return Vec::new();
        }
        let mut sources = self.bases(ty);
        let interfaces: BTreeSet<usize> = std::iter::once(ty)
            .chain(sources.iter().copied())
            .flat_map(|ty| ty.interface_indexes.iter().copied())
            .collect();
        sources.extend(interfaces.into_iter().filter_map(|at| self.types.get(at)));
        // An explicit implementation is named after its interface.
        let simple = simple_member(&target.name);
        sources
            .into_iter()
            .flat_map(|ty| &ty.methods)
            .filter(|m| m.is_virtual && m.params == target.params && m.token != method)
            .filter(|m| m.name == target.name || m.name == simple)
            .map(|m| m.token)
            .collect()
    }

    /// The calls and field accesses in a method, in the order they run through the IL.
    pub fn uses(&self, method: u32) -> Vec<MemberUse> {
        let image = self.image(0);
        let Some(code) = image.body(row_of(method)) else {
            return Vec::new();
        };
        let class_params = self
            .method(method)
            .and_then(|(ty, _)| image.generic_params.get(&ty.token));
        let scope = Scope {
            class: class_params.map_or(&[], Vec::as_slice),
            method: image.generic_params.get(&method).map_or(&[], Vec::as_slice),
        };
        instructions(code)
            .into_iter()
            .filter_map(|(at, kind, target)| self.member(&image, at, kind, target, &scope))
            .collect()
    }

    /// The methods whose IL uses one of these methods or fields, and how.
    pub fn users(&self, definitions: &[u32]) -> Vec<(u32, u32, UseKind)> {
        let image = self.image(0);
        // Another way to write a definition: through a generic instance.
        let mut names: HashMap<u32, u32> = definitions.iter().map(|d| (*d, *d)).collect();
        for row in 1..=image.rows(MEMBER_REF) {
            let member = token(MEMBER_REF, row);
            if let Some(found) = self.definition(&image, member)
                && definitions.contains(&found)
            {
                names.insert(member, found);
            }
        }
        for row in 1..=image.rows(METHOD_SPEC) {
            if let Some(found) = names.get(&image.coded(METHOD_SPEC, row, 0)).copied() {
                names.insert(token(METHOD_SPEC, row), found);
            }
        }
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for row in 1..=image.rows(METHOD) {
            for (_, kind, target) in image.body(row).map(instructions).unwrap_or_default() {
                if let Some(found) = names.get(&target)
                    && seen.insert((row, *found, kind))
                {
                    out.push((token(METHOD, row), *found, kind));
                }
            }
        }
        out
    }

    fn image(&self, at: usize) -> Arc<Image> {
        let images = self.images.lock().unwrap_or_else(|e| e.into_inner());
        images[at].clone()
    }

    /// Finds an assembly in the game's folder.
    fn load(&self, name: &str) -> Option<usize> {
        let key = name.to_ascii_lowercase();
        // The name comes from the file being read, so it must not lead out of the folder.
        if key.is_empty() || key.contains(['/', '\\', ':']) {
            return None;
        }
        let mut by_name = self.by_name.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = by_name.get(&key) {
            return *found;
        }
        let image = ["dll", "exe"]
            .iter()
            .map(|extension| self.dir.join(format!("{name}.{extension}")))
            .filter(|path| path.is_file())
            .find_map(|path| Image::open(&path).ok());
        let at = image.map(|image| {
            let mut images = self.images.lock().unwrap_or_else(|e| e.into_inner());
            images.push(Arc::new(image));
            images.len() - 1
        });
        by_name.insert(key, at);
        at
    }

    /// The assembly and row that define a type.
    fn resolve(&self, image: usize, type_token: u32) -> Option<(usize, u32)> {
        self.resolve_at(image, type_token, 0)
    }

    fn resolve_at(&self, at: usize, type_token: u32, depth: usize) -> Option<(usize, u32)> {
        if depth > MAX_DEPTH {
            return None;
        }
        let row = row_of(type_token);
        match table_of(type_token) {
            TYPE_DEF => Some((at, row)),
            TYPE_REF => {
                let image = self.image(at);
                let name = image.string(TYPE_REF, row, 1);
                let scope = image.coded(TYPE_REF, row, 0);
                if table_of(scope) == TYPE_REF {
                    let (owner, outer) = self.resolve_at(at, scope, depth + 1)?;
                    let found = *self.image(owner).nested.get(&(outer, name))?;
                    return Some((owner, found));
                }
                let target = if table_of(scope) == ASSEMBLY_REF {
                    self.load(&image.string(ASSEMBLY_REF, row_of(scope), 6))?
                } else {
                    at
                };
                self.exported(target, (image.string(TYPE_REF, row, 2), name), depth)
            }
            TYPE_SPEC => match self.sig(at, type_token)? {
                Sig::Named { image, token, .. } => self.resolve_at(image, token, depth + 1),
                _ => None,
            },
            _ => None,
        }
    }

    /// Finds a top-level type, following the forwards that `UnityEngine.dll` and
    /// `netstandard.dll` are made of.
    fn exported(&self, at: usize, name: (String, String), depth: usize) -> Option<(usize, u32)> {
        let image = self.image(at);
        if let Some(row) = image.top_level.get(&name) {
            return Some((at, *row));
        }
        if depth > MAX_DEPTH {
            return None;
        }
        let forward = (1..=image.rows(EXPORTED_TYPE)).find(|row| {
            image.string(EXPORTED_TYPE, *row, 2) == name.1
                && image.string(EXPORTED_TYPE, *row, 3) == name.0
        })?;
        let to = image.coded(EXPORTED_TYPE, forward, 4);
        if table_of(to) != ASSEMBLY_REF {
            return None;
        }
        let target = self.load(&image.string(ASSEMBLY_REF, row_of(to), 6))?;
        self.exported(target, name, depth + 1)
    }

    /// The type a definition, reference, or specification token stands for.
    fn sig(&self, at: usize, type_token: u32) -> Option<Sig> {
        match table_of(type_token) {
            TYPE_SPEC => {
                let image = self.image(at);
                let bytes = image.blob(TYPE_SPEC, row_of(type_token), 0);
                Cursor { bytes, at: 0 }.ty(at, 0)
            }
            TYPE_DEF | TYPE_REF => Some(Sig::Named {
                image: at,
                token: type_token,
                value: false,
                args: Vec::new(),
            }),
            _ => None,
        }
    }

    fn base_sig(&self, at: usize, row: u32) -> Option<Sig> {
        let base = self.image(at).coded(TYPE_DEF, row, 3);
        self.sig(at, base)
    }

    fn kind(&self, at: usize, row: u32) -> TypeKind {
        let image = self.image(at);
        if image.cell(TYPE_DEF, row, 0) & 0x20 != 0 {
            return TypeKind::Interface;
        }
        let base = image.coded(TYPE_DEF, row, 3);
        if image.is_named(base, "System", "Enum") {
            TypeKind::Enum
        } else if image.is_named(base, "System", "ValueType")
            && !image.is_named(token_def(row), "System", "Enum")
        {
            TypeKind::Struct
        } else if image.is_named(base, "System", "MulticastDelegate") {
            TypeKind::Delegate
        } else {
            TypeKind::Class
        }
    }

    fn field_sig(&self, image: &Image, at: usize, field: u32) -> Option<Sig> {
        let mut cursor = Cursor {
            bytes: image.blob(FIELD, field, 2),
            at: 0,
        };
        (cursor.u8()? == 6).then(|| cursor.ty(at, 0))?
    }

    /// `mono_type_size` and `type_has_references`.
    fn measure(&self, sig: &Sig, corlib: bool, depth: usize) -> Measure {
        let plain = |size: u32| Measure {
            size: Some(size),
            align: size.max(1),
            references: References::No,
        };
        let reference = Measure {
            size: Some(self.pointer),
            align: self.pointer,
            references: References::Yes,
        };
        let unknown = Measure {
            size: None,
            align: 1,
            references: References::Unknown,
        };
        match sig {
            Sig::Primitive(element) => match element {
                0x01 => plain(0),
                0x02 | 0x04 | 0x05 => plain(1),
                0x03 | 0x06 | 0x07 => plain(2),
                0x08 | 0x09 | 0x0C => plain(4),
                0x0A | 0x0B | 0x0D => plain(8),
                // The core library keeps object addresses in some of its UIntPtr fields.
                0x19 if corlib => reference,
                0x18 | 0x19 => plain(self.pointer),
                0x0E | 0x1C => reference,
                _ => unknown,
            },
            Sig::Array(..) => reference,
            Sig::Named { value: false, .. } => reference,
            Sig::Pointer(_) | Sig::ByRef(_) | Sig::Function => plain(self.pointer),
            Sig::Var(_) | Sig::MethodVar(_) => unknown,
            Sig::Named {
                image, token, args, ..
            } => {
                let Some((at, row)) = self.resolve(*image, *token) else {
                    return unknown;
                };
                if depth > MAX_DEPTH {
                    return unknown;
                }
                if self.kind(at, row) == TypeKind::Enum {
                    let source = self.image(at);
                    let value = source
                        .fields(row)
                        .into_iter()
                        .find(|field| source.cell(FIELD, *field, 0) & 0x10 == 0)
                        .and_then(|field| self.field_sig(&source, at, field));
                    return value.map_or(unknown, |sig| self.measure(&sig, false, depth + 1));
                }
                let layout = self.layout(at, row, args, depth + 1);
                Measure {
                    size: layout
                        .size
                        .map(|size| size.saturating_sub(self.header_size())),
                    align: layout.align,
                    references: layout.references,
                }
            }
        }
    }

    /// The instance layout of a class.
    fn layout(&self, at: usize, row: u32, args: &[Sig], depth: usize) -> Arc<Layout> {
        if depth > MAX_DEPTH || !self.unity_mono {
            return Arc::new(Layout::unknown());
        }
        self.cached_layout((at, row, format!("{args:?}"), false), || {
            self.instance_layout(at, row, args, depth)
        })
    }

    /// The layout of a class's static storage. It is worked out apart from the instance,
    /// since a static field may be of the class it is in.
    fn statics(&self, at: usize, row: u32, args: &[Sig]) -> Arc<Layout> {
        self.cached_layout((at, row, format!("{args:?}"), true), || {
            let mut out = Layout::unknown();
            let image = self.image(at);
            let mut end = self.unity_mono.then_some(0u32);
            for (field, measure) in self.stored_fields(at, row, args, true, 0) {
                let offset = match measure.size {
                    Some(_) => end.map(|end| end.next_multiple_of(measure.align)),
                    None => None,
                };
                end = offset
                    .zip(measure.size)
                    .map(|(at, len)| at.saturating_add(len));
                // Mono sets room aside for these but keeps the values somewhere else.
                let shared = offset.filter(|_| !image.thread_static.contains(&field));
                out.fields.insert(field, (shared, measure.size));
            }
            out
        })
    }

    fn cached_layout(&self, key: LayoutKey, compute: impl FnOnce() -> Layout) -> Arc<Layout> {
        let layouts = || self.layouts.lock().unwrap_or_else(|e| e.into_inner());
        let found = layouts().get(&key).cloned();
        found.unwrap_or_else(|| {
            let layout = Arc::new(compute());
            layouts().insert(key, layout.clone());
            layout
        })
    }

    /// The static or instance fields of a class that take up storage, and how much.
    fn stored_fields(
        &self,
        at: usize,
        row: u32,
        args: &[Sig],
        statics: bool,
        depth: usize,
    ) -> Vec<(u32, Measure)> {
        let image = self.image(at);
        let corlib = image.name.eq_ignore_ascii_case("mscorlib");
        image
            .fields(row)
            .into_iter()
            .filter(|field| {
                let flags = image.cell(FIELD, *field, 0);
                // A constant is compiled into its uses and is never stored.
                flags & 0x40 == 0 && (flags & 0x10 != 0) == statics
            })
            .map(|field| {
                let sig = self
                    .field_sig(&image, at, field)
                    .map_or(Sig::Primitive(0), |sig| sig.with_args(args));
                (field, self.measure(&sig, corlib, depth))
            })
            .collect()
    }

    /// Lays an instance out the way `mono_class_layout_fields` does.
    fn instance_layout(&self, at: usize, row: u32, args: &[Sig], depth: usize) -> Layout {
        let image = self.image(at);
        let header = self.header_size();
        let base = image.coded(TYPE_DEF, row, 3);
        let parent = match self.sig(at, base).map(|sig| sig.with_args(args)) {
            Some(Sig::Named {
                image: from,
                token,
                args,
                ..
            }) => match self.resolve(from, token) {
                Some((at, row)) => self.layout(at, row, &args, depth + 1),
                // These have no fields, so their size is known without the core library.
                None if ["Object", "ValueType", "Enum"]
                    .iter()
                    .any(|name| image.is_named(base, "System", name)) =>
                {
                    Arc::new(Layout {
                        size: Some(header),
                        align: 1,
                        references: References::No,
                        fields: HashMap::new(),
                    })
                }
                None => Arc::new(Layout::unknown()),
            },
            _ => Arc::new(Layout {
                size: Some(header),
                align: 1,
                references: References::No,
                fields: HashMap::new(),
            }),
        };
        let corlib = image.name.eq_ignore_ascii_case("mscorlib");
        let mode = image.cell(TYPE_DEF, row, 0) & 0x18;
        let (packing, declared) = image.class_layout.get(&row).copied().unwrap_or((0, 0));
        let fields = self.stored_fields(at, row, args, false, depth);
        let mut out = Layout {
            size: parent.size.map(|size| size + declared),
            align: parent.align,
            references: parent.references,
            fields: HashMap::new(),
        };
        for (_, measure) in &fields {
            out.references = match (out.references, measure.references) {
                (References::Yes, _) | (_, References::Yes) => References::Yes,
                (References::Unknown, _) | (_, References::Unknown) => References::Unknown,
                _ => References::No,
            };
        }
        let align_of = |measure: &Measure| {
            let align = match packing {
                0 => measure.align,
                packing => measure.align.min(packing),
            };
            match measure.references {
                References::Yes => align.max(self.pointer),
                _ => align,
            }
        };
        if mode == 0x10 {
            for (field, measure) in &fields {
                let offset = image.field_layout.get(field).map(|offset| offset + header);
                let align = match packing {
                    0 => measure.align,
                    packing => measure.align.min(packing),
                };
                out.align = out.align.max(align);
                out.size = match (out.size, offset, measure.size) {
                    (Some(size), Some(offset), Some(len)) => {
                        Some(size.max(offset.saturating_add(len)))
                    }
                    _ => None,
                };
                out.fields.insert(*field, (offset, measure.size));
            }
            if declared == 0 {
                out.size = out.size.map(|size| size.next_multiple_of(out.align));
            }
        } else {
            // A class with automatic layout holds its references first. List<T> does not,
            // because Unity's native code reads it.
            let list =
                corlib && image.is_named(token_def(row), "System.Collections.Generic", "List`1");
            let by_value = self.kind(at, row) == TypeKind::Struct;
            let references_first = mode == 0 && !by_value && !list;
            let passes: &[Option<bool>] = if references_first {
                &[Some(true), Some(false)]
            } else {
                &[None]
            };
            let mut end = parent.size;
            for pass in passes {
                for (field, measure) in &fields {
                    let mine = match (pass, measure.references) {
                        (None, _) => true,
                        (Some(first), References::Yes) => *first,
                        (Some(first), References::No) => !*first,
                        // It may take space in either pass, so neither is known after it.
                        (Some(_), References::Unknown) => true,
                    };
                    if !mine {
                        continue;
                    }
                    let align = align_of(measure);
                    out.align = out.align.max(align);
                    let offset = match measure.size {
                        Some(_) => end.map(|end| end.next_multiple_of(align)),
                        None => None,
                    };
                    end = offset
                        .zip(measure.size)
                        .map(|(at, len)| at.saturating_add(len));
                    out.fields.insert(*field, (offset, measure.size));
                }
                out.size = match (out.size, end) {
                    (Some(size), Some(end)) => Some(size.max(end).next_multiple_of(out.align)),
                    _ => None,
                };
            }
        }
        out
    }

    /// Writes a type the way C# does, without its namespace.
    fn write(&self, sig: &Sig, scope: &Scope) -> String {
        match sig {
            Sig::Named { .. } => self.name_of(sig, scope).name,
            Sig::Primitive(element) => match element {
                0x01 => "void",
                0x02 => "bool",
                0x03 => "char",
                0x04 => "sbyte",
                0x05 => "byte",
                0x06 => "short",
                0x07 => "ushort",
                0x08 => "int",
                0x09 => "uint",
                0x0A => "long",
                0x0B => "ulong",
                0x0C => "float",
                0x0D => "double",
                0x0E => "string",
                0x16 => "TypedReference",
                0x18 => "IntPtr",
                0x19 => "UIntPtr",
                0x1C => "object",
                _ => "?",
            }
            .to_string(),
            Sig::Array(item, rank) => {
                let commas = ",".repeat((*rank as usize).clamp(1, 32) - 1);
                // C# writes the outer dimensions of an array of arrays first.
                let item = self.write(item, scope);
                let own = item.rfind('>').map_or(0, |at| at + 1);
                match item[own..].find('[').map(|at| own + at) {
                    Some(at) => format!("{}[{commas}]{}", &item[..at], &item[at..]),
                    None => format!("{item}[{commas}]"),
                }
            }
            Sig::Pointer(to) => format!("{}*", self.write(to, scope)),
            Sig::ByRef(to) => format!("ref {}", self.write(to, scope)),
            Sig::Var(at) => scope
                .class
                .get(*at as usize)
                .cloned()
                .unwrap_or_else(|| format!("T{at}")),
            Sig::MethodVar(at) => scope
                .method
                .get(*at as usize)
                .cloned()
                .unwrap_or_else(|| format!("M{at}")),
            Sig::Function => "delegate*".to_string(),
        }
    }

    fn name_of(&self, sig: &Sig, scope: &Scope) -> TypeName {
        let Sig::Named {
            image, token, args, ..
        } = sig
        else {
            return TypeName {
                namespace: String::new(),
                name: self.write(sig, scope),
            };
        };
        let (namespace, names) = self.image(*image).names(*token);
        let args: Vec<String> = args.iter().map(|arg| self.write(arg, scope)).collect();
        if namespace == "System" && names == ["Nullable`1"] && args.len() == 1 {
            return TypeName {
                namespace: String::new(),
                name: format!("{}?", args[0]),
            };
        }
        TypeName {
            namespace,
            name: with_type_args(&names, &args),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn read_field(
        &self,
        image: &Image,
        at: usize,
        field: u32,
        args: &[Sig],
        scope: &Scope,
        layout: &Layout,
        header: u32,
    ) -> ClrField {
        let flags = image.cell(FIELD, field, 0);
        let ty = self
            .field_sig(image, at, field)
            .map(|sig| self.write(&sig.with_args(args), scope));
        let (offset, size) = layout.fields.get(&field).copied().unwrap_or((None, None));
        let is_static = flags & 0x10 != 0;
        ClrField {
            token: token(FIELD, field),
            name: image.string(FIELD, field, 1),
            ty: ty.unwrap_or_else(|| "?".into()),
            access: access(flags),
            is_static,
            constant: None,
            is_readonly: flags & 0x20 != 0,
            offset: match offset {
                Some(offset) if !is_static => Some(offset.saturating_sub(header)),
                other => other,
            },
            size,
        }
    }

    fn read_types(&self) -> Vec<ClrType> {
        let image = self.image(0);
        let mut constants: HashMap<u32, String> = HashMap::new();
        for row in 1..=image.rows(CONSTANT) {
            let owner = image.coded(CONSTANT, row, 1);
            if table_of(owner) == FIELD {
                let kind = image.cell(CONSTANT, row, 0) as u8;
                constants.insert(owner, constant(kind, image.blob(CONSTANT, row, 2)));
            }
        }
        let mut interfaces: HashMap<u32, Vec<u32>> = HashMap::new();
        for row in 1..=image.rows(INTERFACE_IMPL) {
            interfaces
                .entry(image.cell(INTERFACE_IMPL, row, 0))
                .or_default()
                .push(image.coded(INTERFACE_IMPL, row, 1));
        }
        let mut imports: HashMap<u32, (String, String)> = HashMap::new();
        for row in 1..=image.rows(IMPL_MAP) {
            let library = image.string(MODULE_REF, image.cell(IMPL_MAP, row, 3), 0);
            let entry = image.string(IMPL_MAP, row, 2);
            imports.insert(image.coded(IMPL_MAP, row, 1), (library, entry));
        }
        let mut properties: HashMap<u32, Vec<u32>> = HashMap::new();
        for row in 1..=image.rows(PROPERTY_MAP) {
            properties.insert(
                image.cell(PROPERTY_MAP, row, 0),
                image.owned(PROPERTY_MAP, row, 1, PROPERTY, PROPERTY - 1),
            );
        }
        // The getter and setter of each property.
        let mut accessors: HashMap<u32, Vec<(u32, u32)>> = HashMap::new();
        for row in 1..=image.rows(METHOD_SEMANTICS) {
            let method = image.cell(METHOD_SEMANTICS, row, 1);
            let role = image.cell(METHOD_SEMANTICS, row, 0);
            accessors
                .entry(image.coded(METHOD_SEMANTICS, row, 2))
                .or_default()
                .push((role, method));
        }

        // Row 1 holds the module's global functions and is not a type.
        (2..=image.rows(TYPE_DEF))
            .map(|row| {
                let params = image
                    .generic_params
                    .get(&token_def(row))
                    .cloned()
                    .unwrap_or_default();
                let scope = Scope {
                    class: &params,
                    method: &[],
                };
                let (namespace, names) = image.names(token_def(row));
                let kind = self.kind(0, row);
                let layout = self.layout(0, row, &[], 0);
                let statics = self.statics(0, row, &[]);
                // A struct is stored inside other things without a header.
                let header = match kind {
                    TypeKind::Struct | TypeKind::Enum => self.header_size(),
                    _ => 0,
                };
                let fields = image
                    .fields(row)
                    .into_iter()
                    .map(|at| {
                        let is_static = image.cell(FIELD, at, 0) & 0x10 != 0;
                        let layout = if is_static { &statics } else { &layout };
                        let mut field = self.read_field(&image, 0, at, &[], &scope, layout, header);
                        field.constant = constants.get(&field.token).cloned();
                        field
                    })
                    .collect();
                let methods = image
                    .methods(row)
                    .into_iter()
                    .map(|at| {
                        let import = imports.get(&token(METHOD, at)).cloned();
                        self.read_method(&image, at, kind, &names, &params, import)
                    })
                    .collect();
                let properties = properties
                    .get(&row)
                    .into_iter()
                    .flatten()
                    .filter_map(|at| {
                        self.read_property(
                            &image,
                            *at,
                            accessors.get(&token(PROPERTY, *at)),
                            &scope,
                        )
                    })
                    .collect();
                let base = image.coded(TYPE_DEF, row, 3);
                let implemented = interfaces.get(&row).cloned().unwrap_or_default();
                let here = |type_token: u32| match self.resolve(0, type_token) {
                    Some((0, row)) => (row as usize).checked_sub(2),
                    _ => None,
                };
                let name = |type_token: u32| {
                    self.sig(0, type_token)
                        .map(|sig| self.name_of(&sig, &scope))
                };
                ClrType {
                    token: token_def(row),
                    name: TypeName {
                        namespace,
                        name: with_type_args(&names, &params),
                    },
                    kind,
                    base: name(base),
                    interfaces: implemented.iter().filter_map(|t| name(*t)).collect(),
                    size: match kind {
                        TypeKind::Interface => None,
                        _ => layout.size.map(|size| size.saturating_sub(header)),
                    },
                    layout: declared_layout(&image, row, kind),
                    fields,
                    methods,
                    properties,
                    base_index: here(base),
                    interface_indexes: implemented.iter().filter_map(|t| here(*t)).collect(),
                }
            })
            .collect()
    }

    fn read_method(
        &self,
        image: &Image,
        row: u32,
        kind: TypeKind,
        type_names: &[String],
        class_params: &[String],
        import: Option<(String, String)>,
    ) -> ClrMethod {
        let flags = image.cell(METHOD, row, 2);
        let name = image.string(METHOD, row, 3);
        let own_params = image
            .generic_params
            .get(&token(METHOD, row))
            .cloned()
            .unwrap_or_default();
        let scope = Scope {
            class: class_params,
            method: &own_params,
        };
        let sig = Cursor {
            bytes: image.blob(METHOD, row, 4),
            at: 0,
        }
        .method(0, 0);
        let mut words: Vec<String> = Vec::new();
        if kind != TypeKind::Interface {
            words.push(access(flags).into());
        }
        let is_static = flags & 0x10 != 0;
        let is_virtual = flags & 0x40 != 0;
        if is_static {
            words.push("static".into());
        }
        if import.is_some() {
            words.push("extern".into());
        }
        if kind != TypeKind::Interface && is_virtual {
            let new_slot = flags & 0x100 != 0;
            let is_final = flags & 0x20 != 0;
            match (flags & 0x400 != 0, new_slot, is_final) {
                (true, true, _) => words.push("abstract".into()),
                (true, false, _) => words.push("abstract override".into()),
                // An implemented interface method that is not virtual in the source.
                (false, true, true) => {}
                (false, true, false) => words.push("virtual".into()),
                (false, false, _) => words.push("override".into()),
            }
        }
        // A constructor is written with the name of its class.
        let shown = if name == ".ctor" || name == ".cctor" {
            let class = type_names.last().map_or("", String::as_str);
            without_arity(class).to_string()
        } else {
            if let Some(sig) = &sig {
                words.push(self.write(&sig.returns, &scope));
            }
            name.clone()
        };
        let generic = if own_params.is_empty() {
            String::new()
        } else {
            format!("<{}>", own_params.join(", "))
        };
        let mut param_names: HashMap<u32, (u32, String)> = HashMap::new();
        for at in image.owned(METHOD, row, 5, PARAM, PARAM - 1) {
            param_names.insert(
                image.cell(PARAM, at, 1),
                (image.cell(PARAM, at, 0), image.string(PARAM, at, 2)),
            );
        }
        let params = sig.map(|sig| sig.params).unwrap_or_default();
        let written: Vec<String> = params
            .iter()
            .enumerate()
            .map(|(at, sig)| {
                let mut ty = self.write(sig, &scope);
                let Some((flags, name)) = param_names.get(&(at as u32 + 1)) else {
                    return ty;
                };
                if flags & 2 != 0 && matches!(sig, Sig::ByRef(_)) {
                    ty = ty.replacen("ref ", "out ", 1);
                }
                format!("{ty} {name}")
            })
            .collect();
        words.push(format!("{shown}{generic}({})", written.join(", ")));
        ClrMethod {
            token: token(METHOD, row),
            name,
            signature: words.join(" "),
            is_static,
            is_virtual,
            params: params.len(),
            rva: Some(image.cell(METHOD, row, 0)).filter(|rva| *rva != 0),
            import,
        }
    }

    fn read_property(
        &self,
        image: &Image,
        row: u32,
        accessors: Option<&Vec<(u32, u32)>>,
        scope: &Scope,
    ) -> Option<ClrProperty> {
        let name = image.string(PROPERTY, row, 1);
        let mut cursor = Cursor {
            bytes: image.blob(PROPERTY, row, 2),
            at: 0,
        };
        let sig = cursor.method(0, 0)?;
        let mut words = Vec::new();
        let mut body = String::new();
        for (role, method) in accessors.into_iter().flatten() {
            let flags = image.cell(METHOD, *method, 2);
            if words.is_empty() {
                words.push(access(flags).to_string());
                if flags & 0x10 != 0 {
                    words.push("static".into());
                }
            }
            match role {
                1 => body.push_str(" set;"),
                2 => body.push_str(" get;"),
                _ => {}
            }
        }
        words.push(self.write(&sig.returns, scope));
        words.push(name.clone());
        Some(ClrProperty {
            name,
            signature: format!("{} {{{body} }}", words.join(" ")),
        })
    }

    /// The definition in this assembly that a member token stands for.
    fn definition(&self, image: &Image, member: u32) -> Option<u32> {
        match table_of(member) {
            FIELD | METHOD => Some(member),
            METHOD_SPEC => self.definition(image, image.coded(METHOD_SPEC, row_of(member), 0)),
            MEMBER_REF => {
                let row = row_of(member);
                let owner = image.coded(MEMBER_REF, row, 0);
                if table_of(owner) == METHOD {
                    return Some(owner);
                }
                let (0, type_row) = self.resolve(0, owner)? else {
                    return None;
                };
                self.find_member(image, type_row, member)
            }
            _ => None,
        }
    }

    /// The field or method of a type that a member reference in the same assembly names.
    fn find_member(&self, image: &Image, type_row: u32, member: u32) -> Option<u32> {
        let row = row_of(member);
        let name = image.string(MEMBER_REF, row, 1);
        let blob = image.blob(MEMBER_REF, row, 2);
        if blob.first() == Some(&6) {
            let field = image
                .fields(type_row)
                .into_iter()
                .find(|at| image.string(FIELD, *at, 1) == name)?;
            return Some(token(FIELD, field));
        }
        let named: Vec<u32> = image
            .methods(type_row)
            .into_iter()
            .filter(|at| image.string(METHOD, *at, 3) == name)
            .collect();
        named
            .iter()
            .find(|at| image.blob(METHOD, **at, 4) == blob)
            .or_else(|| named.first().filter(|_| named.len() == 1))
            .map(|at| token(METHOD, *at))
    }

    fn member(
        &self,
        image: &Image,
        il_offset: u32,
        kind: UseKind,
        target: u32,
        scope: &Scope,
    ) -> Option<MemberUse> {
        let definition = self.definition(image, target);
        let mut type_args = String::new();
        let target = match table_of(target) {
            METHOD_SPEC => {
                let mut cursor = Cursor {
                    bytes: image.blob(METHOD_SPEC, row_of(target), 1),
                    at: 1,
                };
                let count = cursor.compressed().unwrap_or(0);
                let args: Option<Vec<String>> = (0..count)
                    .map(|_| Some(self.write(&cursor.ty(0, 0)?, scope)))
                    .collect();
                type_args = args.map_or(String::new(), |args| format!("<{}>", args.join(", ")));
                image.coded(METHOD_SPEC, row_of(target), 0)
            }
            _ => target,
        };
        let row = row_of(target);
        // A `ldtoken` of a type names no member.
        let (owner, name, blob) = match table_of(target) {
            FIELD => {
                let ty = image.owner_of(4, row)?;
                (
                    self.open_sig(image, ty),
                    image.string(FIELD, row, 1),
                    image.blob(FIELD, row, 2),
                )
            }
            METHOD => {
                let ty = image.method_owner(row)?;
                (
                    self.open_sig(image, ty),
                    image.string(METHOD, row, 3),
                    image.blob(METHOD, row, 4),
                )
            }
            MEMBER_REF => (
                self.sig(0, image.coded(MEMBER_REF, row, 0))?,
                image.string(MEMBER_REF, row, 1),
                image.blob(MEMBER_REF, row, 2),
            ),
            _ => return None,
        };
        let args = match &owner {
            Sig::Named { args, .. } => args.clone(),
            _ => Vec::new(),
        };
        let mut cursor = Cursor { bytes: blob, at: 0 };
        let mut offset = None;
        let mut is_static = false;
        let ty = if kind.is_field() {
            cursor.u8()?;
            if let Sig::Named {
                image: from, token, ..
            } = &owner
                && let Some((at, type_row)) = self.resolve(*from, *token)
            {
                let source = self.image(at);
                let field = source
                    .fields(type_row)
                    .into_iter()
                    .find(|field| source.string(FIELD, *field, 1) == name);
                if let Some(field) = field {
                    is_static = source.cell(FIELD, field, 0) & 0x10 != 0;
                    let layout = if is_static {
                        self.statics(at, type_row, &args)
                    } else {
                        self.layout(at, type_row, &args, 0)
                    };
                    offset = layout.fields.get(&field).and_then(|(offset, _)| *offset);
                    if !is_static && self.kind(at, type_row) == TypeKind::Struct {
                        offset = offset.map(|at| at.saturating_sub(self.header_size()));
                    }
                }
            }
            self.write(&cursor.ty(0, 0)?.with_args(&args), scope)
        } else {
            is_static = blob
                .first()
                .is_some_and(|convention| convention & 0x20 == 0);
            let params: Vec<String> = cursor
                .method(0, 0)?
                .params
                .iter()
                .map(|sig| self.write(&sig.with_args(&args), scope))
                .collect();
            params.join(", ")
        };
        Some(MemberUse {
            kind,
            il_offset,
            owner: self.name_of(&owner, scope),
            name,
            type_args,
            ty,
            definition,
            is_static,
            offset,
        })
    }

    /// A type of this assembly with its own type parameters as arguments.
    fn open_sig(&self, image: &Image, row: u32) -> Sig {
        let params = image
            .generic_params
            .get(&token_def(row))
            .map_or(0, Vec::len) as u32;
        Sig::Named {
            image: 0,
            token: token_def(row),
            value: false,
            args: (0..params).map(Sig::Var).collect(),
        }
    }
}

fn token_def(row: u32) -> u32 {
    token(TYPE_DEF, row)
}

/// Whether a folder holds the managed assemblies of a Unity Mono game. Il2CppDumper writes
/// stand-ins for them too, and those describe an IL2CPP game.
fn is_unity_mono(dir: &Path) -> bool {
    ["UnityEngine.dll", "UnityEngine.CoreModule.dll"]
        .iter()
        .any(|name| dir.join(name).is_file())
        && !dir.join("Il2CppDummyDll.dll").is_file()
}

/// A 32-bit player beside the `_Data` folder means 4-byte pointers. Managed assemblies are
/// the same file for both.
fn pointer_size(managed: &Path) -> u32 {
    let player = managed.parent().and_then(|data| {
        let name = data.file_name()?.to_str()?.strip_suffix("_Data")?;
        PeFile::open(&data.with_file_name(format!("{name}.exe"))).ok()
    });
    match player {
        Some(pe) if pe.arch == "x86" => 4,
        _ => 8,
    }
}

/// The member name without the interface an explicit implementation puts before it.
fn simple_member(name: &str) -> &str {
    if name.starts_with('.') {
        return name;
    }
    let mut depth = 0i32;
    let mut start = 0;
    for (at, c) in name.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    &name[start..]
}

/// ``Pool`2`` without its count of type parameters.
fn without_arity(name: &str) -> &str {
    name.rsplit_once('`').map_or(name, |(name, _)| name)
}

/// Joins nested type names and shares the type arguments out between them. The metadata
/// gives a nested type the parameters of the types around it as well.
fn with_type_args(names: &[String], args: &[String]) -> String {
    let mut rest = args;
    let mut out = String::new();
    for (at, name) in names.iter().enumerate() {
        if at > 0 {
            out.push('.');
        }
        out.push_str(without_arity(name));
        let count = name
            .rsplit_once('`')
            .and_then(|(_, count)| count.parse::<usize>().ok())
            .unwrap_or(0)
            .min(rest.len());
        let (mine, later) = rest.split_at(count);
        rest = later;
        if !mine.is_empty() {
            out.push_str(&format!("<{}>", mine.join(", ")));
        }
    }
    out
}

/// A `[StructLayout]` attribute, which the compiler turns into flags. C# makes every struct
/// sequential, so that alone says nothing about one.
fn declared_layout(image: &Image, row: u32, kind: TypeKind) -> Option<String> {
    let mode = image.cell(TYPE_DEF, row, 0) & 0x18;
    let (packing, size) = image.class_layout.get(&row).copied().unwrap_or((0, 0));
    let mut parts = match (mode, kind) {
        (0x10, _) => vec!["explicit".to_string()],
        (0x08, TypeKind::Class) => vec!["sequential".to_string()],
        // The compiler gives an empty struct a size of 1.
        (0x08, TypeKind::Struct) if packing != 0 || size > 1 => vec!["sequential".to_string()],
        _ => return None,
    };
    if packing != 0 {
        parts.push(format!("pack {packing}"));
    }
    if size != 0 {
        parts.push(format!("size {size:#x}"));
    }
    Some(parts.join(", "))
}

/// The access of a field or method from its flags.
fn access(flags: u32) -> &'static str {
    match flags & 7 {
        2 => "private protected",
        3 => "internal",
        4 => "protected",
        5 => "protected internal",
        6 => "public",
        _ => "private",
    }
}

/// Writes a constant from the metadata as C# does.
fn constant(kind: u8, bytes: &[u8]) -> String {
    let value = le(&bytes[..bytes.len().min(8)]);
    match kind {
        0x02 => (value != 0).to_string(),
        0x03 => match char::from_u32(value as u32) {
            Some(c) => format!("{c:?}"),
            None => format!("'\\u{value:04x}'"),
        },
        0x04 => (value as u8 as i8).to_string(),
        0x06 => (value as u16 as i16).to_string(),
        0x08 => (value as u32 as i32).to_string(),
        0x0A => (value as i64).to_string(),
        0x0C => f32::from_bits(value as u32).to_string(),
        0x0D => f64::from_bits(value).to_string(),
        0x0E => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| le(c) as u16)
                .collect();
            format!("{:?}", String::from_utf16_lossy(&units))
        }
        0x12 => "null".to_string(),
        _ => value.to_string(),
    }
}

/// The rows of the fields marked `[ThreadStatic]` or `[ContextStatic]`.
fn thread_statics(image: &Image) -> HashSet<u32> {
    let mut constructors: HashMap<u32, bool> = HashMap::new();
    let mut out = HashSet::new();
    for row in 1..=image.rows(CUSTOM_ATTRIBUTE) {
        let owner = image.coded(CUSTOM_ATTRIBUTE, row, 0);
        if table_of(owner) != FIELD {
            continue;
        }
        let constructor = image.coded(CUSTOM_ATTRIBUTE, row, 1);
        let matches = *constructors.entry(constructor).or_insert_with(|| {
            let row = row_of(constructor);
            let class = match table_of(constructor) {
                MEMBER_REF => image.coded(MEMBER_REF, row, 0),
                // The core library defines the attribute itself.
                _ => image.method_owner(row).map_or(0, token_def),
            };
            ["ThreadStaticAttribute", "ContextStaticAttribute"]
                .iter()
                .any(|name| image.is_named(class, "System", name))
        });
        if matches {
            out.insert(row_of(owner));
        }
    }
    out
}

/// How many bytes follow an IL opcode. `rest` is the code after it. None when a switch is
/// cut off before the count of its targets.
fn operand_len(op: u16, rest: &[u8]) -> Option<usize> {
    Some(match op {
        0x0E..=0x13 | 0x1F | 0x2B..=0x37 | 0xDE | 0xFE12 | 0xFE19 => 1,
        0xFE09..=0xFE0E => 2,
        0x20
        | 0x22
        | 0x27..=0x29
        | 0x38..=0x44
        | 0x6F..=0x75
        | 0x79
        | 0x7B..=0x81
        | 0x8C
        | 0x8D
        | 0x8F
        | 0xA3..=0xA5
        | 0xC2
        | 0xC6
        | 0xD0
        | 0xDD
        | 0xFE06
        | 0xFE07
        | 0xFE15
        | 0xFE16
        | 0xFE1C => 4,
        0x21 | 0x23 => 8,
        // A switch lists its targets after their count.
        0x45 => 4 + le(rest.get(..4)?) as usize * 4,
        _ => 0,
    })
}

/// The member instructions of an IL body: their offset, what they do, and their token.
fn instructions(code: &[u8]) -> Vec<(u32, UseKind, u32)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < code.len() {
        let start = at;
        let mut op = u16::from(code[at]);
        at += 1;
        if op == 0xFE {
            let Some(second) = code.get(at) else { break };
            op = 0xFE00 | u16::from(*second);
            at += 1;
        }
        let kind = match op {
            0x27 | 0x28 | 0x6F => Some(UseKind::Call),
            0x73 => Some(UseKind::New),
            0xFE06 | 0xFE07 => Some(UseKind::Delegate),
            0x7B | 0x7E => Some(UseKind::Read),
            0x7D | 0x80 => Some(UseKind::Write),
            0x7C | 0x7F => Some(UseKind::Address),
            _ => None,
        };
        let Some(operand) = operand_len(op, &code[at..]) else {
            break;
        };
        if let Some(kind) = kind
            && let Some(target) = code.get(at..at + 4)
        {
            out.push((start as u32, kind, le(target) as u32));
        }
        at += operand;
    }
    out
}
