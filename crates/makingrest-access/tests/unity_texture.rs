#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{
    DEFAULT_TEXTURE_BYTES, MAX_TEXTURE_BYTES, TextureAt, TextureQuery, inspect_texture,
};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::Cell;
use std::ops::Range;
use unity_memory::*;

const INVALID: &str = "InvalidUnityTexture";
const UNSUPPORTED: &str = "UnsupportedUnityTexture";
/// `R8G8B8A8_UNorm` and `R16G16B16A16_SFloat`, with the bytes of a pixel.
const RGBA32: (i32, u8) = (8, 4);
const RGBA_HALF: (i32, u8) = (48, 8);

/// Memory that fails any read of `hole`, and has other bytes at an address once `data` was read.
struct Target<'a> {
    memory: &'a UnityMemory,
    hole: Range<u64>,
    data: Range<u64>,
    change: Option<(u64, Vec<u8>)>,
    was_read: Cell<bool>,
}

impl<'a> Target<'a> {
    fn new(memory: &'a UnityMemory) -> Self {
        Self {
            memory,
            hole: 0..0,
            data: 0..0,
            change: None,
            was_read: Cell::new(false),
        }
    }
}

impl MemoryAccess for Target<'_> {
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
        let hole = &self.hole;
        let bytes = address
            .checked_sub(BASE)
            .filter(|_| address >= hole.end || hole.start >= address + len as u64)
            .and_then(|at| self.memory.0.get(at as usize..)?.get(..len));
        let Some(bytes) = bytes else {
            return Err(TypedFailure::read_failed(address, len, "not readable"));
        };
        let mut bytes = bytes.to_vec();
        if let Some((at, new)) = &self.change
            && self.was_read.get()
        {
            for (at, new) in (*at..).zip(new) {
                if let Some(index) = at.checked_sub(address)
                    && let Some(byte) = bytes.get_mut(index as usize)
                {
                    *byte = *new;
                }
            }
        }
        if self.data.contains(&address) {
            self.was_read.set(true);
        }
        Ok(bytes)
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

fn scene(size: [i32; 3], format: (i32, u8)) -> (UnityMemory, Texture) {
    let mut memory = UnityMemory::new();
    let texture = memory.texture(size, format);
    (memory, texture)
}

fn query(native: u64, mip: u32, max_bytes: usize) -> TextureQuery {
    TextureQuery {
        texture: TextureAt::Native(native),
        mip,
        max_bytes,
    }
}

#[track_caller]
fn read(memory: &UnityMemory, query: TextureQuery) -> Value {
    inspect_texture(&Target::new(memory), &query).unwrap()
}

#[track_caller]
fn good(memory: &UnityMemory, query: TextureQuery) -> Value {
    let report = read(memory, query);
    assert_eq!(report["ok"], true, "{report}");
    assert!(report.get("error").is_none());
    report
}

/// The error of the first mip of a texture.
#[track_caller]
fn bad(memory: &UnityMemory, native: u64, stage: &str, address: u64, code: &str) -> Value {
    let report = read(memory, query(native, 0, 64));
    is(&report, stage, address, code);
    report
}

#[track_caller]
fn is(report: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("mip").is_none(), "{report}");
    let error = &report["error"];
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

fn bytes(range: Range<usize>) -> String {
    range
        .map(|at| format!("{:02x}", texture_byte(at)))
        .collect()
}

#[test]
fn every_mip_has_its_own_bytes() {
    // The width, height, offset and size of each mip.
    type Mips<'a> = &'a [[usize; 4]];
    let rgba: Mips = &[
        [8, 4, 0, 128],
        [4, 2, 128, 32],
        [2, 1, 160, 8],
        [1, 1, 168, 4],
    ];
    let half: Mips = &[[5, 3, 0, 120], [2, 1, 120, 16], [1, 1, 136, 8]];
    let single: Mips = &[[3, 7, 0, 21]];
    for (format, name, mips) in [
        (RGBA32, "R8G8B8A8_UNorm", rgba),
        (RGBA_HALF, "R16G16B16A16_SFloat", half),
        ((5, 1), "R8_UNorm", single),
    ] {
        let [width, height, ..] = mips[0];
        let count = mips.len();
        let size = [width, height, count].map(|side| side as i32);
        let (memory, texture) = scene(size, format);
        let total: usize = mips.iter().map(|mip| mip[3]).sum();
        for (index, [mip_width, mip_height, offset, size]) in mips.iter().copied().enumerate() {
            let report = good(&memory, query(texture.native, index as u32, 1 << 20));
            let wanted = json!({
                "ok": true,
                "native": format!("0x{:x}", texture.native),
                "managed": format!("0x{:x}", texture.managed),
                "instance_id": -77,
                "width": width,
                "height": height,
                "graphics_format": {"name": name, "value": format.0},
                "mip_count": count,
                "readable": true,
                "raw_data_size": total,
                "mip": {
                    "index": index,
                    "width": mip_width,
                    "height": mip_height,
                    "offset": offset,
                    "address": format!("0x{:x}", texture.data + offset as u64),
                    "row_size": mip_width * usize::from(format.1),
                    "size": size,
                    "bytes_read": size,
                    "truncated": false,
                    "raw_hex": bytes(offset..offset + size),
                },
            });
            assert_eq!(report, wanted);
        }
        let report = read(&memory, query(texture.native, count as u32, 64));
        is(&report, "texture_mip", texture.native, "InvalidArgument");
        assert_eq!(report["mip_count"], count);
        let report = read(&memory, query(texture.native, u32::MAX, 64));
        is(&report, "texture_mip", texture.native, "InvalidArgument");
    }
}

#[test]
fn a_longer_mip_is_truncated() {
    let (memory, texture) = scene([1024, 512, 1], RGBA32);
    let size = 1024 * 512 * 4;
    for (limit, read) in [
        (1, 1),
        (4097, 4097),
        (DEFAULT_TEXTURE_BYTES, 1 << 20),
        (size - 1, size - 1),
        (size, size),
        (MAX_TEXTURE_BYTES, size),
    ] {
        let mip = &good(&memory, query(texture.native, 0, limit))["mip"];
        assert_eq!(mip["size"], size);
        assert_eq!(mip["bytes_read"], read);
        assert_eq!(mip["truncated"], read < size);
        assert!(mip["raw_hex"] == bytes(0..read), "{limit}");
    }
}

#[test]
fn a_query_that_no_texture_can_have_is_refused() {
    let (memory, texture) = scene([2, 2, 1], RGBA32);
    let good = query(texture.native, 0, 16);
    for query in [
        query(texture.native, 0, 0),
        query(texture.native, 0, MAX_TEXTURE_BYTES + 1),
        query(0, 0, 16),
        query(texture.native + 4, 0, 16),
        query(u64::MAX - 7, 0, 16),
        TextureQuery {
            texture: TextureAt::Managed(1),
            ..good
        },
    ] {
        let error = inspect_texture(&Target::new(&memory), &query).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{query:?}");
    }
}

#[test]
fn a_texture_is_also_found_by_its_managed_object() {
    let (mut memory, texture) = scene([4, 4, 3], RGBA32);
    let managed = TextureQuery {
        texture: TextureAt::Managed(texture.managed),
        ..query(0, 1, 64)
    };
    let report = good(&memory, managed);
    assert_eq!(report, good(&memory, query(texture.native, 1, 64)));
    memory.pointer(texture.managed + 0x10, 0);
    let report = read(&memory, managed);
    let at = texture.managed + 0x10;
    is(&report, "texture_native", at, "NullUnityTexture");
    assert!(report.get("native").is_none());
}

#[test]
fn a_texture_does_not_need_a_managed_object() {
    let (mut memory, texture) = scene([4, 4, 1], RGBA32);
    // A handle whose object was collected, and none.
    for at in [memory.word(texture.native + 0x18), texture.native + 0x18] {
        memory.pointer(at, 0);
        let report = good(&memory, query(texture.native, 0, 64));
        assert_eq!(report["managed"], Value::Null);
        assert_eq!(report["mip"]["raw_hex"], bytes(0..64));
    }
}

#[test]
fn a_texture_that_is_destroyed_or_replaced_is_an_error() {
    let (mut memory, texture) = scene([4, 4, 1], RGBA32);
    let other = memory.texture([2, 2, 1], RGBA32);
    let link = texture.managed + 0x10;
    memory.pointer(link, 0);
    bad(
        &memory,
        texture.native,
        "texture_native",
        link,
        "NullUnityTexture",
    );
    // The managed object has another native one by now.
    memory.pointer(link, other.native);
    bad(
        &memory,
        texture.native,
        "texture_native",
        other.native,
        INVALID,
    );
    memory.pointer(link, texture.native);
    // The memory is free, or that of another object.
    let table = memory.word(texture.native);
    memory.pointer(texture.native, 0);
    bad(
        &memory,
        texture.native,
        "texture_type",
        texture.native,
        INVALID,
    );
    memory.pointer(texture.native, table);
    // A GameObject, a Mesh, a Cubemap, a Texture3D and a Texture2DArray.
    for kind in [1, 43, 89, 117, 187] {
        memory.native_type(table, kind);
        let report = bad(
            &memory,
            texture.native,
            "texture_type",
            texture.native,
            INVALID,
        );
        assert_eq!(report["error"]["type_id"], kind);
        assert!(report.get("width").is_none());
    }
}

#[test]
fn what_is_not_kept_for_the_cpu_is_unsupported() {
    for (offset, value, stage) in [
        (0x100, vec![0, 1], "texture_storage"),
        (0x13f, vec![1], "texture_storage"),
        (0x178, vec![1], "texture_storage"),
        (0x13d, vec![0], "texture_storage"),
        (0x48, vec![0; 8], "texture_storage"),
        // Crunched.
        (0x128, vec![1], "texture_format"),
    ] {
        let (mut memory, texture) = scene([4, 4, 1], RGBA32);
        let at = texture.native + offset;
        memory.put(at, &value);
        let report = bad(&memory, texture.native, stage, at, UNSUPPORTED);
        // What is known without the data stays.
        assert_eq!(report["width"], 4);
        assert_eq!(report["mip_count"], 1);
        assert_eq!(report["readable"], offset != 0x13d);
    }
    for (offset, size) in [(0x10, 8), (0x20, 8)] {
        let (mut memory, texture) = scene([4, 4, 1], RGBA32);
        memory.put(texture.shared + offset, &vec![0; size]);
        let at = texture.shared + 0x10;
        bad(&memory, texture.native, "texture_storage", at, UNSUPPORTED);
    }
}

#[test]
fn only_formats_without_blocks_are_read() {
    for (format, message) in [
        (96, "compressed"),
        (140, "compressed"),
        (145, "compressed"),
        (150, "compressed"),
        (90, "depth"),
        (151, "depth"),
        (0, "not known"),
        (141, "not known"),
        (152, "not known"),
        (-1, "not known"),
        (i32::MIN, "not known"),
    ] {
        let (mut memory, texture) = scene([4, 4, 1], RGBA32);
        let at = texture.native + 0x124;
        memory.put(at, &format.to_le_bytes());
        memory.put(texture.shared + 0x38, &format.to_le_bytes());
        let report = bad(&memory, texture.native, "texture_format", at, UNSUPPORTED);
        assert_eq!(report["error"]["value"], format);
        let text = report["error"]["error"]["message"].as_str().unwrap();
        assert!(text.contains(message), "{text}");
        let wanted = json!({"name": null, "value": format});
        assert_eq!(report["graphics_format"], wanted);
    }
}

#[test]
fn the_table_of_the_player_has_to_agree_on_the_format() {
    // The size, width and height of a block, and the flag of a compressed one.
    for (offset, value) in [(0, 3), (1, 4), (2, 4), (0x38, 1)] {
        let (mut memory, texture) = scene([4, 4, 1], RGBA32);
        let entry = texture.formats + 8 * 0x50;
        memory.put(entry + offset, &[value]);
        bad(
            &memory,
            texture.native,
            "texture_format",
            entry,
            UNSUPPORTED,
        );
    }
}

#[test]
fn sizes_that_do_not_fit_are_an_error() {
    let int = |value: i32| value.to_le_bytes().to_vec();
    let long = |value: u64| value.to_le_bytes().to_vec();
    for (offset, value, at) in [
        (0x11c, int(0), 0x11c),
        (0x11c, int(-4), 0x11c),
        (0x120, int(0), 0x11c),
        (0x120, int(i32::MIN), 0x11c),
        (0x68, int(0), 0x68),
        (0x68, int(-1), 0x68),
        (0x68, int(4), 0x68),
        (0x118, int(3), 0x118),
        (0x138, int(6), 0x138),
    ] {
        let (mut memory, texture) = scene([4, 4, 3], RGBA32);
        memory.put(texture.native + offset, &value);
        let at = texture.native + at;
        bad(&memory, texture.native, "texture_state", at, INVALID);
    }
    for (offset, value, at) in [
        (0x10, long(0x1000), 0x10),
        (0x10, long(0x7fff_fffe_fff0), 0x10),
        (0x10, long(u64::MAX - 8), 0x10),
        (0x20, long(83), 0x40),
        (0x20, long(u64::MAX), 0x10),
        (0x30, int(8), 0x30),
        (0x34, int(2), 0x30),
        (0x38, int(4), 0x38),
        (0x3c, int(1), 0x38),
        (0x40, long(0), 0x40),
        (0x40, long(83), 0x40),
        (0x40, long(u64::MAX), 0x40),
        (0x48, int(2), 0x48),
        (0x4c, int(2), 0x48),
    ] {
        let (mut memory, texture) = scene([4, 4, 3], RGBA32);
        memory.put(texture.shared + offset, &value);
        let at = texture.shared + at;
        bad(&memory, texture.native, "texture_data", at, INVALID);
    }
    // More bytes than a u64 can count, and only more than there are.
    for (side, format) in [(i32::MAX, (52, 16)), (1 << 14, RGBA32)] {
        let (mut memory, texture) = scene([4, 4, 1], format);
        for (at, value) in [
            (texture.native + 0x11c, side),
            (texture.native + 0x120, side),
            (texture.shared + 0x30, side),
            (texture.shared + 0x34, side),
        ] {
            memory.put(at, &value.to_le_bytes());
        }
        let at = texture.shared + 0x40;
        bad(&memory, texture.native, "texture_data", at, INVALID);
    }
    let (mut memory, texture) = scene([4, 4, 1], RGBA32);
    let at = texture.native + 0x48;
    memory.pointer(at, texture.shared + 1);
    bad(&memory, texture.native, "texture_data", at, INVALID);
}

#[test]
fn data_that_cannot_be_read_names_its_page() {
    let (memory, texture) = scene([64, 64, 1], RGBA32);
    let page = (texture.data + 0x1000) & !0xfff;
    let target = Target {
        hole: page..page + 1,
        ..Target::new(&memory)
    };
    let report = inspect_texture(&target, &query(texture.native, 0, 1 << 20)).unwrap();
    is(&report, "texture_mip", page, "ReadFailed");
    // What is before it can still be read.
    let before = (page - texture.data) as usize;
    let report = inspect_texture(&target, &query(texture.native, 0, before)).unwrap();
    assert_eq!(report["mip"]["raw_hex"], bytes(0..before));
}

#[test]
fn a_texture_that_changes_while_it_is_read_has_no_bytes() {
    let (memory, texture) = scene([4, 4, 1], RGBA32);
    for at in [
        texture.native,
        texture.native + 8,
        texture.native + 0x48,
        texture.native + 0x11c,
        texture.shared,
        texture.shared + 0x10,
        texture.shared + 0x40,
    ] {
        let target = Target {
            data: texture.data..texture.data + 64,
            change: Some((at, vec![0x5a])),
            ..Target::new(&memory)
        };
        let report = inspect_texture(&target, &query(texture.native, 0, 64)).unwrap();
        is(
            &report,
            "texture_mip",
            texture.native,
            "ChangedUnityTexture",
        );
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    let (good, texture) = scene([4, 4, 1], RGBA32);
    for (object, code, stage) in [
        (texture.native, &TEXTURE_CODE[..], "texture_layout"),
        (texture.shared, &SHARED_CODE[..], "texture_data_layout"),
    ] {
        for (slot, text) in code {
            let function = good.word(good.word(object) + slot);
            // The first byte and the last, after any distance.
            let len = text.replace('|', "00000000").len() as u64 / 2;
            for at in [function, function + len - 1] {
                let (mut memory, _) = scene([4, 4, 1], RGBA32);
                let byte = memory.word(at) as u8;
                memory.put(at, &[byte ^ 1]);
                bad(&memory, texture.native, stage, function, UNSUPPORTED);
            }
        }
    }
}
