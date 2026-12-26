//! The classes and enums stored for a binary, and what the bytes of their fields mean.

use makingrest_access::decode;
use makingrest_bindb::{BinaryDb, FactRecord};
use makingrest_dump::{number_type, simple_name, split_type, value_type};
use makingrest_wbcore::WbResult;
use makingrest_wbcore::ids::ValueType;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// How deep structs in structs are read.
const MAX_DEPTH: usize = 4;
/// Most characters of a string that are read.
const MAX_TEXT: usize = 1024;

/// Reads this many bytes of the target at an address.
pub type Reader<'a> = &'a dyn Fn(u64, usize) -> Option<Vec<u8>>;

pub struct Layouts {
    /// The facts about the fields of each class, by offset.
    fields: HashMap<String, Vec<FactRecord>>,
    classes: HashMap<String, Value>,
    enums: HashMap<String, Vec<(String, i64)>>,
    /// Full names by the part after the namespace. None when several enums end like that.
    enums_by_simple_name: HashMap<String, Option<String>>,
}

impl Layouts {
    pub fn load(db: &BinaryDb, binary_id: &str) -> WbResult<Self> {
        let mut out = Self {
            fields: HashMap::new(),
            classes: HashMap::new(),
            enums: HashMap::new(),
            enums_by_simple_name: HashMap::new(),
        };
        for fact in db.facts_of_kind(binary_id, "field")? {
            if let Some((class, _)) = fact.key.rsplit_once("::") {
                out.fields.entry(class.to_string()).or_default().push(fact);
            }
        }
        for fields in out.fields.values_mut() {
            fields.sort_by_key(|f| (f.value["offset"].as_u64(), f.value["bit"].as_u64()));
        }
        for fact in db.facts_of_kind(binary_id, "class")? {
            out.classes.insert(fact.key, fact.value);
        }
        for fact in db.facts_of_kind(binary_id, "enum")? {
            let Ok(values) = serde_json::from_value(fact.value["values"].clone()) else {
                continue;
            };
            out.enums_by_simple_name
                .entry(simple_name(&fact.key).to_string())
                .and_modify(|name| *name = None)
                .or_insert_with(|| Some(fact.key.clone()));
            out.enums.insert(fact.key, values);
        }
        Ok(out)
    }

    /// A class and those it derives from, starting with the base, and the name of the one
    /// after which nothing more is stored.
    pub fn lineage(&self, class: &str) -> (Vec<String>, Option<String>) {
        let mut out = vec![class.to_string()];
        let mut seen = HashSet::from([class.to_string()]);
        let mut missing = None;
        while let Some(about) = out.last().and_then(|name| self.classes.get(name))
            && let Some(parent) = about["parent"].as_str()
        {
            let known = self.fields.contains_key(parent) || self.classes.contains_key(parent);
            if !known || about["parent_ambiguous"] == true {
                missing = Some(parent.to_string());
                break;
            }
            if !seen.insert(parent.to_string()) {
                break;
            }
            out.push(parent.to_string());
        }
        out.reverse();
        (out, missing)
    }

    pub fn fields(&self, class: &str) -> &[FactRecord] {
        self.fields.get(class).map_or(&[], Vec::as_slice)
    }

    fn find_enum(&self, ty: &str) -> Option<(&str, &[(String, i64)])> {
        let (mut name, _) = split_type(ty);
        if let Some(inner) = name.strip_prefix("TEnumAsByte<") {
            name = split_type(inner.strip_suffix('>')?).0;
        }
        let full = match self.enums.contains_key(&name) {
            true => &name,
            false => self.enums_by_simple_name.get(&name)?.as_ref()?,
        };
        let (name, values) = self.enums.get_key_value(full)?;
        Some((name, values))
    }

    /// How to read a field, with the types that only the stored enums tell.
    pub fn value_type(&self, ty: &str, size: u64) -> ValueType {
        match value_type(ty, size) {
            ValueType::Bytes if split_type(ty).1.is_empty() && self.find_enum(ty).is_some() => {
                number_type(size).unwrap_or(ValueType::Bytes)
            }
            known => known,
        }
    }

    /// What there is to say about the bytes of a field besides their value: the name of an
    /// enum value, the elements of an array, the members of a struct, or what a string or
    /// array of the engine holds.
    pub fn explain(&self, about: &Value, raw: &[u8], read: Reader) -> Map<String, Value> {
        let mut out = Map::new();
        let ty = about["ty"].as_str().unwrap_or("");
        let size = about["size"].as_u64().unwrap_or(0);
        let (name, lengths) = split_type(ty);
        if let Some(bits) = bits(about, raw) {
            if is_one_bit(ty) {
                out.insert("bit_set".into(), (bits == 1).into());
            } else {
                out.insert("bits".into(), bits.into());
            }
            self.explain_enum(ty, bits, u64::MAX, &mut out);
        } else if !lengths.is_empty() {
            let (elements, length) = self.elements(&name, &lengths, size, raw, 0);
            if !elements.is_empty() {
                out.insert("length".into(), length.into());
                out.insert("elements".into(), elements.into());
            }
        } else if let Some(number) = number(raw, size) {
            self.explain_enum(ty, number, mask(size), &mut out);
        }
        if out.is_empty() && lengths.is_empty() {
            if let Some(members) = self.members(&name, raw, 0) {
                out.insert("members".into(), members);
            } else if size == 16 && raw.len() >= 16 {
                explain_container(&name, raw, read, &mut out);
            }
        }
        out
    }

    fn explain_enum(&self, ty: &str, number: u64, mask: u64, out: &mut Map<String, Value>) {
        let Some((name, values)) = self.find_enum(ty) else {
            return;
        };
        // Generated for the end of the enum, so any other name says more.
        let is_end = |value: &str| value.ends_with("_MAX") || value == "MAX";
        let mut exact = values.iter().filter(|(_, v)| *v as u64 & mask == number);
        let first = exact.next();
        let found = match first {
            Some((value, _)) if is_end(value) => exact.next().or(first),
            _ => first,
        };
        if let Some((value, _)) = found {
            out.insert("enum".into(), format!("{name}::{value}").into());
            return;
        }
        // Only an enum with a name for each of several bits is made to be combined.
        let used: Vec<(&str, u64)> = values
            .iter()
            .filter(|(value, _)| !is_end(value))
            .map(|(value, v)| (value.as_str(), *v as u64 & mask))
            .filter(|(_, v)| *v != 0)
            .collect();
        let single = used.iter().filter(|(_, v)| v.is_power_of_two());
        let all = single.clone().fold(0, |all, (_, v)| all | v);
        let is_flags = single.clone().count() >= 3
            && used
                .iter()
                .all(|(_, v)| v.is_power_of_two() || (v & !all == 0 && v.count_ones() > 1))
            // 1, 2, 3 and 4 are only counted.
            && !used.iter().any(|(_, v)| *v == 3);
        if is_flags && number != 0 && number & !all == 0 {
            let set = single.filter(|(_, v)| number & v != 0);
            let set: Vec<&str> = set.map(|(value, _)| *value).collect();
            out.insert("flags".into(), json!(set));
        }
    }

    /// The elements of an array that were read completely, and how many it has.
    fn elements(
        &self,
        ty: &str,
        lengths: &[u64],
        size: u64,
        raw: &[u8],
        depth: usize,
    ) -> (Vec<Value>, u64) {
        let count = lengths
            .iter()
            .try_fold(1u64, |all, n| all.checked_mul(*n))
            .unwrap_or(0);
        if count == 0 || !size.is_multiple_of(count) || size == 0 {
            return (Vec::new(), count);
        }
        let one = size / count;
        // Most of these only pad the struct, and the raw bytes say as much.
        if ty == "uint8" || ty == "char" || one > raw.len() as u64 {
            return (Vec::new(), count);
        }
        let elements = raw
            .chunks_exact(one as usize)
            .take(count as usize)
            .map(|raw| self.value(&json!({"ty": ty, "size": one}), raw, depth))
            .collect();
        (elements, count)
    }

    /// The value of something inside a field, as short as it can be said.
    fn value(&self, about: &Value, raw: &[u8], depth: usize) -> Value {
        let ty = about["ty"].as_str().unwrap_or("");
        let size = about["size"].as_u64().unwrap_or(raw.len() as u64);
        let (name, lengths) = split_type(ty);
        if let Some(bits) = bits(about, raw) {
            return if is_one_bit(ty) {
                (bits == 1).into()
            } else {
                bits.into()
            };
        }
        if !lengths.is_empty() {
            let (elements, _) = self.elements(&name, &lengths, size, raw, depth);
            if !elements.is_empty() {
                return elements.into();
            }
        }
        let mut about = Map::new();
        if lengths.is_empty()
            && let Some(number) = number(raw, size)
        {
            self.explain_enum(ty, number, mask(size), &mut about);
        }
        if let Some(name) = about.remove("enum").or_else(|| about.remove("flags")) {
            return name;
        }
        if lengths.is_empty()
            && let Some(members) = self.members(&name, raw, depth + 1)
        {
            return members;
        }
        decode(self.value_type(ty, size), raw).map_or(Value::Null, |decoded| decoded.value)
    }

    /// The members of a stored struct that has these bytes.
    fn members(&self, class: &str, raw: &[u8], depth: usize) -> Option<Value> {
        if depth >= MAX_DEPTH {
            return None;
        }
        let mut out = Map::new();
        for class in self.lineage(class).0 {
            for fact in self.fields(&class) {
                let about = &fact.value;
                let (Some(offset), Some((_, name))) =
                    (about["offset"].as_u64(), fact.key.rsplit_once("::"))
                else {
                    continue;
                };
                let size = about["size"].as_u64().unwrap_or(0);
                let end = offset.checked_add(size)?;
                if about["static"] == true || size == 0 || end > raw.len() as u64 {
                    continue;
                }
                let raw = &raw[offset as usize..end as usize];
                out.insert(name.to_string(), self.value(about, raw, depth));
            }
        }
        (!out.is_empty()).then_some(Value::Object(out))
    }
}

/// Whether a type with a bit is a flag, and not a number of several bits.
fn is_one_bit(ty: &str) -> bool {
    ty.rsplit_once(" : ")
        .is_none_or(|(_, width)| width.trim() == "1")
}

/// The number that a bitfield member holds. Its bit counts from the first byte.
fn bits(about: &Value, raw: &[u8]) -> Option<u64> {
    let bit = about["bit"].as_u64()?;
    let width = about["ty"].as_str().and_then(|ty| ty.rsplit_once(" : "));
    let width: u32 = width.map_or(Some(1), |(_, width)| width.trim().parse().ok())?;
    let bytes = &raw[..raw.len().min(8)];
    if width == 0 || bit + u64::from(width) > bytes.len() as u64 * 8 {
        return None;
    }
    let all = little_endian(bytes) >> bit;
    Some(all & (u64::MAX >> (64 - width)))
}

fn little_endian(bytes: &[u8]) -> u64 {
    let start = bytes.iter().rev();
    start.fold(0, |all, byte| all << 8 | u64::from(*byte))
}

/// The bytes as a number, if they have the size of one.
fn number(raw: &[u8], size: u64) -> Option<u64> {
    number_type(size)?;
    Some(little_endian(raw.get(..size as usize)?))
}

fn mask(size: u64) -> u64 {
    u64::MAX >> (64 - 8 * size.clamp(1, 8))
}

/// `TArray` and `FString` start with a pointer, the number in use, and the number there is
/// room for.
fn explain_container(ty: &str, raw: &[u8], read: Reader, out: &mut Map<String, Value>) {
    if ty != "FString" && !ty.starts_with("TArray<") {
        return;
    }
    let data = little_endian(&raw[..8]);
    let count = little_endian(&raw[8..12]) as i32;
    let max = little_endian(&raw[12..16]) as i32;
    out.insert("data".into(), format!("0x{data:x}").into());
    out.insert("num".into(), count.into());
    out.insert("max".into(), max.into());
    if ty == "FString" && data != 0 && (1..=max).contains(&count) {
        let units = (count as usize).min(MAX_TEXT);
        if let Some(text) = read(data, units * 2)
            && let Ok(text) = decode(ValueType::WStr, &text)
        {
            out.insert("text".into(), text.value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(ty: &str, data: u64, count: i32, max: i32) -> Map<String, Value> {
        let mut raw = data.to_le_bytes().to_vec();
        raw.extend(count.to_le_bytes());
        raw.extend(max.to_le_bytes());
        let read = |address: u64, len: usize| {
            assert_eq!(address, 0x5000);
            let text = "Hero\0junk".encode_utf16().flat_map(u16::to_le_bytes);
            Some(text.take(len).collect())
        };
        let mut out = Map::new();
        explain_container(ty, &raw, &read, &mut out);
        out
    }

    #[test]
    fn engine_strings_and_arrays_say_what_they_hold() {
        let text = container("FString", 0x5000, 5, 8);
        assert_eq!(text["text"], "Hero");
        assert_eq!((&text["num"], &text["max"]), (&json!(5), &json!(8)));
        // More characters than there is room for means that this is no string.
        assert!(!container("FString", 0x5000, 9, 8).contains_key("text"));
        assert!(!container("FString", 0, 0, 0).contains_key("text"));
        let array = container("TArray<class AActor*>", 0x5000, 2, 4);
        assert_eq!(array["data"], "0x5000");
        assert!(!array.contains_key("text"));
        assert!(container("FGuid", 0x5000, 2, 4).is_empty());
    }

    #[test]
    fn bits_can_reach_into_the_next_byte() {
        let about = |ty: &str, bit: u64| json!({"ty": ty, "bit": bit});
        assert_eq!(bits(&about("uint8 : 1", 3), &[0b1000]), Some(1));
        assert_eq!(
            bits(&about("uint16 : 4", 6), &[0b1100_0000, 0b10]),
            Some(0b1011)
        );
        assert_eq!(bits(&about("uint8 : 4", 6), &[0xff]), None);
        assert_eq!(bits(&about("uint64 : 64", 0), &[0xff; 8]), Some(u64::MAX));
        assert_eq!(bits(&json!({"ty": "uint8"}), &[0xff]), None);
    }
}
