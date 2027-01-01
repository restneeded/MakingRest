//! What tells one managed object from another that is at the same address later.
//!
//! The class alone does not, as the memory of a freed object is often used again for one of the same
//! class. An object that inherits `UnityEngine.Object` also has the address of its native object,
//! which has an instance ID. A GameObject or component can also be in a scene, which is unloaded and
//! loaded again while the rest stays the same.

use super::managed::cached_pointer_offset;
use super::{INSTANCE_ID, invalid_class, managed_class, plausible_pointer, unity_bytes};
use super::{behaviour::find_base, scene, unity_pointer};
use crate::managed_snapshot::bridge_failure;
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

/// One generation of a scene. A scene that is loaded again can have the address or the handle of the
/// one before, but not all three stay the same all the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SceneToken {
    #[serde(serialize_with = "hex")]
    pub address: u64,
    pub handle: i32,
    /// As Unity has it: 0 is unloaded, 2 loaded.
    pub loading_state: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Lifetime {
    #[serde(serialize_with = "hex")]
    pub class: u64,
    /// `None` if the class does not inherit `UnityEngine.Object`. Another object of the same class
    /// at the same address is then not noticed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<NativeIdentity>,
    /// The scene of the GameObject that the native object is or belongs to. `None` if it is neither
    /// a GameObject nor a component, or if its scene is not certain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneToken>,
}

impl Lifetime {
    /// Whether this is the same object, in whatever scene.
    pub fn same_object(&self, other: &Self) -> bool {
        (self.class, self.native) == (other.class, other.native)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Presence {
    Live(Lifetime),
    /// The managed object is there, but Unity has destroyed its native one or not made it yet.
    NativeNull,
    /// The class, the native object or what leads to it could not be read or is not valid.
    Unreadable(Value),
}

/// What the native objects of a class are to a GameObject.
#[derive(Clone, Copy)]
enum Kind {
    GameObject,
    Component,
    Other,
}

/// Reads the lifetime of objects. Where a class has the native pointer and what its native objects
/// are is only looked up once.
pub struct LifetimeReader<'a> {
    root: &'a dyn MemoryAccess,
    pointers: HashMap<u64, Option<u64>>,
    kinds: HashMap<u64, Kind>,
    scene_error: Option<Value>,
}

impl<'a> LifetimeReader<'a> {
    pub fn new(root: &'a dyn MemoryAccess) -> Self {
        Self {
            root,
            pointers: HashMap::new(),
            kinds: HashMap::new(),
            scene_error: None,
        }
    }

    /// Why the last lifetime that was read has no scene, if its object should be in one.
    pub fn scene_error(&self) -> Option<&Value> {
        self.scene_error.as_ref()
    }

    /// What the scene at `address` is now, without an object that leads to it.
    pub fn scene_at(&self, address: u64) -> Result<SceneToken, Value> {
        scene::scene_at(self.root, address)
    }

    pub fn read(&mut self, object: u64) -> Presence {
        match self.lifetime(object) {
            Ok(Some(lifetime)) => Presence::Live(lifetime),
            Ok(None) => Presence::NativeNull,
            Err(error) => Presence::Unreadable(error),
        }
    }

    /// The lifetime by the class alone, for an object whose class cannot be followed further.
    pub(crate) fn class_only(&self, object: u64) -> Result<Lifetime, Value> {
        Ok(Lifetime {
            class: managed_class(self.root, object)?,
            native: None,
            scene: None,
        })
    }

    fn lifetime(&mut self, object: u64) -> Result<Option<Lifetime>, Value> {
        const STAGE: &str = "native_object";
        self.scene_error = None;
        let class = managed_class(self.root, object)?;
        let Some(offset) = self.pointer_offset(class)? else {
            return Ok(Some(Lifetime {
                class,
                native: None,
                scene: None,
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
        let scene = match self.scene(class, address) {
            Ok(scene) => scene,
            // That is no error of the scene, and nothing else can be read any more.
            Err(error) if bridge_failure(&error).is_some() => return Err(error),
            Err(error) => {
                self.scene_error = Some(error);
                None
            }
        };
        Ok(Some(Lifetime {
            class,
            native: Some(NativeIdentity {
                address,
                instance_id: i32::from_le_bytes(id.try_into().unwrap()),
            }),
            scene,
        }))
    }

    /// The scene of the native object at `native`, or `None` if its `class` is in none.
    fn scene(&mut self, class: u64, native: u64) -> Result<Option<SceneToken>, Value> {
        match self.kind(class)? {
            Kind::GameObject => scene::object_scene(self.root, native, None).map(Some),
            Kind::Component => scene::component_scene(self.root, native).map(Some),
            Kind::Other => Ok(None),
        }
    }

    fn kind(&mut self, class: u64) -> Result<Kind, Value> {
        if let Some(known) = self.kinds.get(&class) {
            return Ok(*known);
        }
        let is = |name| find_base(self.root, class, name, "scene_class").map(|base| base.is_some());
        let kind = if is("Component")? {
            Kind::Component
        } else if is("GameObject")? {
            Kind::GameObject
        } else {
            Kind::Other
        };
        self.kinds.insert(class, kind);
        Ok(kind)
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
