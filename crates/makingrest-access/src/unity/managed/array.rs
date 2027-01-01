//! Reads the first elements of one-dimensional arrays, within limits for all arrays of a report.

use super::element_size::struct_stride;
use super::inline_struct::Reader;
use super::value::{FieldValue, Stored, VALUE_STAGE, invalid};
use super::value_type::{BYVAL_ARG, ClassKind, ValueClass};
use super::{TYPE_SZARRAY, TypeInfo, managed_class, plausible_pointer, unity_bytes, unity_pointer};
use crate::roots::MemoryAccess;
use crate::unity::USER_SPACE;
use serde_json::{Value, json};

/// The most items of one array.
pub(super) const MAX_ITEMS: usize = 64;
/// Where an `Il2CppArray` has its length, which has the size of a pointer, and its elements.
const LENGTH_OFFSET: u64 = 0x18;
const ELEMENTS_OFFSET: u64 = 0x20;
/// The runtime does not make longer arrays.
const MAX_LENGTH: u64 = i32::MAX as u64;

const CODE: &str = "InvalidManagedArray";

/// How much more the arrays of a report may add to it.
pub(super) struct Budget {
    items: usize,
    /// The size of the items as JSON.
    bytes: usize,
    /// The members of the items that are structs, also of those that are not reported.
    pub(super) members: usize,
    /// The entries of dictionaries that are looked at to find those in use.
    pub(super) slots: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            items: 1024,
            bytes: 128 * 1024,
            members: 4096,
            slots: 16 * 1024,
        }
    }
}

impl Budget {
    /// Whether there was room for `item`, which is then used up. The arrays in it have already
    /// taken `counted` bytes of it.
    fn take(&mut self, item: &Value, counted: usize) -> bool {
        let size = item.to_string().len().saturating_sub(counted);
        if size > self.bytes {
            return false;
        }
        self.bytes -= size;
        true
    }
}

/// The type of the elements of an array.
pub(super) struct Element {
    pub(super) ty: TypeInfo,
    pub(super) report: Value,
}

impl Element {
    pub(super) fn read(root: &dyn MemoryAccess, address: u64) -> Result<Self, Value> {
        let ty = TypeInfo::read(root, address, "managed_array_element_type")?;
        let mut report = ty.report(root);
        report["address"] = json!(format!("0x{address:x}"));
        Ok(Self { ty, report })
    }

    fn stored(&self, reader: &mut Reader) -> Result<Result<Stored, &'static str>, Value> {
        Stored::of(reader, &self.ty, self.report.get("class").is_some())
    }
}

/// Reads the array that the reference at `address`, whose type is `ty`, points to.
pub(super) fn read_array(
    reader: &mut Reader,
    address: u64,
    ty: &TypeInfo,
) -> Result<FieldValue, Value> {
    let array = unity_pointer(reader.root, address, 0, VALUE_STAGE)?;
    if array == 0 {
        return Ok(FieldValue::Read(Value::Null));
    }
    if !plausible_pointer(array) {
        let message = "the array pointer is not an aligned user-space address";
        return Err(invalid("managed_array", array, CODE, message));
    }
    read_elements(reader, array, ty).map_err(|mut error| {
        error["array"] = json!(format!("0x{array:x}"));
        error
    })
}

/// The header of an array, and the type that its class embeds.
pub(super) struct Array {
    pub(super) address: u64,
    class: u64,
    pub(super) own_type: TypeInfo,
    pub(super) length: u64,
}

impl Array {
    pub(super) fn read(root: &dyn MemoryAccess, address: u64) -> Result<Self, Value> {
        const CLASS_STAGE: &str = "managed_array_class";
        // Without this, any object with a zero at the right place would be an empty array.
        let class = managed_class(root, address)?;
        let own_type = TypeInfo::read(root, class + BYVAL_ARG as u64, CLASS_STAGE)?;
        if own_type.code() != TYPE_SZARRAY {
            let message = "the class of the object is not that of a one-dimensional array";
            return Err(invalid(CLASS_STAGE, class, CODE, message));
        }
        Ok(Self {
            address,
            class,
            own_type,
            length: read_length(root, address)?,
        })
    }

    /// How the elements are stored, whose type is `element` by the field that has the array.
    pub(super) fn stored(
        &self,
        reader: &mut Reader,
        element: &Element,
    ) -> Result<Result<Stored, &'static str>, Value> {
        let stored = element.stored(reader)?;
        if stored.is_err() && plausible_pointer(self.own_type.data) {
            // The type in the metadata of a field rarely is the one that the class of the elements
            // embeds, but the class of the array refers to that one. It has to be the same type.
            if let Ok(own) = reader.element(self.own_type.data)
                && (own.ty.code(), own.ty.data) == (element.ty.code(), element.ty.data)
            {
                return own.stored(reader);
            }
        }
        Ok(stored)
    }

    /// Where the elements begin, if all of them, `stride` bytes apart, are in the user space.
    pub(super) fn elements(&self, stride: usize) -> Result<u64, Value> {
        let elements = self.address + ELEMENTS_OFFSET;
        let end = self
            .length
            .checked_mul(stride as u64)
            .and_then(|size| elements.checked_add(size));
        if end.is_none_or(|end| end > USER_SPACE.end) {
            let message = format!(
                "{} elements of {stride} bytes do not end at a user-space address",
                self.length
            );
            let at = self.address + LENGTH_OFFSET;
            return Err(invalid("managed_array_length", at, CODE, &message));
        }
        Ok(elements)
    }
}

fn read_elements(reader: &mut Reader, array: u64, ty: &TypeInfo) -> Result<FieldValue, Value> {
    let array = Array::read(reader.root, array)?;
    let mut out = json!({
        "address": format!("0x{:x}", array.address),
        "managed_class": format!("0x{:x}", array.class),
        "length": array.length,
    });
    match reader.identity(array.class) {
        Ok(identity) => out["managed_type"] = identity,
        Err(error) => out["managed_type_error"] = error,
    }
    read_items(reader, &array, ty.data, array.length, out, "array")
}

/// Adds the type at `element_type` and the first of `length` elements to `out`, which is what is
/// known about the collection that has them in `array`. If they cannot be read, the field gets
/// `out` under `key`.
pub(super) fn read_items(
    reader: &mut Reader,
    array: &Array,
    element_type: u64,
    length: u64,
    mut out: Value,
    key: &'static str,
) -> Result<FieldValue, Value> {
    let deferred = |state, out| Ok(FieldValue::Deferred(state, key, out));
    let element = match reader.element(element_type) {
        Ok(element) => element,
        Err(error) => {
            out["element_type_error"] = error;
            return deferred("element_type_unknown", out);
        }
    };
    out["element_type"] = element.report.clone();
    if element.ty.flags().0 != Some(false) {
        return deferred("element_type_unsupported", out);
    }
    let stored = match array.stored(reader, &element)? {
        Ok(stored) => stored,
        Err("array" | "unsupported_type") => return deferred("element_type_unsupported", out),
        Err(_) => return deferred("element_type_unresolved", out),
    };
    if let Stored::Value(class) = &stored
        && !class.identity().is_null()
    {
        out["element_type"]["class"] = class.identity().clone();
    }
    let mut is_struct = false;
    let stride = match (stored.size()?, &stored) {
        (Some(size), _) => size,
        (None, Stored::Value(class)) if class.kind == ClassKind::Struct => {
            match struct_size(reader, array, class) {
                Ok(size) => {
                    is_struct = true;
                    out["element_size"] = json!(size);
                    size
                }
                Err(error) => {
                    out["element_size_error"] = error;
                    return deferred("struct_array", out);
                }
            }
        }
        _ => return deferred("element_type_unresolved", out),
    };
    let elements = array.elements(stride)?;

    let wanted = length.min(MAX_ITEMS as u64);
    let returned = add_items(reader, 0..wanted, is_struct, &mut out, |reader, index| {
        let mut item = json!({"index": index});
        let value = stored.read(reader, elements + index * stride as u64);
        let bad = is_bad(&value);
        match value {
            Ok(FieldValue::Read(value)) => item["value"] = value,
            Ok(FieldValue::Skipped(state)) => item["value_state"] = json!(state),
            Ok(FieldValue::Deferred(state, key, known)) => {
                item["value_state"] = json!(state);
                item[key] = known;
            }
            Err(error) => item["error"] = error,
        }
        (item, bad)
    });
    out["truncated"] = json!(returned < length);
    if returned < wanted {
        out["budget_exhausted"] = json!(true);
    }
    Ok(FieldValue::Read(out))
}

/// Whether what an item holds could not be read completely.
pub(super) fn is_bad(value: &Result<FieldValue, Value>) -> bool {
    match value {
        Ok(FieldValue::Read(value)) => {
            value.get("managed_type_error").is_some() || value.get("fields_errors").is_some()
        }
        Ok(_) => false,
        Err(_) => true,
    }
}

/// Adds an item to `out` for each of `slots` that the limits of the report have room for, and
/// returns how many that are. `read` makes the item, and says whether it is a bad one.
pub(super) fn add_items<T>(
    reader: &mut Reader,
    slots: impl IntoIterator<Item = T>,
    has_struct: bool,
    out: &mut Value,
    mut read: impl FnMut(&mut Reader, T) -> (Value, bool),
) -> u64 {
    // What is around an array in an item needs room too, or the item would be left out with it.
    let reserved = if reader.in_item() {
        reader.budget.bytes.div_ceil(2)
    } else {
        0
    };
    reader.budget.bytes -= reserved;
    let mut items = Vec::new();
    let mut failed = 0;
    for slot in slots {
        if reader.budget.items == 0 {
            break;
        }
        // The item comes before those of the arrays in it.
        reader.budget.items -= 1;
        let before = reader.budget.bytes;
        let item = if has_struct {
            reader.struct_item(|reader| read(reader, slot))
        } else {
            Some(read(reader, slot))
        };
        let Some((item, bad)) = item else {
            reader.budget.items += 1;
            break;
        };
        let counted = before - reader.budget.bytes;
        if !reader.budget.take(&item, counted) {
            reader.budget.items += 1;
            break;
        }
        failed += usize::from(bad);
        items.push(item);
    }
    reader.budget.bytes += reserved;
    let returned = items.len() as u64;
    out["returned"] = json!(returned);
    out["items"] = json!(items);
    if failed > 0 {
        out["item_errors"] = json!(failed);
    }
    returned
}

/// The size of the structs in `array`, whose class has to be one for arrays of `class`.
pub(super) fn struct_size(
    reader: &mut Reader,
    array: &Array,
    class: &ValueClass,
) -> Result<usize, Value> {
    const STAGE: &str = "managed_array_element_class";
    let own = reader.element(array.own_type.data)?;
    match own.stored(reader)? {
        Ok(Stored::Value(own)) if own.class() == class.class() => {}
        _ => {
            let message = "the class of the array is not one for arrays of this struct";
            return Err(invalid(STAGE, array.class, CODE, message));
        }
    }
    struct_stride(reader.root, class, array.class)
}

fn read_length(root: &dyn MemoryAccess, array: u64) -> Result<u64, Value> {
    const STAGE: &str = "managed_array_length";
    let length = unity_bytes(root, array, LENGTH_OFFSET, 8, STAGE)?;
    let length = u64::from_le_bytes(length.try_into().unwrap());
    if length > MAX_LENGTH {
        let message = format!(
            "the array length {} is outside 0..={MAX_LENGTH}",
            length as i64
        );
        return Err(invalid(STAGE, array + LENGTH_OFFSET, CODE, &message));
    }
    Ok(length)
}
