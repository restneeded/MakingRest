//! Reads the logical elements of a `System.Collections.Generic.List<T>`, which are the first
//! `_size` ones of its array `_items`. What the array has after those is never reported.

use super::array::{Array, read_items};
use super::collection::{Collection, TYPE_I4, only_field};
use super::inline_struct::Reader;
use super::value::{FieldValue, invalid, read_scalar};
use super::value_type::ValueClass;
use super::{TYPE_SZARRAY, plausible_pointer, unity_pointer};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};

const CODE: &str = "InvalidManagedList";
const FIELDS_STAGE: &str = "managed_list_fields";
const SIZE_STAGE: &str = "managed_list_size";
const ITEMS_STAGE: &str = "managed_list_items";

const LIST: Collection = Collection {
    class_name: "List`1",
    type_name: "List<T>",
    key: "list",
    code: CODE,
    object_stage: "managed_list",
    class_stage: "managed_list_class",
    image_stage: "managed_list_image",
};

const ITEMS: &str = "_items";
const SIZE: &str = "_size";

/// Where the objects of a class that is or inherits `List<T>` have its storage.
pub(super) struct ListClass {
    items: u64,
    /// The address of the type of the elements, from the type of `_items`.
    element: u64,
    size: u64,
}

impl ListClass {
    pub(super) fn read(reader: &mut Reader, class: u64) -> Result<Self, Value> {
        let (list, [items, size]) = LIST.storage(reader, class, [ITEMS, SIZE])?;
        let owner = (list, LIST.type_name);
        let refuse = |message: &str| invalid(FIELDS_STAGE, list, CODE, message);
        let items = only_field(owner, ITEMS, Some(TYPE_SZARRAY), &items, refuse)?;
        let size = only_field(owner, SIZE, Some(TYPE_I4), &size, refuse)?;
        Ok(Self {
            items: items.offset as u64,
            element: items.ty.as_ref().expect("the type was checked").data,
            size: size.offset as u64,
        })
    }
}

/// Reads the list that the reference at `address` points to, or `None` if `declared`, the class of
/// the type of the field, is not a `List<T>` of the core library and does not inherit one.
///
/// An error has what is known about the `list`.
pub(super) fn read_list(
    reader: &mut Reader,
    address: u64,
    declared: &ValueClass,
) -> Result<Option<FieldValue>, Value> {
    LIST.read_reference(reader, address, declared, read_object)
}

fn read_object(
    reader: &mut Reader,
    object: u64,
    class: u64,
    known: &mut Value,
) -> Result<FieldValue, Value> {
    let root = reader.root;
    let list = reader.list_class(class)?;

    // Both are read before either is judged, so that an error can have both.
    let size_at = object + list.size;
    let count = read_scalar(root, size_at, ValueType::I32).map_err(|mut error| {
        error["stage"] = json!(SIZE_STAGE);
        error
    });
    if let Ok(count) = &count {
        known["count"] = count.clone();
    }
    let array = read_backing(root, object + list.items, known);
    let count = count?.as_i64().expect("an i32 is an integer");
    let Ok(length) = u64::try_from(count) else {
        let message = format!("the list size {count} is negative");
        return Err(invalid(SIZE_STAGE, size_at, CODE, &message));
    };
    let array = array?;
    if length > array.length {
        let capacity = array.length;
        let message = format!("the list size {length} is more than its capacity {capacity}");
        return Err(invalid(SIZE_STAGE, size_at, CODE, &message));
    }
    LIST.check_backing(reader, &array, list.element, ITEMS_STAGE)?;

    let mut out = known.clone();
    out.as_object_mut().unwrap().remove("count");
    out["length"] = json!(length);
    read_items(reader, &array, list.element, length, out, "list")
}

/// The array that the reference at `address` points to. A list without elements has one too.
fn read_backing(root: &dyn MemoryAccess, address: u64, known: &mut Value) -> Result<Array, Value> {
    let array = unity_pointer(root, address, 0, ITEMS_STAGE)?;
    known["backing_array"] = json!(format!("0x{array:x}"));
    if !plausible_pointer(array) {
        let message = "the backing array is null or not at an aligned user-space address";
        return Err(invalid(ITEMS_STAGE, array, CODE, message));
    }
    let array = Array::read(root, array)?;
    known["capacity"] = json!(array.length);
    Ok(array)
}
