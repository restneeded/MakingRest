//! Reads the entries in use of a `System.Collections.Generic.Dictionary<TKey, TValue>`.
//!
//! The first `_count` elements of its array `_entries` have been used. Those that were removed since
//! have a negative `hashCode`, and their `next` links them into a list of `_freeCount` entries that
//! begins at `_freeList`. In the others `next` is the next entry of the same bucket. Entries are
//! only reported if all of that agrees as far as it was looked at.

use super::array::{Array, MAX_ITEMS, add_items, is_bad, struct_size};
use super::collection::{Collection, TYPE_I4, named_fields, only_field};
use super::inline_struct::Reader;
use super::value::{FieldValue, Stored, invalid, read_scalar};
use super::value_type::{ClassKind, ValueClass};
use super::{
    FieldInfo, OBJECT_HEADER_SIZE, TYPE_SZARRAY, plausible_pointer, read_pages, staged_error,
    unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Value, json};

const CODE: &str = "InvalidManagedDictionary";
const FIELDS_STAGE: &str = "managed_dictionary_fields";
const COUNT_STAGE: &str = "managed_dictionary_count";
const FREE_COUNT_STAGE: &str = "managed_dictionary_free_count";
const FREE_LIST_STAGE: &str = "managed_dictionary_free_list";
const ENTRIES_STAGE: &str = "managed_dictionary_entries";
const ENTRY_FIELDS_STAGE: &str = "managed_dictionary_entry_fields";
const ENTRY_STAGE: &str = "managed_dictionary_entry";

const DICTIONARY: Collection = Collection {
    class_name: "Dictionary`2",
    type_name: "Dictionary<TKey, TValue>",
    key: "dictionary",
    code: CODE,
    object_stage: "managed_dictionary",
    class_stage: "managed_dictionary_class",
    image_stage: "managed_dictionary_image",
};

/// The most entries of one dictionary that are looked at to find those in use.
const MAX_SLOTS: usize = 4096;
/// Larger entries are not read as a whole to find those in use.
const MAX_WHOLE_ENTRY: usize = 256;
/// The `next` of the last entry of a bucket or of the free list, and the start of an empty one.
const END: i32 = -1;

/// Where the objects of a class that is or inherits `Dictionary<TKey, TValue>` have its storage.
pub(super) struct DictionaryClass {
    entries: u64,
    /// The address of the type of the entries, from the type of `_entries`.
    entry: u64,
    count: u64,
    free_count: u64,
    free_list: u64,
}

impl DictionaryClass {
    pub(super) fn read(reader: &mut Reader, class: u64) -> Result<Self, Value> {
        const NAMES: [&str; 4] = ["_entries", "_count", "_freeCount", "_freeList"];
        let (dictionary, found) = DICTIONARY.storage(reader, class, NAMES)?;
        let owner = (dictionary, DICTIONARY.type_name);
        let refuse = |message: &str| invalid(FIELDS_STAGE, dictionary, CODE, message);
        let field = |at: usize, code| only_field(owner, NAMES[at], Some(code), &found[at], refuse);
        let entries = field(0, TYPE_SZARRAY)?;
        Ok(Self {
            entries: entries.offset as u64,
            entry: entries.ty.as_ref().expect("the type was checked").data,
            count: field(1, TYPE_I4)?.offset as u64,
            free_count: field(2, TYPE_I4)?.offset as u64,
            free_list: field(3, TYPE_I4)?.offset as u64,
        })
    }
}

/// Reads the dictionary that the reference at `address` points to, or `None` if `declared`, the
/// class of the type of the field, is not a `Dictionary<TKey, TValue>` of the core library and does
/// not inherit one.
///
/// An error has what is known about the `dictionary`.
pub(super) fn read_dictionary(
    reader: &mut Reader,
    address: u64,
    declared: &ValueClass,
) -> Result<Option<FieldValue>, Value> {
    DICTIONARY.read_reference(reader, address, declared, read_object)
}

fn read_object(
    reader: &mut Reader,
    object: u64,
    class: u64,
    known: &mut Value,
) -> Result<FieldValue, Value> {
    let root = reader.root;
    let dictionary = reader.dictionary_class(class)?;
    let counts = Counts::read(root, object, &dictionary, known)?;
    let Counts { count, .. } = counts;
    let length = counts.length();
    known["length"] = json!(length);
    if let Some(array) = &counts.array {
        DICTIONARY.check_backing(reader, array, dictionary.entry, ENTRIES_STAGE)?;
    }

    let mut out = known.clone();
    out.as_object_mut().unwrap().remove("free_list");
    let array = match &counts.array {
        Some(array) if count > 0 => array,
        // No entry has been used since it was made or cleared.
        _ => {
            out["scanned"] = json!(0);
            out["returned"] = json!(0);
            out["truncated"] = json!(false);
            out["items"] = json!([]);
            return Ok(FieldValue::Read(out));
        }
    };

    let deferred = |state, out| Ok(FieldValue::Deferred(state, DICTIONARY.key, out));
    let element = match reader.element(dictionary.entry) {
        Ok(element) => element,
        Err(error) => {
            out["entry_type_error"] = error;
            return deferred("entry_type_unknown", out);
        }
    };
    out["entry_type"] = element.report.clone();
    let entry = match array.stored(reader, &element)? {
        Ok(Stored::Value(class)) if class.kind == ClassKind::Struct => class,
        Ok(Stored::Value(class)) if class.kind == ClassKind::Unknown => {
            return deferred("entry_type_unresolved", out);
        }
        Ok(_) => {
            let message = "the entries are not structs";
            return Err(invalid(ENTRIES_STAGE, array.address, CODE, message));
        }
        Err(_) => return deferred("entry_type_unresolved", out),
    };
    out["entry_type"]["class"] = entry.identity().clone();
    let stride = match struct_size(reader, array, &entry) {
        Ok(stride) => stride,
        Err(error) => {
            out["entry_size_error"] = error;
            return deferred("entry_size_unknown", out);
        }
    };
    out["entry_size"] = json!(stride);
    let layout = Layout::read(reader, &entry, stride)?;
    layout.key.describe(&mut out);
    layout.value.describe(&mut out);
    let first = array.elements(stride)?;

    let scanned = (count as usize).min(MAX_SLOTS).min(reader.budget.slots);
    reader.budget.slots -= scanned;
    let links = layout.links(root, first, scanned)?;
    let used = Entries {
        next_at: first + layout.next as u64,
        stride,
        links: &links,
        counts: &counts,
    }
    .used()?;
    out["scanned"] = json!(scanned);
    if scanned < count as usize {
        out["scan_truncated"] = json!(true);
    }
    if layout.key.stored.is_err() && layout.value.stored.is_err() {
        return deferred("entry_types_unresolved", out);
    }

    let wanted = used.len().min(MAX_ITEMS) as u64;
    let slots = used.into_iter().take(MAX_ITEMS);
    let has_struct = layout.key.is_struct() || layout.value.is_struct();
    let returned = add_items(reader, slots, has_struct, &mut out, |reader, index| {
        let at = first + (index * stride) as u64;
        let mut item = json!({"index": index});
        let bad_key = layout.key.add_to(reader, at, &mut item);
        let bad_value = layout.value.add_to(reader, at, &mut item);
        (item, bad_key || bad_value)
    });
    out["truncated"] = json!(returned < length as u64);
    if returned < wanted {
        out["budget_exhausted"] = json!(true);
    }
    Ok(FieldValue::Read(out))
}

/// What a dictionary says about its entries, which agrees with itself.
struct Counts {
    /// How many entries have been used, with those that are free again.
    count: i32,
    free_count: i32,
    free_list: i32,
    free_list_at: u64,
    /// `None` if it never had an entry.
    array: Option<Array>,
}

impl Counts {
    fn read(
        root: &dyn MemoryAccess,
        object: u64,
        class: &DictionaryClass,
        known: &mut Value,
    ) -> Result<Self, Value> {
        let refuse =
            |stage: &str, at: u64, message: String| Err(invalid(stage, at, CODE, &message));
        // All are read before any is judged, so that an error can have all of them.
        let count_at = object + class.count;
        let free_count_at = object + class.free_count;
        let free_list_at = object + class.free_list;
        let count = read_int(root, count_at, COUNT_STAGE, "count", known);
        let free_count = read_int(root, free_count_at, FREE_COUNT_STAGE, "free_count", known);
        let free_list = read_int(root, free_list_at, FREE_LIST_STAGE, "free_list", known);
        let array = read_backing(root, object + class.entries, known);
        let (count, free_count, free_list) = (count?, free_count?, free_list?);
        if count < 0 {
            let message = format!("the entry count {count} is negative");
            return refuse(COUNT_STAGE, count_at, message);
        }
        if !(0..=count).contains(&free_count) {
            let message = format!("the free count {free_count} is outside 0..={count}");
            return refuse(FREE_COUNT_STAGE, free_count_at, message);
        }
        let array = array?;
        let capacity = array.as_ref().map_or(0, |array| array.length);
        if count as u64 > capacity {
            let message = format!("the entry count {count} is more than the capacity {capacity}");
            return refuse(COUNT_STAGE, count_at, message);
        }
        let valid = match (&array, free_count) {
            // The runtime sets it when it makes the array.
            (None, _) => matches!(free_list, 0 | END),
            (Some(_), 0) => free_list == END,
            (Some(_), _) => (0..count).contains(&free_list),
        };
        if !valid {
            let message =
                format!("the free list of {free_count} of {count} entries begins at {free_list}");
            return refuse(FREE_LIST_STAGE, free_list_at, message);
        }
        Ok(Self {
            count,
            free_count,
            free_list,
            free_list_at,
            array,
        })
    }

    /// How many entries are in use.
    fn length(&self) -> i32 {
        self.count - self.free_count
    }
}

fn read_int(
    root: &dyn MemoryAccess,
    address: u64,
    stage: &str,
    key: &str,
    known: &mut Value,
) -> Result<i32, Value> {
    let int = read_scalar(root, address, ValueType::I32).map_err(|mut error| {
        error["stage"] = json!(stage);
        error
    })?;
    known[key] = int.clone();
    Ok(int.as_i64().expect("an i32 is an integer") as i32)
}

/// The array that the reference at `address` points to, if there is one.
fn read_backing(
    root: &dyn MemoryAccess,
    address: u64,
    known: &mut Value,
) -> Result<Option<Array>, Value> {
    let array = unity_pointer(root, address, 0, ENTRIES_STAGE)?;
    if array == 0 {
        known["backing_array"] = Value::Null;
        known["capacity"] = json!(0);
        return Ok(None);
    }
    known["backing_array"] = json!(format!("0x{array:x}"));
    if !plausible_pointer(array) {
        let message = "the backing array is not at an aligned user-space address";
        return Err(invalid(ENTRIES_STAGE, array, CODE, message));
    }
    let array = Array::read(root, array)?;
    known["capacity"] = json!(array.length);
    Ok(Some(array))
}

/// The key or the value of every entry.
struct Side {
    name: &'static str,
    offset: usize,
    ty: Value,
    /// How it is stored, or the reason that it is not read.
    stored: Result<Stored, &'static str>,
}

impl Side {
    fn read(reader: &mut Reader, name: &'static str, field: &FieldInfo) -> Result<Self, Value> {
        let ty = field.ty.as_ref().expect("the type was checked");
        let mut report = field.report["type"].clone();
        report["address"] = field.report["type_address"].clone();
        let mut stored = Stored::of(reader, ty, field.has_generic_class())?;
        if let Ok(Stored::Value(class)) = &stored {
            if !class.identity().is_null() {
                report["class"] = class.identity().clone();
            }
            if class.kind == ClassKind::Unknown {
                stored = Err("value_type_unresolved");
            }
        }
        Ok(Self {
            name,
            offset: inline_offset(field),
            ty: report,
            stored,
        })
    }

    /// Adds the type, and why it is not read if it is not.
    fn describe(&self, out: &mut Value) {
        let name = self.name;
        out[format!("{name}_type")] = self.ty.clone();
        if let Err(state) = self.stored {
            out[format!("{name}_state")] = json!(state);
        }
    }

    fn is_struct(&self) -> bool {
        matches!(&self.stored, Ok(Stored::Value(class)) if class.kind == ClassKind::Struct)
    }

    /// Where it begins, and its size. That of a struct is not known here, but it has one.
    fn extent(&self) -> Result<(usize, usize), Value> {
        let size = match &self.stored {
            Ok(stored) => stored.size()?,
            Err(_) => None,
        };
        Ok((self.offset, size.unwrap_or(1)))
    }

    /// Adds what the entry at `entry` has. True if that could not be read completely.
    fn add_to(&self, reader: &mut Reader, entry: u64, item: &mut Value) -> bool {
        let Ok(stored) = &self.stored else {
            return false;
        };
        let name = self.name;
        let value = stored.read(reader, entry + self.offset as u64);
        let bad = is_bad(&value);
        match value {
            Ok(FieldValue::Read(value)) => item[name] = value,
            Ok(FieldValue::Skipped(state)) => item[format!("{name}_state")] = json!(state),
            Ok(FieldValue::Deferred(state, key, known)) => {
                item[format!("{name}_state")] = json!(state);
                item[format!("{name}_{key}")] = known;
            }
            Err(error) => item[format!("{name}_error")] = error,
        }
        bad
    }
}

/// Offsets count the header of a boxed value, which an entry does not have.
fn inline_offset(field: &FieldInfo) -> usize {
    (field.offset - OBJECT_HEADER_SIZE) as usize
}

/// Where an entry has its fields.
struct Layout {
    stride: usize,
    hash: usize,
    next: usize,
    key: Side,
    value: Side,
}

impl Layout {
    fn read(reader: &mut Reader, entry: &ValueClass, stride: usize) -> Result<Self, Value> {
        const NAMES: [&str; 4] = ["hashCode", "next", "key", "value"];
        let class = entry.class();
        let refuse = |message: &str| invalid(ENTRY_FIELDS_STAGE, class, CODE, message);
        let found = named_fields(reader, entry.classes(), NAMES)?;
        let owner = (class, "the entry");
        let field = |at: usize, code| only_field(owner, NAMES[at], code, &found[at], refuse);
        let layout = Self {
            stride,
            hash: inline_offset(field(0, Some(TYPE_I4))?),
            next: inline_offset(field(1, Some(TYPE_I4))?),
            key: Side::read(reader, "key", field(2, None)?)?,
            value: Side::read(reader, "value", field(3, None)?)?,
        };
        let mut parts = [
            (layout.hash, 4),
            (layout.next, 4),
            layout.key.extent()?,
            layout.value.extent()?,
        ];
        parts.sort_unstable();
        let apart = parts.windows(2).all(|two| two[0].0 + two[0].1 <= two[1].0);
        if !apart || parts[3].0 + parts[3].1 > stride {
            let message =
                format!("the fields overlap or are not in the {stride} bytes of an entry");
            return Err(refuse(&message));
        }
        Ok(layout)
    }

    /// The `hashCode` and `next` of the first `count` entries.
    fn links(
        &self,
        root: &dyn MemoryAccess,
        first: u64,
        count: usize,
    ) -> Result<Vec<(i32, i32)>, Value> {
        let int = |bytes: &[u8]| i32::from_le_bytes(bytes.try_into().unwrap());
        if self.stride > MAX_WHOLE_ENTRY {
            let read = |index: usize, at: usize| {
                let offset = (index * self.stride + at) as u64;
                unity_bytes(root, first, offset, 4, ENTRIES_STAGE).map(|bytes| int(&bytes))
            };
            return (0..count)
                .map(|index| Ok((read(index, self.hash)?, read(index, self.next)?)))
                .collect();
        }
        let (bytes, failure) = read_pages(root, first, count * self.stride);
        if let Some(error) = failure {
            return Err(staged_error(ENTRIES_STAGE, first, error));
        }
        let at = |entry: &[u8], at: usize| int(&entry[at..at + 4]);
        Ok(bytes
            .chunks_exact(self.stride)
            .map(|entry| (at(entry, self.hash), at(entry, self.next)))
            .collect())
    }
}

/// The `hashCode` and `next` of the first entries, which are all that have been used unless a limit
/// left some out.
struct Entries<'a> {
    /// The address of the `next` of the first entry.
    next_at: u64,
    stride: usize,
    links: &'a [(i32, i32)],
    counts: &'a Counts,
}

impl Entries<'_> {
    /// The indexes of those in use, if all agree with the counts and with the free list.
    fn used(&self) -> Result<Vec<usize>, Value> {
        let (links, count) = (self.links, self.counts.count);
        let is_free = |index: usize| links[index].0 < 0;
        let mut used = Vec::new();
        for (index, &(_, next)) in links.iter().enumerate() {
            let problem = if next != END && !(0..count).contains(&next) {
                format!("the next entry {next} is not one of {count}")
            } else if next == index as i32 {
                "the entry is its own next one".to_owned()
            } else if is_free(index) {
                continue;
            } else if next != END && (next as usize) < links.len() && is_free(next as usize) {
                format!("the next entry {next} of one in use is free")
            } else {
                used.push(index);
                continue;
            };
            let at = self.next_at + (index * self.stride) as u64;
            let mut error = invalid(ENTRY_STAGE, at, CODE, &problem);
            error["index"] = json!(index);
            return Err(error);
        }

        let free = links.len() - used.len();
        let free_count = self.counts.free_count as usize;
        let complete = links.len() == count as usize;
        if free > free_count
            || used.len() > self.counts.length() as usize
            || (complete && free != free_count)
        {
            let message = format!(
                "{free} of the first {} entries are free, but {free_count} of all {count} should be",
                links.len()
            );
            return Err(invalid(ENTRIES_STAGE, self.next_at, CODE, &message));
        }
        self.check_free_list()?;
        Ok(used)
    }

    /// Follows the free list, up to the first entry that a limit left out.
    fn check_free_list(&self) -> Result<(), Value> {
        let free_count = self.counts.free_count;
        let refuse = |message: String| {
            let at = self.counts.free_list_at;
            Err(invalid(FREE_LIST_STAGE, at, CODE, &message))
        };
        let mut visited = vec![false; self.links.len()];
        let mut at = self.counts.free_list;
        for step in 0..free_count {
            if at == END {
                return refuse(format!(
                    "the free list ends after {step} of {free_count} entries"
                ));
            }
            let index = at as usize;
            let Some(&(hash, next)) = self.links.get(index) else {
                return Ok(());
            };
            if hash >= 0 {
                return refuse(format!(
                    "the free list has the entry {index}, which is in use"
                ));
            }
            if std::mem::replace(&mut visited[index], true) {
                return refuse(format!("the free list has the entry {index} twice"));
            }
            at = next;
        }
        if at != END {
            return refuse(format!("the free list has more than {free_count} entries"));
        }
        Ok(())
    }
}
