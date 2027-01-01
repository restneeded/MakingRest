//! Reads the logical elements of a `System.Collections.Generic.List<T>`, which are the first
//! `_size` ones of its array `_items`. What the array has after those is never reported.

use super::array::{Array, read_items};
use super::inline_struct::Reader;
use super::value::{FieldValue, VALUE_STAGE, invalid, read_scalar};
use super::value_type::ValueClass;
use super::{
    FIELD_NAME_SIZE, FieldInfo, TYPE_SZARRAY, add_parents, managed_class, managed_text,
    plausible_pointer, unity_pointer,
};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};
use std::rc::Rc;

const CODE: &str = "InvalidManagedList";
const CLASS_STAGE: &str = "managed_list_class";
const FIELDS_STAGE: &str = "managed_list_fields";
const SIZE_STAGE: &str = "managed_list_size";
const ITEMS_STAGE: &str = "managed_list_items";

const ITEMS: &str = "_items";
const SIZE: &str = "_size";
const TYPE_I4: u8 = 0x08;

/// Where the objects of a class that is or inherits `List<T>` have its storage.
pub(super) struct ListClass {
    items: u64,
    /// The address of the type of the elements, from the type of `_items`.
    element: u64,
    size: u64,
}

impl ListClass {
    pub(super) fn read(reader: &mut Reader, class: u64) -> Result<Self, Value> {
        let root = reader.root;
        let mut chain = vec![(class, reader.identity(class)?)];
        add_parents(root, &mut chain)?;
        let Some(list) = chain.iter().find(|(_, identity)| is_list(identity)) else {
            let message = "the class of the object does not inherit List<T>";
            return Err(invalid(CLASS_STAGE, class, CODE, message));
        };
        let list = list.0;
        if !is_in_corlib(root, list)? {
            let message = "the List<T> that the object inherits is not that of mscorlib.dll";
            return Err(invalid(CLASS_STAGE, list, CODE, message));
        }
        // A generic instance and the class that was made for it refer to each other.
        let generic = unity_pointer(root, list, 0x60, CLASS_STAGE)?;
        if !plausible_pointer(generic) || unity_pointer(root, generic, 0x18, CLASS_STAGE)? != list {
            let message = "the class of the list is not one of a generic instance";
            return Err(invalid(CLASS_STAGE, list, CODE, message));
        }

        // Every class counts, as one that inherits the list can have fields of the same names.
        let (mut items, mut size) = (Vec::new(), Vec::new());
        for (class, mut identity) in chain {
            identity["class"] = json!(format!("0x{class:x}"));
            let found = reader.class_fields(class);
            if let Some(error) = &found.error {
                return Err(error.clone());
            }
            for field in &found.fields {
                let info = reader.info(field, &identity);
                if !matches!(info.placement, Some("instance") | None) {
                    continue;
                }
                // A field without a name could be one of the two.
                if let Some(error) = info.report.get("name_error") {
                    return Err(error.clone());
                }
                match info.report["name"].as_str() {
                    Some(ITEMS) => items.push((class, info)),
                    Some(SIZE) => size.push((class, info)),
                    _ => {}
                }
            }
        }
        let items = storage(list, ITEMS, TYPE_SZARRAY, &items)?;
        let size = storage(list, SIZE, TYPE_I4, &size)?;
        Ok(Self {
            items: items.0,
            element: items.1,
            size: size.0,
        })
    }
}

/// The offset and the type data of the one field in `found`, if `list` declares it with this type.
fn storage(
    list: u64,
    name: &str,
    code: u8,
    found: &[(u64, Rc<FieldInfo>)],
) -> Result<(u64, u64), Value> {
    let refuse = |message: String| Err(invalid(FIELDS_STAGE, list, CODE, &message));
    let [(class, info)] = found else {
        let count = found.len();
        return refuse(format!("there are {count} instance fields {name}, not one"));
    };
    if *class != list {
        return refuse(format!("{name} is declared by 0x{class:x}, not by List<T>"));
    }
    match &info.ty {
        Some(ty)
            if info.placement == Some("instance")
                && ty.code() == code
                && ty.flags().0 == Some(false) =>
        {
            Ok((info.offset as u64, ty.data))
        }
        _ => refuse(format!(
            "{name} is no instance field with the type code 0x{code:x}"
        )),
    }
}

fn is_list(identity: &Value) -> bool {
    identity["namespace"] == "System.Collections.Generic" && identity["name"] == "List`1"
}

/// Whether the image of `class` is the one that IL2CPP has the core library in.
fn is_in_corlib(root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
    const STAGE: &str = "managed_list_image";
    let image = unity_pointer(root, class, 0, STAGE)?;
    if !plausible_pointer(image) {
        let message = "the image of the class is not at an aligned user-space address";
        return Err(invalid(STAGE, image, CODE, message));
    }
    let name = unity_pointer(root, image, 0, STAGE)?;
    Ok(managed_text(root, name, FIELD_NAME_SIZE, STAGE)? == "mscorlib.dll")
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
    let root = reader.root;
    let list = declared
        .classes()
        .find(|class| reader.identity(*class).is_ok_and(|it| is_list(&it)));
    let Some(list) = list else {
        return Ok(None);
    };
    let object = unity_pointer(root, address, 0, VALUE_STAGE)?;
    if object == 0 {
        return Ok(Some(FieldValue::Read(Value::Null)));
    }
    // A failure is not an answer. It comes up again for the class of the object.
    if let Ok(false) = is_in_corlib(root, list) {
        return Ok(None);
    }
    let mut known = json!({"address": format!("0x{object:x}")});
    match read_object(reader, object, &mut known) {
        Ok(value) => Ok(Some(value)),
        Err(mut error) => {
            error["list"] = known;
            Err(error)
        }
    }
}

fn read_object(reader: &mut Reader, object: u64, known: &mut Value) -> Result<FieldValue, Value> {
    let root = reader.root;
    if !plausible_pointer(object) {
        let message = "the list pointer is not an aligned user-space address";
        return Err(invalid("managed_list", object, CODE, message));
    }
    let class = managed_class(root, object)?;
    known["managed_class"] = json!(format!("0x{class:x}"));
    known["managed_type"] = reader.identity(class)?;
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
    // A list makes its array itself, so the elements have the same type. Those of another size
    // would give wrong values.
    if let (Ok(own), Ok(element)) = (
        reader.element(array.own_type.data),
        reader.element(list.element),
    ) && own.ty.code() != element.ty.code()
    {
        let message = format!(
            "the backing array has elements of type code 0x{:x}, not 0x{:x}",
            own.ty.code(),
            element.ty.code()
        );
        return Err(invalid(ITEMS_STAGE, array.address, CODE, &message));
    }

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
