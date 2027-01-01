//! What the collections of the core library that are read have in common: how their class is
//! recognized, and how their storage is found by the names of its fields.

use super::array::Array;
use super::inline_struct::Reader;
use super::value::{FieldValue, VALUE_STAGE, invalid};
use super::value_type::ValueClass;
use super::{
    FIELD_NAME_SIZE, FieldInfo, add_parents, managed_class, managed_text, plausible_pointer,
    unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::rc::Rc;

pub(super) const TYPE_I4: u8 = 0x08;

/// A collection, and how its errors name it.
pub(super) struct Collection {
    /// The name of its class in `System.Collections.Generic`.
    pub(super) class_name: &'static str,
    pub(super) type_name: &'static str,
    /// The key of what is known about it.
    pub(super) key: &'static str,
    pub(super) code: &'static str,
    pub(super) object_stage: &'static str,
    pub(super) class_stage: &'static str,
    pub(super) image_stage: &'static str,
}

impl Collection {
    fn is(&self, identity: &Value) -> bool {
        identity["namespace"] == "System.Collections.Generic" && identity["name"] == self.class_name
    }

    /// Whether the image of `class` is the one that IL2CPP has the core library in.
    fn is_in_corlib(&self, root: &dyn MemoryAccess, class: u64) -> Result<bool, Value> {
        let stage = self.image_stage;
        let image = unity_pointer(root, class, 0, stage)?;
        if !plausible_pointer(image) {
            let message = "the image of the class is not at an aligned user-space address";
            return Err(invalid(stage, image, self.code, message));
        }
        let name = unity_pointer(root, image, 0, stage)?;
        Ok(managed_text(root, name, FIELD_NAME_SIZE, stage)? == "mscorlib.dll")
    }

    /// The class of this collection that `class` is or inherits, and the fields with each of
    /// `names` that the objects of `class` have.
    pub(super) fn storage<const N: usize>(
        &self,
        reader: &mut Reader,
        class: u64,
        names: [&str; N],
    ) -> Result<(u64, [Vec<Found>; N]), Value> {
        let root = reader.root;
        let (type_name, stage) = (self.type_name, self.class_stage);
        let mut chain = vec![(class, reader.identity(class)?)];
        add_parents(root, &mut chain)?;
        let Some(own) = chain.iter().find(|(_, identity)| self.is(identity)) else {
            let message = format!("the class of the object does not inherit {type_name}");
            return Err(invalid(stage, class, self.code, &message));
        };
        let own = own.0;
        if !self.is_in_corlib(root, own)? {
            let message =
                format!("the {type_name} that the object inherits is not that of mscorlib.dll");
            return Err(invalid(stage, own, self.code, &message));
        }
        // A generic instance and the class that was made for it refer to each other.
        let generic = unity_pointer(root, own, 0x60, stage)?;
        if !plausible_pointer(generic) || unity_pointer(root, generic, 0x18, stage)? != own {
            let key = self.key;
            let message = format!("the class of the {key} is not one of a generic instance");
            return Err(invalid(stage, own, self.code, &message));
        }
        // Every class counts, as one that inherits the collection can have fields of the same names.
        let classes = chain.into_iter().map(|(class, _)| class);
        Ok((own, named_fields(reader, classes, names)?))
    }

    /// Reads the collection that the reference at `address` points to with `read`, which gets the
    /// object, its class, and what is known about it to add to. `None` if `declared`, the class of
    /// the type of the field, is not this collection of the core library and does not inherit it.
    ///
    /// An error has what is known.
    pub(super) fn read_reference(
        &self,
        reader: &mut Reader,
        address: u64,
        declared: &ValueClass,
        read: fn(&mut Reader, u64, u64, &mut Value) -> Result<FieldValue, Value>,
    ) -> Result<Option<FieldValue>, Value> {
        let root = reader.root;
        let own = declared
            .classes()
            .find(|class| reader.identity(*class).is_ok_and(|it| self.is(&it)));
        let Some(own) = own else {
            return Ok(None);
        };
        let object = unity_pointer(root, address, 0, VALUE_STAGE)?;
        if object == 0 {
            return Ok(Some(FieldValue::Read(Value::Null)));
        }
        // A failure is not an answer. It comes up again for the class of the object.
        if let Ok(false) = self.is_in_corlib(root, own) {
            return Ok(None);
        }
        let mut known = json!({"address": format!("0x{object:x}")});
        let value = self
            .object_class(reader, object, &mut known)
            .and_then(|class| read(reader, object, class, &mut known));
        value.map(Some).map_err(|mut error| {
            error[self.key] = known;
            error
        })
    }

    fn object_class(
        &self,
        reader: &mut Reader,
        object: u64,
        known: &mut Value,
    ) -> Result<u64, Value> {
        if !plausible_pointer(object) {
            let key = self.key;
            let message = format!("the {key} pointer is not an aligned user-space address");
            return Err(invalid(self.object_stage, object, self.code, &message));
        }
        let class = managed_class(reader.root, object)?;
        known["managed_class"] = json!(format!("0x{class:x}"));
        known["managed_type"] = reader.identity(class)?;
        Ok(class)
    }

    /// Refuses a backing array whose elements are of another kind than the type at `element`. A
    /// collection makes its array itself, and elements of another size would give wrong values.
    pub(super) fn check_backing(
        &self,
        reader: &mut Reader,
        array: &Array,
        element: u64,
        stage: &str,
    ) -> Result<(), Value> {
        if let (Ok(own), Ok(element)) =
            (reader.element(array.own_type.data), reader.element(element))
            && own.ty.code() != element.ty.code()
        {
            let message = format!(
                "the backing array has elements of type code 0x{:x}, not 0x{:x}",
                own.ty.code(),
                element.ty.code()
            );
            return Err(invalid(stage, array.address, self.code, &message));
        }
        Ok(())
    }
}

/// An instance field, and the class that declares it.
pub(super) type Found = (u64, Rc<FieldInfo>);

/// The instance fields of `classes` that have each of `names`.
pub(super) fn named_fields<const N: usize>(
    reader: &mut Reader,
    classes: impl Iterator<Item = u64>,
    names: [&str; N],
) -> Result<[Vec<Found>; N], Value> {
    let mut out = [const { Vec::new() }; N];
    for class in classes {
        let mut identity = reader.identity(class)?;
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
            // A field without a name could be any of them.
            if let Some(error) = info.report.get("name_error") {
                return Err(error.clone());
            }
            if let Some(at) = names.iter().position(|name| info.report["name"] == *name) {
                out[at].push((class, info));
            }
        }
    }
    Ok(out)
}

/// The one field in `found`, if `owner` declares it, with this type code if there is one. `refuse`
/// makes the error.
pub(super) fn only_field<'a>(
    owner: (u64, &str),
    name: &str,
    code: Option<u8>,
    found: &'a [Found],
    refuse: impl Fn(&str) -> Value,
) -> Result<&'a FieldInfo, Value> {
    let [(class, info)] = found else {
        let count = found.len();
        let message = format!("there are {count} instance fields {name}, not one");
        return Err(refuse(&message));
    };
    if *class != owner.0 {
        let message = format!("{name} is declared by 0x{class:x}, not by {}", owner.1);
        return Err(refuse(&message));
    }
    let valid = info.placement == Some("instance")
        && info.ty.as_ref().is_some_and(|ty| {
            code.is_none_or(|code| ty.code() == code) && ty.flags().0 == Some(false)
        });
    if !valid {
        let wanted = match code {
            Some(code) => format!("with the type code 0x{code:x}"),
            None => "of a known type".to_owned(),
        };
        return Err(refuse(&format!("{name} is no instance field {wanted}")));
    }
    Ok(info)
}
