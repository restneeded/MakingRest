//! Joins the assemblies Cpp2IL writes with `dll_il_recovery` to an Il2CppDumper model.
//!
//! The result is a map beside the model. It changes nothing in it: the dump stays the
//! source of names and addresses, and the recovered assemblies only say which IL belongs
//! to which of its methods.

use super::names::{self, Kind, TypeName};
use super::{Metadata, TypeDef};
use crate::model::{Class, EngineModel};
use makingrest_static::clr::ClrAssembly;
pub use makingrest_static::clr::cpp2il::BodyState;
use makingrest_static::clr::cpp2il::RecoveredMethod;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// The version of the map as JSON.
pub const SCHEMA: u32 = 1;
/// The file name of the map, in the folder of its dump.
pub const MAP_FILE: &str = "recovered-map.json";
/// The folder, beside those of the dumps, with an entry for each run of Cpp2IL.
pub const CACHE_DIR: &str = "cpp2il";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveredMap {
    pub schema: u32,
    /// The `source` of the model that was joined.
    pub dump_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_id: Option<String>,
    /// None in a map from before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// The file names of the assemblies that were read.
    pub assemblies: Vec<String>,
    /// Files in the folder that Cpp2IL did not write or that cannot be read, and why.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ignored: BTreeMap<String, String>,
    pub summary: Summary,
    pub methods: Vec<MappedMethod>,
}

/// What the assemblies were recovered from and where they are. `binary_id` cannot tell: it
/// is often of the game's exe, which stays the same when the game's code changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// The SHA-256 of GameAssembly.dll.
    pub library_sha256: String,
    /// The entry in `CACHE_DIR`.
    pub cache_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub methods: usize,
    pub joined: usize,
    /// Joined methods by what is known of their address.
    pub addresses: BTreeMap<AddressCheck, usize>,
    pub unmatched: BTreeMap<Unmatched, usize>,
    pub recovered: usize,
    pub stubs: usize,
    pub failed: usize,
    pub no_body: usize,
    /// Methods whose body can be either recovered or a placeholder.
    pub undetermined: usize,
    /// Addresses that more than one joined method has.
    pub shared_rvas: usize,
    /// Methods with a Cpp2IL attribute that makes no sense.
    pub malformed: usize,
    /// Methods of the dump, in the assemblies that were read, that no recovered one joined.
    pub dump_only: usize,
}

/// One method of a recovered assembly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedMethod {
    pub assembly: String,
    /// The type with its namespace.
    pub class: String,
    pub name: String,
    /// The result and parameter types, as `static bool (ref Player, string)`.
    pub signature: String,
    /// The token in the recovered assembly. It finds the IL, and nothing in the game.
    pub output_token: u32,
    /// The token in the game's metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_token: Option<u32>,
    /// The address Cpp2IL gives the native code. See `address` in `link` before using it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_rva: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_offset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_length: Option<u64>,
    /// None when the body can be either recovered or a placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_state: Option<BodyState>,
    /// Places in the body that Cpp2IL could not translate.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub issues: usize,
    pub link: Link,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
pub enum Link {
    Joined {
        /// The name of the class in the model, and the index into its methods.
        class: String,
        method: usize,
        address: AddressCheck,
    },
    Unmatched {
        reason: Unmatched,
    },
}

/// How the address Cpp2IL gives a method compares to the dump's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressCheck {
    /// Both have the same one. Other methods can have it too.
    Confirmed,
    /// The two differ, so neither the address nor the IL can be trusted.
    Mismatch,
    /// Only the recovered assembly has one.
    OnlyRecovered,
    /// Only the dump has one.
    OnlyDump,
    /// Neither has one, as for an abstract method.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unmatched {
    /// The dump has no such type in this assembly.
    TypeMissing,
    TypeAmbiguous,
    /// The model keeps no methods of interfaces and enums.
    TypeWithoutMethods,
    /// The type has no method with this name.
    MethodMissing,
    /// The type has the name, but not with these types.
    SignatureMismatch,
    /// Several methods have this signature, and the address does not tell them apart.
    MethodAmbiguous,
}

impl MappedMethod {
    /// Whether the body is recovered and belongs to the code at `native_rva` for certain.
    pub fn is_usable(&self) -> bool {
        self.body_state == Some(BodyState::Recovered) && self.is_confirmed()
    }

    fn is_confirmed(&self) -> bool {
        matches!(
            self.link,
            Link::Joined {
                address: AddressCheck::Confirmed,
                ..
            }
        )
    }
}

impl RecoveredMap {
    /// The methods whose code is at an address, where the dump agrees. Identical code is
    /// often shared, so there can be several.
    pub fn at_rva(&self, rva: u64) -> impl Iterator<Item = &MappedMethod> {
        self.methods
            .iter()
            .filter(move |m| m.native_rva == Some(rva) && m.is_confirmed())
    }

    /// An index of the code whose place is certain, to look up addresses inside methods.
    pub fn code_index(&self) -> CodeIndex {
        let mut starts: BTreeMap<u64, (u64, Vec<usize>)> = BTreeMap::new();
        for (at, method) in self.methods.iter().enumerate() {
            if let Some(start) = method.native_rva.filter(|_| method.is_confirmed()) {
                let (length, methods) = starts.entry(start).or_default();
                *length = (*length).max(method.native_length.unwrap_or(0));
                methods.push(at);
            }
        }
        let mut reach = 0;
        let spans = starts
            .into_iter()
            .filter(|(_, (length, _))| *length > 0)
            .map(|(start, (length, methods))| {
                let end = start.saturating_add(length);
                reach = end.max(reach);
                Span {
                    start,
                    end,
                    reach,
                    methods,
                }
            })
            .collect();
        CodeIndex { spans }
    }

    /// The recovered method that joined a method of the model.
    pub fn of_method(&self, class: &str, method: usize) -> Option<&MappedMethod> {
        self.methods.iter().find(|m| {
            matches!(&m.link, Link::Joined { class: c, method: at, .. } if c == class && *at == method)
        })
    }
}

/// The code of a map's methods by address. Only methods where the dump agrees on the
/// address and Cpp2IL gives a length are in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeIndex {
    /// By start.
    spans: Vec<Span>,
}

/// Code that one or more methods have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Span {
    start: u64,
    /// The first address after it. Methods with one start have the same code, so the
    /// longest length counts for all.
    end: u64,
    /// The furthest end of this and all earlier spans.
    reach: u64,
    /// Indexes into the methods of the map.
    methods: Vec<usize>,
}

impl CodeIndex {
    /// Every method whose code contains an address, as indexes into the methods of the map.
    /// There are several when code is shared or the lengths overlap, and then nothing here
    /// says which one ran.
    pub fn containing(&self, rva: u64) -> impl Iterator<Item = usize> + '_ {
        let before = self.spans.partition_point(|span| span.start <= rva);
        self.spans[..before]
            .iter()
            .rev()
            .take_while(move |span| span.reach > rva)
            .filter(move |span| span.end > rva)
            .flat_map(|span| span.methods.iter().copied())
    }
}

/// Reads every assembly Cpp2IL wrote into `dir` and joins its methods to `model`, which
/// must come from an Il2CppDumper dump of the same build.
pub fn map_recovered(dir: &Path, model: &EngineModel) -> WbResult<RecoveredMap> {
    let meta = model.il2cpp.as_ref().ok_or_else(|| {
        failure(
            "the model has no IL2CPP types to join the recovered assemblies to".into(),
            "import the dump.cs Il2CppDumper wrote for this game first",
        )
    })?;
    let unreadable = |e: std::io::Error| {
        failure(
            format!("{} could not be read: {e}", dir.display()),
            "pass the output folder of a Cpp2IL dll_il_recovery run",
        )
    };
    let mut files: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        let name = name.to_string_lossy().into_owned();
        if name.to_ascii_lowercase().ends_with(".dll") {
            files.push(name);
        }
    }
    files.sort_unstable();

    let index = Index::new(model, meta);
    let mut map = RecoveredMap {
        schema: SCHEMA,
        dump_source: model.source.clone(),
        binary_id: model.binary_id.clone(),
        origin: None,
        assemblies: Vec::new(),
        ignored: BTreeMap::new(),
        summary: Summary::default(),
        methods: Vec::new(),
    };
    for file in files {
        let read = ClrAssembly::open(&dir.join(&file)).and_then(|assembly| {
            let methods = assembly.recovered_methods(&file);
            methods.ok_or_else(|| "it has none of the attributes Cpp2IL adds".to_string())
        });
        match read {
            Ok(methods) => {
                map.summary.malformed += methods.iter().filter(|m| m.malformed).count();
                map.methods.extend(index.join(&file, methods));
                map.assemblies.push(file);
            }
            Err(why) => {
                map.ignored.insert(file, why);
            }
        }
    }
    if map.assemblies.is_empty() {
        return Err(failure(
            format!("{} has no assemblies written by Cpp2IL", dir.display()),
            "pass the output folder of a Cpp2IL dll_il_recovery run",
        ));
    }
    summarize(&mut map, &index);
    let count = |check| map.summary.addresses.get(&check).copied().unwrap_or(0);
    let (same, different) = (
        count(AddressCheck::Confirmed),
        count(AddressCheck::Mismatch),
    );
    // One left over from another version of the game would put IL on the wrong code.
    if different > same {
        return Err(failure(
            format!(
                "only {same} of {} recovered methods are at the address the dump gives, so they are from different builds",
                same + different
            ),
            "run Il2CppDumper and Cpp2IL on the same GameAssembly.dll and global-metadata.dat",
        ));
    }
    Ok(map)
}

fn failure(message: String, fix: &str) -> TypedFailure {
    TypedFailure::new("DumpImportInvalid", message, fix)
}

fn summarize(map: &mut RecoveredMap, index: &Index) {
    let summary = &mut map.summary;
    summary.methods = map.methods.len();
    let mut at_rva: HashMap<u64, usize> = HashMap::new();
    for method in &map.methods {
        let state = match method.body_state {
            Some(BodyState::Recovered) => &mut summary.recovered,
            Some(BodyState::Stub) => &mut summary.stubs,
            Some(BodyState::Failed) => &mut summary.failed,
            Some(BodyState::NoBody) => &mut summary.no_body,
            None => &mut summary.undetermined,
        };
        *state += 1;
        match &method.link {
            Link::Joined { address, .. } => {
                summary.joined += 1;
                *summary.addresses.entry(*address).or_default() += 1;
                if let Some(rva) = method.native_rva
                    && *address == AddressCheck::Confirmed
                {
                    *at_rva.entry(rva).or_default() += 1;
                }
            }
            Link::Unmatched { reason } => {
                *summary.unmatched.entry(*reason).or_default() += 1;
            }
        }
    }
    summary.shared_rvas = at_rva.values().filter(|count| **count > 1).count();
    let in_dump: usize = index
        .meta
        .types
        .iter()
        .filter(|ty| {
            let assembly = ty.assembly.as_deref();
            assembly.is_some_and(|name| map.assemblies.iter().any(|a| same_module(a, name)))
        })
        .filter_map(|ty| index.classes.get(ty.name.as_str()))
        .map(|class| class.methods.len())
        .sum();
    summary.dump_only = in_dump.saturating_sub(summary.joined);
}

fn same_module(a: &str, b: &str) -> bool {
    let stem = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.strip_suffix(".dll")
            .map(str::to_string)
            .unwrap_or(name)
    };
    stem(a) == stem(b)
}

/// What tells the methods of one type apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    name: String,
    type_params: usize,
    is_static: bool,
    result: String,
    params: Vec<String>,
}

impl Key {
    fn of_recovered(method: &RecoveredMethod) -> Option<Self> {
        Some(Self {
            name: method.name.clone(),
            type_params: method.type_params,
            is_static: method.is_static,
            result: same_type(method.result.as_deref()?),
            params: method.params.iter().map(|ty| same_type(ty)).collect(),
        })
    }

    fn of_dump(signature: &str) -> Option<Self> {
        let method = names::method(names::skip_attributes(signature))?;
        let (name, type_params) = own_params(method.name);
        Some(Self {
            name: name.to_string(),
            type_params,
            is_static: method.is_static,
            result: same_type(method.result),
            params: method.params.iter().map(|(ty, _)| same_type(ty)).collect(),
        })
    }
}

/// Splits `TryGet<T, U>` into its name and the number of its type parameters. The name of
/// an explicit implementation has brackets of its own, but does not end with one.
fn own_params(name: &str) -> (&str, usize) {
    let mut depth = 0i32;
    if name.ends_with('>') {
        for (at, c) in name.char_indices().rev() {
            match c {
                '>' => depth += 1,
                '<' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                let inside = &name[at + 1..name.len() - 1];
                if at == 0 {
                    break;
                }
                return (&name[..at], names::split_top(inside, ',').count());
            }
        }
    }
    (name, 0)
}

/// Writes a type so that both sources agree on it. They differ in the word for passing by
/// address, in `int?`, and in where a nested type has its arguments.
fn same_type(ty: &str) -> String {
    fn plain(ty: &TypeName) -> String {
        let args: Vec<String> = ty.args.iter().map(plain).collect();
        let args = match args.is_empty() {
            true => String::new(),
            false => format!("<{}>", args.join(",")),
        };
        // `?` ends up in the path of a plain type, and after the arguments of a generic one.
        if let Some(path) = ty.path.strip_suffix('?') {
            return format!("Nullable<{path}{args}>{}", ty.suffix);
        }
        match ty.suffix.strip_prefix('?') {
            Some(suffix) => format!("Nullable<{}{args}>{suffix}", ty.path),
            None => format!("{}{args}{}", ty.path, ty.suffix),
        }
    }
    let (ty, by_address) = names::by_address(ty.trim());
    let ty = plain(&TypeName::parse(ty));
    if by_address { format!("ref {ty}") } else { ty }
}

/// The types and methods of a dump, to find.
struct Index<'a> {
    meta: &'a Metadata,
    classes: HashMap<&'a str, &'a Class>,
    /// By name without type arguments, and the number of those.
    types: HashMap<(String, usize), Vec<&'a TypeDef>>,
    /// The addresses of the instances of a generic method.
    instances: HashMap<(&'a str, usize), Vec<u64>>,
}

impl<'a> Index<'a> {
    fn new(model: &'a EngineModel, meta: &'a Metadata) -> Self {
        let mut types: HashMap<_, Vec<&TypeDef>> = HashMap::new();
        for ty in &meta.types {
            let name = TypeName::parse(&ty.display);
            let key = (name.path, name.args.len());
            types.entry(key).or_default().push(ty);
        }
        let mut instances: HashMap<_, Vec<u64>> = HashMap::new();
        for instance in &meta.instances {
            let key = (instance.class.as_str(), instance.method);
            instances.entry(key).or_default().push(instance.rva);
        }
        Self {
            meta,
            classes: model.classes.iter().map(|c| (c.name.as_str(), c)).collect(),
            types,
            instances,
        }
    }

    fn find_type(
        &self,
        assembly: &str,
        namespace: &str,
        name: &str,
    ) -> Result<&'a TypeDef, Unmatched> {
        let name = TypeName::parse(name);
        // What the dump leaves open does not rule a type out.
        let found: Vec<&TypeDef> = self
            .types
            .get(&(name.path, name.args.len()))
            .into_iter()
            .flatten()
            .copied()
            .filter(|ty| {
                let here = ty.assembly.as_deref();
                here.is_none_or(|here| same_module(here, assembly))
                    && ty.namespace.as_deref().is_none_or(|ns| ns == namespace)
            })
            .collect();
        let exact = |ty: &&&TypeDef| ty.assembly.is_some() && ty.namespace.is_some();
        let mut certain = found.iter().filter(exact);
        match (certain.next(), certain.next(), &found[..]) {
            (Some(one), None, _) | (None, _, [one]) => Ok(one),
            (_, _, []) => Err(Unmatched::TypeMissing),
            _ => Err(Unmatched::TypeAmbiguous),
        }
    }

    /// Joins the methods of one assembly.
    fn join(&self, assembly: &str, methods: Vec<RecoveredMethod>) -> Vec<MappedMethod> {
        let mut out = Vec::with_capacity(methods.len());
        // Methods come type by type.
        for group in methods.chunk_by(|a, b| a.class == b.class) {
            let class = &group[0].class;
            let found = self
                .find_type(assembly, &class.namespace, &class.name)
                .and_then(|ty| match ty.kind {
                    Kind::Interface | Kind::Enum => Err(Unmatched::TypeWithoutMethods),
                    _ => self
                        .classes
                        .get(ty.name.as_str())
                        .copied()
                        .ok_or(Unmatched::TypeMissing),
                });
            let links = match found {
                Ok(class) => self.join_class(class, group),
                Err(reason) => vec![Link::Unmatched { reason }; group.len()],
            };
            out.extend(group.iter().zip(links).map(|(method, link)| MappedMethod {
                assembly: assembly.to_string(),
                class: class.full(),
                name: method.name.clone(),
                signature: format!(
                    "{}{} ({})",
                    if method.is_static { "static " } else { "" },
                    method.result.as_deref().unwrap_or("?"),
                    method.params.join(", ")
                ),
                output_token: method.output_token,
                original_token: method.original_token,
                native_rva: method.native_rva,
                native_offset: method.native_offset,
                native_length: method.native_length,
                body_state: method.body,
                issues: method.issues,
                link,
            }));
        }
        out
    }

    fn join_class(&self, class: &'a Class, group: &[RecoveredMethod]) -> Vec<Link> {
        let mut by_key: HashMap<Key, Vec<usize>> = HashMap::new();
        for (at, method) in class.methods.iter().enumerate() {
            if let Some(key) = method.signature.as_deref().and_then(Key::of_dump) {
                by_key.entry(key).or_default().push(at);
            }
        }
        let keys: Vec<Option<Key>> = group.iter().map(Key::of_recovered).collect();
        let mut uses: HashMap<&Key, Vec<usize>> = HashMap::new();
        for (at, key) in keys.iter().enumerate() {
            if let Some(key) = key {
                uses.entry(key).or_default().push(at);
            }
        }
        let pick = |at: usize| -> Result<usize, Unmatched> {
            let method = &group[at];
            let key = keys[at].as_ref();
            let Some((key, found)) = key.and_then(|key| Some((key, by_key.get(key)?))) else {
                let has_name = class
                    .methods
                    .iter()
                    .any(|m| own_params(&m.name).0 == method.name);
                return Err(match has_name {
                    true => Unmatched::SignatureMismatch,
                    false => Unmatched::MethodMissing,
                });
            };
            let same = &uses[key];
            if let ([one], [_]) = (&found[..], &same[..]) {
                return Ok(*one);
            }
            // Types of the same name in different namespaces look alike in a dump.
            let rva = method.native_rva.ok_or(Unmatched::MethodAmbiguous)?;
            let mut there = found.iter().filter(|m| class.methods[**m].rva == Some(rva));
            let mut here = same.iter().filter(|m| group[**m].native_rva == Some(rva));
            match (there.next(), there.next(), here.nth(1)) {
                (Some(one), None, None) => Ok(*one),
                _ => Err(Unmatched::MethodAmbiguous),
            }
        };
        (0..group.len())
            .map(|at| match pick(at) {
                Ok(method) => Link::Joined {
                    class: class.name.clone(),
                    method,
                    address: self.check(class, method, group[at].native_rva),
                },
                Err(reason) => Link::Unmatched { reason },
            })
            .collect()
    }

    fn check(&self, class: &Class, method: usize, recovered: Option<u64>) -> AddressCheck {
        let instances = self.instances.get(&(class.name.as_str(), method));
        match (recovered, class.methods[method].rva) {
            (Some(a), Some(b)) if a == b => AddressCheck::Confirmed,
            (Some(a), _) if instances.is_some_and(|rvas| rvas.contains(&a)) => {
                AddressCheck::Confirmed
            }
            (Some(_), Some(_)) => AddressCheck::Mismatch,
            (Some(_), None) => AddressCheck::OnlyRecovered,
            (None, Some(_)) => AddressCheck::OnlyDump,
            (None, None) => AddressCheck::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ways_to_write_a_type_are_the_same() {
        for (recovered, dump) in [
            ("out Player", "ref Player"),
            ("int?", "Nullable<int>"),
            (
                "KeyValuePair<int, string>?[]",
                "Nullable<KeyValuePair<int, string>>[]",
            ),
            ("Pool<int, long>.Entry", "Pool.Entry<int, long>"),
            ("Dictionary<int, int?>", "Dictionary<int, Nullable<int>>"),
        ] {
            assert_eq!(same_type(recovered), same_type(dump));
        }
        assert_ne!(same_type("int[]"), same_type("int"));
        assert_ne!(same_type("ref int"), same_type("int"));
    }

    #[test]
    fn type_parameters_are_split_off_a_method_name() {
        for (text, name, count) in [
            ("Hit", "Hit", 0),
            ("TryGet<T, U>", "TryGet", 2),
            ("<Fill>b__0", "<Fill>b__0", 0),
            ("<Fill>g__Step|0<T>", "<Fill>g__Step|0", 1),
            ("IFoo<Pair<K, V>>.Add", "IFoo<Pair<K, V>>.Add", 0),
            ("IFoo<K>.Add<T>", "IFoo<K>.Add", 1),
        ] {
            assert_eq!(own_params(text), (name, count), "{text}");
        }
    }
}
