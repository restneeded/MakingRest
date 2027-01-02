//! What Cpp2IL's `dll_il_recovery` output says about each method: the token it had in the
//! game, where its native code is, and whether its IL was recovered.
//!
//! The assemblies are rebuilt, so the tokens in them are not the game's. They are not what
//! the game runs either, and the field offsets Mono would give them mean nothing.

use super::{
    CUSTOM_ATTRIBUTE, ClrAssembly, Cursor, Image, MEMBER_REF, METHOD, Scope, Sig, TypeName, le,
    operand_len, row_of, table_of, token_def,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// The namespace of everything Cpp2IL adds to an assembly.
const INJECTED: &str = "Cpp2ILInjected";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyState {
    /// IL made from the native code.
    Recovered,
    /// A placeholder that only returns a default value, or looks the same as one.
    Stub,
    /// The body does nothing but throw, which is what Cpp2IL writes when recovery fails.
    Failed,
    /// Abstract, external, or provided by the runtime.
    NoBody,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredMethod {
    /// The type it is in, named as in `ClrType`.
    pub class: TypeName,
    pub name: String,
    /// The number of its own type parameters.
    pub type_params: usize,
    pub is_static: bool,
    /// Written as in C#, without namespaces. None when the signature cannot be read.
    pub result: Option<String>,
    pub params: Vec<String>,
    /// The token in this assembly.
    pub output_token: u32,
    /// The token in the game's own metadata.
    pub original_token: Option<u32>,
    pub native_rva: Option<u64>,
    /// Where the native code is in the file.
    pub native_offset: Option<u64>,
    pub native_length: Option<u64>,
    /// None when the IL is unreadable, or is as likely a placeholder as recovered: a field
    /// accessor or a call of the base constructor looks the same either way.
    pub body: Option<BodyState>,
    /// Places in the body where Cpp2IL noted that it could not translate something.
    pub issues: usize,
    /// An attribute of Cpp2IL is there and has a value that makes no sense.
    pub malformed: bool,
}

#[derive(Default)]
struct Attributes {
    token: Option<u32>,
    rva: Option<u64>,
    offset: Option<u64>,
    length: Option<u64>,
    malformed: bool,
}

impl ClrAssembly {
    /// The methods of an assembly Cpp2IL wrote, without those it added itself. None when
    /// another tool wrote the assembly. `module` is its file name, which decides whether
    /// Cpp2IL attempts recovery at all.
    pub fn recovered_methods(&self, module: &str) -> Option<Vec<RecoveredMethod>> {
        if !self.types.iter().any(|ty| ty.name.namespace == INJECTED) {
            return None;
        }
        let image = self.image(0);
        let mut attributes = attributes(&image);
        let note = self
            .types
            .iter()
            .filter(|ty| ty.name.namespace == INJECTED)
            .flat_map(|ty| &ty.methods)
            .find(|method| method.name == "NoteDecompilerIssue")
            .map(|method| method.token);
        let skipped = is_skipped(module);
        let mut out = Vec::new();
        for ty in self.types.iter().filter(|t| t.name.namespace != INJECTED) {
            let class_params = params_of(&image, ty.token);
            for method in &ty.methods {
                let row = row_of(method.token);
                let own_params = params_of(&image, method.token);
                let scope = Scope {
                    class: class_params,
                    method: own_params,
                };
                let sig = Cursor {
                    bytes: image.blob(METHOD, row, 4),
                    at: 0,
                }
                .method(0, 0);
                let (result, params) = match &sig {
                    Some(sig) => {
                        let write = |sig: &Sig| self.write(sig, &scope);
                        (
                            Some(write(&sig.returns)),
                            sig.params.iter().map(write).collect(),
                        )
                    }
                    None => (None, Vec::new()),
                };
                let own = attributes.remove(&row).unwrap_or_default();
                let (body, issues) = body_state(&image, row, skipped, note);
                out.push(RecoveredMethod {
                    class: ty.name.clone(),
                    name: method.name.clone(),
                    type_params: own_params.len(),
                    is_static: method.is_static,
                    result,
                    params,
                    output_token: method.token,
                    original_token: own.token,
                    native_rva: own.rva,
                    native_offset: own.offset,
                    native_length: own.length,
                    body,
                    issues,
                    malformed: own.malformed,
                });
            }
        }
        Some(out)
    }
}

fn params_of(image: &Image, owner: u32) -> &[String] {
    image.generic_params.get(&owner).map_or(&[], Vec::as_slice)
}

/// The modules Cpp2IL writes placeholders for without looking at their code.
fn is_skipped(module: &str) -> bool {
    module == "System"
        || ["UnityEngine.", "Unity.", "System.", "mscorlib"]
            .iter()
            .any(|start| module.starts_with(start))
}

/// The `[Token]` and `[Address]` of each method, by its row.
fn attributes(image: &Image) -> HashMap<u32, Attributes> {
    #[derive(Clone, Copy)]
    enum Which {
        Token,
        Address,
    }
    let mut constructors: HashMap<u32, Option<Which>> = HashMap::new();
    let mut out: HashMap<u32, Attributes> = HashMap::new();
    for row in 1..=image.rows(CUSTOM_ATTRIBUTE) {
        let owner = image.coded(CUSTOM_ATTRIBUTE, row, 0);
        if table_of(owner) != METHOD {
            continue;
        }
        let constructor = image.coded(CUSTOM_ATTRIBUTE, row, 1);
        let which = *constructors.entry(constructor).or_insert_with(|| {
            let row = row_of(constructor);
            let class = match table_of(constructor) {
                MEMBER_REF => image.coded(MEMBER_REF, row, 0),
                _ => image.method_owner(row).map_or(0, token_def),
            };
            if image.is_named(class, INJECTED, "TokenAttribute") {
                Some(Which::Token)
            } else if image.is_named(class, INJECTED, "AddressAttribute") {
                Some(Which::Address)
            } else {
                None
            }
        });
        let Some(which) = which else { continue };
        let own = out.entry(row_of(owner)).or_default();
        let Some(values) = named_strings(image.blob(CUSTOM_ATTRIBUTE, row, 2)) else {
            own.malformed = true;
            continue;
        };
        for (name, value) in values {
            let value = value.strip_prefix("0x").and_then(|digits| {
                // `from_str_radix` also takes a sign.
                let plain = digits.bytes().all(|b| b.is_ascii_hexdigit());
                u64::from_str_radix(digits, 16).ok().filter(|_| plain)
            });
            let slot = match (which, name) {
                (Which::Token, "Token") => {
                    own.token = value
                        .and_then(|value| u32::try_from(value).ok())
                        .filter(|t| table_of(*t) == METHOD && row_of(*t) != 0);
                    own.malformed |= own.token.is_none();
                    continue;
                }
                (Which::Address, "RVA") => &mut own.rva,
                (Which::Address, "Offset") => &mut own.offset,
                (Which::Address, "Length") => &mut own.length,
                _ => continue,
            };
            *slot = value;
            own.malformed |= value.is_none();
        }
    }
    out
}

/// The named arguments of an attribute that has no others, when all of them are strings.
fn named_strings(blob: &[u8]) -> Option<Vec<(&str, &str)>> {
    let rest = blob.strip_prefix(&[1, 0])?;
    let count = le(rest.get(..2)?);
    let mut cursor = Cursor { bytes: rest, at: 2 };
    let mut out = Vec::new();
    for _ in 0..count {
        let (0x53 | 0x54, 0x0E) = (cursor.u8()?, cursor.u8()?) else {
            return None;
        };
        let mut text = || {
            let len = cursor.compressed()? as usize;
            let bytes = cursor.bytes.get(cursor.at..cursor.at.checked_add(len)?)?;
            cursor.at += len;
            std::str::from_utf8(bytes).ok()
        };
        out.push((text()?, text()?));
    }
    Some(out)
}

/// What the IL of a method is, and how many issues are noted in it.
fn body_state(
    image: &Image,
    row: u32,
    skipped: bool,
    note: Option<u32>,
) -> (Option<BodyState>, usize) {
    let no_il = image.cell(METHOD, row, 0) == 0 || image.cell(METHOD, row, 1) & 3 != 0;
    if no_il {
        return (Some(BodyState::NoBody), 0);
    }
    let Some(code) = image.body(row).and_then(decode) else {
        return (None, 0);
    };
    let issues = code
        .iter()
        .filter(|(op, operand)| *op == CALL && note.map(u64::from) == Some(*operand))
        .count();
    // Recovery never ran on a skipped module, so an unknown shape there proves nothing.
    let recovered = (!skipped).then_some(BodyState::Recovered);
    let state = match code.split_last() {
        None => None,
        Some(((THROW, _), before))
            if before
                .iter()
                .all(|(op, _)| matches!(*op, LDNULL | LDSTR | NEWOBJ)) =>
        {
            Some(BodyState::Failed)
        }
        Some(((RET, _), before)) => match placeholder(image, before) {
            Some(true) => Some(BodyState::Stub),
            Some(false) => skipped.then_some(BodyState::Stub),
            None => recovered,
        },
        Some(_) => recovered,
    };
    (state, issues)
}

const LDNULL: u16 = 0x14;
const LDSTR: u16 = 0x72;
const NEWOBJ: u16 = 0x73;
const THROW: u16 = 0x7A;
const CALL: u16 = 0x28;
const RET: u16 = 0x2A;
const LDFLD: u16 = 0x7B;
const STFLD: u16 = 0x7D;
const LDSFLD: u16 = 0x7E;
const STSFLD: u16 = 0x80;
const STIND_REF: u16 = 0x51;
const INITOBJ: u16 = 0xFE15;

/// The instructions of a body with up to eight bytes of their operands, without any `nop`.
fn decode(code: &[u8]) -> Option<Vec<(u16, u64)>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(first) = code.get(at) {
        let mut op = u16::from(*first);
        at += 1;
        if op == 0xFE {
            op = 0xFE00 | u16::from(*code.get(at)?);
            at += 1;
        }
        let end = at.checked_add(operand_len(op, &code[at..])?)?;
        let operand = code.get(at..end)?;
        if op != 0 {
            out.push((op, le(&operand[..operand.len().min(8)])));
        }
        at = end;
    }
    Some(out)
}

/// Whether a body, up to its `ret`, is one Cpp2IL writes as a placeholder. `Some(false)`
/// when real code can look the same. Placeholders use the short forms of instructions.
fn placeholder(image: &Image, mut code: &[(u16, u64)]) -> Option<bool> {
    let ops = |code: &[(u16, u64)]| -> Vec<u16> { code.iter().map(|(op, _)| *op).collect() };
    if matches!(
        ops(code)[..],
        [0x02, LDFLD] | [LDSFLD] | [0x02, 0x03, STFLD] | [0x02, STSFLD]
    ) {
        return Some(false);
    }
    let mut certain = true;
    loop {
        code = match code {
            // An `out` parameter.
            [(0x02..=0x05 | 0x0E | 0xFE09, _), (INITOBJ, _), rest @ ..]
            | [
                (0x02..=0x05 | 0x0E | 0xFE09, _),
                (LDNULL, _),
                (STIND_REF, _),
                rest @ ..,
            ] => rest,
            // A field of a struct, or the base constructor.
            [(0x02, _), after @ ..] => {
                certain = false;
                let mut rest = after;
                let mut values = 0;
                loop {
                    match rest {
                        [(STFLD, _), next @ ..] if values == 1 => break rest = next,
                        [(CALL, target), next @ ..] if is_constructor(image, *target as u32) => {
                            break rest = next;
                        }
                        _ => rest = default_value(rest)?,
                    }
                    values += 1;
                }
                rest
            }
            [] => return Some(certain),
            _ => {
                return default_value(code)
                    .filter(|rest| rest.is_empty())
                    .map(|_| certain);
            }
        };
    }
}

/// What follows the instructions that load the default value of a type.
fn default_value(code: &[(u16, u64)]) -> Option<&[(u16, u64)]> {
    match code {
        // `ldc.i4.0` and a conversion to another integer type.
        [
            (0x16, _),
            (0x67..=0x6A | 0x6D | 0x6E | 0xD1..=0xD3 | 0xE0, _),
            rest @ ..,
        ] => Some(rest),
        [(0x16 | LDNULL, _), rest @ ..] | [(0x22 | 0x23, 0), rest @ ..] => Some(rest),
        // `default(T)` from a local.
        [
            (0x12 | 0xFE0D, _),
            (INITOBJ, _),
            (0x06..=0x09 | 0x11 | 0xFE0C, _),
            rest @ ..,
        ] => Some(rest),
        _ => None,
    }
}

fn is_constructor(image: &Image, target: u32) -> bool {
    let row = row_of(target);
    let name = match table_of(target) {
        METHOD => image.string(METHOD, row, 3),
        MEMBER_REF => image.string(MEMBER_REF, row, 1),
        _ => return false,
    };
    name == ".ctor"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_values_must_be_whole() {
        let blob = b"\x01\x00\x01\x00\x53\x0E\x05Token\x0A0x06000001";
        assert_eq!(named_strings(blob).unwrap(), [("Token", "0x06000001")]);
        assert!(named_strings(&blob[..blob.len() - 1]).is_none());
        // An integer field, and no prolog.
        assert!(named_strings(b"\x01\x00\x01\x00\x53\x08\x01A\x00\x00\x00\x00").is_none());
        assert!(named_strings(b"").is_none());
    }

    #[test]
    fn instructions_that_run_past_the_end_are_unreadable() {
        assert_eq!(decode(&[0x00, 0x16, 0x2A]), Some(vec![(0x16, 0), (RET, 0)]));
        assert!(decode(&[0x72, 1, 0]).is_none());
        assert!(decode(&[0xFE]).is_none());
        assert!(decode(&[0x45, 0xFF, 0xFF, 0xFF, 0xFF]).is_none());
    }

    #[test]
    fn modules_are_skipped_by_their_file_name() {
        for name in [
            "UnityEngine.dll",
            "Unity.Burst.dll",
            "System.dll",
            "mscorlib.dll",
        ] {
            assert!(is_skipped(name), "{name}");
        }
        for name in [
            "Assembly-CSharp.dll",
            "Mono.Security.dll",
            "UnityEngineX.dll",
        ] {
            assert!(!is_skipped(name), "{name}");
        }
    }
}
