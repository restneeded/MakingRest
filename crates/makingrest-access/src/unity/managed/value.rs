//! Reads what an instance field of a managed object holds. A reference is identified, not followed.

use super::{
    TYPE_GENERIC_INSTANCE, TYPE_PTR, TYPE_SZARRAY, TypeInfo, add_parents, class_identity,
    managed_class, plausible_pointer, read_pages, staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use crate::value::decode;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};

/// The most UTF-16 code units of a string that are read.
const MAX_STRING_UNITS: usize = 1024;
/// Where an `Il2CppString` has its length, and its code units.
const STRING_LENGTH_OFFSET: u64 = 0x10;
const STRING_UNITS_OFFSET: u64 = 0x14;
/// The runtime keeps the size of a string, with its header and terminating zero, in an `i32`.
const MAX_STRING_LENGTH: i32 = (i32::MAX - STRING_UNITS_OFFSET as i32 - 2) / 2;

const VALUE_STAGE: &str = "managed_field_value";

pub(super) enum FieldValue {
    Read(Value),
    /// Only the metadata of the field is reported, for this reason.
    Skipped(&'static str),
}

use FieldValue::{Read, Skipped};

/// Reads the field at `offset` of `object`, if it is an instance field of a supported type.
///
/// `generic_class` says whether the class of a generic instance was read and is valid.
pub(super) fn read_field(
    root: &dyn MemoryAccess,
    object: u64,
    offset: i32,
    placement: Option<&'static str>,
    ty: Option<&TypeInfo>,
    generic_class: bool,
) -> Result<FieldValue, Value> {
    match placement {
        Some("instance") | None => {}
        Some(elsewhere) => return Ok(Skipped(elsewhere)),
    }
    let Some(ty) = ty else {
        return Ok(Skipped("type_unknown"));
    };
    if placement.is_none() {
        return Ok(Skipped("placement_unknown"));
    }
    match ty.flags().0 {
        Some(false) => {}
        Some(true) => return Ok(Skipped("byref")),
        None => return Ok(Skipped("byref_unknown")),
    }
    let offset = offset as u64;
    let scalar = |ty| read_scalar(root, object, offset, ty);
    let value = match ty.code() {
        0x02 => scalar(ValueType::Bool)?,
        0x03 => character(&scalar(ValueType::U16)?),
        0x04 => scalar(ValueType::I8)?,
        0x05 => scalar(ValueType::U8)?,
        0x06 => scalar(ValueType::I16)?,
        0x07 => scalar(ValueType::U16)?,
        0x08 => scalar(ValueType::I32)?,
        0x09 => scalar(ValueType::U32)?,
        0x0a | 0x18 => scalar(ValueType::I64)?,
        0x0b | 0x19 => scalar(ValueType::U64)?,
        0x0c => scalar(ValueType::F32)?,
        0x0d => scalar(ValueType::F64)?,
        0x0e => match unity_pointer(root, object, offset, VALUE_STAGE)? {
            0 => Value::Null,
            string => read_string(root, string)?,
        },
        TYPE_PTR | 0x1b => match unity_pointer(root, object, offset, VALUE_STAGE)? {
            0 => Value::Null,
            pointer => json!({"address": format!("0x{pointer:x}")}),
        },
        0x12 | 0x1c | TYPE_SZARRAY => read_reference(root, object, offset)?,
        TYPE_GENERIC_INSTANCE => {
            if ty.flags().1 == Some(true) {
                return Ok(Skipped("value_type"));
            }
            let class = if generic_class {
                ty.generic_class(root)?
            } else {
                None
            };
            let Some(class) = class else {
                return Ok(Skipped("generic_class_unresolved"));
            };
            match is_value_type(root, class)? {
                Some(false) => read_reference(root, object, offset)?,
                Some(true) => return Ok(Skipped("value_type")),
                None => return Ok(Skipped("generic_kind_unknown")),
            }
        }
        0x11 => return Ok(Skipped("value_type")),
        0x14 => return Ok(Skipped("array")),
        _ => return Ok(Skipped("unsupported_type")),
    };
    Ok(Read(value))
}

fn read_scalar(
    root: &dyn MemoryAccess,
    object: u64,
    offset: u64,
    ty: ValueType,
) -> Result<Value, Value> {
    let size = ty.fixed_size().expect("a scalar has a fixed size");
    let bytes = unity_bytes(root, object, offset, size, VALUE_STAGE)?;
    decode(ty, &bytes)
        .map(|decoded| decoded.value)
        .map_err(|error| staged_error(VALUE_STAGE, object + offset, error))
}

/// A UTF-16 code unit, with its text unless it is half of a surrogate pair.
fn character(unit: &Value) -> Value {
    let mut out = json!({"code_unit": unit});
    let text = unit
        .as_u64()
        .and_then(|unit| char::from_u32(u32::try_from(unit).ok()?));
    if let Some(text) = text {
        out["text"] = json!(text);
    }
    out
}

fn invalid(stage: &str, address: u64, code: &str, message: &str) -> Value {
    json!({
        "stage": stage,
        "address": format!("0x{address:x}"),
        "error": {"code": code, "message": message},
    })
}

/// The string at `string`, whose `length` and `returned` count UTF-16 code units.
fn read_string(root: &dyn MemoryAccess, string: u64) -> Result<Value, Value> {
    const LENGTH_STAGE: &str = "managed_string_length";
    const UNITS_STAGE: &str = "managed_string_chars";
    const CODE: &str = "InvalidManagedString";
    if !plausible_pointer(string) {
        let message = "the string pointer is not an aligned user-space address";
        return Err(invalid("managed_string", string, CODE, message));
    }
    let length = unity_bytes(root, string, STRING_LENGTH_OFFSET, 4, LENGTH_STAGE)?;
    let length = i32::from_le_bytes(length.try_into().unwrap());
    if !(0..=MAX_STRING_LENGTH).contains(&length) {
        let message = format!("the string length {length} is outside 0..={MAX_STRING_LENGTH}");
        let at = string + STRING_LENGTH_OFFSET;
        return Err(invalid(LENGTH_STAGE, at, CODE, &message));
    }
    let length = length as usize;
    let wanted = length.min(MAX_STRING_UNITS);
    let address = string + STRING_UNITS_OFFSET;
    let (bytes, failure) = read_pages(root, address, wanted * 2);
    if let Some(error) = failure {
        let mut error = staged_error(UNITS_STAGE, address, error);
        error["length"] = json!(length);
        return Err(error);
    }
    let mut units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|unit| u16::from_le_bytes(*unit))
        .collect();
    // The limit must not make half of a pair look like an unpaired surrogate.
    if wanted < length
        && units
            .last()
            .is_some_and(|unit| (0xd800..0xdc00).contains(unit))
    {
        units.pop();
    }
    let mut out = json!({
        "address": format!("0x{string:x}"),
        "length": length,
        "returned": units.len(),
        "truncated": units.len() < length,
        "text": String::from_utf16_lossy(&units),
    });
    let unpaired = char::decode_utf16(units).filter(Result::is_err).count();
    if unpaired > 0 {
        out["unpaired_surrogates"] = json!(unpaired);
    }
    Ok(out)
}

/// The object that a field refers to, and its concrete class. Nothing else of it is read.
fn read_reference(root: &dyn MemoryAccess, object: u64, offset: u64) -> Result<Value, Value> {
    let pointer = unity_pointer(root, object, offset, VALUE_STAGE)?;
    if pointer == 0 {
        return Ok(Value::Null);
    }
    if !plausible_pointer(pointer) {
        let message = "the reference is not an aligned user-space address";
        let code = "InvalidManagedReference";
        return Err(invalid("managed_reference", pointer, code, message));
    }
    let mut out = json!({"address": format!("0x{pointer:x}")});
    let identity = managed_class(root, pointer).and_then(|class| {
        out["managed_class"] = json!(format!("0x{class:x}"));
        class_identity(root, class)
    });
    match identity {
        Ok(identity) => out["managed_type"] = identity,
        Err(error) => out["managed_type_error"] = error,
    }
    Ok(out)
}

/// Whether the parents of `class` make it a value type, or `None` if they do not settle that.
///
/// An interface has no parent, and neither has a class that is not what it seems, so only a class
/// that reaches `System.Object` is taken for a reference type.
fn is_value_type(root: &dyn MemoryAccess, class: u64) -> Result<Option<bool>, Value> {
    let mut chain = vec![(class, Value::Null)];
    add_parents(root, &mut chain)?;
    let parents = &chain[1..];
    let system = |identity: &Value, name: &str| {
        identity["namespace"] == "System" && identity["name"] == name
    };
    if parents
        .iter()
        .any(|(_, parent)| system(parent, "ValueType") || system(parent, "Enum"))
    {
        return Ok(Some(true));
    }
    Ok(parents
        .last()
        .is_some_and(|(_, parent)| system(parent, "Object"))
        .then_some(false))
}
