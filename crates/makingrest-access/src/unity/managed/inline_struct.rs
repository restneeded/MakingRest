//! Reads the members of structs that are inline in a managed object, within fixed limits.

use super::array::{Budget, Element};
use super::class_index::ClassIndex;
use super::dictionary::DictionaryClass;
use super::list::ListClass;
use super::static_storage::static_storage;
use super::value::FieldValue;
use super::value_type::{ValueClass, embedding_class};
use super::{
    ClassFields, FieldInfo, MAX_FIELDS, OBJECT_HEADER_SIZE, RawField, TYPE_GENERIC_INSTANCE,
    TypeInfo, class_fields, class_identity, invalid_class,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::rc::Rc;

/// How many structs deep members are read, counting the one that is a field of the object.
const MAX_STRUCT_DEPTH: usize = 4;
/// The most members below one field of the object, over all of its nested structs.
const MAX_STRUCT_FIELDS: usize = 512;

/// The class of the type at an address, or `None` if it is not known.
type Resolved = Result<Option<Rc<ValueClass>>, Value>;

/// Reads the fields of one object. What it learns about classes and types is kept, so that structs
/// that share them do not read it again. Values are always read.
pub(super) struct Reader<'a> {
    pub(super) root: &'a dyn MemoryAccess,
    /// The class of the object, then those of the structs around the current field.
    path: Vec<u64>,
    /// Where in `path` the structs begin that are inline in the current array item, 0 outside of
    /// one.
    item_start: usize,
    /// The same for the structs in the current static field, which is elsewhere too.
    static_start: usize,
    /// How many more members may be reported below the current field of the object, or below the
    /// current item of an array that is in no other item.
    remaining: usize,
    infos: HashMap<u64, Rc<FieldInfo>>,
    classes: HashMap<u64, Rc<ClassFields>>,
    types: HashMap<u64, Resolved>,
    /// Finds the classes of the value types that no class embeds.
    index: ClassIndex,
    identities: HashMap<u64, Result<Value, Value>>,
    elements: HashMap<u64, Result<Rc<Element>, Value>>,
    lists: HashMap<u64, Result<Rc<ListClass>, Value>>,
    dictionaries: HashMap<u64, Result<Rc<DictionaryClass>, Value>>,
    statics: HashMap<u64, Result<Option<u64>, Value>>,
    /// What is left for the items of all arrays of the object.
    pub(super) budget: Budget,
}

impl<'a> Reader<'a> {
    /// `index` is what is known already about the classes of value types.
    pub(super) fn new(root: &'a dyn MemoryAccess, class: u64, index: ClassIndex) -> Self {
        Self {
            root,
            path: vec![class],
            item_start: 0,
            static_start: 0,
            remaining: 0,
            infos: HashMap::new(),
            classes: HashMap::new(),
            types: HashMap::new(),
            index,
            identities: HashMap::new(),
            elements: HashMap::new(),
            lists: HashMap::new(),
            dictionaries: HashMap::new(),
            statics: HashMap::new(),
            budget: Budget::default(),
        }
    }

    /// Reports a field of the object itself, which starts new limits for the structs in it.
    pub(super) fn object_field(
        &mut self,
        object: u64,
        field: &RawField,
        declaring: &Value,
    ) -> Value {
        self.remaining = MAX_STRUCT_FIELDS;
        self.field(object, field, declaring)
    }

    fn field(&mut self, object: u64, field: &RawField, declaring: &Value) -> Value {
        self.info(field, declaring).report(self, object)
    }

    /// The metadata of a field that the class `declaring` declares.
    pub(super) fn info(&mut self, field: &RawField, declaring: &Value) -> Rc<FieldInfo> {
        let root = self.root;
        self.infos
            .entry(field.address)
            .or_insert_with(|| Rc::new(FieldInfo::read(root, field, declaring)))
            .clone()
    }

    /// The fields that `class` declares.
    pub(super) fn class_fields(&mut self, class: u64) -> Rc<ClassFields> {
        let root = self.root;
        self.classes
            .entry(class)
            .or_insert_with(|| Rc::new(class_fields(root, class, MAX_FIELDS)))
            .clone()
    }

    /// Where the objects of `class` have the storage of the `List<T>` that they are.
    pub(super) fn list_class(&mut self, class: u64) -> Result<Rc<ListClass>, Value> {
        if let Some(known) = self.lists.get(&class) {
            return known.clone();
        }
        let list = ListClass::read(self, class).map(Rc::new);
        self.lists.insert(class, list.clone());
        list
    }

    /// Where the objects of `class` have the storage of the `Dictionary<TKey, TValue>` that they
    /// are.
    pub(super) fn dictionary_class(&mut self, class: u64) -> Result<Rc<DictionaryClass>, Value> {
        if let Some(known) = self.dictionaries.get(&class) {
            return known.clone();
        }
        let dictionary = DictionaryClass::read(self, class).map(Rc::new);
        self.dictionaries.insert(class, dictionary.clone());
        dictionary
    }

    /// Where `class` has its own static fields, or `None` if it has no storage for them.
    pub(super) fn static_storage(&mut self, class: u64) -> Result<Option<u64>, Value> {
        let root = self.root;
        self.statics
            .entry(class)
            .or_insert_with(|| static_storage(root, class))
            .clone()
    }

    /// Calls `read` for what a static field holds, which is not inside the structs around it.
    pub(super) fn static_field<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        let start = std::mem::replace(&mut self.static_start, self.path.len());
        let out = read(self);
        self.static_start = start;
        out
    }

    /// The name and namespace of a class.
    pub(super) fn identity(&mut self, class: u64) -> Result<Value, Value> {
        let root = self.root;
        self.identities
            .entry(class)
            .or_insert_with(|| class_identity(root, class))
            .clone()
    }

    /// The type at `address`, which is that of the elements of an array.
    pub(super) fn element(&mut self, address: u64) -> Result<Rc<Element>, Value> {
        let root = self.root;
        self.elements
            .entry(address)
            .or_insert_with(|| Element::read(root, address).map(Rc::new))
            .clone()
    }

    /// The class of a field whose type is a value type or a generic instance.
    pub(super) fn value_class(&mut self, ty: &TypeInfo) -> Resolved {
        let root = self.root;
        self.types
            .entry(ty.address)
            .or_insert_with(|| {
                let class = if ty.code() == TYPE_GENERIC_INSTANCE {
                    ty.generic_class(root)?
                } else {
                    embedding_class(root, ty).or_else(|| self.index.find(root, self.path[0], ty))
                };
                class
                    .map(|class| ValueClass::read(root, class).map(Rc::new))
                    .transpose()
            })
            .clone()
    }

    /// What the search for the classes of value types found, or `None` if there was none.
    pub(super) fn index_report(&self) -> Option<Value> {
        self.index.report()
    }

    /// Gives back the index, for another reader.
    pub(super) fn into_index(self) -> ClassIndex {
        self.index
    }

    /// Whether what is read now is inside an array item.
    pub(super) fn in_item(&self) -> bool {
        self.item_start > 0
    }

    /// Calls `read` for an array item that is a struct. Returns `None` if the structs of all arrays
    /// have too few members left for another one.
    pub(super) fn struct_item<T>(&mut self, read: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let outermost = !self.in_item();
        if outermost && self.budget.members < MAX_STRUCT_FIELDS {
            return None;
        }
        let (start, remaining) = (self.item_start, self.remaining);
        // An array is elsewhere, so the struct that has it can be the class of its items.
        self.item_start = self.path.len();
        if outermost {
            self.remaining = MAX_STRUCT_FIELDS;
        }
        let out = read(self);
        self.item_start = start;
        if outermost {
            self.budget.members -= MAX_STRUCT_FIELDS - self.remaining;
            self.remaining = remaining;
        }
        Some(out)
    }

    /// Reads the members of the struct at `address`, those of its parents first.
    ///
    /// All members of a struct count towards the limit before those of the structs in it, so that
    /// a large member does not hide the ones after it.
    pub(super) fn read_struct(
        &mut self,
        address: u64,
        class: u64,
        identity: &Value,
        chain: &[(u64, Value)],
        parents_truncated: bool,
    ) -> Result<FieldValue, Value> {
        // A struct has a fixed size, so none can contain itself, at whatever address.
        let inline = self.item_start.max(self.static_start);
        if self.path[inline..].contains(&class) {
            let message = format!("the struct at 0x{address:x} is inside one of its own class");
            let mut error = invalid_class("managed_struct_cycle", class, &message);
            error["struct_type"] = identity.clone();
            return Err(error);
        }
        // A static member can have the type of its own struct, whose members are then known. The
        // class of the object, which is first, has not been reported as a struct. Items end by
        // themselves, as their static members are not read.
        if !self.in_item()
            && self.static_start > 0
            && self.path[1..self.static_start].contains(&class)
        {
            return Ok(FieldValue::Deferred(
                "static_struct_recursion",
                "struct_type",
                identity.clone(),
            ));
        }
        if self.path.len() > MAX_STRUCT_DEPTH {
            return Ok(FieldValue::Deferred(
                "struct_depth_limit",
                "struct_type",
                identity.clone(),
            ));
        }

        let mut truncated = false;
        let mut errors = Vec::new();
        let mut members = Vec::new();
        for (class, declaring) in chain.iter().rev() {
            let found = self.class_fields(*class);
            if let Some(error) = &found.error {
                let mut error = error.clone();
                error["declaring_class"] = declaring.clone();
                errors.push(error);
            }
            let wanted = found.fields.len().min(self.remaining);
            self.remaining -= wanted;
            truncated |= wanted < found.fields.len();
            members.push((found, wanted, declaring));
        }

        self.path.push(class);
        // Offsets count the header of a boxed value, which an inline one does not have.
        let object = address - OBJECT_HEADER_SIZE as u64;
        let mut fields = Vec::new();
        for (found, wanted, declaring) in members {
            for field in &found.fields[..wanted] {
                fields.push(self.field(object, field, declaring));
            }
        }
        self.path.pop();

        let mut out = json!({"struct_type": identity, "fields": fields});
        if parents_truncated {
            out["parents_truncated"] = json!(true);
        }
        if truncated {
            out["fields_truncated"] = json!(true);
        }
        if !errors.is_empty() {
            out["fields_errors"] = json!(errors);
        }
        Ok(FieldValue::Read(out))
    }
}
