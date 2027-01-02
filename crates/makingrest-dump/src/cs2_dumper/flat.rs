//! Reads the two flat files of cs2-dumper, `buttons.json` and `interfaces.json`, which only have
//! a number for each name of a module. The format is that of commit 1ad41d1
//! (`src/analysis/buttons.rs` and `src/analysis/interfaces.rs`).
//!
//! Both look the same, and neither says what its numbers are. So the importer has to, with a
//! [`Feed`].
//!
//! # Nodes
//!
//! | class | key | properties |
//! |---|---|---|
//! | `cs2_dumper_buttons`, `cs2_dumper_interfaces` | `buttons`, `interfaces` | `file_bytes`, `module_count`, `other_modules`, `entry_count` |
//! | `module` | `module:NAME` | |
//! | `button` | `MODULE/button:NAME` | `module`, `rva`, `symbol`, `target`, `type` |
//! | `interface` | `MODULE/interface:NAME` | `module`, `rva`, `symbol`, `target` |
//!
//! The `rva` of a button is that of the `state` in its `KeyButton`, a `u32`, and not that of the
//! object. The `rva` of an interface is that of the instance that its create function was resolved
//! to, and not that of the function or of a vtable.
//!
//! `contains` goes from the file to the module, and from that to its entries.
//!
//! # Outliers
//!
//! cs2-dumper takes the instance from the first instruction of a create function without a look at
//! what that is, so a real file can have a number that means nothing. One in the module that is
//! imported is refused. One in another module only gives a diagnostic, since it would otherwise
//! keep every module of the file out.

use super::{Builder, Code, FILE, Found, Json, MAX_MODULES, Place, Refused, Source, object, read};
use crate::registry::{Projection, escaped};
use crate::source2_roots::{is_module, module_start};
use makingrest_bindb::registry::{self, Adapter};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::json;
use std::collections::HashSet;

/// How many entries all modules can have together.
pub const MAX_ENTRIES: usize = 10_000;
/// An image is smaller than this, so what is not cannot be relative to one.
const MAX_IMAGE_BYTES: u64 = 1 << 31;
/// The largest RVA that is likely. The largest modules of a game have some ten MiB.
const MAX_LIKELY_RVA: u32 = 512 * 1024 * 1024;
/// The headers of a module are before this, and nothing else is.
const FIRST_SECTION: u32 = 0x1000;
/// Entries are in the data of one module, so none is this far from the one before.
const MAX_LIKELY_GAP: u32 = 64 * 1024 * 1024;
/// How much of a file is looked at to tell what it is.
const DETECT_BYTES: usize = 4096;

const BUTTONS: Source = Source {
    code: "Cs2DumperButtons",
    file: "buttons.json",
};
const INTERFACES: Source = Source {
    code: "Cs2DumperInterfaces",
    file: "interfaces.json",
};

/// Which of the two files it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    Buttons,
    Interfaces,
}

impl Feed {
    /// The kind of an artifact with this graph, which is also the class of its first node.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Buttons => "cs2_dumper_buttons",
            Self::Interfaces => "cs2_dumper_interfaces",
        }
    }

    /// What to name as the adapter of an artifact with this graph. The version changes whenever
    /// the same file gives another graph.
    pub fn adapter(self) -> Adapter {
        let name = match self {
            Self::Buttons => "cs2-dumper-buttons",
            Self::Interfaces => "cs2-dumper-interfaces",
        };
        Adapter {
            name: name.into(),
            version: "1".into(),
        }
    }

    fn source(self) -> &'static Source {
        match self {
            Self::Buttons => &BUTTONS,
            Self::Interfaces => &INTERFACES,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Buttons => "buttons",
            Self::Interfaces => "interfaces",
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Buttons => "button",
            Self::Interfaces => "interface",
        }
    }

    /// How much of a name cs2-dumper reads.
    fn max_name_bytes(self) -> usize {
        match self {
            Self::Buttons => 32,
            Self::Interfaces => 128,
        }
    }

    /// What the target is aligned to: a `u32`, or an object that begins with a pointer.
    fn alignment(self) -> u32 {
        match self {
            Self::Buttons => 4,
            Self::Interfaces => 8,
        }
    }

    /// Buttons are like `attack2`, interfaces like `Source2Client002`, and roots like
    /// `dwEntityList`. A few interfaces have no capital, like `customnavsystem001`, or no version,
    /// like `GameSystem2HostHook`, but none has neither.
    fn check_name(self, name: &str) -> Found<()> {
        if name.len() > self.max_name_bytes() {
            return Err(Refused::TooLarge("bytes in a name", self.max_name_bytes()));
        }
        let is_name = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        if name.is_empty() || name.as_bytes()[0].is_ascii_digit() || !name.bytes().all(is_name) {
            return Err(Refused::Malformed(
                "a name has anything but letters, digits, and `_`",
            ));
        }
        let has_upper = name.bytes().any(|b| b.is_ascii_uppercase());
        let has_version = name
            .as_bytes()
            .windows(3)
            .any(|three| three.iter().all(u8::is_ascii_digit));
        match self {
            Self::Buttons if has_upper || has_version => {
                Err(Refused::Unsupported("a name that is not like attack2"))
            }
            Self::Interfaces if !(has_upper || has_version) || is_root(name) => Err(
                Refused::Unsupported("a name that is not like Source2Client002"),
            ),
            _ => Ok(()),
        }
    }
}

fn is_root(name: &str) -> bool {
    let rest = name.strip_prefix("dw");
    rest.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// Whether the bytes begin with a module that has a number. Then it can be either file, or the
/// roots of `offsets.json`.
pub fn is_cs2_dumper_flat(bytes: &[u8]) -> bool {
    let value = || {
        let rest = module_start(&bytes[..bytes.len().min(DETECT_BYTES)])?;
        let end = rest.iter().position(|&b| b == b'"')?;
        let rest = rest[end + 1..].trim_ascii_start().strip_prefix(b":")?;
        rest.trim_ascii_start().first().copied()
    };
    value().is_some_and(|first| first.is_ascii_digit() || first == b'-')
}

/// Makes the graph of what a file has of `module`, whose name can differ in case. The same
/// arguments always give the same one. What is damaged, incomplete, or contradicts itself is
/// refused as a whole, also when it is of another module.
pub fn parse_flat(bytes: &[u8], module: &str, feed: Feed) -> WbResult<Projection> {
    let fail = |(refused, at): (Refused, Place)| refused.failure_of(at, feed.source());
    let root = read(bytes).map_err(fail)?;
    let modules = modules(&root, feed).map_err(fail)?;
    let found = (1..)
        .zip(&modules)
        .find(|(_, one)| one.name.eq_ignore_ascii_case(module));
    let Some((number, found)) = found else {
        return Err(TypedFailure::new(
            "ArtifactModuleConflict",
            format!("the file has no {} of the module given", feed.key()),
            "pass the file name of a module that the file lists, such as client.dll, with its SHA-256",
        ));
    };
    if let Some(why) = outlier(found, feed) {
        return Err(fail((Refused::Outlier(why), Place("module", number))));
    }
    let graph = graph(&modules, found, bytes.len(), feed)?;
    registry::check_graph(&graph.nodes, &graph.edges, &graph.diagnostics)?;
    Ok(graph)
}

struct Module<'t> {
    name: &'t str,
    entries: Vec<(&'t str, u32)>,
}

fn modules(root: &Json, feed: Feed) -> Result<Vec<Module<'_>>, (Refused, Place)> {
    let in_file = |refused| (refused, FILE);
    if !matches!(root, Json::Map(_)) {
        return Err(in_file(Refused::Malformed("it is not a JSON object")));
    }
    let all = object(root, "modules").map_err(in_file)?;
    if all.is_empty() {
        return Err(in_file(Refused::Malformed("it has no modules")));
    }
    if all.len() > MAX_MODULES {
        return Err(in_file(Refused::TooLarge("modules", MAX_MODULES)));
    }
    let mut names = HashSet::new();
    let mut count = 0;
    let mut out = Vec::with_capacity(all.len());
    for (number, (name, value)) in (1..).zip(all) {
        let in_module = |refused| (refused, Place("module", number));
        if !is_module(name) {
            return Err(in_module(Refused::Malformed(
                "a module has no file name of one",
            )));
        }
        // Windows does not tell such names apart.
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(in_module(Refused::Contradiction("a module is there twice")));
        }
        let entries = object(value, "module").map_err(in_module)?;
        // cs2-dumper leaves out a module in which it found nothing.
        if entries.is_empty() {
            return Err(in_module(Refused::Malformed("it has no entries")));
        }
        count += entries.len();
        if count > MAX_ENTRIES {
            return Err(in_module(Refused::TooLarge("entries", MAX_ENTRIES)));
        }
        let mut rvas = HashSet::with_capacity(entries.len());
        let entries = entries.iter().map(|(name, value)| {
            feed.check_name(name)?;
            let rva = rva(value)?;
            if !rvas.insert(rva) {
                return Err(Refused::Contradiction("two names have the same RVA"));
            }
            Ok((&**name, rva))
        });
        let entries = entries.collect::<Found<_>>().map_err(in_module)?;
        out.push(Module { name, entries });
    }
    Ok(out)
}

fn rva(value: &Json) -> Found<u32> {
    let value = match value {
        Json::Integer(value) => u64::try_from(*value).ok(),
        Json::Large => return Err(Refused::Absolute),
        _ => None,
    };
    let value = value.ok_or(Refused::Malformed(
        "an RVA is not a whole number of 0 or more",
    ))?;
    if value >= MAX_IMAGE_BYTES {
        return Err(Refused::Absolute);
    }
    u32::try_from(value).map_err(|_| Refused::Absolute)
}

/// Why an RVA of the module cannot be what the file says it is, if there is such a one.
fn outlier(module: &Module, feed: Feed) -> Option<&'static str> {
    let mut rvas: Vec<u32> = module.entries.iter().map(|(_, rva)| *rva).collect();
    rvas.sort_unstable();
    if rvas.first().is_some_and(|&rva| rva < FIRST_SECTION) {
        return Some("an RVA is in the headers of the module");
    }
    if rvas.last().is_some_and(|&rva| rva >= MAX_LIKELY_RVA) {
        return Some("an RVA is larger than a module is likely to be");
    }
    if rvas.iter().any(|rva| rva % feed.alignment() != 0) {
        return Some("an RVA is not aligned as its target is");
    }
    rvas.windows(2)
        .any(|pair| pair[1] - pair[0] > MAX_LIKELY_GAP)
        .then_some("an RVA is too far from the others of the module")
}

fn graph(
    modules: &[Module],
    module: &Module,
    file_bytes: usize,
    feed: Feed,
) -> WbResult<Projection> {
    let mut out = Builder::default();
    let others = || modules.iter().filter(|one| one.name != module.name);
    let names: Vec<&str> = others().map(|one| one.name).collect();
    let outliers = others().filter(|one| outlier(one, feed).is_some()).count();
    let root = feed.key();
    let module_key = format!("module:{}", escaped(module.name));
    let properties = json!({
        "file_bytes": file_bytes,
        "module_count": modules.len(),
        "other_modules": names,
        "entry_count": module.entries.len(),
    });
    out.node(root, feed.kind(), "", properties)?;
    out.node(&module_key, "module", module.name, json!({}))?;
    out.edge(root, "contains", &module_key, 0);
    for (order, (name, rva)) in module.entries.iter().enumerate() {
        let (target, ty) = match feed {
            Feed::Buttons => ("KeyButton.state", Some("u32")),
            Feed::Interfaces => ("resolved_instance", None),
        };
        let key = format!("{module_key}/{}:{}", feed.class(), escaped(name));
        let properties = json!({
            "module": module.name,
            "rva": rva,
            "symbol": name,
            "target": target,
            "type": ty,
        });
        out.node(&key, feed.class(), name, properties)?;
        out.edge(&module_key, "contains", &key, order);
    }

    let mut add = |code, message: String| out.diagnostics.add(code, root.into(), message);
    add(
        Code::NoBinaryIdentity,
        "the file names its modules but has the hash of none, so only the importer does".into(),
    );
    if feed == Feed::Interfaces {
        add(
            Code::InstancesInferred,
            "cs2-dumper takes each instance from the first instruction of its create function without a check of what that is".into(),
        );
    }
    if !names.is_empty() {
        add(
            Code::ModulesOmitted,
            format!(
                "the {root} of {} other modules are not in the graph; import the file again for each",
                names.len()
            ),
        );
    }
    if outliers > 0 {
        add(
            Code::OutliersOmitted,
            format!(
                "{outliers} of the other modules have an RVA that cannot be right, and would be refused"
            ),
        );
    }
    Ok(out.finish())
}
