//! What RestDecomp gets about an Unreal game: the names of its script functions, and the
//! layouts of the objects they are called on.
//!
//! The lines are those that [`crate::il2cpp::plan`] describes, after a first line of
//! `MakingRest-unreal 1 <id of the content>`. Only `S`, `F`, `X`, `M` and `N` are used, and a
//! field without a name is the class that the structure derives from.
//!
//! The address a dump has for a function is that of the code scripts call, which gets the
//! object, the script frame, and the place for the result.

use crate::il2cpp::plan::fingerprint;
use crate::import::split_type;
use crate::model::{Class, EngineModel, Field, Parents, simple_name};
use makingrest_wbcore::EngineFamily;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

/// How the first line starts, before the id.
pub const HEADER: &str = "MakingRest-unreal 1 ";
/// How the signature of a function starts that is not called on an object of its class.
const STATIC: &str = "static ";
/// Elements of an array in an object that get a name.
const MAX_ELEMENTS: u64 = 64;
/// Classes that derive from each other. RestDecomp looks no deeper than this.
const MAX_LINEAGE: usize = 24;

const FRAME: &[(u64, &str, &str)] = &[
    (0x00, "p", "vftable"),
    (0x08, "b1", "bSuppressEventTag"),
    (0x09, "b1", "bAutoEmitLineTerminator"),
    (0x10, "p", "Node"),
    (0x18, "p", "Object"),
    (0x20, "p", "Code"),
    (0x28, "p", "Locals"),
    (0x30, "p", "MostRecentProperty"),
    (0x38, "p", "MostRecentPropertyAddress"),
];
const FRAME_SIZE: u64 = 0x40;
/// Also how `FString`, `TSet` and `TMap` start.
const ARRAY: &[(u64, &str, &str)] = &[
    (0x0, "p", "Data"),
    (0x8, "i4", "ArrayNum"),
    (0xc, "i4", "ArrayMax"),
];
const NAME: &[(u64, &str, &str)] = &[(0x0, "u4", "ComparisonIndex"), (0x4, "i4", "Number")];
/// `UObject`, which has no properties for its own members, when it has this size.
const OBJECT_SIZE: u64 = 0x28;

struct Writer<'a> {
    parents: Parents<'a>,
    /// None for a name that several classes have.
    by_name: HashMap<&'a str, Option<&'a Class>>,
    ids: HashMap<String, usize>,
    /// The lines of each structure, by its number.
    types: Vec<String>,
    /// Classes whose fields are written, or will be.
    whole: HashSet<&'a str>,
    todo: Vec<&'a Class>,
}

/// The file for the game, or none when the model is of another engine or has no address.
pub fn unreal_metadata(model: &EngineModel) -> Option<String> {
    if model.engine != EngineFamily::Unreal {
        return None;
    }
    let mut code: BTreeMap<u64, Vec<(&Class, &crate::model::Method)>> = BTreeMap::new();
    for class in &model.classes {
        for method in &class.methods {
            if let Some(rva) = method.rva.filter(|rva| *rva != 0) {
                code.entry(rva).or_default().push((class, method));
            }
        }
    }
    if code.is_empty() {
        return None;
    }
    let mut w = Writer {
        parents: Parents::new(model),
        by_name: HashMap::new(),
        ids: HashMap::new(),
        types: Vec::new(),
        whole: HashSet::new(),
        todo: Vec::new(),
    };
    for class in &model.classes {
        for name in HashSet::from([class.name.as_str(), short(&class.name)]) {
            let known = w.by_name.entry(name).or_insert(Some(class));
            if known.is_some_and(|known| !std::ptr::eq(known, class)) {
                *known = None;
            }
        }
    }
    let mut out = String::new();
    for (rva, functions) in code {
        let different: HashSet<(&str, &str)> = functions
            .iter()
            .map(|(class, method)| (class.name.as_str(), method.name.as_str()))
            .collect();
        let (class, method) = functions[0];
        let (scope, name) = (short(&class.name), method.name.as_str());
        // Nothing says which of several functions the code is.
        if different.len() > 1 || !is_name(scope) || !is_name(name) {
            let _ = writeln!(out, "X\t{rva:x}\t{}", different.len());
            continue;
        }
        // Without its flags a function can be a static one, which gets any object.
        let Some(signature) = &method.signature else {
            let _ = writeln!(out, "N\t{rva:x}\t{scope}\t{name}");
            continue;
        };
        let context = if !signature.starts_with(STATIC) && w.is_object(class) {
            w.whole(class)
        } else {
            "p".into()
        };
        let frame = w.fixed("FFrame", FRAME_SIZE, FRAME);
        let _ = writeln!(
            out,
            "M\t{rva:x}\t{scope}\t{name}\tv\t{}\tContext\t&{frame}\tStack\tp\tResult",
            if context == "p" {
                context
            } else {
                format!("&{context}")
            }
        );
    }
    while let Some(class) = w.todo.pop() {
        w.fields(class);
    }
    out.extend(w.types);
    Some(format!("{HEADER}{:016x}\n{out}", fingerprint(&out)))
}

/// `Actor` for `/Script/Engine.Actor`, which classes with one name are called.
fn short(name: &str) -> &str {
    let name = simple_name(name);
    name.rsplit('/').next().unwrap_or(name)
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn end(field: &Field) -> u64 {
    field.offset.saturating_add(field.size)
}

impl<'a> Writer<'a> {
    /// The classes that `class` derives from. None when that goes in a circle or never ends.
    fn lineage(&self, class: &Class) -> Option<Vec<&'a Class>> {
        let lineage = self.parents.lineage(class);
        let last = lineage.last().copied().unwrap_or(class);
        let ends = self.parents.parent(last).is_none() && lineage.len() < MAX_LINEAGE;
        ends.then_some(lineage)
    }

    /// Whether the functions of `class` are called on objects of it. Those of an interface get
    /// the object that implements it, whose class is not known.
    fn is_object(&self, class: &Class) -> bool {
        let Some(lineage) = self.lineage(class) else {
            return false;
        };
        let names: Vec<&str> = std::iter::once(class)
            .chain(lineage)
            .map(|class| short(&class.name))
            .collect();
        names.last() == Some(&"Object") && !names.contains(&"Interface")
    }

    /// The kind of the structure `key`, which has a line without fields until it gets others.
    fn structure(&mut self, key: String, name: &str, size: u64) -> (usize, String) {
        let next = self.types.len();
        let at = *self.ids.entry(key).or_insert(next);
        if at == next {
            self.types.push(format!("S\t{at}\t{name}\t{size}\n"));
        }
        (at, format!("={at}"))
    }

    fn class(&mut self, class: &'a Class) -> (usize, String) {
        self.structure(
            format!("class {}", class.name),
            short(&class.name),
            class.size.unwrap_or(0),
        )
    }

    /// The kind of `class`, whose fields are written too.
    fn whole(&mut self, class: &'a Class) -> String {
        if self.whole.insert(&class.name) {
            self.todo.push(class);
        }
        self.class(class).1
    }

    /// The kind of a type of the engine that has these members in every version.
    fn fixed(&mut self, name: &str, size: u64, members: &[(u64, &str, &str)]) -> String {
        let before = self.types.len();
        let (at, kind) = self.structure(format!("type {name}"), name, size);
        if at == before {
            for (offset, kind, name) in members {
                let _ = writeln!(self.types[at], "F\t{offset:x}\t{kind}\t{name}");
            }
        }
        kind
    }

    /// The only class that `name` can mean.
    fn named(&self, name: &str) -> Option<&'a Class> {
        let name = name.trim();
        let known = self.by_name.get(name);
        *known.or_else(|| self.by_name.get(short(name)))?
    }

    fn pointer_to(&mut self, name: &str) -> String {
        match self.named(name) {
            Some(class) if is_name(short(&class.name)) => format!("&{}", self.class(class).1),
            _ => "p".into(),
        }
    }

    /// The kind of a value of the type `ty` with `size` bytes.
    fn kind(&mut self, ty: &str, size: u64) -> String {
        if size == 8 {
            let inner = ["TObjectPtr<", "TSubclassOf<"]
                .iter()
                .find_map(|start| ty.strip_prefix(start)?.strip_suffix('>'));
            if ty.starts_with("TSubclassOf<") {
                return self.pointer_to("Class");
            }
            if let Some(to) = inner.or_else(|| ty.strip_suffix('*')) {
                return self.pointer_to(to);
            }
        }
        let number = match ty {
            "bool" => "b1",
            "int8" => "i1",
            "int16" => "i2",
            "int32" => "i4",
            "int64" => "i8",
            "uint8" => "u1",
            "uint16" => "u2",
            "uint32" => "u4",
            "uint64" => "u8",
            "float" => "f4",
            "double" => "f8",
            _ => "",
        };
        if number.ends_with(&size.to_string()) && !number.is_empty() {
            return number.into();
        }
        let list = ty == "FString" || ty.starts_with("TArray<");
        let hashed = ty.starts_with("TMap<") || ty.starts_with("TSet<");
        if (list && size == 0x10) || (hashed && size == 0x50) {
            return self.fixed(ty, size, ARRAY);
        }
        // An editor build has a third number in it.
        if ty == "FName" && size == 8 {
            return self.fixed(ty, size, NAME);
        }
        if let Some(class) = self.named(ty)
            && class.size == Some(size)
            && is_name(short(&class.name))
        {
            return self.whole(class);
        }
        format!("?{size}")
    }

    fn fields(&mut self, class: &'a Class) {
        let (at, _) = self.class(class);
        let size = class.size.unwrap_or(u64::MAX);
        let mut lines = String::new();
        let is_root = short(&class.name) == "Object" && class.fields.is_empty();
        if is_root && class.size == Some(OBJECT_SIZE) {
            let (meta, outer) = (self.pointer_to("Class"), self.pointer_to("Object"));
            let name = self.fixed("FName", 8, NAME);
            lines = format!(
                "F\t0\tp\tvftable\nF\t8\ti4\tObjectFlags\nF\tc\ti4\tInternalIndex\nF\t10\t{meta}\tClassPrivate\nF\t18\t{name}\tNamePrivate\nF\t20\t{outer}\tOuterPrivate\n"
            );
        }
        // Members of a base class that are not where the class can have its own.
        let mut taken = 0;
        let lineage = self.lineage(class).unwrap_or_default();
        if let Some(base) = lineage.first().copied() {
            let kind = self.whole(base);
            let _ = writeln!(lines, "F\t0\t{kind}\t");
            let fields = lineage.iter().flat_map(|base| &base.fields);
            taken = fields
                .filter(|field| !field.is_static)
                .map(end)
                .max()
                .unwrap_or(0);
            if lineage.last().is_some_and(|c| short(&c.name) == "Object") {
                taken = taken.max(OBJECT_SIZE);
            }
        }
        let mut own: Vec<&Field> = class
            .fields
            .iter()
            .filter(|f| !f.is_static && f.size > 0 && f.offset >= taken && end(f) <= size)
            .collect();
        own.sort_by_key(|field| field.offset);
        let mut reached = 0;
        for (k, field) in own.iter().enumerate() {
            // Of two fields in one place, nothing says which one the code uses.
            let alone = field.offset >= reached
                && own.get(k + 1).is_none_or(|next| next.offset >= end(field));
            reached = reached.max(end(field));
            if !alone || field.bit.is_some() || !is_name(&field.name) {
                continue;
            }
            let is_enum = field.ty.starts_with("enum ") || field.ty.starts_with("TEnumAsByte<");
            let (mut ty, lengths) = split_type(&field.ty);
            let count: u64 = lengths.iter().product();
            if is_enum {
                let each = field.size.checked_div(count).unwrap_or(0);
                ty = format!("uint{}", each.saturating_mul(8));
            }
            if lengths.is_empty() {
                let kind = self.kind(&ty, field.size);
                let _ = writeln!(lines, "F\t{:x}\t{kind}\t{}", field.offset, field.name);
            } else if lengths.len() == 1 && count > 0 && field.size.is_multiple_of(count) {
                let each = field.size / count;
                let kind = self.kind(&ty, each);
                for n in 0..count.min(MAX_ELEMENTS) {
                    let offset = field.offset + n * each;
                    let _ = writeln!(lines, "F\t{offset:x}\t{kind}\t{}[{n}]", field.name);
                }
            }
        }
        self.types[at].push_str(&lines);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::zircon;

    fn property(name: &str, kind: &str, of: &str, offset: u64, size: u64) -> serde_json::Value {
        serde_json::json!({
            "name": name, "offset": offset, "size": size, "array_dim": 1,
            "type": { "kind": kind, "name": of, "size": size },
        })
    }

    fn written(classes: serde_json::Value) -> String {
        let dump = serde_json::json!({ "packages": [{
            "name": "/Script/Game",
            "classes": classes,
            "structs": [{ "name": "Vector", "path": "/Script/CoreUObject.Vector", "size": 12, "properties": [
                property("X", "float", "", 0, 4),
                property("Y", "float", "", 4, 4),
                property("Z", "float", "", 8, 4),
            ]}],
        }]});
        unreal_metadata(&zircon::parse(&dump.to_string()).unwrap()).unwrap()
    }

    fn object() -> serde_json::Value {
        serde_json::json!({ "name": "Object", "path": "/Script/CoreUObject.Object", "size": 0x28 })
    }

    /// The fields of the structure called `name`, and what each field without a name has.
    fn layout(text: &str, name: &str) -> Vec<String> {
        let mut lines = text.lines();
        let found =
            lines.find(|line| line.split('\t').nth(2) == Some(name) && line.starts_with('S'));
        assert!(found.is_some(), "{name}: {text}");
        lines
            .take_while(|line| line.starts_with('F'))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn functions_get_their_object_and_objects_their_fields() {
        let mut slots = property("Slots", "int32", "", 0x60, 12);
        slots["array_dim"] = 3.into();
        slots["type"]["size"] = 4.into();
        let mut hidden = property("bHidden", "bool", "", 0x58, 1);
        hidden["is_bitfield"] = true.into();
        hidden["bit_index"] = 2.into();
        let text = written(serde_json::json!([object(),
            { "name": "Actor", "path": "/Script/Engine.Actor", "super": "/Script/CoreUObject.Object", "size": 0x80,
              "properties": [
                property("Location", "struct", "Vector", 0x30, 12),
                property("Owner", "objectptr", "/Script/Engine.Actor", 0x40, 8),
                property("Tags", "array", "", 0x48, 16),
                hidden, slots,
              ],
              "functions": [
                { "name": "SetOwner", "flags": 0x400, "native_rva": "0x1000" },
                { "name": "Find", "flags": 0x2400, "native_rva": "0x1010" },
                { "name": "Unknown", "native_rva": "0x1020" },
                { "name": "A", "flags": 0x400, "native_rva": "0x1030" },
                { "name": "B", "flags": 0x400, "native_rva": "0x1030" },
              ]},
        ]));
        let head = text.lines().next().unwrap();
        assert!(
            head.starts_with(HEADER) && head.len() == HEADER.len() + 16,
            "{head}"
        );
        assert!(text.contains("M\t1000\tActor\tSetOwner\tv\t&="), "{text}");
        assert!(
            text.contains("M\t1010\tActor\tFind\tv\tp\tContext\t&="),
            "{text}"
        );
        assert!(text.contains("N\t1020\tActor\tUnknown\n"), "{text}");
        assert!(text.contains("X\t1030\t2\n"), "{text}");
        let actor = layout(&text, "Actor").join("\n");
        for part in [
            "F\t0\t=",
            "\tLocation",
            "\tOwner",
            "F\t60\ti4\tSlots[0]",
            "F\t68\ti4\tSlots[2]",
        ] {
            assert!(actor.contains(part), "{part}: {actor}");
        }
        assert!(
            !actor.contains("bHidden") && !actor.contains("Slots[3]"),
            "{actor}"
        );
        assert_eq!(layout(&text, "Vector")[1], "F\t4\tf4\tY");
        assert_eq!(layout(&text, "Object").len(), 6);
    }

    #[test]
    fn what_a_dump_leaves_open_gets_no_type() {
        let run =
            |rva: &str| serde_json::json!([{ "name": "Run", "flags": 0x400, "native_rva": rva }]);
        let text = written(serde_json::json!([object(),
            { "name": "Interface", "super": "Object", "size": 0x28 },
            { "name": "Usable", "super": "Interface", "size": 0x28, "functions": run("0x10") },
            { "name": "Alone", "size": 0x40, "functions": run("0x20") },
            { "name": "Left", "super": "Right", "size": 0x40, "functions": run("0x30") },
            { "name": "Right", "super": "Left", "size": 0x40, "functions": run("0x40") },
            { "name": "Mixed", "super": "Object", "size": 0x40, "functions": run("0x50"), "properties": [
                property("Inside", "int32", "", 0x20, 4),
                property("First", "int32", "", 0x30, 4),
                property("Second", "float", "", 0x32, 4),
                property("Outside", "int32", "", 0x40, 4),
                property("Good", "int32", "", 0x38, 4),
            ]},
        ]));
        for class in ["Usable", "Alone", "Left", "Right"] {
            assert!(
                text.contains(&format!("\t{class}\tRun\tv\tp\tContext")),
                "{class}: {text}"
            );
        }
        let mixed = layout(&text, "Mixed");
        assert_eq!(mixed.len(), 2, "{mixed:?}");
        assert_eq!(mixed[1], "F\t38\ti4\tGood");
    }

    #[test]
    fn there_is_none_without_addresses_or_for_another_engine() {
        let mut model = EngineModel::new(EngineFamily::Unreal, "test@1");
        assert_eq!(unreal_metadata(&model), None);
        model.classes.push(Class {
            name: "Actor".into(),
            parent: None,
            size: None,
            fields: Vec::new(),
            methods: vec![crate::model::Method {
                name: "Run".into(),
                rva: Some(0x1000),
                signature: None,
            }],
        });
        assert!(unreal_metadata(&model).is_some());
        model.engine = EngineFamily::Unknown;
        assert_eq!(unreal_metadata(&model), None);
    }
}
