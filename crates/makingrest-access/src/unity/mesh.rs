//! The raw vertex and index buffers that a native Mesh keeps for the CPU, and how they are laid out.
//!
//! Where these are is known for the Windows x64 players of Unity 6000.0.85f2 and 6000.3.31f1 with the
//! symbols of the same build, and is the same in both. A Mesh has no getters for it, so the code that
//! copies, lays out, uploads and loads it is followed from its virtual table, and all of it has to be
//! exactly what is known. See [`code`].
//!
//! Only a readable Mesh without compression is read. Nothing is decoded, and what is only on the GPU,
//! streamed or stripped is an error.

mod code;

use self::code::{PLAYERS, Player, SLOTS, Target};
use super::native::{Subject, has_code, int, word};
use super::{
    INSTANCE_ID, USER_SPACE, active_error, plausible_pointer, read_pages, staged_error, unity_bytes,
};
use crate::roots::MemoryAccess;
use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};

const MESH: Subject = Subject {
    name: "Mesh",
    class_stage: "mesh_class",
    native_stage: "mesh_native",
    null: "NullUnityMesh",
    invalid: "InvalidUnityMesh",
    unsupported: "UnsupportedUnityMesh",
};
const TYPE_STAGE: &str = "mesh_type";
const LAYOUT: &str = "mesh_layout";
const STATE: &str = "mesh_state";
const STORAGE: &str = "mesh_storage";
const DATA: &str = "mesh_data";
const VERTEX_LAYOUT: &str = "mesh_vertex_layout";
const INDEX_FORMAT: &str = "mesh_index_format";
const SUBMESHES: &str = "mesh_submeshes";
const PAYLOAD: &str = "mesh_payload";

/// How many bytes are returned unless more are asked for, and the most that can be.
pub const DEFAULT_MESH_BYTES: usize = 1 << 20;
pub const MAX_MESH_BYTES: usize = 16 << 20;
/// How many streams the vertices of a mesh can be in.
pub const VERTEX_STREAMS: usize = 4;

/// The persistent type ID.
const TYPE: u32 = 43;
/// The most submeshes that are read.
const MAX_SUBMESHES: u64 = 4096;
const SUBMESH_SIZE: usize = 0x38;
/// Each stream but the first starts at a multiple of this.
const STREAM_ALIGNMENT: u64 = 16;

/// The channels, as `UnityEngine.Rendering.VertexAttribute` names them.
const ATTRIBUTES: [&str; 14] = [
    "Position",
    "Normal",
    "Tangent",
    "Color",
    "TexCoord0",
    "TexCoord1",
    "TexCoord2",
    "TexCoord3",
    "TexCoord4",
    "TexCoord5",
    "TexCoord6",
    "TexCoord7",
    "BlendWeight",
    "BlendIndices",
];

/// The formats, as `UnityEngine.Rendering.VertexAttributeFormat` names them, and the bytes of a value.
const FORMATS: [(&str, u8); 12] = [
    ("Float32", 4),
    ("Float16", 2),
    ("UNorm8", 1),
    ("SNorm8", 1),
    ("UNorm16", 2),
    ("SNorm16", 2),
    ("UInt8", 1),
    ("SInt8", 1),
    ("UInt16", 2),
    ("SInt16", 2),
    ("UInt32", 4),
    ("SInt32", 4),
];

/// The names of `UnityEngine.MeshTopology`, and of the strip that it leaves out.
const TOPOLOGIES: [&str; 6] = [
    "Triangles",
    "TriangleStrip",
    "Quads",
    "Lines",
    "LineStrip",
    "Points",
];

/// Which mesh is read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeshAt {
    Native(u64),
    /// By its managed `UnityEngine.Mesh`.
    Managed(u64),
}

/// Which bytes of a mesh are read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeshPart {
    /// Those of one stream, or all of them with the gaps between the streams.
    Vertices { stream: Option<u32> },
    /// Those of one submesh, or all of them.
    Indices { submesh: Option<u32> },
}

/// What [`inspect_mesh`] reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshQuery {
    pub mesh: MeshAt,
    pub part: MeshPart,
    /// The most bytes of the part that are returned, 1 to [`MAX_MESH_BYTES`].
    pub max_bytes: usize,
}

impl MeshQuery {
    /// Refuses what no mesh can have.
    pub fn check(&self) -> WbResult<()> {
        let (MeshAt::Native(address) | MeshAt::Managed(address)) = self.mesh;
        if !plausible_pointer(address) {
            return Err(TypedFailure::invalid_argument(
                format!("0x{address:x} is not an aligned user-space address"),
                "pass the address of a native Mesh, or of its managed object as such",
            ));
        }
        if let MeshPart::Vertices {
            stream: Some(stream),
        } = self.part
            && stream as usize >= VERTEX_STREAMS
        {
            return Err(TypedFailure::invalid_argument(
                format!("there is no vertex stream {stream}"),
                "a mesh has streams 0 to 3",
            ));
        }
        if !(1..=MAX_MESH_BYTES).contains(&self.max_bytes) {
            return Err(TypedFailure::invalid_argument(
                format!(
                    "a limit of {} bytes is outside 1..={MAX_MESH_BYTES}",
                    self.max_bytes
                ),
                "ask for at most 16 MiB of a mesh",
            ));
        }
        Ok(())
    }
}

/// What a native Mesh says of itself.
#[derive(PartialEq)]
struct Mesh {
    table: u64,
    instance_id: i32,
    shared: u64,
    compression: u8,
    readable: bool,
    /// The command that still loads the mesh.
    command: u64,
    /// Whether it has the path of a file that its data is streamed from.
    streamed: bool,
}

impl Mesh {
    fn read(root: &dyn MemoryAccess, native: u64) -> Result<Self, Value> {
        let bytes = unity_bytes(root, native, 0, 0x1a8, STATE)?;
        Ok(Self {
            table: word(&bytes, 0),
            instance_id: int(&bytes, INSTANCE_ID as usize),
            shared: word(&bytes, 0x28),
            compression: bytes[0x80],
            readable: bytes[0x81] != 0,
            command: word(&bytes, 0x170),
            // A short string is in its own object, with what is left of the room for it at the end.
            streamed: match bytes[0x1a7] {
                left @ ..0x40 => left != 0x1f,
                _ => word(&bytes, 0x198) != 0,
            },
        })
    }

    /// Whether the mesh is one that keeps its data for the CPU.
    fn check_storage(&self, native: u64) -> Result<(), Value> {
        let (offset, message) = if self.compression != 0 {
            (0x80, "the mesh is compressed")
        } else if self.streamed {
            (0x198, "the data of the mesh is streamed from a file")
        } else if self.command != 0 {
            (0x170, "the mesh is still uploaded to the GPU")
        } else if !self.readable {
            (0x81, "the mesh is not readable, so its data is on the GPU")
        } else {
            return Ok(());
        };
        Err(MESH.unsupported(STORAGE, native + offset, message))
    }
}

/// A channel of the vertices, as the player keeps it.
#[derive(Clone, Copy, PartialEq)]
struct Channel {
    stream: u8,
    offset: u8,
    format: u8,
    /// How many values a vertex has in the low four bits. The others are not part of the layout.
    dimension: u8,
}

impl Channel {
    fn is_set(self) -> bool {
        [self.stream, self.offset, self.format, self.dimension] != [0; 4]
    }

    fn values(self) -> u8 {
        self.dimension & 0xf
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Stream {
    channels: u32,
    offset: u32,
    stride: u32,
}

/// The `SharedMeshData` of a mesh.
#[derive(PartialEq)]
struct SharedData {
    channels: [Channel; ATTRIBUTES.len()],
    streams: [Stream; VERTEX_STREAMS],
    vertex_size: u32,
    channel_mask: u32,
    vertex_count: u32,
    vertex_data_size: u64,
    vertices: u64,
    indices: u64,
    index_data_size: u64,
    index_format: u32,
    submeshes: u64,
    submesh_count: u64,
}

impl SharedData {
    fn read(root: &dyn MemoryAccess, address: u64) -> Result<Self, Value> {
        let bytes = unity_bytes(root, address, 0, 0xe8, DATA)?;
        let uint = |at| int(&bytes, at) as u32;
        Ok(Self {
            channels: std::array::from_fn(|index| {
                let at = 8 + index * 4;
                Channel {
                    stream: bytes[at],
                    offset: bytes[at + 1],
                    format: bytes[at + 2],
                    dimension: bytes[at + 3],
                }
            }),
            streams: std::array::from_fn(|index| {
                let at = 0x40 + index * 12;
                Stream {
                    channels: uint(at),
                    offset: uint(at + 4),
                    stride: uint(at + 8),
                }
            }),
            vertex_size: uint(0x70),
            channel_mask: uint(0x74),
            vertex_count: uint(0x78),
            vertex_data_size: word(&bytes, 0x80),
            vertices: word(&bytes, 0xa0),
            indices: word(&bytes, 0xa8),
            index_data_size: word(&bytes, 0xb8),
            index_format: uint(0xc8),
            submeshes: word(&bytes, 0xd0),
            submesh_count: word(&bytes, 0xe0),
        })
    }

    /// Whether the streams and the size are those that the player makes of the channels, as
    /// `VertexDataInfo::UpdateImplicitData` does.
    fn check_vertices(&self, address: u64) -> Result<(), Value> {
        let invalid =
            |offset, message: &str| Err(MESH.invalid(VERTEX_LAYOUT, address + offset, message));
        let mut streams = [Stream::default(); VERTEX_STREAMS];
        let mut mask = 0;
        for (index, channel) in self.channels.iter().enumerate() {
            if !channel.is_set() {
                continue;
            }
            let at = 8 + index as u64 * 4;
            let known = (
                streams.get_mut(usize::from(channel.stream)),
                FORMATS.get(usize::from(channel.format)),
            );
            let (Some(stream), Some((_, size)), 0..=4) = (known.0, known.1, channel.values())
            else {
                let message = "the stream, format or dimension of a channel is not known";
                return Err(MESH.unsupported(VERTEX_LAYOUT, address + at, message));
            };
            mask |= 1 << index;
            stream.channels |= 1 << index;
            stream.stride += u32::from(size * channel.values());
        }
        for (index, channel) in self.channels.iter().enumerate() {
            if channel.values() == 0 {
                continue;
            }
            let end = u32::from(channel.offset) + u32::from(channel_size(*channel));
            if end > streams[usize::from(channel.stream)].stride {
                return invalid(
                    8 + index as u64 * 4,
                    "a channel is not within the vertices of its stream",
                );
            }
        }
        let count = u64::from(self.vertex_count);
        let mut end = 0u64;
        for (index, (stream, own)) in streams.iter_mut().zip(&self.streams).enumerate() {
            let at = 0x40 + index as u64 * 12;
            if stream.stride != 0 {
                let start = if index == 0 {
                    0
                } else {
                    end.next_multiple_of(STREAM_ALIGNMENT)
                };
                let Ok(offset) = u32::try_from(start) else {
                    return invalid(at, "a stream starts after the first 4 GiB");
                };
                stream.offset = offset;
                end = start + count * u64::from(stream.stride);
            }
            if stream != own {
                return invalid(at, "a stream is not the one that its channels make");
            }
        }
        if self.vertex_size != streams.iter().map(|stream| stream.stride).sum::<u32>() {
            return invalid(0x70, "the size of a vertex is not that of its channels");
        }
        if self.channel_mask != mask {
            return invalid(0x74, "the mask of channels is not that of the channels");
        }
        if self.vertex_data_size != end {
            return invalid(0x80, "the size of the vertices is not that of the streams");
        }
        Ok(())
    }

    /// The bytes of an index.
    fn index_size(&self, address: u64) -> Result<u64, Value> {
        let size = match self.index_format {
            0 => 2,
            1 => 4,
            value => {
                let message = "the index format is not known";
                let mut error = MESH.unsupported(INDEX_FORMAT, address + 0xc8, message);
                error["value"] = json!(value);
                return Err(error);
            }
        };
        if !self.index_data_size.is_multiple_of(size) {
            let message = "the indices end within one";
            return Err(MESH.invalid(DATA, address + 0xb8, message));
        }
        Ok(size)
    }

    fn submeshes(&self, root: &dyn MemoryAccess, address: u64) -> Result<Vec<Submesh>, Value> {
        if self.submesh_count == 0 {
            return Ok(Vec::new());
        }
        if self.submesh_count > MAX_SUBMESHES {
            let message = format!("the mesh has more than {MAX_SUBMESHES} submeshes");
            return Err(MESH.unsupported(SUBMESHES, address + 0xe0, &message));
        }
        if !plausible_pointer(self.submeshes) {
            let message = "the submeshes are not at an aligned user-space address";
            return Err(MESH.invalid(SUBMESHES, address + 0xd0, message));
        }
        let size = self.submesh_count as usize * SUBMESH_SIZE;
        let bytes = unity_bytes(root, self.submeshes, 0, size, SUBMESHES)?;
        let submesh = |bytes: &[u8; SUBMESH_SIZE]| {
            let uint = |at| int(bytes, at) as u32;
            Submesh {
                first_byte: uint(0x20),
                index_count: uint(0x24),
                topology: int(bytes, 0x28),
                base_vertex: int(bytes, 0x2c),
                first_vertex: uint(0x30),
                vertex_count: uint(0x34),
            }
        };
        Ok(bytes
            .as_chunks::<SUBMESH_SIZE>()
            .0
            .iter()
            .map(submesh)
            .collect())
    }
}

/// The bytes that a channel has in each vertex, if its format is known.
fn channel_size(channel: Channel) -> u8 {
    FORMATS
        .get(usize::from(channel.format))
        .map_or(0, |(_, size)| size * channel.values())
}

#[derive(PartialEq)]
struct Submesh {
    first_byte: u32,
    index_count: u32,
    topology: i32,
    base_vertex: i32,
    first_vertex: u32,
    vertex_count: u32,
}

/// What is known of a mesh before its bytes are read.
struct Described {
    shared: SharedData,
    submeshes: Vec<Submesh>,
    index_size: u64,
}

/// Where the bytes of a part are: in the data that starts at `data`.
struct Place {
    data: u64,
    offset: u64,
    size: u64,
}

/// Reports a native Mesh and the raw bytes of its vertices or indices, in Unity 6000.0.85f2 and
/// 6000.3.31f1.
///
/// The report has the `native` address, the `managed` object or null if it has none, `instance_id`,
/// `readable`, `compression`, `vertex_count`, `vertex_data_size`, the `vertex_channels` that are used
/// with `attribute`, `stream`, `offset` in a vertex, `format` and `dimension`, the `vertex_streams`
/// with `index`, `offset`, `stride` and `size`, `index_format` with `name` and `value`, `index_count`
/// (null if the indices were freed), `index_data_size`, and the `submeshes` with `index_start`,
/// `index_count`, `topology`, `base_vertex`, `first_vertex` and `vertex_count`.
///
/// The `payload` has its `kind`, the `stream` or `submesh` that was asked for or null for all,
/// `offset` in the vertex or index data, `address` (null if it is empty) and `size`, and the first
/// `bytes_read` of these as `raw_hex`. `truncated` says whether that leaves out some. All vertices
/// have each stream after the other, with gaps of up to 15 bytes between them. The indices are as they
/// are kept, without the base vertex.
///
/// If `ok` is false, `error` has the `stage` that failed, and what was known before it is still
/// there. A mesh that is compressed, streamed, stripped or only on the GPU is an
/// `UnsupportedUnityMesh`. One that changes while it is read is a `ChangedUnityMesh`, without its
/// bytes.
pub fn inspect_mesh(root: &dyn MemoryAccess, query: &MeshQuery) -> WbResult<Value> {
    query.check()?;
    let mut out = json!({"ok": false});
    match add_mesh(root, query, &mut out) {
        Ok(()) => out["ok"] = json!(true),
        Err(error) => out["error"] = error,
    }
    Ok(out)
}

fn add_mesh(root: &dyn MemoryAccess, query: &MeshQuery, out: &mut Value) -> Result<(), Value> {
    let native = match query.mesh {
        MeshAt::Native(native) => native,
        MeshAt::Managed(object) => {
            out["managed"] = json!(format!("0x{object:x}"));
            MESH.native_of(root, object)?
        }
    };
    out["native"] = json!(format!("0x{native:x}"));
    MESH.check_type(root, native, TYPE, TYPE_STAGE)?;
    let managed = MESH.managed_of(root, native)?;
    out["managed"] = json!(managed.map(|object| format!("0x{object:x}")));
    check_code(root, native)?;

    let mesh = Mesh::read(root, native)?;
    out["instance_id"] = json!(mesh.instance_id);
    out["readable"] = json!(mesh.readable);
    out["compression"] = json!(mesh.compression);
    let described = describe(root, native, &mesh, out);
    // One without data for the CPU can also lack what describes it, and that is why.
    mesh.check_storage(native)?;
    let described = described?;
    let (place, mut payload) = find_part(native, &mesh, &described, query.part)?;

    let len = place.size.min(query.max_bytes as u64) as usize;
    let address = place.data + place.offset;
    let (bytes, failed) = read_pages(root, address, len);
    if let Some(error) = failed {
        return Err(staged_error(PAYLOAD, address + bytes.len() as u64, error));
    }
    // The mesh could be destroyed, changed or replaced by now, and its memory another's.
    let same = Mesh::read(root, native)? == mesh
        && MESH.managed_of(root, native).ok() == Some(managed)
        && SharedData::read(root, mesh.shared)? == described.shared
        && described.shared.submeshes(root, mesh.shared)? == described.submeshes;
    if !same {
        let message = "the mesh changed while it was read".into();
        return Err(active_error(PAYLOAD, native, "ChangedUnityMesh", message));
    }
    payload["offset"] = json!(place.offset);
    payload["address"] = json!((place.size != 0).then(|| format!("0x{address:x}")));
    payload["size"] = json!(place.size);
    payload["bytes_read"] = json!(bytes.len());
    payload["truncated"] = json!((bytes.len() as u64) < place.size);
    payload["raw_hex"] = json!(hex(&bytes));
    out["payload"] = payload;
    Ok(())
}

/// Adds how the vertices and indices of a mesh are laid out.
fn describe(
    root: &dyn MemoryAccess,
    native: u64,
    mesh: &Mesh,
    out: &mut Value,
) -> Result<Described, Value> {
    let address = mesh.shared;
    if !plausible_pointer(address) {
        let message = "the data of the mesh is not at an aligned user-space address";
        return Err(MESH.invalid(DATA, native + 0x28, message));
    }
    let shared = SharedData::read(root, address)?;
    out["vertex_count"] = json!(shared.vertex_count);
    shared.check_vertices(address)?;
    out["vertex_data_size"] = json!(shared.vertex_data_size);
    let channels = shared.channels.iter().zip(ATTRIBUTES);
    let channels = channels.filter(|(channel, _)| channel.values() != 0);
    let channels = channels.map(|(channel, attribute)| {
        json!({
            "attribute": attribute,
            "stream": channel.stream,
            "offset": channel.offset,
            "format": FORMATS[usize::from(channel.format)].0,
            "dimension": channel.values(),
        })
    });
    out["vertex_channels"] = channels.collect();
    let streams = shared.streams.iter().enumerate();
    let streams = streams.filter(|(_, stream)| stream.stride != 0);
    let streams = streams.map(|(index, stream)| {
        json!({
            "index": index,
            "offset": stream.offset,
            "stride": stream.stride,
            "size": u64::from(stream.stride) * u64::from(shared.vertex_count),
        })
    });
    out["vertex_streams"] = streams.collect();

    let index_size = shared.index_size(address)?;
    let name = if index_size == 2 { "UInt16" } else { "UInt32" };
    out["index_format"] = json!({"name": name, "value": shared.index_format});
    let submeshes = shared.submeshes(root, address)?;
    let freed = is_freed(&shared, &submeshes);
    out["index_count"] = json!((!freed).then_some(shared.index_data_size / index_size));
    out["index_data_size"] = json!(shared.index_data_size);
    let listed = submeshes.iter().map(|submesh| {
        let topology = usize::try_from(submesh.topology).ok();
        let topology = topology.and_then(|value| TOPOLOGIES.get(value));
        json!({
            "index_start": u64::from(submesh.first_byte) / index_size,
            "index_count": submesh.index_count,
            "topology": {"name": topology, "value": submesh.topology},
            "base_vertex": submesh.base_vertex,
            "first_vertex": submesh.first_vertex,
            "vertex_count": submesh.vertex_count,
        })
    });
    out["submeshes"] = listed.collect();
    Ok(Described {
        shared,
        submeshes,
        index_size,
    })
}

/// Whether there are no indices any more, but submeshes that use some.
fn is_freed(shared: &SharedData, submeshes: &[Submesh]) -> bool {
    shared.index_data_size == 0 && submeshes.iter().any(|submesh| submesh.index_count != 0)
}

/// Where the part of a mesh is, and the start of its report.
fn find_part(
    native: u64,
    mesh: &Mesh,
    described: &Described,
    part: MeshPart,
) -> Result<(Place, Value), Value> {
    let Described {
        shared,
        submeshes,
        index_size,
    } = described;
    let missing = |message| active_error(PAYLOAD, native, "InvalidArgument", message);
    let (data, at, full, freed) = match part {
        MeshPart::Vertices { .. } => (shared.vertices, 0xa0, shared.vertex_data_size, false),
        MeshPart::Indices { .. } => {
            let freed = is_freed(shared, submeshes);
            (shared.indices, 0xa8, shared.index_data_size, freed)
        }
    };
    let at = mesh.shared + at;
    if freed || data == 0 && full != 0 {
        let message = "the mesh does not keep this data for the CPU";
        return Err(MESH.unsupported(STORAGE, at, message));
    }
    let end = data.checked_add(full);
    if full != 0 && (!USER_SPACE.contains(&data) || end.is_none_or(|end| end > USER_SPACE.end)) {
        return Err(MESH.invalid(DATA, at, "the data is not in user space"));
    }
    let (offset, size, payload) = match part {
        MeshPart::Vertices { stream } => {
            let (offset, size) = match stream {
                None => (0, full),
                Some(index) => {
                    let used = shared.streams.get(index as usize);
                    let used = used.filter(|stream| stream.stride != 0).ok_or_else(|| {
                        missing(format!("the mesh has no vertices in stream {index}"))
                    })?;
                    let size = u64::from(used.stride) * u64::from(shared.vertex_count);
                    (used.offset.into(), size)
                }
            };
            (offset, size, json!({"kind": "vertices", "stream": stream}))
        }
        MeshPart::Indices { submesh } => {
            let (offset, size) = match submesh {
                None => (0, full),
                Some(index) => {
                    let used = submeshes.get(index as usize).ok_or_else(|| {
                        let count = submeshes.len();
                        missing(format!(
                            "the mesh has no submesh {index}, only {count} from 0 on"
                        ))
                    })?;
                    let offset = u64::from(used.first_byte);
                    let size = u64::from(used.index_count) * index_size;
                    if !offset.is_multiple_of(*index_size) || offset + size > full {
                        let at = shared.submeshes + u64::from(index) * SUBMESH_SIZE as u64 + 0x20;
                        let message = "the submesh is not within the indices";
                        return Err(MESH.invalid(SUBMESHES, at, message));
                    }
                    (offset, size)
                }
            };
            (offset, size, json!({"kind": "indices", "submesh": submesh}))
        }
    };
    Ok((Place { data, offset, size }, payload))
}

/// Whether the code of the mesh is all that of one known player.
fn check_code(root: &dyn MemoryAccess, native: u64) -> Result<(), Value> {
    let mut failed: Option<(usize, Value)> = None;
    for player in &PLAYERS {
        match follow_code(root, native, player) {
            Ok(()) => return Ok(()),
            // The player that is known up to the later function is the more likely one.
            Err(other) => {
                if failed.as_ref().is_none_or(|(index, _)| other.0 > *index) {
                    failed = Some(other);
                }
            }
        }
    }
    Err(failed.expect("there are known players").1)
}

/// Follows the code of a mesh as far as it is that of `player`. An error has the index of the function
/// that is not.
fn follow_code(
    root: &dyn MemoryAccess,
    native: u64,
    player: &Player,
) -> Result<(), (usize, Value)> {
    let mut places = [0; code::FUNCTIONS];
    for (slot, index) in SLOTS {
        let place = MESH.virtual_method(root, native, slot, LAYOUT);
        places[index] = place.map_err(|error| (index, error))?;
    }
    for (index, function) in player.functions.iter().enumerate() {
        let at = places[index];
        let failed = |error| (index, error);
        if !has_code(root, at, function.code, LAYOUT).map_err(failed)? {
            let message = "the mesh is not that of a known version of Unity";
            return Err(failed(MESH.unsupported(LAYOUT, at, message)));
        }
        for (offset, target) in function.leads {
            let distance = unity_bytes(root, at, *offset as u64, 4, LAYOUT).map_err(failed)?;
            let next = at + *offset as u64 + 4;
            let to = next.wrapping_add_signed(int(&distance, 0).into());
            if !USER_SPACE.contains(&to) {
                let message = "the code does not lead to a user-space address";
                return Err(failed(MESH.invalid(LAYOUT, at, message)));
            }
            match target {
                Target::Function(index) => places[*index] = to,
                Target::Formats => check_formats(root, to).map_err(failed)?,
            }
        }
    }
    Ok(())
}

/// Whether the player's own table has the sizes of the vertex formats that are known here.
fn check_formats(root: &dyn MemoryAccess, table: u64) -> Result<(), Value> {
    let sizes = unity_bytes(root, table, 0, FORMATS.len(), VERTEX_LAYOUT)?;
    if !sizes.iter().eq(FORMATS.iter().map(|(_, size)| size)) {
        let message = "the player has other sizes for the vertex formats";
        return Err(MESH.unsupported(VERTEX_LAYOUT, table, message));
    }
    Ok(())
}
