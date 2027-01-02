//! Reads one entry of a flat entity array by its index and serial, by an explicit layout.
//!
//! An index is used again once its entity is gone, and only the serial tells the two apart. So the
//! serial is checked before the value is read, and again after it.

use crate::roots::{MemoryAccess, module_rva};
use crate::unreal_object::{Address, Offset};
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize, Serializer};

/// The most bytes that the value of an entity can have.
pub const MAX_INDEXED_VALUE: u64 = 1 << 20;

const SERIAL_SIZE: u64 = 4;

/// Where a module has an array of entities. Made by [`IndexedLayout::parse`], which checks it, so
/// that a wrong one is refused before anything is read.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexedLayout {
    /// Where the first entry is, not a pointer to it.
    array_rva: Offset,
    module: String,
    stride: Offset,
    max_entities: u32,
    /// Where an entry has its `u32` serial. 0 is a free entry.
    serial_offset: Offset,
    value_offset: Offset,
    value_len: Offset,
}

impl IndexedLayout {
    pub fn parse(text: &str) -> WbResult<Self> {
        let layout: Self = serde_json::from_str(text)
            .map_err(|e| bad_layout(format!("it does not parse: {e}")))?;
        layout.check().map_err(bad_layout)?;
        Ok(layout)
    }

    fn check(&self) -> Result<(), String> {
        if self.module.trim().is_empty() {
            return Err("`module` cannot be empty".into());
        }
        if self.stride.0 == 0 || self.max_entities == 0 {
            return Err("`stride` and `max_entities` cannot be 0".into());
        }
        if !(1..=MAX_INDEXED_VALUE).contains(&self.value_len.0) {
            return Err(format!(
                "value_len is {}, not 1 to {MAX_INDEXED_VALUE}",
                self.value_len.0
            ));
        }
        for (name, offset, len) in [
            ("serial", self.serial_offset.0, SERIAL_SIZE),
            ("value", self.value_offset.0, self.value_len.0),
        ] {
            let end = offset.checked_add(len);
            if end.is_none_or(|end| end > self.stride.0) {
                return Err(format!(
                    "the {len} bytes of the {name} at 0x{offset:x} are not inside the stride of 0x{:x}",
                    self.stride.0
                ));
            }
        }
        Ok(())
    }

    /// The RVA of an entry. Its end is known not to overflow either.
    fn entry_rva(&self, index: u32) -> WbResult<u64> {
        if index >= self.max_entities {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "the index {index} is not below the {} entities of the layout",
                    self.max_entities
                ),
                "pass an --index below `max_entities`",
            ));
        }
        u64::from(index)
            .checked_mul(self.stride.0)
            .and_then(|offset| self.array_rva.0.checked_add(offset))
            .filter(|rva| rva.checked_add(self.stride.0).is_some())
            .ok_or_else(|| overflow(index))
    }

    /// Refuses an index and serial that no entity can have. This needs no target.
    pub fn check_entity(&self, index: u32, serial: u32) -> WbResult<()> {
        if serial == 0 {
            return Err(TypedFailure::invalid_argument(
                "the serial 0 is that of a free entry",
                "pass the --serial that the entity had when its index was found",
            ));
        }
        self.entry_rva(index).map(|_| ())
    }
}

fn bad_layout(message: String) -> TypedFailure {
    TypedFailure::new(
        "IndexedLayoutInvalid",
        format!("the indexed entity layout is not valid: {message}"),
        "correct the layout file; nothing was read from the target",
    )
}

fn overflow(index: u32) -> TypedFailure {
    TypedFailure::invalid_argument(
        format!("the address of the entity {index} overflows"),
        "check `array_rva` and `stride` of the layout",
    )
}

/// The failure for a minidump, which has no live entities.
pub fn indexed_minidump_unsupported() -> TypedFailure {
    TypedFailure::new(
        "IndexedMinidumpUnsupported",
        "indexed entities are not read from a minidump",
        "read the running target with --root process or --root dma",
    )
}

/// One entity, whose serial was the same before and after its bytes were read.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexedEntity {
    pub index: u32,
    pub serial: u32,
    /// Where its entry starts.
    pub address: Address,
    /// Its value, which reports have in hexadecimal.
    #[serde(serialize_with = "hex_bytes")]
    pub bytes: Vec<u8>,
}

fn hex_bytes<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex(bytes))
}

/// Reads the entity that has this index and serial. It is `StaleSerial` if the entry is free or has
/// another entity, and `TornRead` if that happened while the value was read.
pub fn resolve_indexed(
    root: &dyn MemoryAccess,
    layout: &IndexedLayout,
    index: u32,
    serial: u32,
) -> WbResult<IndexedEntity> {
    layout.check_entity(index, serial)?;
    if root.info().kind == "minidump" {
        return Err(indexed_minidump_unsupported());
    }
    let rva = layout.entry_rva(index)?;
    let address = module_rva(&root.modules()?, &layout.module, rva)?;
    // With the end of the entry, every address in it is known to exist.
    address
        .checked_add(layout.stride.0)
        .ok_or_else(|| overflow(index))?;

    let serial_at = address + layout.serial_offset.0;
    let found = read_serial(root, serial_at)?;
    if found == 0 || found != serial {
        let now = match found {
            0 => "is free".into(),
            _ => format!("has the serial {found}"),
        };
        return Err(TypedFailure::new(
            "StaleSerial",
            format!("the entry {index} at 0x{address:x} {now}, not the serial {serial}"),
            "the entity is gone; find the live one and its serial again",
        ));
    }
    // These are requests of their own, as the order within a batch is not certain.
    let bytes = read_value(
        root,
        address + layout.value_offset.0,
        layout.value_len.0 as usize,
    )?;
    let after = read_serial(root, serial_at)?;
    if after != serial {
        return Err(TypedFailure::new(
            "TornRead",
            format!(
                "the serial of the entry {index} at 0x{address:x} went from {serial} to {after} while its value was read"
            ),
            "the entity was replaced; find the live one and its serial again",
        ));
    }
    Ok(IndexedEntity {
        index,
        serial,
        address: Address(address),
        bytes,
    })
}

fn read_serial(root: &dyn MemoryAccess, at: u64) -> WbResult<u32> {
    let bytes = root.read_exact(at, SERIAL_SIZE as usize)?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn read_value(root: &dyn MemoryAccess, at: u64, len: usize) -> WbResult<Vec<u8>> {
    let most = root.max_read().max(1);
    let mut bytes = Vec::with_capacity(len);
    while bytes.len() < len {
        let size = most.min(len - bytes.len());
        bytes.extend(root.read_exact(at + bytes.len() as u64, size)?);
    }
    Ok(bytes)
}
