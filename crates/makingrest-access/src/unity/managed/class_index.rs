//! Finds the live class of a value type by its handle into the metadata.
//!
//! The type of most fields is not the one that a class embeds, so nothing leads from it to the
//! class. But the runtime has a table with the class of every type definition, null until it is
//! loaded, in the order of the definitions in the metadata. A handle is the address of such a
//! definition, which gives the slot without reading what is there.
//!
//! Nothing exports the table or the metadata. Both are only used if the class of the object and its
//! parents are in exactly the slots that their own handles give. This is how metadata versions 27
//! to 31 work. In older ones the type has an index instead of a handle, and newer ones have
//! definitions of other sizes.

use super::value::invalid;
use super::value_type::{BYVAL_ARG, KLASS, THIS_ARG};
use super::{
    FIELD_NAME_SIZE, TypeInfo, add_parents, class_identity, managed_text, plausible_pointer,
    read_pages, staged_error, unity_pointer, word,
};
use crate::roots::{MemoryAccess, ModuleInfo, find_module};
use crate::unity::USER_SPACE;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

const CODE: &str = "InvalidManagedClassIndex";
const ANCHOR_STAGE: &str = "managed_class_index_anchors";
const MODULE_STAGE: &str = "managed_class_index_module";
const METADATA_STAGE: &str = "managed_class_index_metadata";
const TABLE_STAGE: &str = "managed_class_index_table";
const LIMIT_STAGE: &str = "managed_class_index_limit";
const CLASS_STAGE: &str = "managed_class_index_class";
const IMAGE_STAGE: &str = "managed_class_index_image";

const MODULE: &str = "GameAssembly.dll";
const PAGE: u64 = 0x1000;
const CHUNK: usize = 0x1_0000;
/// The most writable bytes of the module that are searched.
const MAX_DATA: u64 = 64 << 20;

const MAGIC: u32 = 0xfab1_1baf;
const VERSIONS: std::ops::RangeInclusive<u32> = 27..=31;
/// Where the header has the offset and the size of the type definitions.
const DEFINITIONS: usize = 0xa0;
const HEADER_SIZE: usize = DEFINITIONS + 8;
const DEFINITION_SIZE: u64 = 0x58;
const MAX_DEFINITIONS: u64 = 1 << 18;
const MAX_METADATA: u64 = 1 << 30;
/// The most addresses that are tried as that of the metadata.
const MAX_HEADERS: usize = 4096;
/// The runtime declares the pointers to the metadata and to the table together, so the latter is
/// looked for this close to the former.
const NEARBY: u64 = 0x1000;

/// How many slots are read at once, for a handle that is in one of them.
const WINDOW: u64 = 1024;
/// The most loaded classes that are read for one report.
const MAX_CLASSES: usize = 8192;
/// The part of a class that has its image, its own types and its pointer to itself.
const HEAD_SIZE: usize = KLASS + 8;
const MAX_ERRORS: usize = 8;

const TYPE_VALUE: u8 = 0x11;
const TYPE_CLASS: u8 = 0x12;
const TYPE_OBJECT: u8 = 0x1c;

/// The classes of one report, by the handles of their types. Nothing is read until one is needed.
#[derive(Default)]
pub(super) struct ClassIndex {
    table: Option<Result<Table, Value>>,
    windows: HashMap<u64, Result<Window, Value>>,
    found: HashMap<u64, Option<u64>>,
    loaded: usize,
    ambiguous: usize,
    errors: Vec<Value>,
    errors_truncated: bool,
}

/// The classes that the table has, in the order of their slots.
#[derive(Default)]
pub(super) struct LoadedClasses {
    /// Each with the address of its image.
    pub(super) classes: Vec<(u64, u64)>,
    /// Why some slots have no class here.
    pub(super) errors: Vec<Value>,
    /// Whether the limit of loaded classes left some out.
    pub(super) truncated: bool,
}

impl ClassIndex {
    /// An index that has its table already, or why there is none for an object of `class`.
    pub(super) fn locate(root: &dyn MemoryAccess, class: u64) -> Result<Self, Value> {
        Ok(Self {
            table: Some(Ok(Table::locate(root, class)?)),
            ..Self::default()
        })
    }

    /// Every loaded class that is in the slot of its own handle. What cannot be read is an error
    /// of its window or slot only.
    pub(super) fn loaded_classes(&mut self, root: &dyn MemoryAccess) -> LoadedClasses {
        let mut out = LoadedClasses::default();
        let Some(Ok(table)) = &self.table else {
            return out;
        };
        let mut seen = BTreeSet::new();
        for number in 0..table.slots.div_ceil(WINDOW) {
            let loaded = &mut self.loaded;
            let window = self
                .windows
                .entry(number)
                .or_insert_with(|| Window::read(root, table, number, loaded));
            let window = match window {
                Ok(window) => window,
                Err(error) if error["stage"] == LIMIT_STAGE => {
                    out.truncated = true;
                    break;
                }
                Err(error) => {
                    out.errors.push(error.clone());
                    continue;
                }
            };
            let bad: BTreeMap<_, _> = window.bad.iter().collect();
            out.errors.extend(bad.into_values().cloned());
            for known in &window.loaded {
                if table.slot(known.handle) != Some(known.slot) {
                    let message = "the class is not in the slot of its own handle";
                    let at = table.at(known.slot);
                    out.errors.push(invalid(CLASS_STAGE, at, CODE, message));
                } else if seen.insert(known.class) {
                    out.classes.push((known.class, known.image));
                }
            }
        }
        out
    }

    /// The one live class whose own type is the value type `ty`, whatever the attributes of that
    /// are. `object_class` is the class of the object of the report.
    pub(super) fn find(
        &mut self,
        root: &dyn MemoryAccess,
        object_class: u64,
        ty: &TypeInfo,
    ) -> Option<u64> {
        if ty.code() != TYPE_VALUE {
            return None;
        }
        if let Some(known) = self.found.get(&ty.data) {
            return *known;
        }
        let class = self.look_up(root, object_class, ty.data);
        let class = class.unwrap_or_else(|error| {
            if self.errors.len() < MAX_ERRORS {
                self.errors.push(error);
            } else {
                self.errors_truncated = true;
            }
            None
        });
        self.found.insert(ty.data, class);
        class
    }

    fn look_up(
        &mut self,
        root: &dyn MemoryAccess,
        object_class: u64,
        handle: u64,
    ) -> Result<Option<u64>, Value> {
        let table = self
            .table
            .get_or_insert_with(|| Table::locate(root, object_class));
        // The report has this error once, and not for every type.
        let Ok(table) = table else {
            return Ok(None);
        };
        let Some(slot) = table.slot(handle) else {
            let message = "the handle is not that of a type definition";
            return Err(invalid(METADATA_STAGE, handle, CODE, message));
        };
        let loaded = &mut self.loaded;
        let window = self
            .windows
            .entry(slot / WINDOW)
            .or_insert_with(|| Window::read(root, table, slot / WINDOW, loaded));
        let window = window.as_ref().map_err(Value::clone)?;
        if let Some(error) = window.bad.get(&slot) {
            return Err(error.clone());
        }
        match window.classes.get(&(handle, TYPE_VALUE)).map(Vec::as_slice) {
            Some(&[(at, class)]) if at == slot => {
                check_identity(root, class)?;
                Ok(Some(class))
            }
            Some([_]) => {
                let message = "the class with this handle is in the slot of another one";
                Err(invalid(CLASS_STAGE, table.at(slot), CODE, message))
            }
            Some(_) => {
                self.ambiguous += 1;
                Ok(None)
            }
            // A class with another handle or type code is not that of the type.
            None if window.occupied.contains(&slot) => {
                let message = "the class in the slot is not one of a value type with this handle";
                Err(invalid(CLASS_STAGE, table.at(slot), CODE, message))
            }
            None => Ok(None),
        }
    }

    /// What was read, or `None` if no type needed it.
    pub(super) fn report(&self) -> Option<Value> {
        let table = match self.table.as_ref()? {
            Ok(table) => table,
            Err(error) => return Some(json!({"error": error})),
        };
        let mut out = json!({
            "table": format!("0x{:x}", table.address),
            "metadata": format!("0x{:x}", table.metadata),
            "metadata_version": table.version,
            "slots": table.slots,
            "loaded": self.loaded,
            "ambiguous": self.ambiguous,
        });
        if !self.errors.is_empty() {
            out["errors"] = json!(self.errors);
        }
        if self.errors_truncated {
            out["errors_truncated"] = json!(true);
        }
        Some(out)
    }
}

/// Requires the name of a class, and that of the image it is in.
fn check_identity(root: &dyn MemoryAccess, class: u64) -> Result<(), Value> {
    class_identity(root, class)?;
    let image = unity_pointer(root, class, 0, IMAGE_STAGE)?;
    if !plausible_pointer(image) {
        let message = "the image of the class is not at an aligned user-space address";
        return Err(invalid(IMAGE_STAGE, image, CODE, message));
    }
    let name = unity_pointer(root, image, 0, IMAGE_STAGE)?;
    if managed_text(root, name, FIELD_NAME_SIZE, IMAGE_STAGE)?.is_empty() {
        let message = "the name of the image is empty";
        return Err(invalid(IMAGE_STAGE, name, CODE, message));
    }
    Ok(())
}

/// The handle and the code of the type that the class at `class` embeds, if `head` is its start.
fn own_type(head: &[u8], class: u64) -> Option<(u64, u8)> {
    let ty = |at: usize| (word(head, at), head[at + 10]);
    (word(head, KLASS) == class && ty(BYVAL_ARG) == ty(THIS_ARG)).then(|| ty(BYVAL_ARG))
}

/// A class that is known without the table, and the handle of its type.
struct Anchor {
    class: u64,
    handle: u64,
}

/// The class of the object and its parents, as far as each has a definition of its own. A generic
/// instance has none.
fn anchors(root: &dyn MemoryAccess, class: u64) -> Result<Vec<Anchor>, Value> {
    let mut chain = vec![(class, Value::Null)];
    // The report has this error already, and the parents before it are valid.
    let _ = add_parents(root, &mut chain);
    let mut out: Vec<Anchor> = Vec::new();
    for (class, _) in chain {
        let (head, _) = read_pages(root, class, HEAD_SIZE);
        if head.len() == HEAD_SIZE
            && let Some((handle, TYPE_CLASS | TYPE_OBJECT)) = own_type(&head, class)
            && USER_SPACE.contains(&handle)
            && handle.is_multiple_of(4)
            && out.iter().all(|known| known.handle != handle)
        {
            out.push(Anchor { class, handle });
        }
    }
    if out.len() < 2 {
        let message = "fewer than two classes of the object have a handle into the metadata";
        return Err(invalid(ANCHOR_STAGE, class, CODE, message));
    }
    Ok(out)
}

/// The table with the classes of all type definitions.
struct Table {
    address: u64,
    metadata: u64,
    version: u32,
    definitions: u64,
    slots: u64,
}

impl Table {
    fn locate(root: &dyn MemoryAccess, class: u64) -> Result<Self, Value> {
        let anchors = anchors(root, class)?;
        let modules = root
            .modules()
            .map_err(|error| staged_error(MODULE_STAGE, 0, error))?;
        let module =
            find_module(&modules, MODULE).map_err(|error| staged_error(MODULE_STAGE, 0, error))?;
        let data = writable_sections(root, &module)?;

        let mut tables = BTreeMap::new();
        for (metadata, pointers) in headers(root, &module, &data, &anchors)? {
            for pointer in pointers {
                let section = data.iter().find(|section| section.contains(&pointer));
                let section = section.expect("the pointer was found in a section");
                let start = pointer.saturating_sub(NEARBY).max(section.start);
                let end = (pointer + NEARBY).min(section.end);
                let (bytes, _) = read_pages(root, start, (end - start) as usize);
                for address in words(&bytes).filter(|word| plausible_pointer(*word)) {
                    let table = Self {
                        address,
                        ..metadata
                    };
                    if !tables.contains_key(&address) && table.has(root, &anchors) {
                        tables.insert(address, table);
                    }
                }
            }
        }
        let count = tables.len();
        match tables.into_values().next() {
            Some(table) if count == 1 => Ok(table),
            _ => {
                let message = format!("{count} tables have the classes of the object, not one");
                Err(invalid(TABLE_STAGE, module.base, CODE, &message))
            }
        }
    }

    /// What the header at `metadata` says, without the address of the table. `None` if there is no
    /// header, or if its type definitions do not include those of `anchors`.
    fn from_header(
        root: &dyn MemoryAccess,
        metadata: u64,
        anchors: &[Anchor],
    ) -> Option<Result<Self, Value>> {
        let (header, failure) = read_pages(root, metadata, HEADER_SIZE);
        // Any pointer can lead to what cannot be read, but this is no answer about the address.
        if let Some(error) = failure.filter(|error| error.code.starts_with("Bridge")) {
            return Some(Err(staged_error(METADATA_STAGE, metadata, error)));
        }
        let int = |at: usize| {
            let bytes = header.get(at..at + 4)?;
            Some(u32::from_le_bytes(bytes.try_into().unwrap()))
        };
        if int(0)? != MAGIC {
            return None;
        }
        let version = int(4)?;
        if !VERSIONS.contains(&version) {
            let message = format!("the metadata version {version} is not supported");
            return Some(Err(invalid(METADATA_STAGE, metadata + 4, CODE, &message)));
        }
        let (offset, size) = (
            u64::from(int(DEFINITIONS)?),
            u64::from(int(DEFINITIONS + 4)?),
        );
        let out = Self {
            address: 0,
            metadata,
            version,
            definitions: metadata + offset,
            slots: size / DEFINITION_SIZE,
        };
        let valid = offset >= HEADER_SIZE as u64
            && offset + size <= MAX_METADATA
            && size.is_multiple_of(DEFINITION_SIZE)
            && out.slots <= MAX_DEFINITIONS
            && anchors
                .iter()
                .all(|anchor| out.slot(anchor.handle).is_some());
        if !valid {
            let message = "the type definitions are not valid or do not have those of the object";
            let at = metadata + DEFINITIONS as u64;
            return Some(Err(invalid(METADATA_STAGE, at, CODE, message)));
        }
        Some(Ok(out))
    }

    /// The slot of the class whose type has this handle.
    fn slot(&self, handle: u64) -> Option<u64> {
        let offset = handle.checked_sub(self.definitions)?;
        let slot = offset / DEFINITION_SIZE;
        (offset.is_multiple_of(DEFINITION_SIZE) && slot < self.slots).then_some(slot)
    }

    fn at(&self, slot: u64) -> u64 {
        self.address + slot * 8
    }

    fn has(&self, root: &dyn MemoryAccess, anchors: &[Anchor]) -> bool {
        self.address
            .checked_add(self.slots * 8)
            .is_some_and(|end| end <= USER_SPACE.end)
            && anchors.iter().all(|anchor| {
                self.slot(anchor.handle).is_some_and(|slot| {
                    unity_pointer(root, self.at(slot), 0, TABLE_STAGE)
                        .is_ok_and(|class| class == anchor.class)
                })
            })
    }
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u64> {
    let words = bytes.as_chunks::<8>().0.iter();
    words.map(|bytes| u64::from_le_bytes(*bytes))
}

/// The metadata that pointers in `data` lead to, each with the addresses of those pointers.
fn headers(
    root: &dyn MemoryAccess,
    module: &ModuleInfo,
    data: &[Range<u64>],
    anchors: &[Anchor],
) -> Result<Vec<(Table, Vec<u64>)>, Value> {
    let handles = || anchors.iter().map(|anchor| anchor.handle);
    let first = handles().min().expect("there are anchors");
    let last = handles().max().expect("there are anchors");
    // The definitions come after the header, so only what is before them can be that.
    let range = last.saturating_sub(MAX_METADATA)..first;
    let mut candidates: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for section in data {
        for_each_word(root, section, |at, value| {
            if range.contains(&value)
                && plausible_pointer(value)
                && (candidates.len() < MAX_HEADERS || candidates.contains_key(&value))
            {
                candidates.entry(value).or_default().push(at);
            }
        });
    }
    let mut out = Vec::new();
    let mut refused = None;
    for (address, pointers) in candidates {
        match Table::from_header(root, address, anchors) {
            Some(Ok(table)) => out.push((table, pointers)),
            Some(Err(error)) => refused = Some(error),
            None => {}
        }
    }
    if out.is_empty() {
        return Err(refused.unwrap_or_else(|| {
            let message = "the module has no pointer to the metadata of the object's classes";
            invalid(METADATA_STAGE, module.base, CODE, message)
        }));
    }
    Ok(out)
}

/// Calls `found` with the address and value of each word that can be read in `section`.
fn for_each_word(root: &dyn MemoryAccess, section: &Range<u64>, mut found: impl FnMut(u64, u64)) {
    let mut add = |at: u64, bytes: &[u8]| {
        for (index, value) in words(bytes).enumerate() {
            found(at + index as u64 * 8, value);
        }
    };
    for start in section.clone().step_by(CHUNK) {
        let end = (start + CHUNK as u64).min(section.end);
        let size = (end - start) as usize;
        if size <= root.max_read()
            && let Ok(bytes) = root.read_exact(start, size)
        {
            add(start, &bytes);
            continue;
        }
        // A page that cannot be read does not hide the others.
        for page in (start..end).step_by(PAGE as usize) {
            let (bytes, _) = read_pages(root, page, (end - page).min(PAGE) as usize);
            add(page, &bytes);
        }
    }
}

/// Where the sections of the module are that it can write to.
fn writable_sections(
    root: &dyn MemoryAccess,
    module: &ModuleInfo,
) -> Result<Vec<Range<u64>>, Value> {
    const WRITABLE: u32 = 0x8000_0000;
    let refuse = |message: &str| invalid(MODULE_STAGE, module.base, CODE, message);
    let (header, failure) = read_pages(root, module.base, PAGE as usize);
    if let Some(error) = failure {
        return Err(staged_error(MODULE_STAGE, module.base, error));
    }
    let short = |at: usize| {
        let bytes = header.get(at..at + 2)?;
        Some(usize::from(u16::from_le_bytes(bytes.try_into().unwrap())))
    };
    let int = |at: usize| {
        let bytes = header.get(at..at + 4)?;
        Some(u32::from_le_bytes(bytes.try_into().unwrap()))
    };
    let parse = || {
        let nt = int(0x3c)? as usize;
        if !header.starts_with(b"MZ") || header.get(nt..nt + 4)? != b"PE\0\0" {
            return None;
        }
        let first = nt + 24 + short(nt + 20)?;
        let mut sections = Vec::new();
        for index in 0..short(nt + 6)? {
            let at = first + index * 40;
            let (size, start) = (u64::from(int(at + 8)?), u64::from(int(at + 12)?));
            if int(at + 36)? & WRITABLE != 0 && size > 0 {
                sections.push((start, size));
            }
        }
        Some(sections)
    };
    let sections = parse().ok_or_else(|| refuse("the module has no valid PE header"))?;
    let valid =
        |&(start, size): &(u64, u64)| start.is_multiple_of(PAGE) && start + size <= module.size;
    let size: u64 = sections.iter().map(|(_, size)| size).sum();
    if sections.is_empty() || !sections.iter().all(valid) || size > MAX_DATA {
        return Err(refuse(
            "the writable sections of the module are missing, too large or not in it",
        ));
    }
    let place = |(start, size)| module.base + start..module.base + start + size;
    Ok(sections.into_iter().map(place).collect())
}

/// A class as its slot and its start have it.
struct Loaded {
    slot: u64,
    class: u64,
    handle: u64,
    image: u64,
}

/// The classes in some slots of the table that are next to each other.
#[derive(Default)]
struct Window {
    /// All valid classes, in the order of the slots.
    loaded: Vec<Loaded>,
    /// The slot and address of each class with this handle and type code.
    classes: HashMap<(u64, u8), Vec<(u64, u64)>>,
    /// The slots with a valid class.
    occupied: BTreeSet<u64>,
    /// Why the other slots that are not null have none.
    bad: HashMap<u64, Value>,
}

impl Window {
    fn read(
        root: &dyn MemoryAccess,
        table: &Table,
        window: u64,
        loaded: &mut usize,
    ) -> Result<Self, Value> {
        let first = window * WINDOW;
        let count = WINDOW.min(table.slots - first);
        let at = table.at(first);
        let (bytes, failure) = read_pages(root, at, count as usize * 8);
        if let Some(error) = failure {
            return Err(staged_error(TABLE_STAGE, at, error));
        }
        let classes: Vec<(u64, u64)> = (first..)
            .zip(words(&bytes))
            .filter(|(_, class)| *class != 0)
            .collect();
        if *loaded + classes.len() > MAX_CLASSES {
            let message = format!("more than {MAX_CLASSES} loaded classes would be read");
            return Err(invalid(LIMIT_STAGE, at, CODE, &message));
        }
        *loaded += classes.len();

        let mut out = Self::default();
        let (valid, bad): (Vec<_>, Vec<_>) = classes
            .into_iter()
            .partition(|(_, class)| plausible_pointer(*class));
        for (slot, class) in bad {
            let message = "the class pointer is not an aligned user-space address";
            out.bad
                .insert(slot, invalid(CLASS_STAGE, class, CODE, message));
        }
        let heads = Heads::read(root, valid.iter().map(|(_, class)| *class).collect());
        for (slot, class) in valid {
            match heads.get(root, class) {
                Ok(head) => match own_type(&head, class) {
                    Some(ty) => {
                        out.occupied.insert(slot);
                        out.loaded.push(Loaded {
                            slot,
                            class,
                            handle: ty.0,
                            image: word(&head, 0),
                        });
                        out.classes.entry(ty).or_default().push((slot, class));
                    }
                    None => {
                        let message = "the class does not embed its own type";
                        out.bad
                            .insert(slot, invalid(CLASS_STAGE, class, CODE, message));
                    }
                },
                Err(error) => {
                    out.bad.insert(slot, error);
                }
            }
        }
        Ok(out)
    }
}

/// The pages that have the starts of many classes. Several are usually in one page, so each page is
/// read once.
struct Heads(HashMap<u64, Vec<u8>>);

impl Heads {
    fn read(root: &dyn MemoryAccess, classes: Vec<u64>) -> Self {
        const BATCH: usize = 64;
        let pages: BTreeSet<u64> = classes
            .iter()
            .flat_map(|class| [*class, class + HEAD_SIZE as u64 - 1])
            .map(|at| at - at % PAGE)
            .collect();
        let pages: Vec<(u64, usize)> = pages.into_iter().map(|at| (at, PAGE as usize)).collect();
        let mut out = HashMap::new();
        for batch in pages.chunks(BATCH) {
            match root.read_batch(batch) {
                Ok(read) if read.len() == batch.len() => {
                    out.extend(batch.iter().map(|(at, _)| *at).zip(read));
                }
                // One bad page fails the batch, but not the other pages.
                _ => {
                    for &(at, size) in batch {
                        out.insert(at, read_pages(root, at, size).0);
                    }
                }
            }
        }
        Self(out)
    }

    fn get(&self, root: &dyn MemoryAccess, class: u64) -> Result<Vec<u8>, Value> {
        let mut head = Vec::with_capacity(HEAD_SIZE);
        while head.len() < HEAD_SIZE {
            let at = class + head.len() as u64;
            let start = (at % PAGE) as usize;
            let end = (start + HEAD_SIZE - head.len()).min(PAGE as usize);
            let page = self.0.get(&(at - at % PAGE));
            let Some(bytes) = page.and_then(|page| page.get(start..end)) else {
                // The read that failed says why.
                let (head, failure) = read_pages(root, class, HEAD_SIZE);
                return match failure {
                    Some(error) => Err(staged_error(CLASS_STAGE, class, error)),
                    None => Ok(head),
                };
            };
            head.extend_from_slice(bytes);
        }
        Ok(head)
    }
}
