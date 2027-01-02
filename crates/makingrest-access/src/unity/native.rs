//! What the states of native objects share: how a managed object leads to its native one, how the
//! code of UnityPlayer.dll leads to its globals, and how an instance ID leads to the object that has
//! it.
//!
//! Nothing here knows a version of Unity but for what 6000.0 and 6000.3 have in common. Code is only
//! followed if it is exactly what the caller knows.

use super::behaviour::find_base;
use super::managed::cached_pointer_offset;
use super::{
    INSTANCE_ID, USER_SPACE, active_error, managed_handle, managed_object, plausible_pointer,
    staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Where the virtual table of any native object has `GetTypeVirtualInternal`, which returns the
/// `RTTI` of its class, and where that has the persistent type ID that
/// `TypeManager::RegisterType` gives it.
const GET_TYPE: u64 = 0x40;
const TYPE_ID: u64 = 0x28;
/// The most buckets that are looked at for one key.
const MAX_PROBES: u32 = 128;
/// A bucket of a `core::hash_map`: the hash (u32), or one of the next two, the key (i32) at 8, and the
/// pointer at 16.
pub(super) const BUCKET: usize = 0x18;
pub(super) const EMPTY: u32 = u32::MAX;
pub(super) const DELETED: u32 = u32::MAX - 1;

/// Parts of the code of a function, each with its offset there.
pub(super) type Code = &'static [(usize, &'static [u8])];

/// The class of native objects whose state is read, and how the errors call it.
pub(super) struct Subject {
    pub(super) name: &'static str,
    pub(super) class_stage: &'static str,
    pub(super) native_stage: &'static str,
    /// The codes of the errors.
    pub(super) null: &'static str,
    pub(super) invalid: &'static str,
    pub(super) unsupported: &'static str,
}

/// What an object that Unity has for an instance ID has to be, and how the errors call it.
pub(super) struct Kind {
    pub(super) name: &'static str,
    pub(super) class: &'static str,
    /// The persistent type IDs of the native class and of those that inherit from it.
    pub(super) types: &'static [u32],
    pub(super) stage: &'static str,
    pub(super) type_stage: &'static str,
    pub(super) missing: &'static str,
    pub(super) mismatch: &'static str,
}

/// How a native object that is known by its instance ID is reported.
pub(super) fn identity(native: u64, id: i32) -> Value {
    json!({"address": format!("0x{native:x}"), "instance_id": id})
}

/// Whether the function at `address` has all of this code.
pub(super) fn has_code(
    root: &dyn MemoryAccess,
    address: u64,
    code: Code,
    stage: &'static str,
) -> Result<bool, Value> {
    let start = code.iter().map(|(at, _)| *at).min().unwrap_or(0);
    let end = code.iter().map(|(at, part)| at + part.len()).max();
    let size = end.unwrap_or(0) - start;
    let bytes = unity_bytes(root, address, start as u64, size, stage)?;
    let same = |(at, part): &(usize, &[u8])| bytes[at - start..].starts_with(part);
    Ok(code.iter().all(same))
}

pub(super) fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

pub(super) fn int(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

impl Subject {
    /// The native object of the managed one at `object`, whose class is at `class`. `listed` is the
    /// native component that led to it, if one did. Both have to lead to each other, as what is at
    /// the address of a destroyed one can be another by now.
    pub(super) fn native(
        &self,
        root: &dyn MemoryAccess,
        object: u64,
        class: u64,
        listed: Option<u64>,
    ) -> Result<u64, Value> {
        let stage = self.native_stage;
        let Some(base) = find_base(root, class, "Object", self.class_stage)? else {
            let message = "the class does not inherit UnityEngine.Object";
            return Err(self.invalid(self.class_stage, class, message));
        };
        let at = object.saturating_add(cached_pointer_offset(root, base)?);
        let native = unity_pointer(root, at, 0, stage)?;
        if native == 0 {
            let message = format!("the native {} is destroyed or not made yet", self.name);
            return Err(active_error(stage, at, self.null, message));
        }
        if !plausible_pointer(native) {
            let message = "the native pointer is not an aligned user-space address";
            return Err(self.invalid(stage, at, message));
        }
        let linked = match listed {
            Some(listed) => listed == native,
            None => managed_object(root, managed_handle(root, native)?)? == Some(object),
        };
        if !linked {
            let message = "the native object belongs to another managed object";
            return Err(self.invalid(stage, native, message));
        }
        Ok(native)
    }

    /// The native object of the managed one at `object`, as [`Self::native`] has it.
    pub(super) fn native_of(&self, root: &dyn MemoryAccess, object: u64) -> Result<u64, Value> {
        let class = unity_pointer(root, object, 0, self.class_stage)?;
        if !plausible_pointer(class) {
            let message = "the class is not at an aligned user-space address";
            return Err(self.invalid(self.class_stage, object, message));
        }
        self.native(root, object, class, None)
    }

    /// The managed object of a native one, which has to lead back to it. Unity only makes one for an
    /// object that a script uses, and can collect it again.
    pub(super) fn managed_of(
        &self,
        root: &dyn MemoryAccess,
        native: u64,
    ) -> Result<Option<u64>, Value> {
        let object = managed_object(root, managed_handle(root, native)?)?;
        let Some(object) = object.filter(|object| *object != 0) else {
            return Ok(None);
        };
        if !plausible_pointer(object) {
            let message = "the managed object is not at an aligned user-space address";
            return Err(self.invalid(self.native_stage, native, message));
        }
        if self.native_of(root, object)? != native {
            let message = "the managed object belongs to another native object";
            return Err(self.invalid(self.native_stage, native, message));
        }
        Ok(Some(object))
    }

    /// Whether the class of a native object has this persistent type ID.
    pub(super) fn check_type(
        &self,
        root: &dyn MemoryAccess,
        native: u64,
        wanted: u32,
        stage: &'static str,
    ) -> Result<(), Value> {
        let id = self.type_id(root, native, stage)?;
        if id != wanted {
            let message = format!("the native object is no {}", self.name);
            let mut error = self.invalid(stage, native, &message);
            error["type_id"] = json!(id);
            return Err(error);
        }
        Ok(())
    }

    /// The address of the code that the virtual table of `native` has at `slot`.
    pub(super) fn virtual_method(
        &self,
        root: &dyn MemoryAccess,
        native: u64,
        slot: u64,
        stage: &'static str,
    ) -> Result<u64, Value> {
        let table = unity_pointer(root, native, 0, stage)?;
        if !plausible_pointer(table) {
            let message = "the virtual table is not at an aligned user-space address";
            return Err(self.invalid(stage, native, message));
        }
        let method = unity_pointer(root, table, slot, stage)?;
        if !USER_SPACE.contains(&method) {
            let message = "the virtual method is not at a user-space address";
            return Err(self.invalid(stage, table + slot, message));
        }
        Ok(method)
    }

    /// Where the instruction at `code` leads that has its distance (i32) to that after `before`. It
    /// and what follows it have to be exactly this.
    pub(super) fn relative(
        &self,
        root: &dyn MemoryAccess,
        code: u64,
        before: &[u8],
        after: &[u8],
        stage: &'static str,
    ) -> Result<u64, Value> {
        let end = before.len() + 4;
        let bytes = unity_bytes(root, code, 0, end + after.len(), stage)?;
        if !bytes.starts_with(before) || bytes[end..] != *after {
            let message = "the code is not that of a known version of Unity";
            return Err(self.unsupported(stage, code, message));
        }
        let distance = i32::from_le_bytes(bytes[before.len()..end].try_into().unwrap());
        let target = (code + end as u64).wrapping_add_signed(distance.into());
        if !USER_SPACE.contains(&target) {
            let message = "the code does not lead to a user-space address";
            return Err(self.invalid(stage, code, message));
        }
        Ok(target)
    }

    /// The object that the global pointer at `address` has.
    pub(super) fn global(
        &self,
        root: &dyn MemoryAccess,
        address: u64,
        stage: &'static str,
    ) -> Result<u64, Value> {
        let object = unity_pointer(root, address, 0, stage)?;
        if !plausible_pointer(object) {
            let message = "the global pointer is not an aligned user-space address";
            return Err(self.invalid(stage, address, message));
        }
        Ok(object)
    }

    /// Returns the object that Unity has for an instance ID if it has that ID itself and is of this
    /// kind. `tables` are the virtual tables that are known to be those of one.
    pub(super) fn check_object(
        &self,
        root: &dyn MemoryAccess,
        id: i32,
        native: Option<u64>,
        kind: &Kind,
        tables: &mut HashSet<u64>,
    ) -> Result<u64, Value> {
        let name = kind.name;
        let failed = |address, code, message: String| {
            let mut error = active_error(kind.stage, address, code, message);
            error["instance_id"] = json!(id);
            error
        };
        let with_id = |mut error: Value| {
            error["instance_id"] = json!(id);
            error
        };
        let Some(native) = native else {
            // Unity would look for it in its files, which also finds nothing for a destroyed one.
            let message = format!("the {name} is destroyed or not loaded");
            return Err(failed(0, kind.missing, message));
        };
        if !plausible_pointer(native) {
            let message = format!("the {name} is not at an aligned user-space address");
            return Err(with_id(self.invalid(kind.stage, native, &message)));
        }
        let own = unity_bytes(root, native, INSTANCE_ID, 4, kind.stage).map_err(with_id)?;
        if own != id.to_le_bytes() {
            let message = format!("the object has another instance ID than the {name}");
            return Err(failed(native, kind.mismatch, message));
        }
        let table = unity_pointer(root, native, 0, kind.type_stage).map_err(with_id)?;
        if tables.contains(&table) {
            return Ok(native);
        }
        let found = self
            .type_id(root, native, kind.type_stage)
            .map_err(with_id)?;
        if !kind.types.contains(&found) {
            let message = format!("the object is no {}", kind.class);
            let mut error = failed(native, kind.mismatch, message);
            error["type_id"] = json!(found);
            return Err(error);
        }
        tables.insert(table);
        Ok(native)
    }

    /// The persistent type ID of the class of a native object.
    pub(super) fn type_id(
        &self,
        root: &dyn MemoryAccess,
        native: u64,
        stage: &'static str,
    ) -> Result<u32, Value> {
        let class = self.type_info(root, native, stage)?;
        let id = unity_bytes(root, class, TYPE_ID, 4, stage)?;
        Ok(u32::from_le_bytes(id.try_into().unwrap()))
    }

    /// Where the `RTTI` of the class of a native object is.
    pub(super) fn type_info(
        &self,
        root: &dyn MemoryAccess,
        native: u64,
        stage: &'static str,
    ) -> Result<u64, Value> {
        let getter = self.virtual_method(root, native, GET_TYPE, stage)?;
        // lea rax, [rip + distance]; ret
        self.relative(root, getter, &[0x48, 0x8d, 0x05], &[0xc3], stage)
    }

    /// The objects that the `core::hash_map` at `map` has for these instance IDs. Those that it does
    /// not have are left out.
    pub(super) fn find_objects(
        &self,
        root: &dyn MemoryAccess,
        map: u64,
        ids: impl Iterator<Item = i32>,
        stage: &'static str,
    ) -> Result<HashMap<i32, u64>, Value> {
        let keys = ids.map(|id| (id, (id as u32).wrapping_mul(0x9e37_79b1)));
        self.find_keys(root, map, keys, "map of instance IDs", stage)
    }

    /// Where the `core::hash_map` at `map` has its buckets, and the mask of a position in them, which
    /// is 8 for each. `name` is how the errors call the map.
    pub(super) fn map_buckets(
        &self,
        root: &dyn MemoryAccess,
        map: u64,
        name: &str,
        stage: &'static str,
    ) -> Result<(u64, u32), Value> {
        let header = unity_bytes(root, map, 0, 12, stage)?;
        let buckets = u64::from_le_bytes(header[..8].try_into().unwrap());
        let mask = u32::from_le_bytes(header[8..].try_into().unwrap());
        if !plausible_pointer(buckets) || mask % 8 != 0 || !(mask / 8 + 1).is_power_of_two() {
            return Err(self.invalid(stage, map, &format!("the {name} is invalid")));
        }
        Ok((buckets, mask))
    }

    /// The pointers that the `core::hash_map` at `map` has for these keys, each with its hash. Those
    /// that it does not have are left out.
    pub(super) fn find_keys(
        &self,
        root: &dyn MemoryAccess,
        map: u64,
        keys: impl Iterator<Item = (i32, u32)>,
        name: &str,
        stage: &'static str,
    ) -> Result<HashMap<i32, u64>, Value> {
        struct Probe {
            id: i32,
            hash: u32,
            /// 8 for each bucket, as is the mask.
            at: u32,
        }
        let (buckets, mask) = self.map_buckets(root, map, name, stage)?;
        let mut probes: Vec<_> = keys
            .map(|(id, hash)| Probe {
                id,
                hash: hash & !3,
                at: hash & mask,
            })
            .collect();
        let mut found = HashMap::new();
        for step in 1..=MAX_PROBES {
            let reads: Vec<_> = probes
                .iter()
                .map(|probe| (buckets + u64::from(probe.at) * 3, BUCKET))
                .collect();
            let read = root
                .read_batch(&reads)
                .map_err(|error| staged_error(stage, buckets, error))?;
            let mut rest = Vec::new();
            for (mut probe, bucket) in probes.into_iter().zip(read) {
                let hash = u32::from_le_bytes(bucket[..4].try_into().unwrap());
                if hash == probe.hash && bucket[8..12] == probe.id.to_le_bytes() {
                    let object = u64::from_le_bytes(bucket[16..].try_into().unwrap());
                    found.insert(probe.id, object);
                } else if hash != EMPTY {
                    probe.at = probe.at.wrapping_add(step * 8) & mask;
                    rest.push(probe);
                }
            }
            if rest.is_empty() {
                return Ok(found);
            }
            probes = rest;
        }
        let message = format!("the {name} has no end to a search");
        Err(self.invalid(stage, map, &message))
    }

    pub(super) fn unsupported(&self, stage: &str, address: u64, message: &str) -> Value {
        active_error(stage, address, self.unsupported, message.into())
    }

    pub(super) fn invalid(&self, stage: &str, address: u64, message: &str) -> Value {
        active_error(stage, address, self.invalid, message.into())
    }
}
