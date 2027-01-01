//! Finds the live class of a value type, and reads the enums among them.

use super::inline_struct::Reader;
use super::value::{FieldValue, integer, read_scalar};
use super::{
    FIELD_ATTRIBUTE_STATIC, FIELD_NAME_SIZE, FIELD_SIZE, OBJECT_HEADER_SIZE, TypeInfo, add_parents,
    class_identity, invalid_class, managed_text, plausible_pointer, read_pages, staged_error,
    unity_bytes, unity_pointer, word,
};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Where an `Il2CppClass` has its own by-value type and by-reference type, which it embeds, and
/// its pointer to itself. They are valid in every class, also in one that is not initialized.
pub(super) const BYVAL_ARG: usize = 0x20;
pub(super) const THIS_ARG: usize = 0x30;
pub(super) const KLASS: usize = 0x78;

/// The most fields of an enum, which has one for each of its members.
const MAX_ENUM_FIELDS: usize = 4096;

/// What the parents of a class make it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ClassKind {
    Enum,
    Struct,
    Reference,
    /// An interface has no parent, and neither has a class that is not what it seems, so only a
    /// class that reaches `System.Object` is taken for a reference type.
    Unknown,
}

/// The class of a field of a value type or generic instance, with what its values need.
pub(super) struct ValueClass {
    class: u64,
    pub(super) kind: ClassKind,
    /// The class, then its parents. Each has its identity if this is a struct, and an enum has its
    /// own.
    chain: Vec<(u64, Value)>,
    parents_truncated: bool,
    /// The type of the integer, if this is an enum.
    integer: Option<Result<ValueType, Value>>,
}

impl ValueClass {
    pub(super) fn read(root: &dyn MemoryAccess, class: u64) -> Result<Self, Value> {
        let mut chain = vec![(class, Value::Null)];
        let parents_truncated = add_parents(root, &mut chain)?;
        let is = |(_, parent): &(u64, Value), name: &str| {
            parent["namespace"] == "System" && parent["name"] == name
        };
        let parents = &chain[1..];
        let kind = if parents.iter().any(|parent| is(parent, "Enum")) {
            ClassKind::Enum
        } else if parents.iter().any(|parent| is(parent, "ValueType")) {
            ClassKind::Struct
        } else if parents.last().is_some_and(|parent| is(parent, "Object")) {
            ClassKind::Reference
        } else {
            ClassKind::Unknown
        };
        if matches!(kind, ClassKind::Enum | ClassKind::Struct) {
            chain[0].1 = class_identity(root, class)?;
            for (class, identity) in &mut chain {
                identity["class"] = json!(format!("0x{class:x}"));
            }
        }
        Ok(Self {
            class,
            kind,
            chain,
            parents_truncated,
            integer: (kind == ClassKind::Enum).then(|| enum_integer(root, class)),
        })
    }

    /// The identity of an enum or a struct, null for other classes.
    pub(super) fn identity(&self) -> &Value {
        &self.chain[0].1
    }

    pub(super) fn class(&self) -> u64 {
        self.class
    }

    /// The classes System.Object and System.ValueType, if this has both as parents.
    pub(super) fn system_bases(&self) -> Option<[u64; 2]> {
        let find = |name: &str| {
            let is = |(_, it): &&(u64, Value)| it["namespace"] == "System" && it["name"] == name;
            self.chain[1..].iter().find(is).map(|(class, _)| *class)
        };
        Some([find("Object")?, find("ValueType")?])
    }

    /// The class, then its parents.
    pub(super) fn classes(&self) -> impl Iterator<Item = u64> {
        self.chain.iter().map(|(class, _)| *class)
    }

    /// The size of an enum, which is that of its integer. `None` for other classes.
    pub(super) fn enum_size(&self) -> Result<Option<usize>, Value> {
        let Some(integer) = &self.integer else {
            return Ok(None);
        };
        integer
            .clone()
            .map(|ty| ty.fixed_size())
            .map_err(|mut error| {
                error["enum_type"] = self.identity().clone();
                error
            })
    }
}

/// The class that embeds `ty` as its own by-value type, or `None` if no class does.
///
/// The `data` of a value type is an index or handle into the metadata, so it is only compared. A
/// type that is not embedded, as most types of fields, has no pointer to its class. Those are left
/// to the [`ClassIndex`](super::class_index::ClassIndex).
pub(super) fn embedding_class(root: &dyn MemoryAccess, ty: &TypeInfo) -> Option<u64> {
    let class = ty.address.checked_sub(BYVAL_ARG as u64)?;
    if !plausible_pointer(class) {
        return None;
    }
    // What is before a type that is not embedded can be anything, so a failure is no error.
    let (bytes, _) = read_pages(root, class, KLASS + 8);
    if bytes.len() < KLASS + 8 || word(&bytes, KLASS) != class {
        return None;
    }
    let same_type = [BYVAL_ARG, THIS_ARG]
        .iter()
        .all(|at| word(&bytes, *at) == ty.data && bytes[at + 10] == ty.code());
    same_type.then_some(class)
}

/// Reads the value of type `class` that is inline at `address`.
pub(super) fn read_value_type(
    reader: &mut Reader,
    address: u64,
    class: &ValueClass,
) -> Result<FieldValue, Value> {
    let identity = class.identity();
    let integer = match (class.kind, &class.integer) {
        (ClassKind::Unknown, _) => return Ok(FieldValue::Skipped("value_type_unresolved")),
        (ClassKind::Enum, Some(integer)) => integer.clone(),
        (ClassKind::Struct, _) => {
            return reader.read_struct(
                address,
                class.class,
                identity,
                &class.chain,
                class.parents_truncated,
            );
        }
        _ => {
            let message = "the class of the value type is a reference type";
            return Err(invalid_class("managed_value_class", class.class, message));
        }
    };
    match integer.and_then(|ty| read_scalar(reader.root, address, ty)) {
        Ok(value) => Ok(FieldValue::Read(
            json!({"enum_type": identity, "value": value}),
        )),
        Err(mut error) => {
            error["enum_type"] = identity.clone();
            Err(error)
        }
    }
}

/// The type of the integer that the enum `class` consists of, which is that of its one instance
/// field, `value__`. The members are static fields, whose names are not read.
fn enum_integer(root: &dyn MemoryAccess, class: u64) -> Result<ValueType, Value> {
    const STAGE: &str = "managed_enum_fields";
    const VALUE_STAGE: &str = "managed_enum_value_field";
    let count = unity_bytes(root, class, 0x11a, 2, STAGE)?;
    let count = usize::from(u16::from_le_bytes(count.try_into().unwrap()));
    if count > MAX_ENUM_FIELDS {
        let message = format!("the enum has {count} fields, more than {MAX_ENUM_FIELDS}");
        return Err(invalid_class(STAGE, class + 0x11a, &message));
    }
    let mut found = None;
    if count > 0 {
        let array = unity_pointer(root, class, 0x80, STAGE)?;
        if !plausible_pointer(array) {
            let message = "the field array is not at an aligned user-space address";
            return Err(invalid_class(STAGE, array, message));
        }
        let (bytes, failure) = read_pages(root, array, count * FIELD_SIZE);
        if let Some(error) = failure {
            return Err(staged_error(STAGE, array, error));
        }
        // The members share their type, so that it is read once.
        let mut is_static = HashMap::new();
        for (index, field) in bytes.as_chunks::<FIELD_SIZE>().0.iter().enumerate() {
            let address = array + (index * FIELD_SIZE) as u64;
            let declaring = word(field, 0x10);
            if declaring != class {
                let message = format!("field {index} has the declaring class 0x{declaring:x}");
                return Err(invalid_class(STAGE, address + 0x10, &message));
            }
            let pointer = word(field, 8);
            let is_static = match is_static.get(&pointer) {
                Some(known) => *known,
                None => {
                    let ty = TypeInfo::read(root, pointer, STAGE)?;
                    let bit = ty.attributes() & FIELD_ATTRIBUTE_STATIC != 0;
                    is_static.insert(pointer, bit);
                    bit
                }
            };
            if is_static || managed_text(root, word(field, 0), FIELD_NAME_SIZE, STAGE)? != "value__"
            {
                continue;
            }
            if found.is_some() {
                let message = "the enum has more than one value__ field";
                return Err(invalid_class(VALUE_STAGE, address, message));
            }
            let offset = i32::from_le_bytes(field[0x18..0x1c].try_into().unwrap());
            found = Some((address, offset, pointer));
        }
    }
    let Some((address, offset, pointer)) = found else {
        let message = "the enum has no value__ instance field";
        return Err(invalid_class(VALUE_STAGE, class, message));
    };
    // Offsets count the header of a boxed value, which an inline one does not have.
    if offset != OBJECT_HEADER_SIZE {
        let message = format!("value__ is at offset {offset}, not {OBJECT_HEADER_SIZE}");
        return Err(invalid_class(VALUE_STAGE, address + 0x18, &message));
    }
    let ty = TypeInfo::read(root, pointer, VALUE_STAGE)?;
    integer(ty.code())
        .filter(|_| ty.flags().0 == Some(false))
        .ok_or_else(|| {
            let message = format!("value__ has the type code 0x{:x}, no integer", ty.code());
            invalid_class(VALUE_STAGE, pointer, &message)
        })
}
