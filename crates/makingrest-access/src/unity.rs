//! Reads the managed objects and native transforms of a Unity IL2CPP target. Nothing here knows a
//! particular game: adapters pass the objects to start from and the bone names to look for.

use crate::roots::MemoryAccess;
use makingrest_wbcore::WbResult;
use std::collections::{HashMap, HashSet, VecDeque};

const POINTER_SIZE: usize = 8;
/// How many references away from the first object [`find_reference`] looks.
const MAX_REFERENCE_DEPTH: usize = 3;
/// The most objects that [`find_reference`] queues.
const MAX_REFERENCE_NODES: usize = 64;
/// The most transforms of one native hierarchy.
const MAX_TRANSFORMS: usize = 2048;
/// The most parents that are followed from one transform.
const MAX_TRANSFORM_DEPTH: usize = 128;
/// How many transforms, from the given one up, are tried as the root of the bones.
const MAX_ROOT_CANDIDATES: usize = 10;
/// A bone name is compared within its first bytes only.
const BONE_NAME_SIZE: usize = 32;
/// A local transform is a translation, a rotation and a scale, padded to this size.
const TRS_SIZE: usize = 48;

pub(crate) fn read_u64(root: &dyn MemoryAccess, address: u64) -> WbResult<u64> {
    let mut bytes = [0; POINTER_SIZE];
    bytes.copy_from_slice(&root.read_exact(address, POINTER_SIZE)?);
    Ok(u64::from_le_bytes(bytes))
}

pub(crate) fn read_i32(root: &dyn MemoryAccess, address: u64) -> WbResult<i32> {
    Ok(i32::from_le_bytes(
        root.read_exact(address, 4)?.try_into().unwrap(),
    ))
}

/// Whether a value can be the address of an object: aligned, and in user space.
pub fn plausible_pointer(pointer: u64) -> bool {
    (0x1_0000..0x7fff_ffff_0000).contains(&pointer) && pointer.is_multiple_of(8)
}

/// Reads a pointer, or `None` if it cannot be read or is not plausible.
pub fn read_plausible_pointer(root: &dyn MemoryAccess, address: u64) -> Option<u64> {
    read_u64(root, address)
        .ok()
        .filter(|pointer| plausible_pointer(*pointer))
}

/// The pointer-aligned offsets of the fields that a managed class and its parents declare, sorted.
///
/// `None` when `class` is not a readable IL2CPP class, or is a system or engine type.
pub fn declared_field_offsets(root: &dyn MemoryAccess, class: u64) -> Option<Vec<u64>> {
    const MAX_PARENTS: usize = 8;
    const MAX_FIELDS: u16 = 512;
    const FIELD_SIZE: usize = 0x28;
    const MAX_OFFSET: u64 = 0x2000;

    let text = |address: u64| {
        let bytes = root.read(address, 64).ok()?;
        let length = bytes.iter().position(|byte| *byte == 0)?;
        let text = std::str::from_utf8(&bytes[..length]).ok()?;
        (!text.chars().any(char::is_control)).then(|| text.to_owned())
    };
    let name = text(read_u64(root, class + 0x10).ok()?)?;
    if name.is_empty() || name == "String" || name.ends_with("[]") {
        return None;
    }
    let namespace = read_u64(root, class + 0x18).ok().and_then(text);
    if namespace.is_some_and(|name| name.starts_with("System") || name.starts_with("UnityEngine")) {
        return None;
    }

    let mut offsets = Vec::new();
    let mut declaring = class;
    for _ in 0..MAX_PARENTS {
        let count = root.read_exact(declaring + 0x11a, 2).ok()?;
        let count = u16::from_le_bytes(count.try_into().unwrap());
        if count > MAX_FIELDS {
            return None;
        }
        if count > 0 {
            let fields = read_plausible_pointer(root, declaring + 0x80)?;
            let fields = root.read_exact(fields, count as usize * FIELD_SIZE).ok()?;
            for field in fields.as_chunks::<FIELD_SIZE>().0 {
                if u64::from_le_bytes(field[0x10..0x18].try_into().unwrap()) != declaring {
                    return None;
                }
                let offset = u32::from_le_bytes(field[0x18..0x1c].try_into().unwrap()) as u64;
                if (0x10..MAX_OFFSET).contains(&offset) && offset.is_multiple_of(8) {
                    offsets.push(offset);
                }
            }
        }
        let Some(parent) = read_plausible_pointer(root, declaring + 0x58) else {
            break;
        };
        declaring = parent;
    }
    offsets.sort_unstable();
    offsets.dedup();
    (!offsets.is_empty()).then_some(offsets)
}

/// Searches the managed objects that `start` references through declared fields, nearest first,
/// and returns the first result of `terminal`.
///
/// `terminal` gets the address of an object and the offsets of its declared fields. It is not
/// called for `start`. The objects in `excluded` are never followed, and neither is another object
/// of the class of `start`.
pub fn find_reference<T>(
    root: &dyn MemoryAccess,
    start: u64,
    excluded: impl IntoIterator<Item = u64>,
    mut terminal: impl FnMut(u64, &[u64]) -> Option<T>,
) -> Option<T> {
    let mut objects: HashSet<u64> = excluded.into_iter().collect();
    objects.insert(start);
    let start_class = read_plausible_pointer(root, start)?;
    let mut classes = HashMap::new();
    let mut queue = VecDeque::from([(start, 0)]);
    let mut nodes = 0;
    while let Some((object, depth)) = queue.pop_front() {
        let Some(class) = read_plausible_pointer(root, object) else {
            continue;
        };
        if depth > 0 && class == start_class {
            continue;
        }
        let Some(offsets) = classes
            .entry(class)
            .or_insert_with(|| declared_field_offsets(root, class))
        else {
            continue;
        };
        if depth > 0
            && let Some(found) = terminal(object, offsets)
        {
            return Some(found);
        }
        if depth == MAX_REFERENCE_DEPTH {
            continue;
        }
        // One read normally covers the object. A static field's offset can reach past its end.
        let body = root
            .read_exact(object, *offsets.last()? as usize + POINTER_SIZE)
            .ok();
        for &mut offset in offsets {
            if nodes == MAX_REFERENCE_NODES {
                break;
            }
            let child = match &body {
                Some(body) => {
                    let at = offset as usize;
                    u64::from_le_bytes(body[at..at + POINTER_SIZE].try_into().unwrap())
                }
                None => read_u64(root, object + offset).unwrap_or(0),
            };
            if plausible_pointer(child) && objects.insert(child) {
                nodes += 1;
                queue.push_back((child, depth + 1));
            }
        }
    }
    None
}

/// Where the named bones are in a native Transform hierarchy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoneHierarchy {
    /// The address of the native hierarchy.
    pub address: u64,
    /// The address of its array of local transforms.
    pub transforms: u64,
    /// The address of its array of parent indexes.
    pub parents: u64,
    /// The lowest index among the bones and their ancestors.
    pub first: usize,
    /// The index of each bone in the order of the names, or -1 for an optional one that is
    /// missing.
    pub bones: Vec<i32>,
}

impl BoneHierarchy {
    /// The address of the local transform at `index`.
    pub fn transform_address(&self, index: usize) -> u64 {
        self.transforms + (index * TRS_SIZE) as u64
    }
}

/// Finds the bones called `names` below the native Transform at `native`, or below the nearest of
/// its ancestors that has them all.
///
/// A name that is also in `optional` can be missing, and the last one counts if there are several.
/// Any other name must be there exactly once. `debug` gets a line for each step of the search.
pub fn map_bones(
    root: &dyn MemoryAccess,
    native: u64,
    names: &[&str],
    optional: &[&str],
    debug: impl Fn(&str),
) -> Option<BoneHierarchy> {
    let hierarchy = read_plausible_pointer(root, native + 0x28)?;
    let root_index = read_i32(root, native + 0x30).ok()?;
    let header = root.read_exact(hierarchy + 0x10, 0x28).ok()?;
    let count = i32::from_le_bytes(header[..4].try_into().unwrap());
    let transforms = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let parents_address = u64::from_le_bytes(header[16..24].try_into().unwrap());
    let pointers = u64::from_le_bytes(header[32..40].try_into().unwrap());
    debug(&format!(
        "native={native:x} hierarchy={hierarchy:x} root={root_index} count={count} transforms={transforms:x} parents={parents_address:x} pointers={pointers:x}"
    ));
    if count <= 0 || count > MAX_TRANSFORMS as i32 || root_index < 0 || root_index >= count {
        return None;
    }
    let parents = read_parents(root, parents_address, count as usize)?;
    let pointer_bytes = root
        .read_exact(pointers, count as usize * POINTER_SIZE)
        .ok()?;
    let pointers: Vec<u64> = pointer_bytes
        .as_chunks::<POINTER_SIZE>()
        .0
        .iter()
        .map(|bytes| u64::from_le_bytes(*bytes))
        .collect();
    if pointers[root_index as usize] != native {
        return None;
    }
    let is_optional = |bone: usize| optional.contains(&names[bone]);
    let mut candidate = root_index;
    for _ in 0..MAX_ROOT_CANDIDATES {
        let mut bones = vec![-1i32; names.len()];
        let mut ambiguous = false;
        for index in 0..count {
            if !is_descendant(&parents, index, candidate) {
                continue;
            }
            let native = pointers[index as usize];
            if native == 0 {
                continue;
            }
            let Ok(object) = read_u64(root, native + 0x20) else {
                continue;
            };
            let Ok(name) = read_u64(root, object + 0x50) else {
                continue;
            };
            let Ok(bytes) = root.read_exact(name, BONE_NAME_SIZE) else {
                continue;
            };
            let length = bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(bytes.len());
            let Ok(name) = std::str::from_utf8(&bytes[..length]) else {
                continue;
            };
            if let Some(bone) = names.iter().position(|wanted| *wanted == name) {
                if bones[bone] >= 0 && !is_optional(bone) {
                    ambiguous = true;
                    break;
                }
                bones[bone] = index;
            }
        }
        debug(&format!(
            "hierarchy={hierarchy:x} candidate={candidate} ambiguous={ambiguous} joints={bones:?}"
        ));
        if !ambiguous
            && bones
                .iter()
                .enumerate()
                .all(|(bone, index)| *index >= 0 || is_optional(bone))
        {
            let mut first = count;
            for &index in &bones {
                let mut index = index;
                for _ in 0..MAX_TRANSFORM_DEPTH {
                    if index < 0 {
                        break;
                    }
                    if index >= count {
                        return None;
                    }
                    first = first.min(index);
                    index = parents[index as usize];
                }
            }
            return Some(BoneHierarchy {
                address: hierarchy,
                transforms,
                parents: parents_address,
                first: first as usize,
                bones,
            });
        }
        candidate = parents[candidate as usize];
        if candidate < 0 || candidate >= count {
            break;
        }
    }
    None
}

/// Reads the world position of each bone, in the order of its names. The inner `None` is for an
/// optional bone that is missing. If any other cannot be read, there are no positions at all.
pub fn sample_bones(
    root: &dyn MemoryAccess,
    hierarchy: &BoneHierarchy,
) -> Option<Vec<Option<[f32; 3]>>> {
    let first = hierarchy.first;
    let last = usize::try_from(hierarchy.bones.iter().copied().max()?).ok()?;
    let count = last.checked_sub(first)? + 1;
    if count > MAX_TRANSFORMS {
        return None;
    }
    let transforms = root
        .read_exact(hierarchy.transform_address(first), count * TRS_SIZE)
        .ok()?;
    let parents = read_parents(root, hierarchy.parents + first as u64 * 4, count)?;
    hierarchy
        .bones
        .iter()
        .map(|&index| match usize::try_from(index) {
            Ok(index) => world_position(&transforms, &parents, first, index).map(Some),
            Err(_) => Some(None),
        })
        .collect()
}

fn read_parents(root: &dyn MemoryAccess, address: u64, count: usize) -> Option<Vec<i32>> {
    let bytes = root.read_exact(address, count * 4).ok()?;
    Some(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| i32::from_le_bytes(*bytes))
            .collect(),
    )
}

fn is_descendant(parents: &[i32], mut index: i32, ancestor: i32) -> bool {
    for _ in 0..MAX_TRANSFORM_DEPTH {
        if index == ancestor {
            return true;
        }
        if index < 0 || index as usize >= parents.len() {
            return false;
        }
        index = parents[index as usize];
    }
    false
}

/// Applies the local transforms from the one at `index` up to its root. `transforms` and `parents`
/// start at the transform `first`.
fn world_position(
    transforms: &[u8],
    parents: &[i32],
    first: usize,
    index: usize,
) -> Option<[f32; 3]> {
    let local = index.checked_sub(first)?;
    let float = |index: usize, offset: usize| {
        let at = index * TRS_SIZE + offset;
        f32::from_le_bytes(transforms[at..at + 4].try_into().unwrap())
    };
    let mut value = [float(local, 0), float(local, 4), float(local, 8)];
    let mut parent = parents[local];
    for _ in 0..MAX_TRANSFORM_DEPTH {
        if parent == -1 {
            return value.iter().all(|value| value.is_finite()).then_some(value);
        }
        if parent < 0 || (parent as usize) < first || parent as usize >= first + parents.len() {
            return None;
        }
        let index = parent as usize - first;
        let x = value[0] * float(index, 28);
        let y = value[1] * float(index, 32);
        let z = value[2] * float(index, 36);
        let q = [
            float(index, 12),
            float(index, 16),
            float(index, 20),
            float(index, 24),
        ];
        let t = [
            2.0 * (q[1] * z - q[2] * y),
            2.0 * (q[2] * x - q[0] * z),
            2.0 * (q[0] * y - q[1] * x),
        ];
        value = [
            float(index, 0) + x + q[3] * t[0] + q[1] * t[2] - q[2] * t[1],
            float(index, 4) + y + q[3] * t[1] + q[2] * t[0] - q[0] * t[2],
            float(index, 8) + z + q[3] * t[2] + q[0] * t[1] - q[1] * t[0],
        ];
        parent = parents[index];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roots::{ModuleInfo, Region, RootInfo};
    use makingrest_wbcore::TypedFailure;

    const BASE: u64 = 0x1000_0000;
    const HIERARCHY: u64 = BASE + 0x100;
    const TRANSFORMS: u64 = BASE + 0x200;
    const PARENTS: u64 = BASE + 0x800;
    const POINTERS: u64 = BASE + 0x900;
    const CLASSES: u64 = BASE + 0x4000;
    const OBJECTS: u64 = BASE + 0x8000;

    struct Memory(Vec<u8>);

    impl Memory {
        fn new() -> Self {
            Self(vec![0; 0x10000])
        }

        fn put(&mut self, address: u64, bytes: &[u8]) {
            let at = (address - BASE) as usize;
            self.0[at..at + bytes.len()].copy_from_slice(bytes);
        }

        fn pointer(&mut self, address: u64, value: u64) {
            self.put(address, &value.to_le_bytes());
        }

        fn floats(&mut self, address: u64, values: &[f32]) {
            for (index, value) in values.iter().enumerate() {
                self.put(address + index as u64 * 4, &value.to_le_bytes());
            }
        }

        fn native(index: usize) -> u64 {
            BASE + 0x1000 + index as u64 * 0x100
        }

        /// A hierarchy of transforms with these names and parents, each moved by 1 along x.
        fn hierarchy(nodes: &[(&str, i32)]) -> Self {
            let mut memory = Self::new();
            memory.put(HIERARCHY + 0x10, &(nodes.len() as i32).to_le_bytes());
            memory.pointer(HIERARCHY + 0x18, TRANSFORMS);
            memory.pointer(HIERARCHY + 0x20, PARENTS);
            memory.pointer(HIERARCHY + 0x30, POINTERS);
            for (index, (name, parent)) in nodes.iter().enumerate() {
                let native = Self::native(index);
                let at = index as u64;
                memory.pointer(POINTERS + at * 8, native);
                memory.put(PARENTS + at * 4, &parent.to_le_bytes());
                memory.pointer(native + 0x20, native + 0x40);
                memory.pointer(native + 0x28, HIERARCHY);
                memory.put(native + 0x30, &(index as i32).to_le_bytes());
                memory.pointer(native + 0x90, native + 0xa0);
                memory.put(native + 0xa0, name.as_bytes());
                memory.floats(
                    TRANSFORMS + at * 48,
                    &[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                );
            }
            memory
        }

        /// Makes `object` an instance of the class in `slot`, with these fields.
        fn declare(&mut self, slot: u64, object: u64, name: &str, fields: &[u32]) {
            let class = CLASSES + slot * 0x400;
            self.pointer(object, class);
            self.pointer(class + 0x10, class + 0x200);
            self.put(class + 0x200, name.as_bytes());
            self.pointer(class + 0x80, class + 0x240);
            self.put(class + 0x11a, &(fields.len() as u16).to_le_bytes());
            for (index, offset) in fields.iter().enumerate() {
                let field = class + 0x240 + index as u64 * 0x28;
                self.pointer(field + 0x10, class);
                self.put(field + 0x18, &offset.to_le_bytes());
            }
        }
    }

    impl MemoryAccess for Memory {
        fn info(&self) -> RootInfo {
            RootInfo {
                kind: "fake".into(),
                pid: None,
                writable: false,
                detail: None,
            }
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(vec![])
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok(vec![])
        }

        fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
            let bytes = address
                .checked_sub(BASE)
                .and_then(|at| self.0.get(at as usize..))
                .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
            Ok(bytes[..len.min(bytes.len())].to_vec())
        }

        fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
            Err(TypedFailure::write_failed(address, "read only"))
        }
    }

    fn map(memory: &Memory, index: usize) -> Option<BoneHierarchy> {
        map_bones(
            memory,
            Memory::native(index),
            &["hip", "tip", "head"],
            &["tip"],
            |_| {},
        )
    }

    #[test]
    fn plausible_pointers_are_aligned_user_addresses() {
        assert!(plausible_pointer(0x1_0000));
        for pointer in [0, 0xfff8, 0x1_0004, 0x7fff_ffff_0000, u64::MAX] {
            assert!(!plausible_pointer(pointer), "{pointer:x}");
        }
    }

    #[test]
    fn field_offsets_are_sorted_and_include_those_of_parents() {
        let mut memory = Memory::new();
        memory.declare(0, OBJECTS, "child", &[0x30, 0x8, 0x24, 0x2000]);
        memory.declare(1, OBJECTS + 0x100, "parent", &[0x18, 0x30]);
        memory.pointer(CLASSES + 0x58, CLASSES + 0x400);
        assert_eq!(
            declared_field_offsets(&memory, CLASSES),
            Some(vec![0x18, 0x30])
        );
    }

    #[test]
    fn the_terminal_gets_references_nearest_first_without_the_excluded() {
        let mut memory = Memory::new();
        let object = |index: u64| OBJECTS + index * 0x100;
        memory.declare(0, object(0), "start", &[0x18, 0x20, 0x28]);
        memory.declare(1, object(1), "node", &[0x18]);
        for index in 2..5 {
            memory.pointer(object(index), CLASSES + 0x400);
        }
        memory.pointer(object(0) + 0x18, object(1));
        memory.pointer(object(0) + 0x20, object(2));
        memory.pointer(object(0) + 0x28, object(3));
        memory.pointer(object(1) + 0x18, object(4));

        let mut seen = Vec::new();
        let found = find_reference(&memory, object(0), [object(2)], |object, offsets| {
            assert_eq!(offsets, [0x18]);
            seen.push(object);
            None::<()>
        });
        assert!(found.is_none());
        assert_eq!(seen, [object(1), object(3), object(4)]);
        let found = find_reference(&memory, object(0), [], |object, _| Some(object));
        assert_eq!(found, Some(object(1)));
    }

    #[test]
    fn bones_are_in_the_order_of_their_names() {
        let memory = Memory::hierarchy(&[("root", -1), ("head", 0), ("hip", 0), ("tip", 1)]);
        let found = map(&memory, 0).unwrap();
        assert_eq!((found.first, found.bones), (0, vec![2, 3, 1]));
    }

    #[test]
    fn bones_are_looked_for_below_ancestors_too() {
        let memory = Memory::hierarchy(&[("root", -1), ("hip", 0), ("head", 0), ("mesh", 0)]);
        assert_eq!(map(&memory, 3).unwrap().bones, [1, -1, 2]);
    }

    #[test]
    fn only_optional_bones_can_be_missing_or_repeated() {
        let memory = Memory::hierarchy(&[("hip", -1), ("tip", 0), ("tip", 0), ("head", 0)]);
        assert_eq!(map(&memory, 0).unwrap().bones, [0, 2, 3]);
        let memory = Memory::hierarchy(&[("hip", -1), ("head", 0), ("head", 0)]);
        assert!(map(&memory, 0).is_none());
        let memory = Memory::hierarchy(&[("hip", -1), ("tip", 0)]);
        assert!(map(&memory, 0).is_none());
    }

    #[test]
    fn world_positions_apply_the_scale_rotation_and_translation_of_parents() {
        let mut memory = Memory::hierarchy(&[("hip", -1), ("head", 0)]);
        // Twice the size, and turned by 90 degrees around z.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        memory.floats(
            TRANSFORMS,
            &[10.0, 20.0, 30.0, 0.0, 0.0, half, half, 2.0, 2.0, 2.0],
        );
        let hierarchy = map(&memory, 0).unwrap();
        let points = sample_bones(&memory, &hierarchy).unwrap();
        assert_eq!(points[0], Some([10.0, 20.0, 30.0]));
        assert_eq!(points[1], None);
        for (value, wanted) in points[2].unwrap().into_iter().zip([10.0, 22.0, 30.0]) {
            assert!((value - wanted).abs() < 1e-4, "{value} {wanted}");
        }

        memory.floats(TRANSFORMS, &[f32::NAN]);
        assert!(sample_bones(&memory, &hierarchy).is_none());
    }
}
