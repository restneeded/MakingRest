#[path = "support/unity_memory.rs"]
mod unity_memory;

use makingrest_access::unity::{
    DEFAULT_MESH_BYTES, MAX_MESH_BYTES, MeshAt, MeshPart, MeshQuery, inspect_mesh,
};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::cell::Cell;
use std::ops::Range;
use unity_memory::mesh_code::{PLAYERS, SLOTS};
use unity_memory::*;

const INVALID: &str = "InvalidUnityMesh";
const UNSUPPORTED: &str = "UnsupportedUnityMesh";
const VERTICES: MeshPart = MeshPart::Vertices { stream: None };
const INDICES: MeshPart = MeshPart::Indices { submesh: None };

/// Positions, normals and half-precision texture coordinates in one stream.
const INTERLEAVED: MeshShape = MeshShape {
    version: 0,
    vertex_count: 5,
    channels: &[(0, [0, 0, 0, 3]), (1, [0, 12, 0, 3]), (4, [0, 24, 1, 2])],
    wide: false,
    index_count: 9,
    submeshes: &[[0, 6, 0, 0, 0, 4], [6, 3, 0, 1, 1, 3]],
};
/// Three streams of 5 vertices, of which the second is not used, with gaps before the others. The
/// dimension of the color has a high part, which Unity keeps for the GPU.
const STREAMED: MeshShape = MeshShape {
    version: 1,
    channels: &[
        (0, [0, 0, 0, 3]),
        (3, [2, 0, 2, 0x54]),
        (4, [2, 4, 0, 2]),
        (12, [3, 0, 4, 2]),
        (13, [3, 4, 8, 2]),
    ],
    wide: true,
    submeshes: &[[0, 4, 2, 0, 0, 4], [4, 5, 5, -1, 1, 4]],
    ..INTERLEAVED
};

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

fn scene(shape: &MeshShape) -> (UnityMemory, Mesh) {
    let mut memory = UnityMemory::new();
    let mesh = memory.mesh(shape);
    (memory, mesh)
}

fn query(native: u64, part: MeshPart, max_bytes: usize) -> MeshQuery {
    MeshQuery {
        mesh: MeshAt::Native(native),
        part,
        max_bytes,
    }
}

#[track_caller]
fn read(memory: &UnityMemory, query: MeshQuery) -> Value {
    inspect_mesh(&Target::new(memory), &query).unwrap()
}

#[track_caller]
fn good(memory: &UnityMemory, query: MeshQuery) -> Value {
    let report = read(memory, query);
    assert_eq!(report["ok"], true, "{report}");
    assert!(report.get("error").is_none());
    report
}

#[track_caller]
fn is(report: &Value, stage: &str, address: u64, code: &str) {
    assert_eq!(report["ok"], false, "{report}");
    assert!(report.get("payload").is_none(), "{report}");
    let error = &report["error"];
    assert_eq!(error["stage"], stage, "{error}");
    assert_eq!(error["address"], format!("0x{address:x}"), "{error}");
    assert_eq!(error["error"]["code"], code, "{error}");
}

/// The error of a mesh, which is the same for its vertices and indices.
#[track_caller]
fn bad(memory: &UnityMemory, native: u64, stage: &str, address: u64, code: &str) -> Value {
    let report = read(memory, query(native, INDICES, 64));
    is(&report, stage, address, code);
    assert_eq!(report, read(memory, query(native, VERTICES, 64)));
    report
}

fn bytes(range: Range<usize>, byte: fn(usize) -> u8) -> String {
    range.map(|at| format!("{:02x}", byte(at))).collect()
}

#[test]
fn an_interleaved_mesh_has_its_layout_and_vertices() {
    for version in [0, 1] {
        let shape = MeshShape {
            version,
            ..INTERLEAVED
        };
        let (memory, mesh) = scene(&shape);
        let report = good(&memory, query(mesh.native, VERTICES, 1 << 20));
        let wanted = json!({
            "ok": true,
            "native": format!("0x{:x}", mesh.native),
            "managed": format!("0x{:x}", mesh.managed),
            "instance_id": -431,
            "readable": true,
            "compression": 0,
            "vertex_count": 5,
            "vertex_data_size": 140,
            "vertex_channels": [
                {"attribute": "Position", "stream": 0, "offset": 0, "format": "Float32", "dimension": 3},
                {"attribute": "Normal", "stream": 0, "offset": 12, "format": "Float32", "dimension": 3},
                {"attribute": "TexCoord0", "stream": 0, "offset": 24, "format": "Float16", "dimension": 2},
            ],
            "vertex_streams": [{"index": 0, "offset": 0, "stride": 28, "size": 140}],
            "index_format": {"name": "UInt16", "value": 0},
            "index_count": 9,
            "index_data_size": 18,
            "submeshes": [
                {
                    "index_start": 0,
                    "index_count": 6,
                    "topology": {"name": "Triangles", "value": 0},
                    "base_vertex": 0,
                    "first_vertex": 0,
                    "vertex_count": 4,
                },
                {
                    "index_start": 6,
                    "index_count": 3,
                    "topology": {"name": "Triangles", "value": 0},
                    "base_vertex": 1,
                    "first_vertex": 1,
                    "vertex_count": 3,
                },
            ],
            "payload": {
                "kind": "vertices",
                "stream": null,
                "offset": 0,
                "address": format!("0x{:x}", mesh.vertices),
                "size": 140,
                "bytes_read": 140,
                "truncated": false,
                "raw_hex": bytes(0..140, texture_byte),
            },
        });
        assert_eq!(report, wanted);
    }
}

#[test]
fn each_stream_has_its_own_bytes() {
    for version in [0, 1] {
        let shape = MeshShape {
            version,
            ..STREAMED
        };
        let (memory, mesh) = scene(&shape);
        let report = good(&memory, query(mesh.native, VERTICES, 1 << 20));
        // 60 bytes, a gap of 4, 60, another of 4, and 40.
        assert_eq!(report["vertex_data_size"], 168);
        let wanted = json!([
            {"index": 0, "offset": 0, "stride": 12, "size": 60},
            {"index": 2, "offset": 64, "stride": 12, "size": 60},
            {"index": 3, "offset": 128, "stride": 8, "size": 40},
        ]);
        assert_eq!(report["vertex_streams"], wanted);
        let wanted = json!([
            {"attribute": "Position", "stream": 0, "offset": 0, "format": "Float32", "dimension": 3},
            {"attribute": "Color", "stream": 2, "offset": 0, "format": "UNorm8", "dimension": 4},
            {"attribute": "TexCoord0", "stream": 2, "offset": 4, "format": "Float32", "dimension": 2},
            {"attribute": "BlendWeight", "stream": 3, "offset": 0, "format": "UNorm16", "dimension": 2},
            {"attribute": "BlendIndices", "stream": 3, "offset": 4, "format": "UInt16", "dimension": 2},
        ]);
        assert_eq!(report["vertex_channels"], wanted);
        assert_eq!(report["payload"]["raw_hex"], bytes(0..168, texture_byte));
        for (stream, offset, size) in [(0, 0, 60), (2, 64, 60), (3, 128, 40)] {
            let part = MeshPart::Vertices {
                stream: Some(stream),
            };
            let payload = &good(&memory, query(mesh.native, part, 1 << 20))["payload"];
            let wanted = json!({
                "kind": "vertices",
                "stream": stream,
                "offset": offset,
                "address": format!("0x{:x}", mesh.vertices + offset as u64),
                "size": size,
                "bytes_read": size,
                "truncated": false,
                "raw_hex": bytes(offset..offset + size, texture_byte),
            });
            assert_eq!(*payload, wanted);
        }
        let part = MeshPart::Vertices { stream: Some(1) };
        let report = read(&memory, query(mesh.native, part, 64));
        is(&report, "mesh_payload", mesh.native, "InvalidArgument");
        assert_eq!(report["vertex_count"], 5);
    }
}

#[test]
fn indices_have_16_or_32_bits_and_submeshes() {
    for (shape, name, size) in [(INTERLEAVED, "UInt16", 2), (STREAMED, "UInt32", 4)] {
        let (memory, mesh) = scene(&shape);
        let report = good(&memory, query(mesh.native, INDICES, 1 << 20));
        let wanted = json!({"name": name, "value": size / 2 - 1});
        assert_eq!(report["index_format"], wanted);
        assert_eq!(report["index_count"], 9);
        assert_eq!(report["index_data_size"], 9 * size);
        let wanted = json!({
            "kind": "indices",
            "submesh": null,
            "offset": 0,
            "address": format!("0x{:x}", mesh.indices),
            "size": 9 * size,
            "bytes_read": 9 * size,
            "truncated": false,
            "raw_hex": bytes(0..9 * size, index_byte),
        });
        assert_eq!(report["payload"], wanted);
        for (index, [start, count, ..]) in shape.submeshes.iter().enumerate() {
            assert_eq!(report["submeshes"][index]["index_start"], *start);
            let part = MeshPart::Indices {
                submesh: Some(index as u32),
            };
            let payload = &good(&memory, query(mesh.native, part, 1 << 20))["payload"];
            let (start, count) = (*start as usize * size, *count as usize * size);
            assert_eq!(payload["submesh"], index);
            assert_eq!(payload["offset"], start);
            assert_eq!(payload["size"], count);
            assert_eq!(payload["raw_hex"], bytes(start..start + count, index_byte));
        }
        for index in [2, u32::MAX] {
            let part = MeshPart::Indices {
                submesh: Some(index),
            };
            let report = read(&memory, query(mesh.native, part, 64));
            is(&report, "mesh_payload", mesh.native, "InvalidArgument");
        }
    }
    let (memory, mesh) = scene(&STREAMED);
    let report = good(&memory, query(mesh.native, INDICES, 1));
    let second = json!({
        "index_start": 4,
        "index_count": 5,
        "topology": {"name": "Points", "value": 5},
        "base_vertex": -1,
        "first_vertex": 1,
        "vertex_count": 4,
    });
    assert_eq!(report["submeshes"][1], second);
}

#[test]
fn a_longer_part_is_truncated() {
    let shape = MeshShape {
        vertex_count: 50_000,
        index_count: 600_000,
        submeshes: &[[0, 300_000, 0, 0, 0, 9], [300_000, 300_000, 0, 0, 0, 9]],
        ..INTERLEAVED
    };
    let (memory, mesh) = scene(&shape);
    let second = MeshPart::Indices { submesh: Some(1) };
    for (part, offset, size, byte) in [
        (VERTICES, 0, 1_400_000, texture_byte as fn(usize) -> u8),
        (INDICES, 0, 1_200_000, index_byte),
        (second, 600_000, 600_000, index_byte),
    ] {
        for limit in [1, 4097, DEFAULT_MESH_BYTES, size - 1, size, MAX_MESH_BYTES] {
            let payload = &good(&memory, query(mesh.native, part, limit))["payload"];
            let read = limit.min(size);
            assert_eq!(payload["size"], size);
            assert_eq!(payload["bytes_read"], read);
            assert_eq!(payload["truncated"], read < size);
            assert!(
                payload["raw_hex"] == bytes(offset..offset + read, byte),
                "{limit}"
            );
        }
    }
}

#[test]
fn a_mesh_can_be_empty() {
    let shape = MeshShape {
        vertex_count: 0,
        channels: &[],
        index_count: 0,
        submeshes: &[],
        ..INTERLEAVED
    };
    let (mut memory, mesh) = scene(&shape);
    for offset in [0xa0, 0xa8, 0xd0] {
        memory.pointer(mesh.shared + offset, 0);
    }
    for part in [VERTICES, INDICES] {
        let report = good(&memory, query(mesh.native, part, 64));
        assert_eq!(report["vertex_count"], 0);
        assert_eq!(report["index_count"], 0);
        assert_eq!(report["submeshes"], json!([]));
        assert_eq!(report["payload"]["address"], Value::Null);
        assert_eq!(report["payload"]["size"], 0);
        assert_eq!(report["payload"]["truncated"], false);
        assert_eq!(report["payload"]["raw_hex"], "");
    }
}

#[test]
fn a_query_that_no_mesh_can_have_is_refused() {
    let (memory, mesh) = scene(&INTERLEAVED);
    for query in [
        query(mesh.native, VERTICES, 0),
        query(mesh.native, INDICES, MAX_MESH_BYTES + 1),
        query(mesh.native, MeshPart::Vertices { stream: Some(4) }, 16),
        query(0, VERTICES, 16),
        query(mesh.native + 4, VERTICES, 16),
        query(u64::MAX - 7, VERTICES, 16),
        MeshQuery {
            mesh: MeshAt::Managed(1),
            ..query(0, VERTICES, 16)
        },
    ] {
        let error = inspect_mesh(&Target::new(&memory), &query).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{query:?}");
    }
}

#[test]
fn a_mesh_is_also_found_by_its_managed_object() {
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let managed = MeshQuery {
        mesh: MeshAt::Managed(mesh.managed),
        ..query(0, INDICES, 64)
    };
    let report = good(&memory, managed);
    assert_eq!(report, good(&memory, query(mesh.native, INDICES, 64)));
    let at = mesh.managed + 0x10;
    memory.pointer(at, 0);
    let report = read(&memory, managed);
    is(&report, "mesh_native", at, "NullUnityMesh");
    assert!(report.get("native").is_none());
}

#[test]
fn a_mesh_does_not_need_a_managed_object() {
    let (mut memory, mesh) = scene(&INTERLEAVED);
    // A handle whose object was collected, and none.
    for at in [memory.word(mesh.native + 0x18), mesh.native + 0x18] {
        memory.pointer(at, 0);
        let report = good(&memory, query(mesh.native, VERTICES, 64));
        assert_eq!(report["managed"], Value::Null);
        assert_eq!(report["payload"]["raw_hex"], bytes(0..64, texture_byte));
    }
}

#[test]
fn a_mesh_that_is_destroyed_or_replaced_is_an_error() {
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let other = memory.mesh(&INTERLEAVED);
    let link = mesh.managed + 0x10;
    memory.pointer(link, 0);
    bad(&memory, mesh.native, "mesh_native", link, "NullUnityMesh");
    // The managed object has another native one by now.
    memory.pointer(link, other.native);
    bad(&memory, mesh.native, "mesh_native", other.native, INVALID);
    memory.pointer(link, mesh.native);
    // The memory is free, or that of another object.
    let table = memory.word(mesh.native);
    memory.pointer(mesh.native, 0);
    bad(&memory, mesh.native, "mesh_type", mesh.native, INVALID);
    memory.pointer(mesh.native, table);
    // A GameObject, a Texture2D, a MeshFilter and a SkinnedMeshRenderer.
    for kind in [1, 28, 33, 137] {
        memory.native_type(table, kind);
        let report = bad(&memory, mesh.native, "mesh_type", mesh.native, INVALID);
        assert_eq!(report["error"]["type_id"], kind);
        assert!(report.get("vertex_count").is_none());
    }
}

#[test]
fn what_is_not_kept_for_the_cpu_is_unsupported() {
    for (offset, value, at) in [
        // Compressed, streamed with a short and a long path, still uploaded, and not readable.
        (0x80, vec![1], 0x80),
        (0x1a7, vec![0x1e], 0x198),
        (
            0x198,
            [&[40, 0, 0, 0, 0, 0, 0, 0][..], &[0; 7], &[0x40]].concat(),
            0x198,
        ),
        (0x170, vec![0, 1], 0x170),
        (0x81, vec![0], 0x81),
    ] {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        memory.put(mesh.native + offset, &value);
        let at = mesh.native + at;
        let report = bad(&memory, mesh.native, "mesh_storage", at, UNSUPPORTED);
        // What is known without the data stays.
        assert_eq!(report["vertex_count"], 5);
        assert_eq!(report["index_count"], 9);
        assert_eq!(report["readable"], offset != 0x81);
        // That is also the reason if nothing else is there.
        memory.pointer(mesh.native + 0x28, 0);
        bad(&memory, mesh.native, "mesh_storage", at, UNSUPPORTED);
    }

    // Only one of the two buffers was freed.
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let at = mesh.shared + 0xa0;
    memory.pointer(at, 0);
    let report = read(&memory, query(mesh.native, VERTICES, 64));
    is(&report, "mesh_storage", at, UNSUPPORTED);
    good(&memory, query(mesh.native, INDICES, 64));
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let at = mesh.shared + 0xa8;
    memory.pointer(at, 0);
    for size in [18, 0] {
        memory.pointer(mesh.shared + 0xb8, size);
        let submesh = MeshPart::Indices { submesh: Some(0) };
        for part in [INDICES, submesh] {
            let report = read(&memory, query(mesh.native, part, 64));
            is(&report, "mesh_storage", at, UNSUPPORTED);
            let count = if size == 0 { Value::Null } else { json!(9) };
            assert_eq!(report["index_count"], count);
        }
    }
    good(&memory, query(mesh.native, VERTICES, 64));
}

#[test]
fn a_layout_that_is_not_known_is_unsupported() {
    // A stream, format and dimension that there are not.
    for (offset, value) in [(0, 4), (2, 12), (2, 255), (3, 5)] {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        let at = mesh.shared + 8 + 4;
        memory.put(at + offset, &[value]);
        bad(&memory, mesh.native, "mesh_vertex_layout", at, UNSUPPORTED);
    }
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let at = mesh.shared + 0xc8;
    memory.put(at, &[2]);
    let report = bad(&memory, mesh.native, "mesh_index_format", at, UNSUPPORTED);
    assert_eq!(report["error"]["value"], 2);
    // The player has another size for a format.
    for index in 0..12 {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        memory.put(mesh.formats + index, &[3]);
        bad(
            &memory,
            mesh.native,
            "mesh_vertex_layout",
            mesh.formats,
            UNSUPPORTED,
        );
    }
}

#[test]
fn sizes_that_do_not_fit_are_an_error() {
    let int = |value: u32| value.to_le_bytes().to_vec();
    let long = |value: u64| value.to_le_bytes().to_vec();
    for (offset, value, at, stage) in [
        // A channel past its stream.
        (8 + 4 + 1, vec![17], 8 + 4, "mesh_vertex_layout"),
        // The mask, offset and stride of a stream that is used, and of one that is not.
        (0x40, int(1), 0x40, "mesh_vertex_layout"),
        (0x44, int(16), 0x40, "mesh_vertex_layout"),
        (0x48, int(32), 0x40, "mesh_vertex_layout"),
        (0x48, int(u32::MAX), 0x40, "mesh_vertex_layout"),
        (0x54, int(4), 0x4c, "mesh_vertex_layout"),
        (0x70, int(24), 0x70, "mesh_vertex_layout"),
        (0x74, int(3), 0x74, "mesh_vertex_layout"),
        (0x78, int(6), 0x80, "mesh_vertex_layout"),
        (0x78, int(u32::MAX), 0x80, "mesh_vertex_layout"),
        (0x80, long(139), 0x80, "mesh_vertex_layout"),
        (0x80, long(u64::MAX), 0x80, "mesh_vertex_layout"),
        (0xb8, long(17), 0xb8, "mesh_data"),
        (0xd0, long(0), 0xd0, "mesh_submeshes"),
        (0xd0, long(u64::MAX - 7), 0xd0, "mesh_submeshes"),
    ] {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        memory.put(mesh.shared + offset, &value);
        bad(&memory, mesh.native, stage, mesh.shared + at, INVALID);
    }
    let (mut memory, mesh) = scene(&INTERLEAVED);
    let at = mesh.shared + 0xe0;
    memory.pointer(at, 4097);
    bad(&memory, mesh.native, "mesh_submeshes", at, UNSUPPORTED);
    for shared in [0, mesh.shared + 1, u64::MAX - 7] {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        let at = mesh.native + 0x28;
        memory.pointer(at, shared);
        bad(&memory, mesh.native, "mesh_data", at, INVALID);
    }

    // A second stream that starts after 4 GiB.
    let (mut memory, mesh) = scene(&STREAMED);
    memory.put(mesh.shared + 0x78, &int(u32::MAX));
    let at = mesh.shared + 0x40 + 2 * 12;
    bad(&memory, mesh.native, "mesh_vertex_layout", at, INVALID);

    // The data itself is only looked at if it is asked for.
    for (part, other, offset) in [(VERTICES, INDICES, 0xa0), (INDICES, VERTICES, 0xa8)] {
        for data in [0x10, 0x7fff_fffe_fff8, u64::MAX - 8] {
            let (mut memory, mesh) = scene(&INTERLEAVED);
            let at = mesh.shared + offset;
            memory.pointer(at, data);
            let report = read(&memory, query(mesh.native, part, 64));
            is(&report, "mesh_data", at, INVALID);
            good(&memory, query(mesh.native, other, 64));
        }
    }
}

#[test]
fn a_submesh_has_to_be_within_the_indices() {
    for (offset, value) in [
        (0x20, 1),
        (0x20, 14),
        (0x20, u32::MAX),
        (0x24, 4),
        (0x24, u32::MAX),
    ] {
        let (mut memory, mesh) = scene(&INTERLEAVED);
        let second = mesh.submeshes + 0x38;
        memory.put(second + offset, &value.to_le_bytes());
        let part = MeshPart::Indices { submesh: Some(1) };
        let report = read(&memory, query(mesh.native, part, 64));
        is(&report, "mesh_submeshes", second + 0x20, INVALID);
        // The others are still there.
        let part = MeshPart::Indices { submesh: Some(0) };
        good(&memory, query(mesh.native, part, 64));
        good(&memory, query(mesh.native, INDICES, 64));
    }
}

#[test]
fn data_that_cannot_be_read_names_its_page() {
    let shape = MeshShape {
        vertex_count: 500,
        ..INTERLEAVED
    };
    let (memory, mesh) = scene(&shape);
    let page = (mesh.vertices + 0x1000) & !0xfff;
    let target = Target {
        hole: page..page + 1,
        ..Target::new(&memory)
    };
    let report = inspect_mesh(&target, &query(mesh.native, VERTICES, 1 << 20)).unwrap();
    is(&report, "mesh_payload", page, "ReadFailed");
    // What is before it can still be read.
    let before = (page - mesh.vertices) as usize;
    let report = inspect_mesh(&target, &query(mesh.native, VERTICES, before)).unwrap();
    assert_eq!(report["payload"]["raw_hex"], bytes(0..before, texture_byte));
}

#[test]
fn a_mesh_that_changes_while_it_is_read_has_no_bytes() {
    let (memory, mesh) = scene(&INTERLEAVED);
    for (part, data) in [(VERTICES, mesh.vertices), (INDICES, mesh.indices)] {
        for at in [
            mesh.native,
            mesh.native + 8,
            mesh.native + 0x28,
            mesh.native + 0x80,
            mesh.native + 0x170,
            mesh.managed + 0x10,
            mesh.shared + 8,
            mesh.shared + 0x44,
            mesh.shared + 0x78,
            mesh.shared + 0xa0,
            mesh.shared + 0xa8,
            mesh.shared + 0xb8,
            mesh.shared + 0xc8,
            mesh.submeshes + 0x24,
            mesh.submeshes + 0x38 + 0x2c,
        ] {
            let target = Target {
                data: data..data + 1,
                change: Some((at, vec![0x5a])),
                ..Target::new(&memory)
            };
            let report = inspect_mesh(&target, &query(mesh.native, part, 64)).unwrap();
            is(&report, "mesh_payload", mesh.native, "ChangedUnityMesh");
        }
    }
}

#[test]
fn another_version_of_unity_is_not_guessed() {
    for version in [0, 1] {
        let shape = MeshShape {
            version,
            ..INTERLEAVED
        };
        let (_, mesh) = scene(&shape);
        for (index, function) in PLAYERS[version].functions.iter().enumerate() {
            // The first byte and the last of each part.
            for (at, code) in function.code {
                for at in [*at, at + code.len() - 1] {
                    let (mut memory, _) = scene(&shape);
                    let at = mesh.functions[index] + at as u64;
                    let byte = memory.word(at) as u8;
                    memory.put(at, &[byte ^ 1]);
                    let report = read(&memory, query(mesh.native, VERTICES, 64));
                    is(&report, "mesh_layout", mesh.functions[index], UNSUPPORTED);
                    assert!(report.get("vertex_count").is_none());
                }
            }
        }
        for (slot, _) in SLOTS {
            let (mut memory, _) = scene(&shape);
            let at = memory.word(mesh.native) + slot;
            memory.pointer(at, 0);
            let report = read(&memory, query(mesh.native, VERTICES, 64));
            assert_eq!(report["error"]["stage"], "mesh_layout");
            assert!(report.get("vertex_count").is_none());
        }
    }
}
