//! What tells one managed object from another that is at the same address later.
//!
//! The class alone does not, as the memory of a freed object is often used again for one of the same
//! class. An object that inherits `UnityEngine.Object` also has the address of its native object,
//! which has an instance ID.

use super::managed::cached_pointer_offset;
use super::{INSTANCE_ID, invalid_class, managed_class, plausible_pointer, unity_bytes};
use super::{behaviour::find_base, unity_pointer};
use crate::roots::MemoryAccess;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::collections::HashMap;

fn hex<S: Serializer>(address: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("0x{address:x}"))
}

/// The native object of a managed one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct NativeIdentity {
    #[serde(serialize_with = "hex")]
    pub address: u64,
    pub instance_id: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Lifetime {
    #[serde(serialize_with = "hex")]
    pub class: u64,
    /// `None` if the class does not inherit `UnityEngine.Object`. Another object of the same class
    /// at the same address is then not noticed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeIdentity>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Presence {
    Live(Lifetime),
    /// The managed object is there, but Unity has destroyed its native one or not made it yet.
    NativeNull,
    /// The class, the native object or what leads to it could not be read or is not valid.
    Unreadable(Value),
}

/// Reads the lifetime of objects. Where a class has the native pointer is only looked up once.
pub struct LifetimeReader<'a> {
    root: &'a dyn MemoryAccess,
    pointers: HashMap<u64, Option<u64>>,
}

impl<'a> LifetimeReader<'a> {
    pub fn new(root: &'a dyn MemoryAccess) -> Self {
        Self {
            root,
            pointers: HashMap::new(),
        }
    }

    pub fn read(&mut self, object: u64) -> Presence {
        match self.lifetime(object) {
            Ok(Some(lifetime)) => Presence::Live(lifetime),
            Ok(None) => Presence::NativeNull,
            Err(error) => Presence::Unreadable(error),
        }
    }

    fn lifetime(&mut self, object: u64) -> Result<Option<Lifetime>, Value> {
        const STAGE: &str = "native_object";
        let class = managed_class(self.root, object)?;
        let Some(offset) = self.pointer_offset(class)? else {
            return Ok(Some(Lifetime {
                class,
                native: None,
            }));
        };
        let address = unity_pointer(self.root, object, offset, STAGE)?;
        if address == 0 {
            return Ok(None);
        }
        if !plausible_pointer(address) {
            let message = "the native pointer is not an aligned user-space address";
            return Err(invalid_class(STAGE, address, message));
        }
        let id = unity_bytes(self.root, address, INSTANCE_ID, 4, "instance_id")?;
        Ok(Some(Lifetime {
            class,
            native: Some(NativeIdentity {
                address,
                instance_id: i32::from_le_bytes(id.try_into().unwrap()),
            }),
        }))
    }

    /// Where objects of `class` have their native pointer, or `None` if they have none.
    fn pointer_offset(&mut self, class: u64) -> Result<Option<u64>, Value> {
        if let Some(known) = self.pointers.get(&class) {
            return Ok(*known);
        }
        let offset = find_base(self.root, class, "Object", "unity_object_class")?
            .map(|base| cached_pointer_offset(self.root, base))
            .transpose()?;
        self.pointers.insert(class, offset);
        Ok(offset)
    }
}
