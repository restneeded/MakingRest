//! Reads what a field of a managed object, or a static one of its class, holds. A reference is
//! identified, not followed.

use super::array::read_array;
use super::dictionary::read_dictionary;
use super::inline_struct::Reader;
use super::list::read_list;
use super::static_storage::static_address;
use super::value_type::{ClassKind, ValueClass, read_value_type};
use super::{
    FieldInfo, TYPE_GENERIC_INSTANCE, TYPE_PTR, TYPE_SZARRAY, TypeInfo, managed_class,
    plausible_pointer, read_pages, staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use crate::value::decode;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};
use std::rc::Rc;

/// The most UTF-16 code units of a string that are read.
const MAX_STRING_UNITS: usize = 1024;
/// Where an `Il2CppString` has its length, and its code units.
const STRING_LENGTH_OFFSET: u64 = 0x10;
const STRING_UNITS_OFFSET: u64 = 0x14;
/// The runtime keeps the size of a string, with its header and terminating zero, in an `i32`.
const MAX_STRING_LENGTH: i32 = (i32::MAX - STRING_UNITS_OFFSET as i32 - 2) / 2;

pub(super) const VALUE_STAGE: &str = "managed_field_value";

pub(super) enum FieldValue {
    Read(Value),
    /// Only the metadata of the field is reported, for this reason.
    Skipped(&'static str),
    /// What the value holds is not read, for this reason. The report of the field gets the value
    /// under the key, which says what is known.
    Deferred(&'static str, &'static str, Value),
}

use FieldValue::{Read, Skipped};

/// Reads what `field` has in `object`, or in the class that declares it if it is static, if its type
/// is supported.
pub(super) fn read_field(
    reader: &mut Reader,
    object: u64,
    field: &FieldInfo,
) -> Result<FieldValue, Value> {
    let placement = field.placement;
    match placement {
        // It is the same for every item of an array, and would use up what those may report.
        Some("static") if reader.in_item() => return Ok(Skipped("static")),
        Some("instance" | "static") | None => {}
        Some(elsewhere) => return Ok(Skipped(elsewhere)),
    }
    let Some(ty) = &field.ty else {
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
    if placement == Some("static") {
        let Some(storage) = reader.static_storage(field.class)? else {
            return Ok(Skipped("static_unavailable"));
        };
        let address = static_address(storage, field.offset)?;
        return reader.static_field(|reader| read_at(reader, address, field, ty));
    }
    read_at(reader, object + field.offset as u64, field, ty)
}

/// Reads the value of `field`, whose type is `ty`, at `address`.
fn read_at(
    reader: &mut Reader,
    address: u64,
    field: &FieldInfo,
    ty: &TypeInfo,
) -> Result<FieldValue, Value> {
    if ty.code() == TYPE_SZARRAY {
        return read_array(reader, address, ty);
    }
    let stored = match Stored::of(reader, ty, field.has_generic_class())? {
        Ok(stored) => stored,
        Err(reason) => return Ok(Skipped(reason)),
    };
    // Only the collection of a field is read. One that is an item is a reference like any other.
    if matches!(stored, Stored::Reference)
        && ty.code() == TYPE_GENERIC_INSTANCE
        && let Some(class) = reader.value_class(ty)?
    {
        if let Some(list) = read_list(reader, address, &class)? {
            return Ok(list);
        }
        if let Some(dictionary) = read_dictionary(reader, address, &class)? {
            return Ok(dictionary);
        }
    }
    stored.read(reader, address)
}

/// How a field or an array element of some type is stored.
pub(super) enum Stored {
    Scalar(ValueType),
    Character,
    String,
    /// A pointer to something that is no managed object.
    Pointer,
    Reference,
    Value(Rc<ValueClass>),
}

impl Stored {
    /// How values of type `ty` are stored, or the reason that they are not read.
    ///
    /// `has_generic_class` says whether the class of a generic instance was read and is valid.
    pub(super) fn of(
        reader: &mut Reader,
        ty: &TypeInfo,
        has_generic_class: bool,
    ) -> Result<Result<Self, &'static str>, Value> {
        if let Some(integer) = integer(ty.code()) {
            return Ok(Ok(Self::Scalar(integer)));
        }
        Ok(Ok(match ty.code() {
            0x02 => Self::Scalar(ValueType::Bool),
            0x03 => Self::Character,
            0x0c => Self::Scalar(ValueType::F32),
            0x0d => Self::Scalar(ValueType::F64),
            0x0e => Self::String,
            TYPE_PTR | 0x1b => Self::Pointer,
            0x12 | 0x1c | TYPE_SZARRAY => Self::Reference,
            TYPE_GENERIC_INSTANCE => {
                let value_type = ty.flags().1 == Some(true);
                let class = if has_generic_class {
                    reader.value_class(ty)?
                } else {
                    None
                };
                let Some(class) = class else {
                    return Ok(Err(if value_type {
                        "value_type_unresolved"
                    } else {
                        "generic_class_unresolved"
                    }));
                };
                match class.kind {
                    ClassKind::Reference if !value_type => Self::Reference,
                    ClassKind::Unknown if !value_type => return Ok(Err("generic_kind_unknown")),
                    _ => Self::Value(class),
                }
            }
            0x11 => match reader.value_class(ty)? {
                Some(class) => Self::Value(class),
                None => return Ok(Err("value_type_unresolved")),
            },
            0x14 => return Ok(Err("array")),
            _ => return Ok(Err("unsupported_type")),
        }))
    }

    /// The size of what is stored, or `None` for a value type that is no enum.
    pub(super) fn size(&self) -> Result<Option<usize>, Value> {
        Ok(match self {
            Self::Scalar(ty) => ty.fixed_size(),
            Self::Character => Some(2),
            Self::String | Self::Pointer | Self::Reference => Some(8),
            Self::Value(class) => class.enum_size()?,
        })
    }

    /// Reads what is stored at `address`.
    pub(super) fn read(&self, reader: &mut Reader, address: u64) -> Result<FieldValue, Value> {
        let root = reader.root;
        let pointer = || unity_pointer(root, address, 0, VALUE_STAGE);
        Ok(Read(match self {
            Self::Scalar(ty) => read_scalar(root, address, *ty)?,
            Self::Character => character(&read_scalar(root, address, ValueType::U16)?),
            Self::String => match pointer()? {
                0 => Value::Null,
                string => read_string(root, string)?,
            },
            Self::Pointer => match pointer()? {
                0 => Value::Null,
                pointer => json!({"address": format!("0x{pointer:x}")}),
            },
            Self::Reference => match pointer()? {
                0 => Value::Null,
                object => read_reference(reader, object)?,
            },
            Self::Value(class) => return read_value_type(reader, address, class),
        }))
    }
}

/// The integer with this type code, if it is one.
pub(super) fn integer(code: u8) -> Option<ValueType> {
    Some(match code {
        0x04 => ValueType::I8,
        0x05 => ValueType::U8,
        0x06 => ValueType::I16,
        0x07 => ValueType::U16,
        0x08 => ValueType::I32,
        0x09 => ValueType::U32,
        0x0a | 0x18 => ValueType::I64,
        0x0b | 0x19 => ValueType::U64,
        _ => return None,
    })
}

pub(super) fn read_scalar(
    root: &dyn MemoryAccess,
    address: u64,
    ty: ValueType,
) -> Result<Value, Value> {
    let size = ty.fixed_size().expect("a scalar has a fixed size");
    let bytes = unity_bytes(root, address, 0, size, VALUE_STAGE)?;
    decode(ty, &bytes)
        .map(|decoded| decoded.value)
        .map_err(|error| staged_error(VALUE_STAGE, address, error))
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

pub(super) fn invalid(stage: &str, address: u64, code: &str, message: &str) -> Value {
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

/// The object that a reference points to, and its concrete class. Nothing else of it is read.
fn read_reference(reader: &mut Reader, pointer: u64) -> Result<Value, Value> {
    if !plausible_pointer(pointer) {
        let message = "the reference is not an aligned user-space address";
        let code = "InvalidManagedReference";
        return Err(invalid("managed_reference", pointer, code, message));
    }
    let mut out = json!({"address": format!("0x{pointer:x}")});
    let identity = managed_class(reader.root, pointer).and_then(|class| {
        out["managed_class"] = json!(format!("0x{class:x}"));
        reader.identity(class)
    });
    match identity {
        Ok(identity) => out["managed_type"] = identity,
        Err(error) => out["managed_type_error"] = error,
    }
    Ok(out)
}
