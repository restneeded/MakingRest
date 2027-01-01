//! Finds the size of the structs in an array from what the live classes say about it.
//!
//! Where an `Il2CppClass` has its sizes differs between Unity versions, and nothing in the target
//! names its version. So a layout is only used if this target shows that it is the right one.

use super::OBJECT_HEADER_SIZE;
use super::unity_bytes;
use super::value::invalid;
use super::value_type::ValueClass;
use crate::roots::MemoryAccess;
use serde_json::Value;

const CODE: &str = "InvalidManagedElementSize";
const LAYOUT_STAGE: &str = "managed_struct_size_layout";

/// The largest struct whose arrays are read.
const MAX_STRUCT_SIZE: u32 = 64 * 1024;

/// Where the 64-bit classes of Unity 2018.1 and later have `instance_size` and `element_size`. In
/// all of them `native_size` comes right after the latter.
const LAYOUTS: [(usize, usize); 6] = [
    (0xe8, 0xf0),
    (0xec, 0xf4),
    (0xf0, 0xf8),
    (0xf4, 0xfc),
    (0xf8, 0x100),
    (0xf8, 0x104),
];
/// The part of a class that has all of these.
const SIZES_OFFSET: usize = 0xe8;
const SIZES_END: usize = 0x10c;

/// The words of a class that can be its sizes.
struct Sizes(Vec<u8>);

impl Sizes {
    fn read(root: &dyn MemoryAccess, class: u64) -> Result<Self, Value> {
        let size = SIZES_END - SIZES_OFFSET;
        unity_bytes(root, class, SIZES_OFFSET as u64, size, LAYOUT_STAGE).map(Self)
    }

    fn at(&self, offset: usize) -> u32 {
        let at = offset - SIZES_OFFSET;
        u32::from_le_bytes(self.0[at..at + 4].try_into().unwrap())
    }
}

/// The distance between the elements of an array of the struct `element`, whose class is `array`.
///
/// `System.Object` and `System.ValueType` have no fields, so their instances are only a header, and
/// the runtime gives every array class a native size of -1. One layout has to agree with all of
/// that. By it, the size of the struct has to be the one that the array class has for its elements.
pub(super) fn struct_stride(
    root: &dyn MemoryAccess,
    element: &ValueClass,
    array: u64,
) -> Result<usize, Value> {
    const HEADER: u32 = OBJECT_HEADER_SIZE as u32;
    let class = element.class();
    let Some(bases) = element.system_bases() else {
        let message = "System.Object is not among the parents of the struct that were read";
        return Err(invalid(LAYOUT_STAGE, class, CODE, message));
    };
    let [object, value_type] = bases.map(|class| Sizes::read(root, class));
    let (object, value_type) = (object?, value_type?);
    let of_array = Sizes::read(root, array)?;
    let mut matching = LAYOUTS.iter().filter(|(instance, element)| {
        object.at(*instance) == HEADER
            && value_type.at(*instance) == HEADER
            && of_array.at(element + 4) == u32::MAX
    });
    let (Some(&(instance, element)), None) = (matching.next(), matching.next()) else {
        let message = "the classes do not show which known layout their sizes have";
        return Err(invalid(LAYOUT_STAGE, array, CODE, message));
    };

    // Offsets and sizes count the header of a boxed value, which an element does not have.
    let boxed = Sizes::read(root, class)?.at(instance);
    let size = boxed
        .checked_sub(HEADER)
        .filter(|size| (1..=MAX_STRUCT_SIZE).contains(size));
    let Some(size) = size else {
        let message = format!(
            "the instance size {boxed} is not that of a struct of 1 to {MAX_STRUCT_SIZE} bytes"
        );
        let at = class + instance as u64;
        return Err(invalid("managed_struct_size", at, CODE, &message));
    };
    let declared = of_array.at(element);
    if declared != size {
        let message =
            format!("the array class has elements of {declared} bytes, and the struct has {size}");
        let at = array + element as u64;
        return Err(invalid("managed_array_element_size", at, CODE, &message));
    }
    Ok(size as usize)
}
