//! The raw bytes that a native Texture2D keeps for the CPU, as `Texture2D.GetRawTextureData` has them,
//! one mip at a time.
//!
//! Where these are is known for the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1 with the
//! symbols of the same build, and is the same in both. The virtual getters of the texture and of its
//! `SharedTextureData` have the offsets, and have to be exactly what is known. `IsCompressed` of the
//! latter also leads to the table of formats, which has to agree with what is known of the format.
//!
//! Only a readable Texture2D whose format has no blocks is read. Nothing is decoded, and what is only
//! on the GPU, streamed or compressed is an error.

use super::native::{Code, Subject, has_code};
use super::{
    INSTANCE_ID, USER_SPACE, active_error, managed_handle, managed_object, plausible_pointer,
    read_pages, staged_error, unity_bytes, unity_pointer,
};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};

const TEXTURE: Subject = Subject {
    name: "Texture2D",
    class_stage: "texture_class",
    native_stage: "texture_native",
    null: "NullUnityTexture",
    invalid: "InvalidUnityTexture",
    unsupported: "UnsupportedUnityTexture",
};
const TYPE_STAGE: &str = "texture_type";
const LAYOUT: &str = "texture_layout";
const STATE: &str = "texture_state";
const STORAGE: &str = "texture_storage";
const FORMAT: &str = "texture_format";
const DATA_LAYOUT: &str = "texture_data_layout";
const DATA: &str = "texture_data";
const MIP: &str = "texture_mip";

/// How many bytes of a mip are returned unless more are asked for, and the most that can be.
pub const DEFAULT_TEXTURE_BYTES: usize = 1 << 20;
pub const MAX_TEXTURE_BYTES: usize = 16 << 20;

/// The persistent type ID. Those that inherit from it, as Cubemap, have more than one image.
const TYPE: u32 = 28;
/// `UnityEngine.Rendering.TextureDimension.Tex2D`
const TEX_2D: i32 = 2;
/// The flag of a texture that was made of one of the graphics API.
const NATIVE_TEXTURE: u32 = 1 << 8;

/// Where the virtual table of a Texture2D has its getters, and the code of each: the mip count, the
/// width, the height, `GetImageData`, `GetImageDataSize`, `GetDataFormatLinear`, the dimension,
/// `GetIsReadable` and `GetMipsStripped`.
#[rustfmt::skip]
const TEXTURE_CODE: [(u64, Code); 9] = [
    (0xb0, &[(0, b"\x8b\x41\x68\xc3")]),
    (0x100, &[(0, b"\x8b\x81\x1c\x01\x00\x00\xc3")]),
    (0x108, &[(0, b"\x8b\x81\x20\x01\x00\x00\xc3")]),
    (0x110, &[(0, b"\x40\x56\x48\x83\xec\x20\x48\x83\x79\x48\x00\x48\x63\xf2\x74\x3a\x48\x89\x5c\x24\
                    \x30\x48\x89\x7c\x24\x38\x48\x8b\x79\x48\x48\x8b\xcf\x4c\x8b\x07\x49\x8b\x18\x41\
                    \xff\x50\x38\x48\x8b\xd0\x48\x8b\xcf\x48\x0f\xaf\xd6\x48\x8b\xc3\x48\x8b\x7c\x24\
                    \x38\x48\x8b\x5c\x24\x30\x48\x83\xc4\x20\x5e\x48\xff\xe0\x33\xc0\x48\x83\xc4\x20\
                    \x5e\xc3")]),
    (0x118, &[(0, b"\x48\x83\x79\x48\x00\x74\x09\x48\x8b\x41\x48\x48\x8b\x40\x20\xc3\x33\xc0\xc3")]),
    (0x120, &[(0, b"\x48\x83\x79\x48\x00\x75\x15\x83\xb9\x24\x01\x00\x00\xff\xb8\x58\x00\x00\x00\x74\
                    \x15\x8b\x81\x24\x01\x00\x00\xc3\x48\x8b\x41\x48\x48\x8b\xc8\x48\x8b\x10\x48\xff\
                    \x62\x20\xc3")]),
    (0x138, &[(0, b"\x8b\x81\x18\x01\x00\x00\xc3")]),
    (0x158, &[(0, b"\x80\xb9\x3d\x01\x00\x00\x00\x0f\x95\xc0\xc3")]),
    (0x188, &[(0, b"\x8b\x81\x78\x01\x00\x00\xc3")]),
];

/// The same of a `SharedTextureData`: `GetData`, the width, the height, the format, the asset
/// compression, the size of an image, the number of images, `HasMipMap` and the mip count.
#[rustfmt::skip]
const DATA_CODE: [(u64, Code); 9] = [
    (0, &[(0, b"\x48\x8b\x41\x10\x48\x03\xc2\xc3")]),
    (0x10, &[(0, b"\x8b\x41\x30\xc3")]),
    (0x18, &[(0, b"\x8b\x41\x34\xc3")]),
    (0x20, &[(0, b"\x8b\x41\x38\xc3")]),
    (0x28, &[(0, b"\x8b\x41\x3c\xc3")]),
    (0x38, &[(0, b"\x48\x8b\x41\x40\xc3")]),
    (0x40, &[(0, b"\x8b\x41\x48\xc3")]),
    (0x48, &[(0, b"\x83\x79\x4c\x01\x0f\x9f\xc0\xc3")]),
    (0x50, &[(0, b"\x8b\x41\x4c\xc3")]),
];

/// `SharedTextureData::IsCompressed`, before and after the distance to the flags of the first format.
const IS_COMPRESSED: u64 = 0x30;
const COMPRESSED_BEFORE: &[u8] = b"\x33\xc0\x81\x79\x38\x97\x00\x00\x00\x0f\x46\x41\x38\x48\x98\
    \x48\x8d\x14\x80\x48\x03\xd2\x48\x8d\x05";
const COMPRESSED_AFTER: &[u8] =
    b"\xf6\x04\xd0\x01\x75\x09\x83\x79\x3c\x00\x75\x03\x32\xc0\xc3\xb0\x01\xc3";
/// How far apart the formats are in their table, and where each has its flags (u32), of which the
/// first is that it is compressed. It starts with the bytes, width and height (u8) of a block.
const FORMAT_SIZE: u64 = 0x50;
const FORMAT_FLAGS: u64 = 0x38;

/// The formats without blocks or depth, from 1 on, and the bytes of a pixel. The names are those of
/// `UnityEngine.Experimental.Rendering.GraphicsFormat`, and in its style for the six that it leaves
/// out: 53 to 55 and 87 to 89.
#[rustfmt::skip]
const FORMATS: [(&str, u8); 89] = [
    ("R8_SRGB", 1), ("R8G8_SRGB", 2), ("R8G8B8_SRGB", 3), ("R8G8B8A8_SRGB", 4),
    ("R8_UNorm", 1), ("R8G8_UNorm", 2), ("R8G8B8_UNorm", 3), ("R8G8B8A8_UNorm", 4),
    ("R8_SNorm", 1), ("R8G8_SNorm", 2), ("R8G8B8_SNorm", 3), ("R8G8B8A8_SNorm", 4),
    ("R8_UInt", 1), ("R8G8_UInt", 2), ("R8G8B8_UInt", 3), ("R8G8B8A8_UInt", 4),
    ("R8_SInt", 1), ("R8G8_SInt", 2), ("R8G8B8_SInt", 3), ("R8G8B8A8_SInt", 4),
    ("R16_UNorm", 2), ("R16G16_UNorm", 4), ("R16G16B16_UNorm", 6), ("R16G16B16A16_UNorm", 8),
    ("R16_SNorm", 2), ("R16G16_SNorm", 4), ("R16G16B16_SNorm", 6), ("R16G16B16A16_SNorm", 8),
    ("R16_UInt", 2), ("R16G16_UInt", 4), ("R16G16B16_UInt", 6), ("R16G16B16A16_UInt", 8),
    ("R16_SInt", 2), ("R16G16_SInt", 4), ("R16G16B16_SInt", 6), ("R16G16B16A16_SInt", 8),
    ("R32_UInt", 4), ("R32G32_UInt", 8), ("R32G32B32_UInt", 12), ("R32G32B32A32_UInt", 16),
    ("R32_SInt", 4), ("R32G32_SInt", 8), ("R32G32B32_SInt", 12), ("R32G32B32A32_SInt", 16),
    ("R16_SFloat", 2), ("R16G16_SFloat", 4), ("R16G16B16_SFloat", 6), ("R16G16B16A16_SFloat", 8),
    ("R32_SFloat", 4), ("R32G32_SFloat", 8), ("R32G32B32_SFloat", 12), ("R32G32B32A32_SFloat", 16),
    ("L8_UNorm", 1), ("A8_UNorm", 1), ("A16_UNorm", 2),
    ("B8G8R8_SRGB", 3), ("B8G8R8A8_SRGB", 4), ("B8G8R8_UNorm", 3), ("B8G8R8A8_UNorm", 4),
    ("B8G8R8_SNorm", 3), ("B8G8R8A8_SNorm", 4), ("B8G8R8_UInt", 3), ("B8G8R8A8_UInt", 4),
    ("B8G8R8_SInt", 3), ("B8G8R8A8_SInt", 4),
    ("R4G4B4A4_UNormPack16", 2), ("B4G4R4A4_UNormPack16", 2), ("R5G6B5_UNormPack16", 2),
    ("B5G6R5_UNormPack16", 2), ("R5G5B5A1_UNormPack16", 2), ("B5G5R5A1_UNormPack16", 2),
    ("A1R5G5B5_UNormPack16", 2), ("E5B9G9R9_UFloatPack32", 4), ("B10G11R11_UFloatPack32", 4),
    ("A2B10G10R10_UNormPack32", 4), ("A2B10G10R10_UIntPack32", 4), ("A2B10G10R10_SIntPack32", 4),
    ("A2R10G10B10_UNormPack32", 4), ("A2R10G10B10_UIntPack32", 4), ("A2R10G10B10_SIntPack32", 4),
    ("A2R10G10B10_XRSRGBPack32", 4), ("A2R10G10B10_XRUNormPack32", 4),
    ("R10G10B10_XRSRGBPack32", 4), ("R10G10B10_XRUNormPack32", 4),
    ("A10R10G10B10_XRSRGBPack32", 8), ("A10R10G10B10_XRUNormPack32", 8),
    ("A8R8G8B8_SRGB", 4), ("A8R8G8B8_UNorm", 4), ("A32R32G32B32_SFloat", 16),
];

/// Which texture is read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextureAt {
    Native(u64),
    /// By its managed `UnityEngine.Texture2D`.
    Managed(u64),
}

/// What [`inspect_texture`] reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureQuery {
    pub texture: TextureAt,
    pub mip: u32,
    /// The most bytes of the mip that are returned, 1 to [`MAX_TEXTURE_BYTES`].
    pub max_bytes: usize,
}

impl TextureQuery {
    /// Refuses what no texture can have.
    pub fn check(&self) -> WbResult<()> {
        let (TextureAt::Native(address) | TextureAt::Managed(address)) = self.texture;
        if !plausible_pointer(address) {
            return Err(TypedFailure::invalid_argument(
                format!("0x{address:x} is not an aligned user-space address"),
                "pass the address of a native Texture2D, or of its managed object as such",
            ));
        }
        if !(1..=MAX_TEXTURE_BYTES).contains(&self.max_bytes) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "a limit of {} bytes is outside 1..={MAX_TEXTURE_BYTES}",
                    self.max_bytes
                ),
                "ask for at most 16 MiB of a mip",
            ));
        }
        Ok(())
    }
}

/// What a native Texture2D says of itself.
#[derive(PartialEq)]
struct Texture {
    table: u64,
    instance_id: i32,
    data: u64,
    mip_count: i32,
    flags: u32,
    dimension: i32,
    width: i32,
    height: i32,
    format: i32,
    asset_compression: i32,
    image_count: i32,
    readable: bool,
    streaming: bool,
    mips_stripped: i32,
}

impl Texture {
    fn read(root: &dyn MemoryAccess, native: u64) -> Result<Self, Value> {
        let bytes = unity_bytes(root, native, 0, 0x17c, STATE)?;
        Ok(Self {
            table: word(&bytes, 0),
            instance_id: int(&bytes, INSTANCE_ID as usize),
            data: word(&bytes, 0x48),
            mip_count: int(&bytes, 0x68),
            flags: int(&bytes, 0x100) as u32,
            dimension: int(&bytes, 0x118),
            width: int(&bytes, 0x11c),
            height: int(&bytes, 0x120),
            format: int(&bytes, 0x124),
            asset_compression: int(&bytes, 0x128),
            image_count: int(&bytes, 0x138),
            readable: bytes[0x13d] != 0,
            streaming: bytes[0x13f] != 0,
            mips_stripped: int(&bytes, 0x178),
        })
    }

    /// The bytes of a pixel, if the texture is one whose data can be read.
    fn check(&self, native: u64) -> Result<u8, Value> {
        let invalid = |offset, message: &str| Err(TEXTURE.invalid(STATE, native + offset, message));
        if self.dimension != TEX_2D {
            return invalid(0x118, "the dimension is not that of a Texture2D");
        }
        if self.width <= 0 || self.height <= 0 {
            return invalid(0x11c, "the width or height is not positive");
        }
        // A mip for each power of two up to the longer side.
        let most = 32 - self.width.max(self.height).leading_zeros();
        if !(1..=most as i32).contains(&self.mip_count) {
            return invalid(0x68, "the mip count does not fit the width and height");
        }
        if self.image_count != 1 {
            return invalid(0x138, "a Texture2D has one image");
        }
        let storage =
            |offset, message: &str| Err(TEXTURE.unsupported(STORAGE, native + offset, message));
        if self.flags & NATIVE_TEXTURE != 0 {
            return storage(
                0x100,
                "the texture is one of the graphics API, only on the GPU",
            );
        }
        if self.streaming {
            return storage(0x13f, "the mips of the texture are streamed");
        }
        if self.mips_stripped != 0 {
            return storage(0x178, "mips of the texture are stripped");
        }
        let size = pixel_size(self.format, self.asset_compression, native)?;
        if !self.readable {
            return storage(
                0x13d,
                "the texture is not readable, so its data is on the GPU",
            );
        }
        if self.data == 0 {
            return storage(0x48, "the texture has no data for the CPU");
        }
        Ok(size)
    }
}

/// The data that a Texture2D shares with its uploads to the GPU.
#[derive(PartialEq)]
struct SharedData {
    table: u64,
    data: u64,
    size: u64,
    width: i32,
    height: i32,
    format: i32,
    asset_compression: i32,
    image_size: u64,
    image_count: i32,
    mip_count: i32,
}

impl SharedData {
    fn read(root: &dyn MemoryAccess, address: u64) -> Result<Self, Value> {
        let bytes = unity_bytes(root, address, 0, 0x50, DATA)?;
        Ok(Self {
            table: word(&bytes, 0),
            data: word(&bytes, 0x10),
            size: word(&bytes, 0x20),
            width: int(&bytes, 0x30),
            height: int(&bytes, 0x34),
            format: int(&bytes, 0x38),
            asset_compression: int(&bytes, 0x3c),
            image_size: word(&bytes, 0x40),
            image_count: int(&bytes, 0x48),
            mip_count: int(&bytes, 0x4c),
        })
    }

    /// Whether this is the data of the texture, all of it in user space.
    fn check(&self, address: u64, texture: &Texture) -> Result<(), Value> {
        let invalid = |offset, message: &str| Err(TEXTURE.invalid(DATA, address + offset, message));
        if (self.width, self.height) != (texture.width, texture.height) {
            return invalid(
                0x30,
                "the data has another width or height than the texture",
            );
        }
        if (self.format, self.asset_compression) != (texture.format, texture.asset_compression) {
            return invalid(0x38, "the data has another format than the texture");
        }
        if (self.image_count, self.mip_count) != (texture.image_count, texture.mip_count) {
            return invalid(0x48, "the data has other images or mips than the texture");
        }
        if self.data == 0 || self.size == 0 {
            let message = "the texture has no data for the CPU";
            return Err(TEXTURE.unsupported(STORAGE, address + 0x10, message));
        }
        if self.image_size == 0 || self.image_size > self.size {
            return invalid(0x40, "the image is empty or larger than the data");
        }
        let end = self.data.checked_add(self.size);
        if !USER_SPACE.contains(&self.data) || end.is_none_or(|end| end > USER_SPACE.end) {
            return invalid(0x10, "the data is not in user space");
        }
        Ok(())
    }
}

/// Where a mip is in the data of an image.
struct Mip {
    width: i32,
    height: i32,
    offset: u64,
    size: u64,
}

impl Mip {
    /// The mip of a texture that passed its check, and where the last one ends. They follow each
    /// other without gaps, as in `CalculateMipMapOffset`. That is `None` if it is no u64.
    fn find(texture: &Texture, pixel: u8, wanted: u32) -> Option<(Option<Self>, u64)> {
        let mut found = None;
        let mut end = 0u64;
        for index in 0..texture.mip_count as u32 {
            let [width, height] =
                [texture.width, texture.height].map(|side| (side >> index).max(1));
            let size = (width as u64 * height as u64).checked_mul(pixel.into())?;
            if index == wanted {
                found = Some(Self {
                    width,
                    height,
                    offset: end,
                    size,
                });
            }
            end = end.checked_add(size)?;
        }
        Some((found, end))
    }
}

/// Reports a native Texture2D and the raw bytes of one of its mips, in Unity 6000.0.85f2 and
/// 6000.3.31f1.
///
/// The report has the `native` address, the `managed` object or null if it has none, `instance_id`,
/// `width`, `height`, `graphics_format` with `name` and `value` (the name is null for one that is not
/// read), `mip_count` and `readable`. `raw_data_size` has all mips. The `mip` has its `index`,
/// `width`, `height`, `offset` in the data, `address`, `row_size` and `size`, and the first
/// `bytes_read` of these as `raw_hex`, the first row of Unity's first. `truncated` says whether that
/// leaves out some.
///
/// The format is the one that Unity keeps. It has the color space of a texture apart from that, so
/// one that is sRGB can have the format of a linear one.
///
/// If `ok` is false, `error` has the `stage` that failed, and what was known before it is still
/// there. A texture that is compressed, streamed or only on the GPU is an `UnsupportedUnityTexture`.
/// One that changes while it is read is a `ChangedUnityTexture`, without its bytes.
pub fn inspect_texture(root: &dyn MemoryAccess, query: &TextureQuery) -> WbResult<Value> {
    query.check()?;
    let mut out = json!({"ok": false});
    match add_texture(root, query, &mut out) {
        Ok(()) => out["ok"] = json!(true),
        Err(error) => out["error"] = error,
    }
    Ok(out)
}

fn add_texture(
    root: &dyn MemoryAccess,
    query: &TextureQuery,
    out: &mut Value,
) -> Result<(), Value> {
    let native = match query.texture {
        TextureAt::Native(native) => native,
        TextureAt::Managed(object) => {
            out["managed"] = json!(format!("0x{object:x}"));
            native_of(root, object)?
        }
    };
    out["native"] = json!(format!("0x{native:x}"));
    check_type(root, native)?;
    let managed = managed_of(root, native)?;
    out["managed"] = json!(managed.map(|object| format!("0x{object:x}")));
    check_code(root, native, &TEXTURE_CODE, LAYOUT)?;

    let texture = Texture::read(root, native)?;
    out["instance_id"] = json!(texture.instance_id);
    out["width"] = json!(texture.width);
    out["height"] = json!(texture.height);
    let name = known_format(texture.format).map(|(name, _)| name);
    out["graphics_format"] = json!({"name": name, "value": texture.format});
    out["mip_count"] = json!(texture.mip_count);
    out["readable"] = json!(texture.readable);
    let pixel = texture.check(native)?;

    let shared = texture.data;
    if !plausible_pointer(shared) {
        let message = "the data of the texture is not at an aligned user-space address";
        return Err(TEXTURE.invalid(DATA, native + 0x48, message));
    }
    check_code(root, shared, &DATA_CODE, DATA_LAYOUT)?;
    let data = SharedData::read(root, shared)?;
    data.check(shared, &texture)?;
    check_format(root, shared, data.format, pixel)?;
    let (mip, _) = Mip::find(&texture, pixel, query.mip)
        .filter(|(_, end)| *end <= data.image_size)
        .ok_or_else(|| {
            let message = "the mips are larger than the image";
            TEXTURE.invalid(DATA, shared + 0x40, message)
        })?;
    out["raw_data_size"] = json!(data.size);

    let mip = mip.ok_or_else(|| {
        let message = format!(
            "the texture has no mip {}, only {} from 0 on",
            query.mip, texture.mip_count
        );
        active_error(MIP, native, "InvalidArgument", message)
    })?;
    let address = data.data + mip.offset;
    let len = mip.size.min(query.max_bytes as u64) as usize;
    let (bytes, failed) = read_pages(root, address, len);
    if let Some(error) = failed {
        return Err(staged_error(MIP, address + bytes.len() as u64, error));
    }
    // The texture could be destroyed, resized or replaced by now, and its memory another's.
    if Texture::read(root, native)? != texture || SharedData::read(root, shared)? != data {
        let message = "the texture changed while it was read".into();
        return Err(active_error(MIP, native, "ChangedUnityTexture", message));
    }
    out["mip"] = json!({
        "index": query.mip,
        "width": mip.width,
        "height": mip.height,
        "offset": mip.offset,
        "address": format!("0x{address:x}"),
        "row_size": mip.width as u64 * u64::from(pixel),
        "size": mip.size,
        "bytes_read": bytes.len(),
        "truncated": (bytes.len() as u64) < mip.size,
        "raw_hex": hex(&bytes),
    });
    Ok(())
}

fn native_of(root: &dyn MemoryAccess, object: u64) -> Result<u64, Value> {
    let class = unity_pointer(root, object, 0, TEXTURE.class_stage)?;
    if !plausible_pointer(class) {
        let message = "the class is not at an aligned user-space address";
        return Err(TEXTURE.invalid(TEXTURE.class_stage, object, message));
    }
    TEXTURE.native(root, object, class, None)
}

/// The managed object of a native one, which has to lead back to it. Unity only makes one for a
/// texture that a script uses, and can collect it again.
fn managed_of(root: &dyn MemoryAccess, native: u64) -> Result<Option<u64>, Value> {
    let object = managed_object(root, managed_handle(root, native)?)?;
    let Some(object) = object.filter(|object| *object != 0) else {
        return Ok(None);
    };
    if !plausible_pointer(object) {
        let message = "the managed object is not at an aligned user-space address";
        return Err(TEXTURE.invalid(TEXTURE.native_stage, native, message));
    }
    if native_of(root, object)? != native {
        let message = "the managed object belongs to another native object";
        return Err(TEXTURE.invalid(TEXTURE.native_stage, native, message));
    }
    Ok(Some(object))
}

fn check_type(root: &dyn MemoryAccess, native: u64) -> Result<(), Value> {
    let id = TEXTURE.type_id(root, native, TYPE_STAGE)?;
    if id != TYPE {
        let mut error = TEXTURE.invalid(TYPE_STAGE, native, "the native object is no Texture2D");
        error["type_id"] = json!(id);
        return Err(error);
    }
    Ok(())
}

/// Whether the virtual table of `object` has all of these getters.
fn check_code(
    root: &dyn MemoryAccess,
    object: u64,
    getters: &[(u64, Code)],
    stage: &'static str,
) -> Result<(), Value> {
    for (slot, code) in getters {
        let getter = TEXTURE.virtual_method(root, object, *slot, stage)?;
        if !has_code(root, getter, code, stage)? {
            let message = "the texture is not that of a known version of Unity";
            return Err(TEXTURE.unsupported(stage, getter, message));
        }
    }
    Ok(())
}

/// The name of a format that can be read, and the bytes of its pixels.
fn known_format(format: i32) -> Option<(&'static str, u8)> {
    let index = usize::try_from(format).ok()?.checked_sub(1)?;
    FORMATS.get(index).copied()
}

fn pixel_size(format: i32, asset_compression: i32, native: u64) -> Result<u8, Value> {
    let message = match (known_format(format), format) {
        (Some((_, size)), _) if asset_compression == 0 => return Ok(size),
        (Some(_), _) | (None, 96..=140 | 145..=150) => "the texture is compressed",
        (None, 90..=95 | 151) => "the format is one of depth or stencil",
        (None, _) => "the format is not known",
    };
    // A format without blocks is only refused for the compression of the asset.
    let at = native
        + if known_format(format).is_some() {
            0x128
        } else {
            0x124
        };
    let mut error = TEXTURE.unsupported(FORMAT, at, message);
    error["value"] = json!(format);
    Err(error)
}

/// Whether the player's own table has the format as it is known here.
fn check_format(root: &dyn MemoryAccess, shared: u64, format: i32, pixel: u8) -> Result<(), Value> {
    let code = TEXTURE.virtual_method(root, shared, IS_COMPRESSED, DATA_LAYOUT)?;
    let (before, after) = (COMPRESSED_BEFORE, COMPRESSED_AFTER);
    let flags = TEXTURE.relative(root, code, before, after, DATA_LAYOUT)?;
    let entry = flags - FORMAT_FLAGS + format as u64 * FORMAT_SIZE;
    let bytes = unity_bytes(root, entry, 0, FORMAT_FLAGS as usize + 4, FORMAT)?;
    if bytes[..3] != [pixel, 1, 1] || bytes[FORMAT_FLAGS as usize] & 1 != 0 {
        let message = "the player has another layout for the format";
        let mut error = TEXTURE.unsupported(FORMAT, entry, message);
        error["value"] = json!(format);
        return Err(error);
    }
    Ok(())
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn int(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
