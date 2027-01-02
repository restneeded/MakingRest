//! `makingrest-wb mem ...`

use crate::cmd::batch_refs::{
    Done, Reference, Selection, bad_reference, select_argument, take_id, take_references,
    take_selection,
};
use crate::cmd::layout::Layouts;
use crate::cmd::statics::batch_text;
use crate::common;
use crate::envelope::ErrorEnvelope;
use crate::remote_target::local_copy;
use clap::{Args, Subcommand, ValueEnum};
use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo, module_at};
use makingrest_access::unity::{
    CameraQuery, DEFAULT_MESH_BYTES, DEFAULT_TEXTURE_BYTES, GAME_OBJECT_LISTS, GameObjectManager,
    GameObjectQuery, MeshAt, MeshPart, MeshQuery, TextureAt, TextureQuery, inspect_cameras,
    inspect_game_object, inspect_game_objects, inspect_managed_object, inspect_mesh,
    inspect_texture, plausible_pointer,
};
use makingrest_access::{
    ComparePage, ComparePlan, Comparison, DiffFilter, IndexedLayout, ManagedSnapshot, NativeAccess,
    NativeWatch, NativeWatchPlan, PropertyRequest, RobloxLayout, Snapshot, Tape, TapeLabels,
    TargetIdentity, TournamentRequest, UnrealLayout, UnrealObjectFilter, UnrealObjectList,
    UnrealPage, UnrealSessionLayout, WatchFrame, WatchPlan, check_ref_depth, classify_properties,
    compare_bases, compare_tape, decode, indexed_minidump_unsupported, inspect_unreal_object,
    list_unreal_objects, managed_paths, managed_refs, native_probe_unsupported, open_entry_probe,
    open_native_probe, parse_path_offsets, read_roblox_camera, read_roblox_character, record_bases,
    resolve_indexed, roblox_minidump_unsupported, run_tournament, unreal_minidump_unsupported,
    unreal_refs, watch_managed, watch_native,
};
use makingrest_bindb::Feature;
use makingrest_bindb::visual::{ROBRUN_ENTITIES, ReadyRole};
use makingrest_static::same_file;
use makingrest_static::signature::find_all;
use makingrest_wbcore::address::{AddressRef, PointerPath, static_path_module};
use makingrest_wbcore::ids::{ValueType, parse_u64_any};
use makingrest_wbcore::{BinaryId, BinaryInfo, Mode, TypedFailure, WbResult, now_ms, state_dir};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::cell::{LazyCell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

#[derive(Args, Clone, Debug, Default)]
pub struct TargetArgs {
    #[arg(long)]
    pub pid: Option<u32>,
    /// Use the pid from the session file.
    #[arg(long)]
    pub session: bool,
    /// `auto`, `process`, or `dma`. In a DMA session `auto` is `dma`.
    #[arg(long, default_value = "auto")]
    pub root: String,
    /// MemProcFS mount root for DMA.
    #[arg(long)]
    pub dma_root: Option<PathBuf>,
}

impl TargetArgs {
    fn open(&self) -> WbResult<(u32, Box<dyn MemoryAccess>)> {
        common::open_target(self.pid, self.session, &self.root, self.dma_root.as_deref())
    }
}

#[derive(Subcommand)]
pub enum MemCmd {
    /// Read and decode a typed value.
    Read(MemReadArgs),
    /// Write a typed value and read it back.
    Write(MemWriteArgs),
    /// List virtual memory regions.
    Regions(TargetArgs),
    /// List loaded modules.
    Modules(TargetArgs),
    /// Follow a pointer chain and read the final value.
    Ptr(MemPtrArgs),
    /// Read a struct from a layout string or the binary DB.
    Struct(MemStructArgs),
    /// Compare the same range at up to 16 bases, such as several objects of one class, over a few
    /// samples of one open target. Each of `rows` is a run of neighboring offsets with the same
    /// evidence. `across` says whether the bases had the `same` value in every sample, a
    /// `different` one, or either by sample (`mixed`), or is `not_compared` without two that could
    /// be read. The others name bases by their index, as in `0-3,5`: `stable` and `changed` over
    /// the samples, `pointer_like` if each value could be the address of an object (only with
    /// --width 8), `unreadable`, and `partly_unreadable` if only some samples have it. A base that
    /// fails has its error in `bases` and leaves the others. Values are not shown: read those of
    /// interest with `mem read` or `mem batch`.
    Compare(MemCompareArgs),
    /// Record what `mem compare` reads, and compare it later without the target.
    #[command(subcommand)]
    Tape(MemTapeCmd),
    /// Run up to 32 read, ptr, struct, compare, modules, regions, unity_gameobjects, unity_gameobject,
    /// unity_cameras, unity_objects, unity_object and unity_managed operations on one open target.
    Batch(MemBatchArgs),
    /// List the native GameObjects of any Unity game, with their native and managed components.
    /// Each also has its `layer` (0 to 31), its `tag` as the numeric ID that Unity keeps, its own
    /// state `active_self`, and `active_in_hierarchy`, which is false if it or an ancestor is
    /// inactive or belongs to an asset such as a prefab. One that cannot be read or is invalid is a
    /// `layer_error`, `tag_error`, `active_error` or `active_hierarchy_error` and leaves the rest.
    /// `scene` is the one that the root of its hierarchy is in, also that of `DontDestroyOnLoad`:
    /// its `handle`, `name`, `path`, `build_index`, `loading_state` (0 is unloaded, 2 loaded) and
    /// whether it is `loaded`. A `scene_error` has those of them that could be read.
    /// It and its components have the signed `instance_id` of their native objects. A component
    /// whose managed class inherits from `UnityEngine.Behaviour` has its own state `enabled`; no
    /// other has one. One that inherits from `UnityEngine.Renderer` has a `renderer` with its
    /// `enabled` and `visible` (Unity's `isVisible`), in Unity 6000.0 and 6000.3. Each can be an
    /// `instance_id_error`, `enabled_error` or `renderer_error` instead. `renderer` also has the
    /// world `bounds` (`center` and `extents`), the `address` and `instance_id` of up to 256
    /// `materials` (Unity's `sharedMaterials`) in the order of their slots, null where none is set,
    /// with `materials_truncated` if there are more, and for a SkinnedMeshRenderer a `skin` with the
    /// native Transforms `root_bone` and up to 512 `bones` in Unity's order, null where none is set.
    /// The latter also has `update_when_offscreen` (Unity's `updateWhenOffscreen`). It and a
    /// MeshRenderer have the `address` and `instance_id` of their `mesh` (Unity's `sharedMesh`, for
    /// a MeshRenderer that of the MeshFilter beside it), null where none is set. A
    /// `renderer_bounds_error`, as while Unity has yet to update them, `renderer_materials_error`,
    /// `renderer_skin_error`, `renderer_offscreen_error` or `renderer_mesh_error` leaves the rest
    /// of it. One that inherits from `UnityEngine.Animator` has an `animator` with the `address` and
    /// `instance_id` of its `controller` (Unity's `runtimeAnimatorController`) and `avatar`, null
    /// where none is set, or an `animator_controller_error` or `animator_avatar_error` instead. It
    /// also has `avatar_valid` and `avatar_human` (Unity's `Avatar.isValid` and `Avatar.isHuman`),
    /// null without an avatar, or an `animator_avatar_state_error` instead of these two. Its
    /// `human_bones` are null unless the avatar is human, and else the 55 bones in the order of
    /// Unity's internal slots: each has its `name` in `HumanBodyBones`, its number there as
    /// `human_body_bone`, and its native `transform`, null where none is mapped. An
    /// `animator_human_bones_error`, as while Unity has yet to bind them, leaves the rest. Its
    /// `layers` are what up to 32 layers of the controller play now, all at once, with
    /// `layers_truncated` if there are more, and null if no controller plays. Each has its `index`,
    /// `weight`, `current` state (`name_hash`, `full_path_hash`, `normalized_time` and `loop`) and
    /// `in_transition`, and in one the `next` state and the `transition` (`normalized_time`,
    /// `duration` and `has_fixed_duration`). An `animator_layers_error`, as while the controller has
    /// no state yet, leaves the rest. Its `parameters` are up to 256 of the same controller, with
    /// `parameters_truncated` if there are more, and null if none plays. Each has its `index`,
    /// `name_hash`, `type` (`float`, `int`, `bool` or `trigger`) and current `value`, and a null
    /// `name`. An `animator_parameters_error`, as while they keep changing, leaves the rest. Its
    /// `clips` are the AnimationClips that these layers play (Unity's `GetCurrentAnimatorClipInfo`
    /// and `GetNextAnimatorClipInfo`), up to 64 of each state, with `clips_truncated` if one has
    /// more, and null if no controller plays. Each has its `layer`, its `state` (`current` or
    /// `next`), the `address` and `instance_id` of the `clip`, its `weight`, and the address of its
    /// playable as `leaf`. An `animator_clips_error` leaves the rest. Its `playable_inputs` are what
    /// is directly connected to the playable of this controller, up to 256 in order, with
    /// `playable_inputs_truncated` if there are more, and null if none plays. Each is null if nothing
    /// is connected, or has its `index`, the address of its `playable`, its `weight`, and its `kind`:
    /// `animation_clip`, `animator_controller` or `mixer` where that is proven, else `custom`, as for
    /// a Timeline. `playable_inputs_recursive` is false, as their own inputs are not read. An
    /// `animator_playables_error` leaves the rest. Its `root_motion` has `apply`
    /// (Unity's `applyRootMotion`) and `has` (`hasRootMotion`), or an `animator_motion_error` for one
    /// that is not known. Its `update_mode` and `culling_mode` each have a `name` and a `value`, and
    /// `initialized` is Unity's `isInitialized`, or there is an `animator_schedule_error` for one that
    /// is not known. Both errors name it as `property`. One that inherits from `UnityEngine.Camera`
    /// has a `camera` with its `near`, `far`, vertical `field_of_view`, `aspect`, `culling_mask`,
    /// `orthographic`, `orthographic_size` and `viewport` (Unity's `rect`), whether Unity derives the
    /// aspect (`implicit_aspect`), and its `projection_mode` (`custom`, `implicit` or `physical`).
    /// `field_of_view_effective` is false if its stereo state lets a device replace that. A
    /// `camera_error` names a value that is left out as `property`, or is there instead of it all. Its
    /// matrices are `world_to_camera`, `projection` and `non_jittered_projection`, column-major, or there is
    /// a `camera_matrix_error`. Its `target_texture`, null where none is set, `target_display` and
    /// `main_camera_tag`, which is whether its GameObject has the tag `MainCamera`, can be a
    /// `camera_target_error`. `main` is whether Unity's `Camera.main` returns this one, or there is a
    /// `camera_main_error`. Cameras of inactive GameObjects are only in `mem unity-cameras`.
    /// One that inherits from `UnityEngine.Collider` has a `collider` with its `kind`, `enabled`,
    /// `is_trigger` and `contact_offset`. A `collider_state_error` names a value that is left out as
    /// `property`, or is there instead of it all. A box, sphere, capsule or CharacterController has a
    /// `shape` with its local `center` and its `size`, `radius`, `height` and `direction`, or a
    /// `collider_shape_error`. Its `bounds` in the world are computed from that and the current
    /// Transform, which PhysX can be behind. Those of the other kinds are only known while there is no
    /// shape in PhysX, as when it is inactive, and otherwise are a `collider_bounds_error`.
    /// One that inherits from `UnityEngine.Rigidbody` has a `rigidbody` with its `mass`,
    /// `linear_damping`, `angular_damping`, `use_gravity`, `is_kinematic`, `constraints`,
    /// `interpolation` and `collision_detection_mode`, in Unity 6000.0.85f2 and 6000.3.31f1. A
    /// `rigidbody_config_error` names one that is left out as `property`. Its `linear_velocity` and
    /// `angular_velocity` are what PhysX has now, zero without a body there as when it is inactive,
    /// or a `rigidbody_motion_error`. Both errors are there instead of it all if the native object
    /// is not certain.
    #[command(name = "unity-gameobjects")]
    UnityGameObjects(MemUnityGameObjectsArgs),
    /// Inspect one native Unity GameObject and its components, with its `layer`, `tag`,
    /// `active_self`, `active_in_hierarchy`, `scene` and `instance_id`, and the `instance_id`,
    /// `enabled`, `renderer`, `animator`, `camera`, `collider` and `rigidbody` of components, as in
    /// `mem unity-gameobjects`.
    #[command(name = "unity-gameobject")]
    UnityGameObject(MemUnityGameObjectArgs),
    /// List all native Cameras at once, also those that are disabled, inactive or part of a prefab,
    /// in Unity 6000.0.85f2 and 6000.3.31f1. Each has its `native` address, `instance_id`,
    /// `managed` object, `enabled` and `camera` as in `mem unity-gameobjects`, and its `game_object`
    /// without components. An error of one leaves the others. They are in the order of their
    /// `instance_id`, which is not the one they render in. `camera_count` has all, and `truncated`
    /// says whether `--limit` leaves out some. `main` is the Camera that Unity's `Camera.main`
    /// returns, also if it is left out, null if there is none, or a `main_error`. If `ok` is false,
    /// `error` says why Unity's objects are not found. Objects that cannot be told apart from a
    /// Camera are `object_errors`.
    #[command(name = "unity-cameras")]
    UnityCameras(MemUnityCamerasArgs),
    /// Read the raw bytes of one mip of a readable Texture2D in Unity 6000.0.85f2 and 6000.3.31f1, as
    /// `Texture2D.GetRawTextureData` has them, without decoding pixels. There is its `native` address,
    /// `managed` object (null if it has none), `instance_id`, `width`, `height`, `graphics_format`
    /// with Unity's `name` and `value`, `mip_count`, `readable`, and the `raw_data_size` of all mips.
    /// The `mip` has its `index`, `width`, `height`, `offset`, `address`, `row_size` and `size` in
    /// bytes, and the first `bytes_read` of them as `raw_hex`, with the bottom row first as Unity
    /// does. `truncated` says whether `--max-bytes` leaves out some. The format is without the color
    /// space, which Unity keeps apart. If `ok` is false, `error` has the `stage` and why: one that is
    /// compressed, streamed or only on the GPU is an `UnsupportedUnityTexture`.
    #[command(name = "unity-texture")]
    UnityTexture(MemUnityTextureArgs),
    /// Read the raw vertex or index bytes of a readable Mesh in Unity 6000.0.85f2 and 6000.3.31f1,
    /// without decoding them. There is its `native` address, `managed` object (null if it has none),
    /// `instance_id`, `readable`, `compression`, `vertex_count`, `vertex_data_size`, and the
    /// `vertex_channels` with Unity's `attribute` and `format`, the `stream`, `offset` in a vertex and
    /// `dimension`. The `vertex_streams` have their `index`, `offset`, `stride` and `size`. There is
    /// also `index_format`, `index_count` (null if the indices were freed), `index_data_size`, and the
    /// `submeshes` with `index_start`, `index_count`, `topology`, `base_vertex`, `first_vertex` and
    /// `vertex_count`. The `payload` has the `offset`, `address` and `size` in bytes of what was asked
    /// for, and the first `bytes_read` of them as `raw_hex`. `truncated` says whether `--max-bytes`
    /// leaves out some. All vertices are one stream after the other, with gaps of up to 15 bytes, and
    /// indices are without the base vertex. If `ok` is false, `error` has the `stage` and why: one that
    /// is compressed, streamed, stripped or only on the GPU is an `UnsupportedUnityMesh`.
    #[command(name = "unity-mesh")]
    UnityMesh(MemUnityMeshArgs),
    /// Describe the class of a managed IL2CPP object and its declared and inherited fields, with the
    /// values of primitive, string, reference, enum and struct fields. References are identified,
    /// not followed. The members of a struct are its `value.fields`, up to 4 structs deep and 512
    /// per field of the object, with offsets that count a 0x10-byte object header. A
    /// one-dimensional array has its `length` and up to 64 `items`, and all arrays together up to
    /// 1024 items and 128 KiB. A `List<T>` field is read like an array, with its size as `length`
    /// and its `capacity`. A `Dictionary<TKey, TValue>` field has up to 64 `items` with the `key`
    /// and `value` of an entry in use, whose `index` is its place among all entries. Up to 4096
    /// entries of each and 16384 of all are looked at, or it is `scan_truncated`, and it is an
    /// error if they do not agree with its counts and free list. Items that are structs have up to
    /// 512 members each, and are only read if the live classes agree on their size, or
    /// `element_size_error` or `entry_size_error` says why not. Static fields are read from the
    /// storage of the class that declares them, and are `static_unavailable` if it has none yet.
    /// Constants, thread-static fields, other collections and multidimensional arrays are not read,
    /// nor enums and structs whose class is not found, as `value_state` says. A Renderer also has
    /// its `renderer` state, an Animator its `animator` state, a Camera its `camera` state, a
    /// Collider its `collider` state and a Rigidbody its `rigidbody` state, or the errors of it, as
    /// in `mem unity-gameobjects`.
    UnityManaged(MemUnityManagedArgs),
    /// Save what `mem unity-managed` reports about one managed object, or only the parts at the
    /// `--select` paths, under a tag for `mem unity-diff`. If it fails, an earlier snapshot of that
    /// tag is kept. It shares its tags with `mem snap`.
    #[command(name = "unity-snapshot")]
    UnitySnapshot(MemUnitySnapshotArgs),
    /// Compare two snapshots of `mem unity-snapshot`. Fields are matched by their class and
    /// metadata, items of arrays and lists by `index`, and entries of dictionaries by their slot.
    /// `changes` has up to 256 differences with what was `before` and `after`, and
    /// `changes_truncated` counts the others. Snapshots of different addresses are not compared,
    /// but are `replaced`. Those of another target, launch, provider or class are refused.
    #[command(name = "unity-diff")]
    UnityDiff(MemUnityDiffArgs),
    /// Sample one managed object 1 to 64 times and report what changed from each sample to the next,
    /// as `mem unity-diff` does. Nothing is saved. Each of the `frames` has its index, `started_at`,
    /// `taken_at` and an `event`. An object is known by its class and, if it inherits
    /// `UnityEngine.Object`, by its native address and instance ID. Another one at the address is
    /// `replaced`, one that is null or unreadable has `disappeared`, and the same instance ID with
    /// another native object has `moved`. A GameObject or component also has the `address`, `handle`
    /// and `loading_state` of its `scene`. If one of these is another, the event is `scene_changed`
    /// whatever else happened, and `identity`, `previous` and `absence` tell about the object.
    /// Nothing is compared across these. If the scene was known and is not now, the sample has a
    /// `scene_error`, which `scene_unknown` counts. Sampling goes on after an object disappears, and
    /// `terminated` says that it was still gone at the end. Up to 256 changes are listed in all, and
    /// `changes_truncated` counts the others. Without a native object, another one of the same class
    /// is not noticed, as `class_only` says.
    #[command(name = "unity-watch")]
    UnityWatch(MemUnityWatchArgs),
    /// Follow the managed references of one object for 1 to 4 levels. `edges` has each reference
    /// with its `source`, its `target`, their class and type, and the `path` and `label` of the
    /// field, struct member, array or list item, or dictionary `key` or `value` that has it. One to
    /// an array, list or dictionary in a field is a `collection`, and the items of that are further
    /// edges of the same source. Null references, strings and raw pointers are no edges. `nodes`
    /// has each object once, so that shared objects and cycles end there. One that was inspected is
    /// `expanded` and has its `lifetime`, which is checked before and after. If it was replaced, moved
    /// or gone, or its scene changed, it is `terminal`, with an `error` and no edges. `gaps` tell
    /// what of a node could not be read. The limits are 64 nodes and 256 edges, and `truncated`,
    /// `nodes_omitted` and `edges_omitted` say what they left out. `complete` is true if nothing is
    /// missing down to the depth. An array, list or dictionary that is itself an item is inspected
    /// like any other object, without its elements. Without a native object, another one of the same
    /// class is not noticed, and `class_only` counts such nodes.
    #[command(name = "unity-refs")]
    UnityRefs(MemUnityRefsArgs),
    /// Find what leads to one object from the static fields of the loaded IL2CPP classes, over 1 to
    /// 4 references. Each of the `paths` has its `root`, the class and static field it starts at,
    /// and its `hops`, with the `path` and `label` of `mem unity-refs`. Shorter ones come first.
    /// Only static fields are roots, as `provenance` says with `managed_static`: GC handles, stacks,
    /// thread-static fields, native references and the static fields of generic instances are not
    /// looked at, and the heap is not searched. So no path does not mean that nothing refers to the
    /// object. Classes in the image of the object's class are first, then the others in the order of
    /// the metadata, which has to be version 27 to 31. They are found with the object's class and its
    /// parents, of which two must not be generic, so a `List<T>` cannot be the object. Every object is inspected once, and its
    /// lifetime is checked before and after. One that changed is among `terminals`, and ends its
    /// branch only. If the object at --addr itself changed, or its scene, `target.error` says so and
    /// all paths are dropped, which `paths_discarded` counts. `gaps` tell what could not be read. The
    /// limits are 64 paths, 256 inspected objects, 512 classes and 512 references, and `truncated`
    /// says that one left something out. `complete` is true if nothing of these static fields is
    /// missing down to the depth. `depth_limited` counts the objects that were not followed there.
    #[command(name = "unity-paths")]
    UnityPaths(MemUnityPathsArgs),
    /// Inspect live Unity battle objects, character views and their native transforms.
    UnityObjects(MemUnityObjectsArgs),
    /// Inspect one Unity character view and its native transform.
    UnityObject(MemUnityObjectArgs),
    /// Dump a Unity native Transform hierarchy with names, parents and local TRS.
    UnityTransform(MemUnityTransformArgs),
    /// Scan for a typed value.
    Scan(MemScanArgs),
    /// Capture a snapshot of readable regions.
    Snap(MemSnapArgs),
    /// Diff two snapshots.
    Diff(MemDiffArgs),
    /// Find code that may write a module address, from static references in its file.
    TraceWriter(MemTraceArgs),
    /// See which native code touches an address while the target runs.
    #[command(subcommand)]
    Native(MemNativeCmd),
    /// Inspect live Unreal objects by a layout file. Nothing about a game is built in.
    #[command(subcommand)]
    Unreal(MemUnrealCmd),
    /// Read entities of a flat array by index and serial, by a layout file.
    #[command(subcommand)]
    Indexed(MemIndexedCmd),
    /// Read a generation-safe Roblox Character/RootPart or CurrentCamera by an explicit layout.
    #[command(subcommand)]
    Roblox(MemRobloxCmd),
}

#[derive(Subcommand)]
pub enum MemRobloxCmd {
    Character(MemRobloxArgs),
    Camera(MemRobloxArgs),
}

#[derive(Args)]
pub struct MemRobloxArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Explicit Roblox pointer, parent, class, generation and CFrame layout JSON.
    #[arg(long)]
    pub layout: PathBuf,
}

#[derive(Subcommand)]
pub enum MemIndexedCmd {
    /// Read the value of one entity as `bytes` in hexadecimal, with the `address` of its entry. An
    /// index is used again once its entity is gone, so the serial in the entry has to be --serial,
    /// or it is a `StaleSerial`. It is read again after the value, and a `TornRead` if it changed.
    Entity(MemIndexedArgs),
}

#[derive(Args)]
pub struct MemIndexedArgs {
    /// A minidump is not supported.
    #[command(flatten)]
    pub target: TargetArgs,
    /// JSON file with `module`, `array_rva` (where the first entry itself is), `stride`,
    /// `max_entities`, and where an entry has its u32 serial and its value: `serial_offset`,
    /// `value_offset` and `value_len`. Both have to be inside the stride. Numbers can be "0xHEX",
    /// except for `max_entities`. A wrong file is refused before anything is read.
    #[arg(long)]
    pub layout: PathBuf,
    /// Index of the entity, below `max_entities`.
    #[arg(long)]
    pub index: u32,
    /// Serial of the entity, which is never 0.
    #[arg(long)]
    pub serial: u32,
}

#[derive(Subcommand)]
pub enum MemUnrealCmd {
    /// List the live objects of the object array by their `index`, each with its `address`, `name`,
    /// `class` and direct `outer`, but without properties. Every filter that is given has to fit,
    /// and texts are compared without regard to case. --offset is the first index to look at, not a
    /// number of objects, and `next_offset` is the next page. Without `complete`, objects can be
    /// missing: `gaps` has what could not be read, or not be decided for a filter. What could not
    /// be read of a listed object is its `error`.
    List(MemUnrealListArgs),
    /// Inspect one object of the object array: its `index`, `name`, `class`, `outer` and reflected
    /// `properties`. Numbers, names, object pointers, arrays, maps and sets are read, also in each
    /// other. Other types are `unsupported`. The elements of a container have their `ordinal`, the
    /// index or slot, and `free_slots` counts the unused slots of a map or set. --offset and
    /// --limit are for the containers of the object, and `next_offset` is the next page. Nested
    /// ones start at 0, and at most 4096 elements are read in all. `complete` is false if anything
    /// is on another page, unsupported or unreadable.
    Object(MemUnrealArgs),
    /// Search the whole object array for references from and to one object. Each edge has its
    /// `source` and `target`, the `slot` of the pointer, and the `path` and `label` of the class,
    /// outer, property or container elements that have it. Static roots of the layout are sources
    /// too. `ancestry` has the outers of the object and its `world`. --offset and --limit are for
    /// both lists of edges. `truncated` says that containers were too large to search whole, and
    /// `gaps` what could not be read, so without `complete` a reference can be missing.
    Refs(MemUnrealArgs),
}

#[derive(Args)]
pub struct MemUnrealSource {
    /// A minidump is not supported.
    #[command(flatten)]
    pub target: TargetArgs,
    /// JSON file that says where this build has its object array and the fields of its objects,
    /// classes, properties and containers. The object array can be flat or in chunks, and names
    /// stored as a length with the text behind it (`inline_length_v1`) or in a pool
    /// (`fname_pool_v1`). A wrong file is refused before anything is read.
    #[arg(long)]
    pub layout: PathBuf,
    /// Lowercase SHA-256 of the build that --layout has to be for. With it, --layout is a session
    /// layout for one launch: `schema` 2, `binary_sha256`, `runtime_session`, and the usual file
    /// as `layout`. It is compared with the file, not with the target.
    #[arg(long, value_name = "SHA256", requires = "layout_runtime_session")]
    pub layout_binary_sha256: Option<String>,
    /// The `runtime_session` that the session layout has to be for.
    #[arg(long, value_name = "ID", requires = "layout_binary_sha256")]
    pub layout_runtime_session: Option<String>,
}

#[derive(Args)]
pub struct MemUnrealListArgs {
    #[command(flatten)]
    pub source: MemUnrealSource,
    /// A part of the name of the object.
    #[arg(long)]
    pub name: Option<String>,
    /// The whole name of its own class. Objects of derived classes do not fit.
    #[arg(long)]
    pub class: Option<String>,
    /// The whole name of its last outer, which has none itself. A package is not in itself.
    #[arg(long)]
    pub package: Option<String>,
    /// The address of its direct outer, or 0 for objects without one.
    #[arg(long)]
    pub outer: Option<String>,
    /// The address of the object.
    #[arg(long)]
    pub address: Option<String>,
    /// Its index in the whole object array.
    #[arg(long)]
    pub index: Option<u32>,
    /// The first index of the object array to look at.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// How many objects to report, 1 to 1024.
    #[arg(long, default_value_t = 64)]
    pub limit: usize,
}

#[derive(Args)]
pub struct MemUnrealArgs {
    #[command(flatten)]
    pub source: MemUnrealSource,
    /// Object address, such as a `target` of an earlier report.
    #[arg(long)]
    pub addr: String,
    /// The first element or edge to report.
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// How many elements or edges to report, 1 to 1024.
    #[arg(long, default_value_t = 64)]
    pub limit: usize,
}

#[derive(Subcommand)]
pub enum MemNativeCmd {
    /// Attach as a debugger for a short time and report the code, registers and callers that
    /// read, write or execute an address. Every hit stops the target for a moment. The target can
    /// see the debugger, and ending this command by force can end the target. Not for DMA.
    Watch(MemNativeWatchArgs),
    /// Hook the entry of a function for a short time with the bundled Frida and report what calls
    /// of it start with: registers, flags, XMM, stack, callers and `this`. Calls with the same
    /// `this` and caller are one context. This loads Frida into the target and changes the first
    /// bytes of the function until it ends, which the target can see. About 33 MB of Frida that no
    /// longer runs stay mapped in the target for each probe, until the target ends. Not for DMA.
    Probe(MemNativeProbeArgs),
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum NativeAccessArg {
    Read,
    Write,
    ReadWrite,
    Execute,
}

#[derive(Args)]
pub struct MemNativeWatchArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    /// What to watch for. With `read`, hits that are known to have only written are left out.
    #[arg(long, value_enum, default_value = "write")]
    pub access: NativeAccessArg,
    /// How many bytes to watch: 1, 2, 4 or 8, and the address is a multiple of it. By default 4,
    /// and for `execute` always 1.
    #[arg(long)]
    pub size: Option<u8>,
    /// How long to watch, 1 to 10000.
    #[arg(long, default_value_t = 1000)]
    pub ttl_ms: u64,
    /// End after this many hits, 1 to 10000.
    #[arg(long, default_value_t = 256)]
    pub max_hits: u64,
}

#[derive(Args)]
pub struct MemNativeProbeArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: String,
    /// The first byte of the function.
    #[arg(long)]
    pub rva: String,
    /// How long to probe once the hook is in, 1 to 10000.
    #[arg(long, default_value_t = 1000)]
    pub ttl_ms: u64,
    /// End after this many calls, 1 to 10000.
    #[arg(long, default_value_t = 256)]
    pub max_hits: u64,
}

#[derive(Args)]
pub struct MemReadArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long, default_value_t = 256)]
    pub len: usize,
    /// Read several values at once: `TYPE:module+0xRVA[:LEN]` or `TYPE:0xADDRESS[:LEN]`,
    /// e.g. `--entry u32:game.exe+0x10 --entry cstr:0x7ff612340000:64`. Repeat it for each
    /// value. Results keep this order, and an entry that fails does not stop the others.
    #[arg(
        long = "entry",
        value_name = "ENTRY",
        conflicts_with_all = ["module", "rva", "addr", "ty", "len"]
    )]
    pub entries: Vec<String>,
}

#[derive(Args)]
pub struct MemWriteArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    pub value: String,
}

#[derive(Args)]
pub struct MemPtrArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// `module+0xRVA` or an absolute `0xADDRESS` for the pointer slot.
    #[arg(long)]
    pub base: String,
    /// Comma-separated offsets, e.g. `0x10,0x18`.
    #[arg(long, default_value = "")]
    pub offsets: String,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    module: Option<String>,
    #[arg(long, default_value_t = 256)]
    pub len: usize,
}

#[derive(Args)]
pub struct MemStructArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// `name=offset:type,...`, e.g. `health=0x4:u32,speed=0x8:f32`.
    #[arg(long)]
    pub layout: Option<String>,
    /// Class name from the binary DB (`Class::field` facts).
    #[arg(long = "struct")]
    pub struct_name: Option<String>,
    /// Base as `module+0xRVA` or `0xADDRESS`.
    #[arg(long)]
    pub ptr: Option<String>,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
}

/// What a comparison reads.
#[derive(Args)]
pub struct CompareReadArgs {
    /// Where the range starts, as module+0xRVA or 0xADDRESS. Give 1 to 16.
    #[arg(long = "base", required = true, num_args = 1.., value_name = "BASE")]
    pub bases: Vec<String>,
    /// How many bytes to compare at each base, up to 4096, and a multiple of --width.
    #[arg(long, default_value = "256")]
    pub len: String,
    /// The bytes of each compared value: 1, 2, 4 or 8. Pointers are only found with 8.
    #[arg(long, default_value_t = DEFAULT_COMPARE_WIDTH)]
    pub width: usize,
    /// How many samples to take, 1 to 8. One sample only compares the bases with each other.
    #[arg(long, default_value_t = DEFAULT_COMPARE_SAMPLES)]
    pub samples: usize,
    /// How long to wait between two samples, up to 5000.
    #[arg(long, default_value_t = DEFAULT_COMPARE_INTERVAL_MS)]
    pub interval_ms: u64,
}

#[derive(Args)]
pub struct MemCompareArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[command(flatten)]
    pub read: CompareReadArgs,
    /// The first offset to list. For the next page give `next_from`; that takes new samples.
    #[arg(long, default_value = "0")]
    pub from: String,
    /// The most rows to list, 1 to 64.
    #[arg(long, default_value_t = DEFAULT_COMPARE_ROWS)]
    pub limit: usize,
}

#[derive(Subcommand)]
pub enum MemTapeCmd {
    /// Take the samples of `mem compare` and save them in the `tapes` folder of MAKINGREST_HOME.
    /// The `tape` of the report is the ID to compare it with.
    Record(MemTapeRecordArgs),
    /// Report what `mem compare` would have when the tape was recorded, without opening a target.
    Compare(MemTapeCompareArgs),
    /// Pick the one base whose values moved as the sample labels say, without opening a target.
    Tournament(MemTapeTournamentArgs),
    /// Say which single values act like a property of the local player, the camera, a team or a
    /// state, by the sample labels and without opening a target. Nothing is saved.
    Classify(MemTapeClassifyArgs),
}

#[derive(Args)]
pub struct MemTapeRecordArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[command(flatten)]
    pub read: CompareReadArgs,
    /// A name for a base by its index, like `0=before`. It is only kept and reported.
    #[arg(long = "base-label", value_name = "INDEX=TEXT")]
    pub base_labels: Vec<String>,
    /// A name for a sample by its index, like `0=idle`. It is only kept and reported.
    #[arg(long = "sample-label", value_name = "INDEX=TEXT")]
    pub sample_labels: Vec<String>,
}

#[derive(Args)]
pub struct MemTapeCompareArgs {
    /// The `tape` that `mem tape record` printed.
    pub tape: String,
    /// Refuse a tape that was not recorded from the process of the session.
    #[arg(long)]
    pub same_target: bool,
    /// The first offset to list. For the next page give `next_from`.
    #[arg(long, default_value = "0")]
    pub from: String,
    /// The most rows to list, 1 to 64.
    #[arg(long, default_value_t = DEFAULT_COMPARE_ROWS)]
    pub limit: usize,
}

#[derive(Args)]
pub struct MemTapeTournamentArgs {
    /// The `tape` that `mem tape record` printed. Record it with `--width 4` if its values are
    /// f32. With the width 8 they are taken for f64.
    pub tape: String,
    /// UTF-8 JSON file like
    /// `{"candidates":[{"base_index":0,"kind":"vector_array","stride":12,"space":"world"}]}`.
    /// `kind` is `vector_array`, `matrix` or `scalar`, and `space` is `world`, `model`, `parent`
    /// or `unknown`. The samples count by their labels: `movement` tests a `vector_array` and
    /// `camera_rotation` a `matrix`, each after an `idle` one. A `scalar` that changes at
    /// `death`, `respawn` or `scene_transition` makes the samples before it not count.
    pub request: PathBuf,
}

#[derive(Args)]
pub struct MemTapeClassifyArgs {
    /// The `tape` that `mem tape record` printed. Label each sample with what was done since the
    /// one before: `idle`, `movement`, `camera_rotation`, `death`, `respawn`, `scene_transition`
    /// or an action of your own. Only what follows the last of `death`, `respawn` and
    /// `scene_transition` counts.
    pub tape: String,
    /// UTF-8 JSON file like
    /// `{"candidates":[{"base_index":0,"offset":16,"value_type":"f32","semantic":"local_player"}]}`.
    /// `value_type` is `u32`, `i32`, `f32` or `f64`. `semantic` is `local_player`, `camera_owned`,
    /// `team`, `state` or `unlabelled`. The first two need two samples each of `idle`, `movement`
    /// and `camera_rotation`, at uneven times. Optional are
    /// `"actions":[{"sample":1,"direction":"increase"}]` (or `decrease`), for a team
    /// `"groups":[{"name":"friend","bases":[0,1]},{"name":"enemy","bases":[2,3]}]`, for a state
    /// the label of the samples with it on as `"state_action":"crouch"`, and `"identity_offset":0`
    /// for 8 bytes of each base that only change if the address is given to another object.
    pub request: PathBuf,
}

#[derive(Args)]
pub struct MemBatchArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// UTF-8 JSON array of operations. Each has `op` and the options of that command:
    /// `{"op":"read","module":"game.exe","rva":"0x10","type":"u32"}` (or `addr`; `len`),
    /// `{"op":"ptr","base":"game.exe+0x10","offsets":["0x8"],"type":"f32"}`,
    /// `{"op":"struct","addr":"0x1000","layout":"health=0x4:u32"}` (or `ptr`; `struct`),
    /// `{"op":"compare","bases":["0x1000","game.exe+0x10"],"len":256}` (`width`, `samples`,
    /// `interval_ms`, `from`, `limit`; the waits of all of them take at most 35 seconds),
    /// `{"op":"modules"}`, `{"op":"regions"}`,
    /// `{"op":"unity_objects","name":"head","limit":64}` (both optional; `limit` up to 256),
    /// `{"op":"unity_object","addr":"0x1000"}`,
    /// `{"op":"unity_gameobjects","module":"UnityPlayer.dll","rva":"0x10","name":"Player"}` (or
    /// `gom`; `lists` as an array of offsets, `limit`, `max_nodes`),
    /// `{"op":"unity_gameobject","addr":"0x1000"}`,
    /// `{"op":"unity_cameras","module":"UnityPlayer.dll","rva":"0x10","limit":64}` (or `gom`),
    /// `{"op":"unity_managed","addr":"0x20000"}`,
    /// `{"op":"roblox_character","layout":"roblox.json"}`,
    /// `{"op":"roblox_camera","layout":"roblox.json"}`,
    /// `{"op":"indexed_entity","layout":"entities.json","index":3,"serial":7}`,
    /// `{"op":"unreal_list","layout":"unreal.json","class":"Actor"}` (`name`, `class`, `package`,
    /// `outer`, `address` and `index` are all optional, and every one that is given has to fit),
    /// `{"op":"unreal_object","layout":"unreal.json","addr":"0x20000"}` and
    /// `{"op":"unreal_refs","layout":"unreal.json","addr":"0x20000"}` (all three with `offset`, and
    /// `limit` up to 1024, by default 0 and 64; for a session layout also `layout_binary_sha256`
    /// and `layout_runtime_session`, always together). Each `layout` of these six is the path of
    /// a layout file, as in the single commands. The whole file, with the layout files it names,
    /// is checked before the target is opened. Results keep its order, and an operation that
    /// fails does not stop the others.
    /// An Unreal `value` with `complete` false lacks something: see its `next_offset`, `kind`,
    /// `gaps` and `truncated`.
    /// As in the single commands, a Unity object path that breaks off is a report with an
    /// `error` in its `value`, and an address that has no GameObject or managed object is one
    /// with `ok` false and a `name_error`, `components_error` or `type_error`, not a failed
    /// operation.
    ///
    /// An operation can have an `id`, and a later one can take a number from its `value`:
    /// `{"id":"p","op":"read","module":"game.exe","rva":"0x10","type":"ptr"}`, then
    /// `{"op":"struct","addr":"$p.value","layout":"health=0x4:u32"}`. This works in `addr`,
    /// `rva`, `gom`, `base`, `ptr`, `len`, each of `offsets` and `bases`, and `outer`, `address`
    /// and `index` of `unreal_list`, also as `{"from":"p","path":"value"}`.
    /// Other paths are `address`, `base_address`, `steps[0].pointer`, `fields[0].value`,
    /// `modules[0].base`, and `objects[0].view` of `unity_objects`, which is the `addr` of
    /// `unity_object`. For `unreal_object` and `unreal_refs` such an address is
    /// `objects[0].address` of an earlier `unreal_list`, or `outer.address` of an earlier
    /// `unreal_object`. Without that number the operation fails with `BadReference`.
    ///
    /// `unreal_list` finds the objects that `unreal_object` inspects:
    /// `{"id":"list","op":"unreal_list","layout":"unreal.json","class":"Actor"}`, then
    /// `{"op":"unreal_object","layout":"unreal.json","addr":"$list.objects[*].address"}`. Its
    /// `offset` is the first index to look at, and `outer` 0 is for objects without one. A `[*]`
    /// takes at most 256 of its objects, so a larger `limit` can be too many.
    ///
    /// `unity_managed` reports the class and the fields of a managed object, as
    /// `mem unity-managed` does. Its `addr` is a managed address that an earlier `value` has:
    /// `view`, `movement` or `transform` of `unity_objects` and `unity_object`, `managed` of a
    /// component of `unity_gameobjects` and `unity_gameobject` or of one of the `cameras` of
    /// `unity_cameras`, or `fields[0].value.address` of another `unity_managed`. `native_transform`, the nodes of a hierarchy, and `object` and
    /// `native` of a GameObject are native objects, which are not converted.
    ///
    /// `unity_gameobjects` and `unity_gameobject` work with any Unity game. They lead from a scene
    /// to the fields of a component: `{"id":"all","op":"unity_gameobjects","gom":"0x1000"}`,
    /// `{"id":"go","op":"unity_gameobject","addr":"$all.objects[0].object"}`, then
    /// `{"op":"unity_managed","addr":"$go.components[*].managed"}`. A component without a
    /// managed object fails alone. For one component of each GameObject, inspect
    /// `$all.objects[*].object` and refer to `$go.items[*].value.components[1].managed`.
    /// `"select":["name","layer","tag","active_in_hierarchy","scene.name","scene.loaded"]` shows
    /// only these of each GameObject, and `"select":["components[1].enabled"]` the state of one
    /// component, which is missing if that is no Behaviour.
    ///
    /// The `addr` of `unity_object`, `unity_gameobject`, `unity_managed` and `unreal_object` also
    /// takes every item of a list, up to 256, with one `[*]`:
    /// `{"id":"units","op":"unity_objects"}`, then
    /// `{"op":"unity_object","addr":"$units.objects[*].view"}`. Its `value` is
    /// `{count, succeeded, failed, items}`, where each of `items` has `index`, `ok`, and `value`
    /// or an error. It succeeds if one item does. An empty list fails with `BadReference`, and
    /// a longer one with `TooManyItems`.
    ///
    /// Any operation can have a `select` of up to 32 paths in its `value`, or in that of each
    /// item: `"select":["view","native_transform","hierarchy.nodes[0].name"]`. Only those are
    /// reported, as `"value":{"view":...,"hierarchy.nodes[0].name":...}`, and `missing` has a
    /// `path` and a `message` for each that is not there. For `unity_managed`, `type` is the
    /// class, and `fields[0]` or `fields[0].value` one field or what it holds. References still
    /// see the whole `value`.
    #[arg(long, value_name = "FILE", verbatim_doc_comment)]
    pub batch_file: PathBuf,
}

#[derive(Args)]
pub struct MemUnityGameObjectsArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Module that holds the pointer to the GameObjectManager, normally UnityPlayer.dll.
    #[arg(long)]
    pub module: Option<String>,
    /// RVA of the pointer to the GameObjectManager.
    #[arg(long)]
    pub rva: Option<String>,
    /// Address of the GameObjectManager itself, instead of --module and --rva.
    #[arg(long, conflicts_with_all = ["module", "rva"])]
    pub gom: Option<String>,
    /// Offset of a list's first pointer in the GameObjectManager; repeat it for more lists.
    /// [default: 0x18 0x28 0x8 0x20 0x30]
    #[arg(long = "list")]
    pub lists: Vec<String>,
    /// Only GameObjects whose name contains this text.
    #[arg(long)]
    pub name: Option<String>,
    /// Maximum GameObjects to return, up to 256.
    #[arg(long, default_value_t = 64)]
    pub limit: usize,
    /// Maximum nodes to follow in each list, up to 65536.
    #[arg(long, default_value_t = 4096)]
    pub max_nodes: usize,
}

#[derive(Args)]
pub struct MemUnityCamerasArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Module that holds the pointer to the GameObjectManager, normally UnityPlayer.dll.
    #[arg(long)]
    pub module: Option<String>,
    /// RVA of the pointer to the GameObjectManager.
    #[arg(long)]
    pub rva: Option<String>,
    /// Address of the GameObjectManager itself, instead of --module and --rva.
    #[arg(long, conflicts_with_all = ["module", "rva"])]
    pub gom: Option<String>,
    /// Maximum Cameras to return, up to 256.
    #[arg(long, default_value_t = 64)]
    pub limit: usize,
}

#[derive(Args)]
pub struct MemUnityTextureArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Native Texture2D address.
    #[arg(long, required_unless_present = "managed")]
    pub addr: Option<String>,
    /// Address of the managed Texture2D, such as a field of `mem unity-managed`, instead of --addr.
    #[arg(long, conflicts_with = "addr")]
    pub managed: Option<String>,
    /// The mip to read. 0 is the full size.
    #[arg(long, default_value_t = 0)]
    pub mip: u32,
    /// Maximum bytes of the mip to return, up to 16777216 (16 MiB).
    #[arg(long, default_value_t = DEFAULT_TEXTURE_BYTES)]
    pub max_bytes: usize,
}

#[derive(Args)]
pub struct MemUnityMeshArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Native Mesh address.
    #[arg(long, required_unless_present = "managed")]
    pub addr: Option<String>,
    /// Address of the managed Mesh, such as a field of `mem unity-managed`, instead of --addr.
    #[arg(long, conflicts_with = "addr")]
    pub managed: Option<String>,
    /// The bytes to read.
    #[arg(long, value_enum)]
    pub part: MeshPartArg,
    /// Only the vertices of this stream, 0 to 3.
    #[arg(long, conflicts_with = "submesh")]
    pub stream: Option<u32>,
    /// Only the indices of this submesh, from 0 on.
    #[arg(long)]
    pub submesh: Option<u32>,
    /// Maximum bytes to return, up to 16777216 (16 MiB).
    #[arg(long, default_value_t = DEFAULT_MESH_BYTES)]
    pub max_bytes: usize,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum MeshPartArg {
    Vertices,
    Indices,
}

#[derive(Args)]
pub struct MemUnityGameObjectArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Native GameObject address, such as `object` of `mem unity-gameobjects`.
    #[arg(long)]
    pub addr: String,
}

#[derive(Args)]
pub struct MemUnityManagedArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Managed object address, such as `managed` of a component of `mem unity-gameobject`.
    #[arg(long)]
    pub addr: String,
}

#[derive(Args)]
pub struct MemUnitySnapshotArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub tag: String,
    /// Managed object address, as for `mem unity-managed`.
    #[arg(long)]
    pub addr: String,
    /// Up to 32 paths in the report of `mem unity-managed` to save instead of all of it, such as
    /// `fields[3].value`, written as in `select` of `mem batch`.
    #[arg(long, num_args = 1.., value_name = "PATH")]
    pub select: Vec<String>,
}

#[derive(Args)]
pub struct MemUnityDiffArgs {
    #[arg(long)]
    pub before: String,
    #[arg(long)]
    pub after: String,
}

#[derive(Args)]
pub struct MemUnityWatchArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Managed object address, as for `mem unity-managed`.
    #[arg(long)]
    pub addr: String,
    /// How many samples to take, 1 to 64.
    #[arg(long)]
    pub frames: usize,
    /// How long to wait between two samples, up to 60000.
    #[arg(long, default_value_t = 0)]
    pub interval_ms: u64,
    /// Up to 32 paths to compare instead of the whole report, as for `mem unity-snapshot`.
    #[arg(long, num_args = 1.., value_name = "PATH")]
    pub select: Vec<String>,
}

#[derive(Args)]
pub struct MemUnityRefsArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Managed object address, as for `mem unity-managed`.
    #[arg(long)]
    pub addr: String,
    /// How many references to follow from the object, 1 to 4.
    #[arg(long, default_value_t = 2)]
    pub depth: usize,
}

#[derive(Args)]
pub struct MemUnityPathsArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Address of the managed object to find, as for `mem unity-managed`.
    #[arg(long)]
    pub addr: String,
    /// The most references from a static field to the object, 1 to 4. With 1 the static field has
    /// to hold the object itself.
    #[arg(long, default_value_t = 2)]
    pub depth: usize,
}

#[derive(Args)]
pub struct MemUnityObjectsArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Only objects whose native GameObject name contains this text.
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long, default_value_t = 64)]
    pub limit: usize,
}

#[derive(Args)]
pub struct MemUnityObjectArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Character-view address returned by `mem unity-objects`.
    #[arg(long)]
    pub addr: String,
}

#[derive(Args)]
pub struct MemUnityTransformArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Native Transform, managed Transform, or character-view address.
    #[arg(long)]
    pub addr: String,
    /// Maximum hierarchy nodes to return, up to 2048.
    #[arg(long, default_value_t = 256)]
    pub limit: usize,
}

#[derive(Args)]
pub struct MemScanArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub value: String,
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 64)]
    pub max: usize,
    #[arg(long, default_value_t = 512 * 1024 * 1024)]
    pub max_bytes: u64,
    #[arg(long)]
    pub alignment: Option<u64>,
}

#[derive(Args)]
pub struct MemSnapArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub tag: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 16 * 1024 * 1024)]
    pub max_region_bytes: usize,
    #[arg(long, default_value_t = 256 * 1024 * 1024)]
    pub max_total_bytes: usize,
}

#[derive(Args)]
pub struct MemDiffArgs {
    #[arg(long)]
    pub before: String,
    #[arg(long)]
    pub after: String,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long, default_value_t = 1)]
    pub int_delta_min: u64,
    #[arg(long, default_value_t = 0.0001)]
    pub float_eps: f32,
    #[arg(long)]
    pub no_pointers: bool,
    #[arg(long, default_value_t = 256)]
    pub max: usize,
}

#[derive(Args)]
pub struct MemTraceArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    #[arg(long)]
    pub module: Option<String>,
    #[arg(long)]
    pub rva: Option<String>,
    #[arg(long)]
    pub addr: Option<String>,
}

pub fn run(cmd: MemCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        MemCmd::Read(args) => read(args),
        MemCmd::Write(args) => write(args),
        MemCmd::Regions(target) => regions(target),
        MemCmd::Modules(target) => modules(target),
        MemCmd::Ptr(args) => ptr(args),
        MemCmd::Struct(args) => read_struct(args),
        MemCmd::Compare(args) => compare(args),
        MemCmd::Tape(MemTapeCmd::Record(args)) => tape_record(args),
        MemCmd::Tape(MemTapeCmd::Compare(args)) => tape_compare(args),
        MemCmd::Tape(MemTapeCmd::Tournament(args)) => tape_tournament(args),
        MemCmd::Tape(MemTapeCmd::Classify(args)) => tape_classify(args),
        MemCmd::Batch(args) => batch(args),
        MemCmd::UnityGameObjects(args) => unity_game_objects(args),
        MemCmd::UnityGameObject(args) => unity_game_object(args),
        MemCmd::UnityCameras(args) => unity_cameras(args),
        MemCmd::UnityTexture(args) => unity_texture(args),
        MemCmd::UnityMesh(args) => unity_mesh(args),
        MemCmd::UnityManaged(args) => unity_managed(args),
        MemCmd::UnitySnapshot(args) => unity_snapshot(args),
        MemCmd::UnityDiff(args) => unity_diff(args),
        MemCmd::UnityWatch(args) => unity_watch(args),
        MemCmd::UnityRefs(args) => unity_refs(args),
        MemCmd::UnityPaths(args) => unity_paths(args),
        MemCmd::UnityObjects(args) => unity_objects(args),
        MemCmd::UnityObject(args) => unity_object(args),
        MemCmd::UnityTransform(args) => unity_transform(args),
        MemCmd::Scan(args) => scan(args),
        MemCmd::Snap(args) => snap(args),
        MemCmd::Diff(args) => diff(args),
        MemCmd::TraceWriter(args) => trace_writer(args),
        MemCmd::Native(MemNativeCmd::Watch(args)) => native_watch(args),
        MemCmd::Native(MemNativeCmd::Probe(args)) => native_probe(args),
        MemCmd::Unreal(MemUnrealCmd::List(args)) => unreal_list(args),
        MemCmd::Unreal(MemUnrealCmd::Object(args)) => unreal_object(args),
        MemCmd::Unreal(MemUnrealCmd::Refs(args)) => unreal_object_refs(args),
        MemCmd::Indexed(MemIndexedCmd::Entity(args)) => indexed_entity(args),
        MemCmd::Roblox(MemRobloxCmd::Character(args)) => roblox_character(args),
        MemCmd::Roblox(MemRobloxCmd::Camera(args)) => roblox_camera(args),
    }
}

fn unity_game_objects(args: MemUnityGameObjectsArgs) -> Result<ExitCode, TypedFailure> {
    let report = game_objects_report(&args, || Ok(args.target.open()?.1))?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

/// Opens the target only once the arguments are known to be good.
fn game_objects_report(
    args: &MemUnityGameObjectsArgs,
    open: impl FnOnce() -> WbResult<Box<dyn MemoryAccess>>,
) -> WbResult<Value> {
    let (gom, module, rva) = (&args.gom, &args.module, &args.rva);
    let manager = ManagerAt::from_args(gom.as_deref(), module.as_deref(), rva.as_deref())?;
    let lists = args.lists.iter().map(|list| parse_num(list));
    let wanted = GameObjectList {
        manager,
        lists: lists.collect::<WbResult<_>>()?,
        name: args.name.clone(),
        limit: args.limit,
        max_nodes: args.max_nodes,
    }
    .checked()?;
    let root = open()?;
    wanted.report(root.as_ref(), |_| {
        let (module, rva) = (args.module.as_deref(), args.rva.as_deref());
        Ok(resolve_from_args(root.as_ref(), module, rva, None)?.0)
    })
}

/// Where the GameObjectManager was said to be.
enum ManagerAt {
    Address(u64),
    /// Where the pointer to it is in a module.
    Pointer(AddressRef),
}

impl ManagerAt {
    fn from_args(gom: Option<&str>, module: Option<&str>, rva: Option<&str>) -> WbResult<Self> {
        match (gom, module, rva) {
            (Some(gom), ..) => Ok(Self::Address(parse_num(gom)?)),
            (None, Some(module), Some(rva)) => {
                let slot = AddressRef::module_rva(module, parse_num(rva)?);
                Ok(Self::Pointer(slot))
            }
            _ => Err(TypedFailure::invalid_argument(
                "no GameObjectManager was given",
                "pass --module UnityPlayer.dll --rva <hex> of its pointer, or --gom <hex>",
            )),
        }
    }

    fn from_batch(
        gom: Option<BatchNumber>,
        module: Option<String>,
        rva: Option<BatchNumber>,
    ) -> WbResult<Self> {
        match (gom, module, rva) {
            (Some(gom), None, None) => Ok(Self::Address(gom.get()?)),
            (None, Some(module), Some(rva)) if !module.trim().is_empty() => {
                Ok(Self::Pointer(AddressRef::module_rva(module, rva.get()?)))
            }
            _ => Err(TypedFailure::invalid_argument(
                "the GameObjectManager is missing or ambiguous",
                "give `module` and `rva` of the pointer to it, or `gom` alone",
            )),
        }
    }

    /// `resolve` gives the address of a pointer in a module.
    fn find(
        &self,
        resolve: impl FnOnce(&AddressRef) -> WbResult<u64>,
    ) -> WbResult<GameObjectManager> {
        Ok(match self {
            Self::Address(gom) => GameObjectManager::At(*gom),
            Self::Pointer(slot) => GameObjectManager::PointedToBy(resolve(slot)?),
        })
    }
}

/// What `mem unity-gameobjects` and the `unity_gameobjects` of a batch list.
struct GameObjectList {
    manager: ManagerAt,
    lists: Vec<u64>,
    name: Option<String>,
    limit: usize,
    max_nodes: usize,
}

impl GameObjectList {
    fn query(&self, manager: GameObjectManager) -> GameObjectQuery<'_> {
        GameObjectQuery {
            manager,
            lists: &self.lists,
            name: self.name.as_deref(),
            limit: self.limit,
            max_nodes: self.max_nodes,
        }
    }

    /// Takes the usual lists if none were given, and refuses what is out of range.
    fn checked(mut self) -> WbResult<Self> {
        if self.lists.is_empty() {
            self.lists = GAME_OBJECT_LISTS.to_vec();
        }
        self.query(GameObjectManager::At(0)).check()?;
        Ok(self)
    }

    /// `resolve` gives the address of a pointer in a module.
    fn report(
        &self,
        root: &dyn MemoryAccess,
        resolve: impl FnOnce(&AddressRef) -> WbResult<u64>,
    ) -> WbResult<Value> {
        inspect_game_objects(root, &self.query(self.manager.find(resolve)?))
    }
}

fn unity_cameras(args: MemUnityCamerasArgs) -> Result<ExitCode, TypedFailure> {
    let report = cameras_report(&args, || Ok(args.target.open()?.1))?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

/// Opens the target only once the arguments are known to be good.
fn cameras_report(
    args: &MemUnityCamerasArgs,
    open: impl FnOnce() -> WbResult<Box<dyn MemoryAccess>>,
) -> WbResult<Value> {
    let (module, rva) = (args.module.as_deref(), args.rva.as_deref());
    let wanted = CameraList {
        manager: ManagerAt::from_args(args.gom.as_deref(), module, rva)?,
        limit: args.limit,
    }
    .checked()?;
    let root = open()?;
    wanted.report(root.as_ref(), |_| {
        Ok(resolve_from_args(root.as_ref(), module, rva, None)?.0)
    })
}

/// What `mem unity-cameras` and the `unity_cameras` of a batch list.
struct CameraList {
    manager: ManagerAt,
    limit: usize,
}

impl CameraList {
    fn query(&self, manager: GameObjectManager) -> CameraQuery {
        let limit = self.limit;
        CameraQuery { manager, limit }
    }

    fn checked(self) -> WbResult<Self> {
        self.query(GameObjectManager::At(0)).check()?;
        Ok(self)
    }

    /// `resolve` gives the address of a pointer in a module.
    fn report(
        &self,
        root: &dyn MemoryAccess,
        resolve: impl FnOnce(&AddressRef) -> WbResult<u64>,
    ) -> WbResult<Value> {
        inspect_cameras(root, &self.query(self.manager.find(resolve)?))
    }
}

fn unity_texture(args: MemUnityTextureArgs) -> Result<ExitCode, TypedFailure> {
    let texture = match (&args.addr, &args.managed) {
        (Some(native), _) => TextureAt::Native(parse_num(native)?),
        (None, Some(object)) => TextureAt::Managed(parse_num(object)?),
        (None, None) => {
            return Err(TypedFailure::invalid_argument(
                "no texture was given",
                "pass --addr or --managed",
            ));
        }
    };
    let query = TextureQuery {
        texture,
        mip: args.mip,
        max_bytes: args.max_bytes,
    };
    query.check()?;
    let (_, root) = args.target.open()?;
    common::print_json(&inspect_texture(root.as_ref(), &query)?)?;
    Ok(ExitCode::SUCCESS)
}

fn unity_mesh(args: MemUnityMeshArgs) -> Result<ExitCode, TypedFailure> {
    let mesh = match (&args.addr, &args.managed) {
        (Some(native), _) => MeshAt::Native(parse_num(native)?),
        (None, Some(object)) => MeshAt::Managed(parse_num(object)?),
        (None, None) => {
            return Err(TypedFailure::invalid_argument(
                "no mesh was given",
                "pass --addr or --managed",
            ));
        }
    };
    let part = match (args.part, args.stream, args.submesh) {
        (MeshPartArg::Vertices, stream, None) => MeshPart::Vertices { stream },
        (MeshPartArg::Indices, None, submesh) => MeshPart::Indices { submesh },
        _ => {
            return Err(TypedFailure::invalid_argument(
                "only vertices have a stream, and only indices a submesh",
                "pass --stream with --part vertices, or --submesh with --part indices",
            ));
        }
    };
    let query = MeshQuery {
        mesh,
        part,
        max_bytes: args.max_bytes,
    };
    query.check()?;
    let (_, root) = args.target.open()?;
    common::print_json(&inspect_mesh(root.as_ref(), &query)?)?;
    Ok(ExitCode::SUCCESS)
}

fn unity_game_object(args: MemUnityGameObjectArgs) -> Result<ExitCode, TypedFailure> {
    let address = parse_num(&args.addr)?;
    let (_, root) = args.target.open()?;
    common::print_json(&inspect_game_object(root.as_ref(), address))?;
    Ok(ExitCode::SUCCESS)
}

fn unity_managed(args: MemUnityManagedArgs) -> Result<ExitCode, TypedFailure> {
    let report = managed_report(&args.addr, || Ok(args.target.open()?.1))?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn unity_snapshot(args: MemUnitySnapshotArgs) -> Result<ExitCode, TypedFailure> {
    let path = common::snapshot_path(&args.tag)?;
    let object = managed_address(parse_num(&args.addr)?)?;
    let select = match args.select.as_slice() {
        [] => Vec::new(),
        texts => select_argument(texts)?,
    };
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let session = common::load_session().ok().flatten();
    let mut snapshot =
        makingrest_access::managed_snapshot(target.root.as_ref(), &args.tag, object, &select)?;
    snapshot.pid = pid;
    snapshot.binary_id = session.and_then(|s| s.binary.map(|b| b.sha256));
    snapshot.process_start_time = target.start_time;
    snapshot.provider = Some(target.provider.into());
    snapshot.save(&path)?;
    let missing: Vec<_> = snapshot.missing().collect();
    let warning = if !missing.is_empty() {
        Some(
            "the report does not have the paths in `missing`; compare them with `mem unity-managed`",
        )
    } else if !snapshot.complete {
        Some(
            "the classes or fields of the object could not all be read, so some are not in the snapshot",
        )
    } else {
        None
    };
    common::print_json(&json!({
        "ok": true,
        "tag": args.tag,
        "kind": snapshot.kind,
        "pid": pid,
        "process_start_time": snapshot.process_start_time,
        "provider": snapshot.provider,
        "path": path,
        "object": snapshot.object,
        "class": snapshot.class,
        "type": snapshot.ty,
        "complete": snapshot.complete,
        "selected": select.len(),
        "missing": missing,
        "warning": warning,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn unity_diff(args: MemUnityDiffArgs) -> Result<ExitCode, TypedFailure> {
    let before = ManagedSnapshot::load(&common::snapshot_path(&args.before)?)?;
    let after = ManagedSnapshot::load(&common::snapshot_path(&args.after)?)?;
    let result = makingrest_access::diff_managed(&before, &after)?;
    let compared = result.replaced.is_none();
    let warning = if compared {
        result.launch.warning()
    } else {
        Some("the snapshots are of objects at different addresses, so nothing was compared")
    };
    common::print_json(&json!({
        "ok": compared,
        "empty": compared && result.change_count == 0,
        "before": args.before,
        "after": args.after,
        "object": after.object,
        "class": after.class,
        "type": after.ty,
        "warning": warning,
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn unity_watch(args: MemUnityWatchArgs) -> Result<ExitCode, TypedFailure> {
    let plan = WatchPlan::new(args.frames, args.interval_ms)?;
    let object = managed_address(parse_num(&args.addr)?)?;
    let select = match args.select.as_slice() {
        [] => Vec::new(),
        texts => select_argument(texts)?,
    };
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = watch_managed(
        target.root.as_ref(),
        object,
        &select,
        plan,
        std::thread::sleep,
    )?;
    let incomplete = |frame: &WatchFrame| frame.complete == Some(false);
    let warning = if result.terminated.is_some() {
        Some("the object was gone at the end, as `terminated` says; find the live object again")
    } else if !result.missing.is_empty() {
        Some(
            "the report does not have the paths in `missing`; compare them with `mem unity-managed`",
        )
    } else if result.frames.iter().any(incomplete) {
        Some(
            "the classes or fields of the object could not all be read, so changes of some are not seen",
        )
    } else if result.scene_unknown > 0 {
        Some(
            "the scene of the object was not always known, so a change of it can be missing; see `scene_error`",
        )
    } else if result.class_only {
        Some(
            "the object has no native Unity object, so another one of its class at the address would look like changes",
        )
    } else {
        None
    };
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "process_start_time": target.start_time,
        "provider": target.provider,
        "interval_ms": args.interval_ms,
        "selected": select.len(),
        "warning": warning,
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn unity_refs(args: MemUnityRefsArgs) -> Result<ExitCode, TypedFailure> {
    check_ref_depth(args.depth)?;
    let object = managed_address(parse_num(&args.addr)?)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = managed_refs(target.root.as_ref(), object, args.depth)?;
    let warning = if result.terminal > 0 {
        Some(
            "some objects were gone, replaced or in another scene, as the `error` of their nodes says; their references are missing",
        )
    } else if result.truncated {
        Some(
            "the limits left out some references; start from a later object or use a lower --depth",
        )
    } else if !result.complete {
        Some("some values could not be read, so references can be missing; see `gaps`")
    } else {
        None
    };
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "process_start_time": target.start_time,
        "provider": target.provider,
        "warning": warning,
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn unity_paths(args: MemUnityPathsArgs) -> Result<ExitCode, TypedFailure> {
    check_ref_depth(args.depth)?;
    let object = managed_address(parse_num(&args.addr)?)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = managed_paths(target.root.as_ref(), object, args.depth)?;
    let warning = if result.target.error.is_some() {
        Some(
            "the object was gone, replaced or in another scene, as `target.error` says; there are no paths to it",
        )
    } else if result.truncated {
        Some("the limits left out some static fields, objects or paths")
    } else if !result.complete {
        Some(
            "some values could not be read or objects changed, so paths can be missing; see `gaps` and `terminals`",
        )
    } else {
        None
    };
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "process_start_time": target.start_time,
        "provider": target.provider,
        "warning": warning,
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// The most bytes of a layout file.
const MAX_LAYOUT_BYTES: u64 = 1 << 20;

fn read_layout(path: &Path) -> WbResult<String> {
    let unreadable = |why: String| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {why}", path.display()),
            "pass the path of a layout file with --layout",
        )
    };
    let size = std::fs::metadata(path).map_err(|e| unreadable(e.to_string()))?;
    if size.len() > MAX_LAYOUT_BYTES {
        return Err(unreadable("it is larger than 1 MiB".into()));
    }
    std::fs::read_to_string(path).map_err(|e| unreadable(e.to_string()))
}

/// Opens the target only once the arguments and the layout are known to be good.
fn indexed_entity(args: MemIndexedArgs) -> Result<ExitCode, TypedFailure> {
    if args.target.root.trim().eq_ignore_ascii_case("minidump") {
        return Err(indexed_minidump_unsupported());
    }
    let layout = IndexedLayout::parse(&read_layout(&args.layout)?)?;
    layout.check_entity(args.index, args.serial)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = resolve_indexed(target.root.as_ref(), &layout, args.index, args.serial)?;
    common::print_json(&json!({
        "ok": true,
        "pid": pid,
        "process_start_time": target.start_time,
        "provider": target.provider,
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn roblox_character(args: MemRobloxArgs) -> Result<ExitCode, TypedFailure> {
    if args.target.root.trim().eq_ignore_ascii_case("minidump") {
        return Err(roblox_minidump_unsupported());
    }
    let layout = RobloxLayout::parse(&read_layout(&args.layout)?)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = read_roblox_character(target.root.as_ref(), &layout)?;
    common::print_json(
        &json!({"ok": true, "pid": pid, "provider": target.provider, "result": result}),
    )?;
    Ok(ExitCode::SUCCESS)
}

fn roblox_camera(args: MemRobloxArgs) -> Result<ExitCode, TypedFailure> {
    if args.target.root.trim().eq_ignore_ascii_case("minidump") {
        return Err(roblox_minidump_unsupported());
    }
    let layout = RobloxLayout::parse(&read_layout(&args.layout)?)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let result = read_roblox_camera(target.root.as_ref(), &layout)?;
    common::print_json(
        &json!({"ok": true, "pid": pid, "provider": target.provider, "result": result}),
    )?;
    Ok(ExitCode::SUCCESS)
}

/// The build and the runtime session that a session layout has to be for.
type UnrealPins<'a> = (Option<&'a str>, Option<&'a str>);

fn unreal_layout(layout: &Path, pins: UnrealPins) -> WbResult<UnrealLayout> {
    match pins {
        (None, None) => UnrealLayout::parse(&read_layout(layout)?),
        (Some(build), Some(session)) => {
            UnrealSessionLayout::parse(&read_layout(layout)?, build, session)
        }
        _ => Err(TypedFailure::invalid_argument(
            "only one of `layout_binary_sha256` and `layout_runtime_session` was given",
            "give both for a session layout, or neither",
        )),
    }
}

/// The checked arguments of `mem unreal object` or `refs`, or of such a batch operation.
#[derive(Clone)]
struct UnrealQuery {
    /// Shared, so that a batch does not read the file again for an address it learns later.
    layout: Rc<UnrealLayout>,
    object: u64,
    page: UnrealPage,
}

impl UnrealQuery {
    fn new(
        layout: &Path,
        pins: UnrealPins,
        object: u64,
        offset: usize,
        limit: usize,
    ) -> WbResult<Self> {
        let object = unreal_address(object)?;
        let page = UnrealPage::new(offset, limit)?;
        Ok(Self {
            layout: Rc::new(unreal_layout(layout, pins)?),
            object,
            page,
        })
    }

    /// The same for another object.
    fn at(&self, object: u64) -> WbResult<Self> {
        Ok(Self {
            object: unreal_address(object)?,
            ..self.clone()
        })
    }
}

/// The checked arguments of `mem unreal list`, or of such a batch operation.
#[derive(Clone)]
struct UnrealListQuery {
    /// Shared like that of an [`UnrealQuery`].
    layout: Rc<UnrealLayout>,
    page: UnrealPage,
    filter: UnrealObjectFilter,
}

impl UnrealListQuery {
    fn new(
        layout: &Path,
        pins: UnrealPins,
        filter: UnrealObjectFilter,
        offset: usize,
        limit: usize,
    ) -> WbResult<Self> {
        check_unreal_filter(&filter)?;
        let page = UnrealPage::new(offset, limit)?;
        Ok(Self {
            layout: Rc::new(unreal_layout(layout, pins)?),
            page,
            filter,
        })
    }

    /// The same with the numbers that are given in the place of those of the filter.
    fn with_numbers(
        &self,
        outer: Option<u64>,
        address: Option<u64>,
        index: Option<u64>,
    ) -> WbResult<Self> {
        let mut query = self.clone();
        let filter = &mut query.filter;
        filter.outer = outer.or(filter.outer);
        filter.address = address.or(filter.address);
        filter.index = index.map(unreal_index).transpose()?.or(filter.index);
        check_unreal_filter(filter)?;
        Ok(query)
    }

    fn list(&self, root: &dyn MemoryAccess) -> WbResult<UnrealObjectList> {
        list_unreal_objects(root, &self.layout, self.page, &self.filter, &|| false)
    }
}

fn check_unreal_filter(filter: &UnrealObjectFilter) -> WbResult<()> {
    // An outer of 0 is for the objects without one.
    let outer = filter.outer.filter(|outer| *outer != 0);
    for address in outer.into_iter().chain(filter.address) {
        unreal_address(address)?;
    }
    Ok(())
}

fn unreal_index(index: u64) -> WbResult<u32> {
    u32::try_from(index).map_err(|_| {
        TypedFailure::invalid_argument(
            format!("{index} is too large for an index of the object array"),
            "pass the `index` of an Unreal object",
        )
    })
}

fn unreal_address(object: u64) -> WbResult<u64> {
    if !plausible_pointer(object) {
        return Err(TypedFailure::invalid_argument(
            format!("0x{object:x} is not an aligned user-space address"),
            "pass the address of an Unreal object",
        ));
    }
    Ok(object)
}

/// What a `mem unreal` command was asked for, with the target open.
struct UnrealRequest<Q> {
    pid: u32,
    target: common::SnapshotRoot,
    query: Q,
}

impl UnrealRequest<UnrealQuery> {
    fn of_object(args: &MemUnrealArgs) -> WbResult<Self> {
        Self::open(&args.source, |layout, pins| {
            let object = parse_num(&args.addr)?;
            UnrealQuery::new(layout, pins, object, args.offset, args.limit)
        })
    }
}

impl<Q> UnrealRequest<Q> {
    /// Opens the target only once `check` has found the arguments and the layout to be good.
    fn open(
        source: &MemUnrealSource,
        check: impl FnOnce(&Path, UnrealPins) -> WbResult<Q>,
    ) -> WbResult<Self> {
        let at = &source.target;
        if at.root.trim().eq_ignore_ascii_case("minidump") {
            return Err(unreal_minidump_unsupported());
        }
        let pins = (
            source.layout_binary_sha256.as_deref(),
            source.layout_runtime_session.as_deref(),
        );
        let query = check(&source.layout, pins)?;
        let (pid, root) = common::resolve_target(at.pid, at.session, &at.root)?;
        let target = common::open_snapshot_root(root, pid, at.dma_root.as_deref())?;
        Ok(Self { pid, target, query })
    }

    fn print(&self, warning: Option<&str>, result: impl serde::Serialize) -> WbResult<ExitCode> {
        common::print_json(&json!({
            "ok": true,
            "pid": self.pid,
            "process_start_time": self.target.start_time,
            "provider": self.target.provider,
            "warning": warning,
            "result": result,
        }))?;
        Ok(ExitCode::SUCCESS)
    }
}

fn unreal_list(args: MemUnrealListArgs) -> Result<ExitCode, TypedFailure> {
    let request = UnrealRequest::open(&args.source, |layout, pins| {
        let filter = UnrealObjectFilter {
            name: args.name.clone(),
            class: args.class.clone(),
            outer: args.outer.as_deref().map(parse_num).transpose()?,
            package: args.package.clone(),
            address: args.address.as_deref().map(parse_num).transpose()?,
            index: args.index,
        };
        UnrealListQuery::new(layout, pins, filter, args.offset, args.limit)
    })?;
    let result = request.query.list(request.target.root.as_ref())?;
    let warning = (!result.complete)
        .then_some("something could not be read or checked, so objects can be missing; see `gaps`");
    request.print(warning, result)
}

fn unreal_object(args: MemUnrealArgs) -> Result<ExitCode, TypedFailure> {
    let request = UnrealRequest::of_object(&args)?;
    let root = request.target.root.as_ref();
    let query = &request.query;
    let result = inspect_unreal_object(root, &query.layout, query.object, query.page)?;
    let warning = (!result.complete).then_some(
        "some values are on another page, unsupported or unreadable; see `next_offset` and `kind`",
    );
    request.print(warning, result)
}

fn unreal_object_refs(args: MemUnrealArgs) -> Result<ExitCode, TypedFailure> {
    let request = UnrealRequest::of_object(&args)?;
    let root = request.target.root.as_ref();
    let query = &request.query;
    let result = unreal_refs(root, &query.layout, query.object, query.page)?;
    let warning = if result.truncated {
        Some("some containers were too large to search whole, so references can be missing")
    } else if !result.complete {
        Some("some values could not be searched, so references can be missing; see `gaps`")
    } else {
        None
    };
    request.print(warning, result)
}

/// Opens the target only once the address is known to be one that an object can have.
fn managed_report(
    address: &str,
    open: impl FnOnce() -> WbResult<Box<dyn MemoryAccess>>,
) -> WbResult<Value> {
    let object = managed_address(parse_num(address)?)?;
    Ok(inspect_managed_object(open()?.as_ref(), object))
}

/// Refuses an address that no managed object can have.
fn managed_address(object: u64) -> WbResult<u64> {
    if !plausible_pointer(object) {
        return Err(TypedFailure::invalid_argument(
            format!("0x{object:x} is not an aligned user-space address"),
            "pass the address of a managed object, such as `managed` of a component from `mem unity-gameobject` or `view` from `mem unity-objects`",
        ));
    }
    Ok(object)
}

fn unity_scene_role() -> WbResult<ReadyRole> {
    let session = common::load_session()?;
    let binary_id = common::binary_arg(None, session.as_ref())?.ok_or_else(|| {
        TypedFailure::invalid_argument(
            "the session has no binary for Unity scene inspection",
            "run `session init` with the running Unity game first",
        )
    })?;
    let mut db = common::open_db()?;
    makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, &binary_id)?;
    let mut visual = db.visual_status(&binary_id, Feature::Overlay)?;
    if !visual.ready()
        && let Some(engine) = makingrest_bindb::prebuilt::prebuilt_engine_for_launcher(&binary_id)
    {
        makingrest_bindb::prebuilt::apply_prebuilt_visual(&mut db, engine)?;
        visual = db.visual_status(engine, Feature::Overlay)?;
    }
    visual
        .roles
        .into_iter()
        .find(|role| role.ty.as_deref() == Some(ROBRUN_ENTITIES))
        .ok_or_else(|| {
            TypedFailure::unsupported(
                "no supported live Unity entity scene is bound for this target",
                "use a READY Unity scene recipe, or inspect a transform directly with `mem unity-transform`",
            )
        })
}

fn check_unity_limit(limit: usize, fix: &str) -> WbResult<()> {
    if !(1..=256).contains(&limit) {
        return Err(TypedFailure::invalid_argument(
            format!("Unity object limit {limit} is outside 1..=256"),
            fix,
        ));
    }
    Ok(())
}

fn unity_objects(args: MemUnityObjectsArgs) -> Result<ExitCode, TypedFailure> {
    check_unity_limit(args.limit, "pass --limit from 1 to 256")?;
    let role = unity_scene_role()?;
    let (_, root) = args.target.open()?;
    let report = makingrest_access::evaluate::inspect_unity_objects(
        root.as_ref(),
        &role,
        args.name.as_deref(),
        args.limit,
    )?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn unity_object(args: MemUnityObjectArgs) -> Result<ExitCode, TypedFailure> {
    let address = parse_num(&args.addr)?;
    let (_, root) = args.target.open()?;
    let report = makingrest_access::evaluate::inspect_unity_object(root.as_ref(), address)?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn unity_transform(args: MemUnityTransformArgs) -> Result<ExitCode, TypedFailure> {
    if args.limit > 2048 {
        return Err(TypedFailure::invalid_argument(
            format!("Unity Transform limit {} exceeds 2048", args.limit),
            "pass --limit from 0 to 2048",
        ));
    }
    let address = parse_num(&args.addr)?;
    let (_, root) = args.target.open()?;
    let report =
        makingrest_access::evaluate::inspect_unity_transform(root.as_ref(), address, args.limit)?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn parse_type(text: &str) -> WbResult<ValueType> {
    text.parse::<ValueType>().map_err(|e| {
        TypedFailure::invalid_argument(
            e,
            "use u8..u64, i8..i64, f32, f64, bool, ptr, bytes, cstr, or wstr",
        )
    })
}

fn parse_num(text: &str) -> WbResult<u64> {
    parse_u64_any(text)
        .map_err(|e| TypedFailure::invalid_argument(e, "write numbers as 0xHEX or decimal"))
}

fn resolve_from_args(
    root: &dyn MemoryAccess,
    module: Option<&str>,
    rva: Option<&str>,
    addr: Option<&str>,
) -> WbResult<(u64, AddressRef)> {
    let rva = match rva {
        Some(t) => Some(parse_num(t)?),
        None => None,
    };
    let addr = match addr {
        Some(t) => Some(parse_num(t)?),
        None => None,
    };
    common::resolve_address(root, module, rva, addr)
}

fn root_and_binary(
    root: &dyn MemoryAccess,
    va: u64,
    session: Option<&makingrest_wbcore::WorkbenchSession>,
) -> (Option<makingrest_access::ModuleInfo>, Option<String>) {
    let module = root
        .modules()
        .ok()
        .and_then(|ms| module_at(&ms, va).cloned());
    let binary_id =
        common::module_binary_id(module.as_ref(), session.and_then(|s| s.binary.as_ref()));
    (module, binary_id)
}

/// Reads one value, records it as a finding, and reports it. `binary_id` picks the binary
/// the finding belongs to from the module that holds the address.
fn read_typed(
    root: &dyn MemoryAccess,
    va: u64,
    reference: &AddressRef,
    ty: ValueType,
    len: usize,
    binary_id: impl FnOnce(Option<&ModuleInfo>) -> Option<String>,
) -> WbResult<Value> {
    let (decoded, raw, region, module) = makingrest_access::read_value_at(root, va, ty, len)?;
    let binary_id = binary_id(module.as_ref());
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &reference.to_string(),
        json!({
            "value": decoded.value,
            "type": ty.to_string(),
            "display": decoded.display,
            "address": format!("0x{va:x}"),
        }),
        Some(format!("mem read of {decoded:?}")),
    )?;
    Ok(json!({
        "ok": true,
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "type": ty.to_string(),
        "value": decoded.value,
        "display": decoded.display,
        "raw_hex": makingrest_wbcore::ids::hex(&raw),
        "bytes": raw.len(),
        "region": region,
        "module": module.map(|m| json!({"name": m.name, "base": format!("0x{:x}", m.base), "rva": format!("0x{:x}", va.saturating_sub(m.base)), "path": m.path})),
        "binary_sha256": binary_id,
        "fact_id": finding,
    }))
}

/// The most one `--entry` can ask for. The buffer is allocated before the read, so without
/// a limit one absurd length would end the whole batch.
const MAX_ENTRY_LEN: u64 = 16 * 1024 * 1024;

/// One value of a batch read.
struct BatchEntry {
    ty: ValueType,
    address: AddressRef,
    len: usize,
}

/// Parses `TYPE:module+0xRVA[:LEN]` or `TYPE:0xADDRESS[:LEN]`.
fn parse_entry(text: &str) -> WbResult<BatchEntry> {
    let invalid = |message: String| {
        TypedFailure::invalid_argument(
            message,
            "write each --entry as TYPE:module+0xRVA[:LEN] or TYPE:0xADDRESS[:LEN]",
        )
    };
    let (ty, rest) = text
        .split_once(':')
        .ok_or_else(|| invalid(format!("entry `{text}` has no : after its type")))?;
    let ty = parse_type(ty)?;
    // A module can be given by its path, so a colon before the `+` is a drive letter's.
    let (location, len) = match rest.rsplit_once(':') {
        Some((location, len)) if !len.contains('+') => (
            location,
            parse_u64_any(len).map_err(|e| invalid(format!("entry `{text}`: length {e}")))?,
        ),
        _ => (rest, 256),
    };
    if !(1..=MAX_ENTRY_LEN).contains(&len) {
        return Err(invalid(format!(
            "entry `{text}`: length {len} is not between 1 and {MAX_ENTRY_LEN}"
        )));
    }
    let address = AddressRef::parse_loose(location, None)
        .map_err(|e| invalid(format!("entry `{text}`: {e}")))?;
    Ok(BatchEntry {
        ty,
        address,
        len: len as usize,
    })
}

/// A read-only root that lists the modules and regions once, however many values are read.
struct ListedOnce {
    root: Box<dyn MemoryAccess>,
    modules: OnceCell<WbResult<Vec<ModuleInfo>>>,
    regions: OnceCell<WbResult<Vec<Region>>>,
}

impl ListedOnce {
    fn new(root: Box<dyn MemoryAccess>) -> Self {
        Self {
            root,
            modules: OnceCell::new(),
            regions: OnceCell::new(),
        }
    }
}

impl MemoryAccess for ListedOnce {
    fn info(&self) -> RootInfo {
        self.root.info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.regions.get_or_init(|| self.root.regions()).clone()
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        self.modules.get_or_init(|| self.root.modules()).clone()
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        self.root.read(addr, len)
    }

    fn max_read(&self) -> usize {
        self.root.max_read()
    }

    fn read_batch(&self, reads: &[(u64, usize)]) -> WbResult<Vec<Vec<u8>>> {
        self.root.read_batch(reads)
    }

    fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
        Err(TypedFailure::unsupported(
            "a batch read does not write memory",
            "use `makingrest-wb mem write`",
        ))
    }
}

/// The binaries behind the modules of a batch. Checking or identifying a module hashes its
/// file, so each is done once.
struct Binaries<'a> {
    session: Option<&'a BinaryInfo>,
    checked: HashMap<String, WbResult<()>>,
    ids: HashMap<String, Option<String>>,
}

impl<'a> Binaries<'a> {
    fn new(session: Option<&'a BinaryInfo>) -> Self {
        Self {
            session,
            checked: HashMap::new(),
            ids: HashMap::new(),
        }
    }

    /// The virtual address of `address`, unless its module is no longer the session's binary.
    fn resolve(&mut self, root: &ListedOnce, address: &AddressRef) -> WbResult<u64> {
        if let Some(module) = address.module() {
            self.checked
                .entry(module.to_string())
                .or_insert_with(|| {
                    common::resolve_address(root, Some(module), Some(0), None).map(drop)
                })
                .clone()?;
        }
        makingrest_access::roots::resolve_address(root, address)
    }

    /// The binary that a finding in `module` belongs to.
    fn id(&mut self, module: Option<&ModuleInfo>) -> Option<String> {
        let Some(m) = module else {
            return common::module_binary_id(None, self.session);
        };
        self.ids
            .entry(m.path.clone())
            .or_insert_with(|| common::module_binary_id(module, self.session))
            .clone()
    }
}

/// Resolves every entry, then reads those that resolved. The results are in entry order.
fn read_entries(
    root: &ListedOnce,
    entries: &[(String, WbResult<BatchEntry>)],
    session_binary: Option<&BinaryInfo>,
) -> Vec<Value> {
    let mut binaries = Binaries::new(session_binary);
    let resolved: Vec<WbResult<(u64, &BatchEntry)>> = entries
        .iter()
        .map(|(_, entry)| {
            let entry = entry.as_ref().map_err(Clone::clone)?;
            Ok((binaries.resolve(root, &entry.address)?, entry))
        })
        .collect();

    entries
        .iter()
        .zip(resolved)
        .enumerate()
        .map(|(index, ((text, parsed), resolved))| {
            let read = resolved.and_then(|(va, entry)| {
                read_typed(root, va, &entry.address, entry.ty, entry.len, |module| {
                    binaries.id(module)
                })
            });
            let mut result = read.unwrap_or_else(|e| {
                let about = match parsed {
                    Ok(entry) => json!({
                        "type": entry.ty.to_string(),
                        "address_ref": entry.address,
                    }),
                    Err(_) => json!({}),
                };
                ErrorEnvelope::from(e).with_result(about)
            });
            result["index"] = index.into();
            result["entry"] = text.as_str().into();
            result
        })
        .collect()
}

fn read_batch(args: MemReadArgs) -> Result<ExitCode, TypedFailure> {
    let entries: Vec<(String, WbResult<BatchEntry>)> = args
        .entries
        .into_iter()
        .map(|text| {
            let entry = parse_entry(&text);
            (text, entry)
        })
        .collect();
    if entries.iter().all(|(_, entry)| entry.is_err()) {
        // Nothing to read, so the target is not opened.
        let results: Vec<Value> = entries
            .into_iter()
            .enumerate()
            .filter_map(|(index, (text, entry))| {
                let failure = ErrorEnvelope::from(entry.err()?);
                Some(failure.with_result(json!({"index": index, "entry": text})))
            })
            .collect();
        let failure = TypedFailure::invalid_argument(
            "no --entry is valid",
            "correct the entries; `entries` says what is wrong with each",
        );
        common::print_json(&ErrorEnvelope::from(failure).with_result(json!({
            "count": results.len(),
            "read": 0,
            "failed": results.len(),
            "entries": results,
        })))?;
        return Ok(ExitCode::from(1));
    }
    let (_pid, root) = args.target.open()?;
    let root = ListedOnce::new(root);
    let session_binary = common::load_session().ok().flatten().and_then(|s| s.binary);
    let results = read_entries(&root, &entries, session_binary.as_ref());
    let read = results.iter().filter(|r| r["ok"] == true).count();
    let report = json!({
        "ok": true,
        "pid": root.info().pid,
        "root": root.info(),
        "count": results.len(),
        "read": read,
        "failed": results.len() - read,
        "entries": results,
        "source": common::source(&common::command_line()),
    });
    if read == 0 {
        let failure = TypedFailure::new(
            "BatchReadFailed",
            "no --entry could be read",
            "see `entries` for what is wrong with each",
        );
        common::print_json(&ErrorEnvelope::from(failure).with_result(report))?;
        return Ok(ExitCode::from(1));
    }
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn read(args: MemReadArgs) -> Result<ExitCode, TypedFailure> {
    if !args.entries.is_empty() {
        return read_batch(args);
    }
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let session = common::load_session().ok().flatten();
    let mut report = read_typed(root.as_ref(), va, &reference, ty, args.len, |module| {
        common::module_binary_id(module, session.as_ref().and_then(|s| s.binary.as_ref()))
    })?;
    report["pid"] = json!(root.info().pid);
    report["root"] = json!(root.info());
    report["source"] = json!(common::source(&common::command_line()));
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn write(args: MemWriteArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let written = makingrest_access::write_at(root.as_ref(), va, ty, &args.value)?;
    let raw = root.read_exact(va, written)?;
    let decoded = decode(ty, &raw)?;
    let session = common::load_session().ok().flatten();
    let (_module, binary_id) = root_and_binary(root.as_ref(), va, session.as_ref());
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &reference.to_string(),
        json!({"value": decoded.value, "type": ty.to_string(), "written": written}),
        Some(format!("mem write of {}", args.value)),
    )?;
    common::print_json(&json!({
        "ok": true,
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "written": written,
        "readback": {
            "value": decoded.value,
            "display": decoded.display,
            "raw_hex": makingrest_wbcore::ids::hex(&raw),
        },
        "fact_id": finding,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn regions(target: TargetArgs) -> Result<ExitCode, TypedFailure> {
    let (pid, root) = target.open()?;
    let mut report = regions_report(root.as_ref())?;
    report["pid"] = json!(pid);
    report["root"] = json!(root.info());
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn regions_report(root: &dyn MemoryAccess) -> WbResult<Value> {
    let regions = root.regions()?;
    Ok(json!({"ok": true, "count": regions.len(), "regions": regions}))
}

fn modules(target: TargetArgs) -> Result<ExitCode, TypedFailure> {
    let (pid, root) = target.open()?;
    let mut report = modules_report(root.as_ref())?;
    report["pid"] = json!(pid);
    report["root"] = json!(root.info());
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn modules_report(root: &dyn MemoryAccess) -> WbResult<Value> {
    let modules = root.modules()?;
    Ok(json!({"ok": true, "count": modules.len(), "modules": modules}))
}

/// Passes reads on to `root` and keeps the address and value of every pointer read, so that
/// `mem ptr` can show the steps of a path.
struct PointerLog<'a> {
    /// Borrowed as mutable because a shared borrow of a root is not `Send`, which
    /// `MemoryAccess` asks for.
    root: &'a mut dyn MemoryAccess,
    pointers: RefCell<Vec<(u64, u64)>>,
}

impl MemoryAccess for PointerLog<'_> {
    fn info(&self) -> RootInfo {
        self.root.info()
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.root.regions()
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        self.root.modules()
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = self.root.read(addr, len)?;
        if let Ok(pointer) = bytes.as_slice().try_into() {
            let pointer = u64::from_le_bytes(pointer);
            self.pointers.borrow_mut().push((addr, pointer));
        }
        Ok(bytes)
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        self.root.write(addr, bytes)
    }
}

fn ptr(args: MemPtrArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, mut root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let offsets = parse_path_offsets(&args.offsets)?;
    let path = PointerPath::new(parse_base(&args.base, args.module.as_deref())?, offsets);
    let report = ptr_report(root.as_mut(), &path, ty, args.len, |module| {
        let session = common::load_session().ok().flatten();
        common::module_binary_id(module, session.as_ref().and_then(|s| s.binary.as_ref()))
    })?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn parse_base(text: &str, module: Option<&str>) -> WbResult<AddressRef> {
    AddressRef::parse_loose(text, module).map_err(|e| {
        TypedFailure::invalid_argument(e, "write the base as module+0xRVA or 0xADDRESS")
    })
}

/// Follows `path`, records the value at its end as a finding, and reports every step.
fn ptr_report(
    root: &mut dyn MemoryAccess,
    path: &PointerPath,
    ty: ValueType,
    len: usize,
    binary_id: impl FnOnce(Option<&ModuleInfo>) -> Option<String>,
) -> WbResult<Value> {
    let log = PointerLog {
        root,
        pointers: RefCell::default(),
    };
    let value_va = makingrest_access::resolve_pointer_path(&log, path)?;
    let pointers = log.pointers.into_inner();
    let base_va = pointers.first().map_or(value_va, |(addr, _)| *addr);
    let mut steps: Vec<Value> = pointers
        .iter()
        .enumerate()
        .map(|(step, (addr, pointer))| {
            json!({"step": step, "address": format!("0x{addr:x}"), "pointer": format!("0x{pointer:x}")})
        })
        .collect();
    if !path.offsets.is_empty() {
        steps.push(json!({"step": steps.len(), "address": format!("0x{value_va:x}")}));
    }
    // Every step after the base is reached through an offset.
    for (step, offset) in steps.iter_mut().skip(1).zip(&path.offsets) {
        step["offset"] = json!(format!("0x{offset:x}"));
    }
    let (decoded, _raw, region, module) =
        makingrest_access::read_value_at(root, value_va, ty, len)?;
    let binary_id = binary_id(module.as_ref());
    let finding = common::record_discovery(
        binary_id.as_deref(),
        "finding",
        &format!(
            "{}+0x{:x}",
            module.as_ref().map(|m| m.name.as_str()).unwrap_or("abs"),
            value_va.saturating_sub(module.as_ref().map(|m| m.base).unwrap_or(0))
        ),
        json!({
            "value": decoded.value,
            "type": ty.to_string(),
            "pointer_path": path,
        }),
        Some("mem ptr".into()),
    )?;
    Ok(json!({
        "ok": true,
        "base": path.base,
        "base_address": format!("0x{base_va:x}"),
        "offsets": path.offsets,
        "steps": steps,
        "address": format!("0x{value_va:x}"),
        "type": ty.to_string(),
        "value": decoded.value,
        "display": decoded.display,
        "region": region,
        "module": module,
        "binary_sha256": binary_id,
        "fact_id": finding,
    }))
}

fn parse_layout(text: &str) -> WbResult<Vec<(String, u64, ValueType)>> {
    let mut out = Vec::new();
    for item in text.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (name, rest) = item.split_once('=').ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("layout item `{item}` has no ="),
                "use name=offset:type, e.g. health=0x4:u32",
            )
        })?;
        let (offset, ty) = rest.split_once(':').ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("layout item `{item}` has no :type"),
                "use name=offset:type, e.g. health=0x4:u32",
            )
        })?;
        out.push((name.trim().to_string(), parse_num(offset)?, parse_type(ty)?));
    }
    if out.is_empty() {
        return Err(TypedFailure::invalid_argument(
            "empty struct layout",
            "use name=offset:type,...",
        ));
    }
    Ok(out)
}

/// A field to read from a struct.
struct StructField {
    name: String,
    /// The class that declares it, which can be a base of the one that is read.
    class: String,
    offset: u64,
    ty: ValueType,
    /// How much to read when the type has no size of its own.
    len: usize,
    /// What the dump said about the field.
    about: Value,
    /// What to store once a read confirms the offset. An offset the importer only guessed
    /// has nothing here, since reading some bytes there does not make it right.
    confirms: Option<Value>,
}

/// The instance fields stored for a class and those it derives from, starting with the base,
/// and the names of its static ones, which are not at an offset from any instance.
fn stored_fields(layouts: &Layouts, lineage: &[String]) -> (Vec<StructField>, Vec<String>) {
    let mut fields = Vec::new();
    let mut statics = Vec::new();
    let facts = lineage
        .iter()
        .flat_map(|class| layouts.fields(class).iter().map(move |fact| (class, fact)));
    for (class, fact) in facts {
        let Some((_, name)) = fact.key.rsplit_once("::") else {
            continue;
        };
        let name = name.to_string();
        if fact.value["static"] == true {
            statics.push(name);
            continue;
        }
        let Some(offset) = fact.value["offset"].as_u64() else {
            continue;
        };
        let size = fact.value["size"].as_u64().unwrap_or(0);
        let ty = layouts.value_type(fact.value["ty"].as_str().unwrap_or("u32"), size);
        fields.push(StructField {
            name,
            class: class.clone(),
            offset,
            ty,
            len: match (ty, size) {
                (ValueType::Bytes, 1..=256) => size as usize,
                _ => 256,
            },
            about: fact.value.clone(),
            confirms: (fact.status != makingrest_wbcore::FactStatus::Inferred)
                .then(|| fact.value.clone()),
        });
    }
    (fields, statics)
}

/// What the types of an IL2CPP dump say about a class.
struct StoredClass {
    name: String,
    fields: Vec<StructField>,
    statics: Vec<String>,
    /// How to get to each static field, where the dump says.
    static_paths: Vec<Value>,
    /// Fields that have a place nobody knows.
    unplaced: Vec<String>,
    missing_base: Option<String>,
}

/// Finds a class among the types of an IL2CPP dump, with the fields it inherits and, for
/// `Pool<int>`, those of that instance. None when there is no such dump or class.
fn stored_class(
    db: &makingrest_bindb::BinaryDb,
    binary_id: &str,
    facts: &[makingrest_bindb::FactRecord],
    class: &str,
) -> WbResult<Option<StoredClass>> {
    use makingrest_dump::il2cpp::Types;
    use makingrest_wbcore::FactStatus;
    let classes = db.facts_of_kind(binary_id, "class")?;
    let Some(types) = Types::of_facts(
        classes.iter().map(|fact| (fact.key.as_str(), &fact.value)),
        facts
            .iter()
            .map(|fact| (&fact.value, fact.status == FactStatus::Inferred)),
    ) else {
        return Ok(None);
    };
    let (at, args) = match types.find(class) {
        Ok(found) => found,
        Err(several) if several.is_empty() => return Ok(None),
        Err(several) => {
            return Err(TypedFailure::new(
                "StructAmbiguous",
                format!("several types are named {class}: {}", several.join(", ")),
                "pass --struct with one of these names",
            ));
        }
    };
    let name = types.get(at).name.clone();
    let stored: std::collections::HashMap<&str, &makingrest_bindb::FactRecord> =
        facts.iter().map(|fact| (fact.key.as_str(), fact)).collect();
    let layout = types.layout(at, &args);
    let mut out = StoredClass {
        statics: types.statics(at).map(str::to_string).collect(),
        static_paths: Vec::new(),
        fields: Vec::new(),
        unplaced: Vec::new(),
        missing_base: layout.missing_base,
        name,
    };
    for field in &out.statics {
        let key = format!("{}::{field}", out.name);
        if let Some(fact) = stored.get(key.as_str())
            && let Some(path) = fact.value.get("static_path")
            && let Ok(module) = static_path_module(path)
        {
            out.static_paths.push(json!({
                "name": field,
                "type": fact.value["ty"],
                "base": format!("{module}+{}", path["base_rva"].as_str().unwrap_or("0x0")),
                "offsets": path["offsets"],
            }));
        }
    }
    for slot in layout.fields {
        let Some(offset) = slot.offset else {
            out.unplaced.push(slot.name);
            continue;
        };
        let ty = makingrest_dump::value_type(&types.read_as(&slot.ty), slot.size);
        let fact = stored.get(format!("{}::{}", slot.class, slot.name).as_str());
        out.fields.push(StructField {
            offset,
            ty,
            len: match (ty, slot.size) {
                (ValueType::Bytes, 1..=256) => slot.size as usize,
                _ => 256,
            },
            about: Value::Null,
            // What is stored is about the generic class, and not about this instance of it.
            confirms: fact
                .filter(|_| !slot.inferred && !slot.instantiated)
                .map(|fact| fact.value.clone()),
            name: slot.name,
            class: slot.class,
        });
    }
    Ok(Some(out))
}

fn read_struct(args: MemStructArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let base_ref = if let Some(ptr) = &args.ptr {
        parse_base(ptr, args.module.as_deref())?
    } else {
        resolve_from_args(
            root.as_ref(),
            args.module.as_deref(),
            args.rva.as_deref(),
            args.addr.as_deref(),
        )?
        .1
    };
    let report = struct_report(
        root.as_ref(),
        &base_ref,
        args.layout.as_deref(),
        args.struct_name.as_deref(),
        || {
            let session = common::load_session().ok().flatten()?;
            session.binary.map(|b| b.sha256)
        },
    )?;
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

/// Reads the fields of `layout`, or those stored for `struct_name`, from the struct at
/// `base_ref`. A field that cannot be read is reported beside the others.
fn struct_report(
    root: &dyn MemoryAccess,
    base_ref: &AddressRef,
    layout: Option<&str>,
    struct_name: Option<&str>,
    binary_id: impl FnOnce() -> Option<String>,
) -> WbResult<Value> {
    let base_va = makingrest_access::roots::resolve_address(root, base_ref)?;
    let binary_id = binary_id();

    let mut statics = Vec::new();
    let mut known: Option<StoredClass> = None;
    let mut layouts = None;
    let mut missing = None;
    let fields: Vec<StructField> = if let Some(layout) = layout {
        parse_layout(layout)?
            .into_iter()
            .map(|(name, offset, ty)| StructField {
                name,
                class: struct_name.unwrap_or_default().to_string(),
                offset,
                ty,
                len: 256,
                about: Value::Null,
                confirms: Some(json!({"offset": offset, "ty": ty.to_string()})),
            })
            .collect()
    } else if let Some(class) = struct_name {
        let id = binary_id.as_deref().ok_or_else(|| {
            TypedFailure::new(
                "SessionMissing",
                "no binary is selected, so a named struct cannot be looked up",
                "run `session init` or pass --layout name=offset:type,...",
            )
        })?;
        let db = common::open_db()?;
        let facts = db.facts_of_kind(id, "field")?;
        known = stored_class(&db, id, &facts, class)?;
        let out;
        (out, statics) = match &mut known {
            Some(known) => (
                std::mem::take(&mut known.fields),
                std::mem::take(&mut known.statics),
            ),
            None => {
                let stored = layouts.insert(Layouts::load(&db, id)?);
                let lineage;
                (lineage, missing) = stored.lineage(class);
                stored_fields(stored, &lineage)
            }
        };
        if out.is_empty() {
            return Err(TypedFailure::new(
                "StructNotFound",
                if statics.is_empty() {
                    format!("no fields are stored for struct {class}")
                } else {
                    format!("struct {class} has only static fields, which no instance holds")
                },
                "import an engine dump (`makingrest-wb dump import`) or pass --layout",
            ));
        }
        out
    } else {
        return Err(TypedFailure::invalid_argument(
            "no struct layout was given",
            "pass --layout name=offset:type,... or --struct <Class>",
        ));
    };

    let mut results = Vec::new();
    let mut confirmed = 0usize;
    let mut db = if struct_name.is_some() {
        Some(common::open_db()?)
    } else {
        None
    };
    let read = |address: u64, len: usize| root.read(address, len).ok();
    for field in &fields {
        let StructField {
            name, offset, ty, ..
        } = field;
        let va = base_va.checked_add(*offset).ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("field `{name}` offset 0x{offset:x} overflows base 0x{base_va:x}"),
                "check the struct base and field offsets",
            )
        })?;
        let entry = match makingrest_access::read_value_at(root, va, *ty, field.len) {
            Ok((decoded, raw, _region, _module)) => {
                if let (Some(db), Some(id), Some(value)) =
                    (db.as_mut(), binary_id.as_deref(), &field.confirms)
                {
                    let mut value = value.clone();
                    if ty.fixed_size().is_some() || value.get("size").is_none() {
                        value["size"] = raw.len().into();
                    }
                    let _ = common::record_fact(
                        db,
                        id,
                        "field",
                        &format!("{}::{name}", field.class),
                        value,
                        makingrest_wbcore::FactStatus::Confirmed,
                        makingrest_wbcore::Confidence::High,
                        Some(format!("mem struct read at 0x{va:x}")),
                    );
                    confirmed += 1;
                }
                let mut entry = json!({
                    "name": name,
                    "offset": format!("0x{offset:x}"),
                    "type": ty.to_string(),
                    "address": format!("0x{va:x}"),
                    "ok": true,
                    "value": decoded.value,
                    "display": decoded.display,
                    "raw_hex": makingrest_wbcore::ids::hex(&raw),
                });
                if let Some(layouts) = &layouts {
                    for (key, value) in layouts.explain(&field.about, &raw, &read) {
                        entry[key] = value;
                    }
                }
                if field.about["bit"].is_u64() {
                    entry["bit"] = field.about["bit"].clone();
                }
                if layouts.is_some() && struct_name != Some(field.class.as_str()) {
                    entry["declared_by"] = field.class.clone().into();
                }
                if field.confirms.is_none() {
                    entry["inferred"] = true.into();
                }
                if known
                    .as_ref()
                    .is_some_and(|known| known.name != field.class)
                {
                    entry["declared_by"] = field.class.clone().into();
                }
                entry
            }
            Err(e) => ErrorEnvelope::from(e).with_result(json!({
                "name": name,
                "offset": format!("0x{offset:x}"),
                "type": ty.to_string(),
                "address": format!("0x{va:x}"),
            })),
        };
        results.push(entry);
    }
    let mut out = json!({
        "ok": true,
        "base": base_ref,
        "base_address": format!("0x{base_va:x}"),
        "struct": struct_name,
        "confirmed": confirmed,
        "fields": results,
        "skipped_static": statics,
    });
    if let Some(known) = known {
        // Each of these can be read with `mem ptr`.
        if !known.static_paths.is_empty() {
            out["static_paths"] = known.static_paths.into();
        }
        if !known.unplaced.is_empty() {
            out["unknown_offsets"] = known.unplaced.into();
        }
        if let Some(base) = known.missing_base {
            out["missing_base"] = base.into();
        }
    }
    if let Some(base) = missing {
        // Its fields are left out, as no dump that has it was imported.
        out["missing_base"] = base.into();
    }
    Ok(out)
}

const DEFAULT_COMPARE_WIDTH: usize = 8;
const DEFAULT_COMPARE_SAMPLES: usize = 3;
const DEFAULT_COMPARE_INTERVAL_MS: u64 = 100;
const DEFAULT_COMPARE_ROWS: usize = 16;

/// The longest that the comparisons of one batch wait between samples in all, which is what a
/// single one can.
const MAX_BATCH_WAIT: Duration = Duration::from_secs(35);

impl CompareReadArgs {
    fn check(&self) -> WbResult<(Vec<AddressRef>, ComparePlan)> {
        let plan = ComparePlan::new(
            self.bases.len(),
            parse_num(&self.len)?,
            self.width,
            self.samples,
            self.interval_ms,
        )?;
        let bases = self.bases.iter().map(|base| parse_base(base, None));
        Ok((bases.collect::<WbResult<_>>()?, plan))
    }
}

/// A checked comparison.
struct CompareBases {
    bases: Vec<AddressRef>,
    plan: ComparePlan,
    page: ComparePage,
}

impl CompareBases {
    fn from_args(args: &MemCompareArgs) -> WbResult<Self> {
        let (bases, plan) = args.read.check()?;
        Ok(Self {
            bases,
            plan,
            page: ComparePage::new(&plan, parse_num(&args.from)?, args.limit)?,
        })
    }

    /// Compares the bases.
    fn report(&self, root: &ListedOnce, binaries: &mut Binaries) -> WbResult<Value> {
        let addresses: Vec<WbResult<u64>> = self
            .bases
            .iter()
            .map(|base| binaries.resolve(root, base))
            .collect();
        let result = compare_bases(root, &addresses, self.plan, std::thread::sleep)?;
        Ok(self.describe(&result))
    }

    /// What `result` says about the bases. If none could be read it is a `BatchReadFailed`
    /// envelope with the same fields.
    fn describe(&self, result: &Comparison) -> Value {
        let (rows, next_from) = result.rows(self.page);
        let read = result.bases.iter().filter(|base| base.read).count();
        let failed = result.bases.iter().any(|base| base.error.is_some());
        let changed = result.bases.iter().any(|base| base.summary.changed > 0);
        let mut known: Vec<u64> = result
            .bases
            .iter()
            .filter_map(|base| base.address)
            .collect();
        known.sort_unstable();
        let twice = known.windows(2).any(|pair| pair[0] == pair[1]);
        let warning = if failed {
            Some("some memory could not be read, as the `error` of its base says")
        } else if twice {
            Some("two bases are the same address, so that they agree says nothing")
        } else if !changed && self.plan.samples() > 1 {
            Some(
                "nothing changed; if the target is paused or gets no input, compare again while it runs and the value should change",
            )
        } else {
            None
        };
        let bases: Vec<Value> = result
            .bases
            .iter()
            .zip(&self.bases)
            .enumerate()
            .map(|(index, (base, asked))| {
                let mut about = json!({"index": index, "base": asked.to_string()});
                if let (Some(address), Some(_)) = (base.address, asked.module()) {
                    about["address"] = format!("0x{address:x}").into();
                }
                let error = base.error.clone().map(ErrorEnvelope::from);
                if !base.read
                    && let Some(error) = error
                {
                    return error.with_result(about);
                }
                about["ok"] = true.into();
                if let Value::Object(counts) = json!(base.summary) {
                    for (name, count) in counts.into_iter().filter(|(_, count)| *count != 0) {
                        about[name] = count;
                    }
                }
                if let Some(error) = error {
                    about["error"] = json!(error);
                }
                about
            })
            .collect();
        let report = json!({
            "ok": true,
            "count": bases.len(),
            "read": read,
            "failed": bases.len() - read,
            "bases": bases,
            "across": result.across,
            "rows": rows,
            "next_from": next_from.map(|from| format!("0x{from:x}")),
            "timing": result.timing,
            "warning": warning,
            "caveats": {
                "tearing": "the target runs on during the reads of a sample, so `mixed` or `changed` can come from values of different moments",
                "paused_input": "`stable` only holds for these samples, and a paused or idle target keeps everything stable",
            },
        });
        if read == 0 {
            let failure = TypedFailure::new(
                "BatchReadFailed",
                "no base could be read",
                "see `bases` for what is wrong with each",
            );
            return ErrorEnvelope::from(failure).with_result(report);
        }
        report
    }
}

/// Opens the target only once the arguments are known to be good.
fn compare_report(
    args: &MemCompareArgs,
    open: impl FnOnce() -> WbResult<(u32, Box<dyn MemoryAccess>)>,
    session_binary: impl FnOnce() -> Option<BinaryInfo>,
) -> WbResult<Value> {
    let wanted = CompareBases::from_args(args)?;
    let (pid, root) = open()?;
    let root = ListedOnce::new(root);
    let session_binary = session_binary();
    let mut report = wanted.report(&root, &mut Binaries::new(session_binary.as_ref()))?;
    report["pid"] = pid.into();
    report["root"] = json!(root.info());
    Ok(report)
}

fn compare(args: MemCompareArgs) -> Result<ExitCode, TypedFailure> {
    let mut report = compare_report(
        &args,
        || args.target.open(),
        || common::load_session().ok().flatten().and_then(|s| s.binary),
    )?;
    print_comparison(&mut report)
}

fn print_comparison(report: &mut Value) -> Result<ExitCode, TypedFailure> {
    report["source"] = json!(common::source(&common::command_line()));
    common::print_json(report)?;
    Ok(if report["ok"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn tapes_dir() -> PathBuf {
    state_dir().join("tapes")
}

/// The labels given as `INDEX=TEXT` for `count` bases or samples.
fn parse_labels(option: &str, texts: &[String], count: usize) -> WbResult<Vec<Option<String>>> {
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let mut labels = vec![None; count];
    for text in texts {
        let refused = |why: &str| {
            TypedFailure::invalid_argument(
                format!("{option} `{text}` {why}"),
                format!("write INDEX=TEXT with an index of 0 to {}", count - 1),
            )
        };
        let (index, label) = text.split_once('=').ok_or_else(|| refused("has no `=`"))?;
        let slot = index
            .parse::<usize>()
            .ok()
            .and_then(|index| labels.get_mut(index))
            .ok_or_else(|| refused("does not start with a known index"))?;
        if slot.replace(label.to_string()).is_some() {
            return Err(refused("gives the same index again"));
        }
    }
    Ok(labels)
}

fn tape_record(args: MemTapeRecordArgs) -> Result<ExitCode, TypedFailure> {
    let (requests, plan) = args.read.check()?;
    let labels = TapeLabels {
        bases: parse_labels("--base-label", &args.base_labels, requests.len())?,
        samples: parse_labels("--sample-label", &args.sample_labels, plan.samples())?,
    };
    labels.check(&plan)?;
    let (pid, kind) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(kind, pid, args.target.dma_root.as_deref())?;
    let root = ListedOnce::new(target.root);
    let session = common::load_session().ok().flatten();
    let of_session = session
        .as_ref()
        .is_some_and(|s| s.process.as_ref().is_some_and(|p| p.pid == pid));
    let binary = session.and_then(|s| s.binary);
    let mut binaries = Binaries::new(binary.as_ref());
    let bases: Vec<WbResult<u64>> = requests
        .iter()
        .map(|base| binaries.resolve(&root, base))
        .collect();
    let identity = TargetIdentity {
        pid,
        process_start_time: target.start_time,
        provider: Some(target.provider.into()),
        // The binary of the session says nothing about another process.
        binary_id: binary
            .as_ref()
            .filter(|_| of_session)
            .map(|b| b.sha256.to_string()),
    };
    let tape = record_bases(
        &root,
        identity,
        &requests,
        &bases,
        plan,
        labels,
        std::thread::sleep,
    )?;
    let result = compare_tape(&tape, ComparePage::new(&plan, 0, 1)?)?;
    let dir = tapes_dir();
    let id = tape.save(&dir)?;
    let read = result.bases.iter().filter(|base| base.read).count();
    let warning = result
        .bases
        .iter()
        .any(|base| base.error.is_some())
        .then_some("some memory could not be read; `mem tape compare` says what and why");
    common::print_json(&json!({
        "ok": true,
        "tape": id,
        "path": makingrest_access::compare::tape_path(&dir, &id)?,
        "target": tape.target_identity,
        "root": tape.root,
        "count": requests.len(),
        "read": read,
        "failed": requests.len() - read,
        "samples": tape.samples.len(),
        "timing": result.timing,
        "warning": warning,
        "source": common::source(&common::command_line()),
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// The process of the session, as far as the session file knows it.
fn session_target() -> WbResult<TargetIdentity> {
    let session = common::require_session()?;
    let process = session.process.ok_or_else(|| {
        TypedFailure::new(
            "SessionNoProcess",
            "the session has no target process",
            "run `makingrest-wb session attach --pid <pid>`, or leave out --same-target",
        )
    })?;
    let provider = if session.mode == Mode::Dma {
        "dma"
    } else {
        "process"
    };
    Ok(TargetIdentity {
        pid: process.pid,
        process_start_time: process.start_time,
        provider: Some(provider.into()),
        binary_id: session.binary.map(|b| b.sha256.to_string()),
    })
}

fn tape_compare(args: MemTapeCompareArgs) -> Result<ExitCode, TypedFailure> {
    let from = parse_num(&args.from)?;
    let tape = Tape::load(&tapes_dir(), &args.tape)?;
    if args.same_target {
        tape.check_target(&session_target()?)?;
    }
    let page = ComparePage::new(&tape.plan, from, args.limit)?;
    let result = compare_tape(&tape, page)?;
    let compared = CompareBases {
        bases: tape.requests,
        plan: tape.plan,
        page,
    };
    let mut report = compared.describe(&result);
    for (index, label) in tape.labels.bases.iter().enumerate() {
        if let Some(label) = label {
            report["bases"][index]["label"] = label.as_str().into();
        }
    }
    if !tape.labels.samples.is_empty() {
        report["sample_labels"] = json!(tape.labels.samples);
    }
    report["tape"] = args.tape.into();
    report["pid"] = tape.target_identity.pid.into();
    report["root"] = json!(tape.root);
    print_comparison(&mut report)
}

fn tape_tournament(args: MemTapeTournamentArgs) -> Result<ExitCode, TypedFailure> {
    let text = batch_text(None, Some(&args.request))?.unwrap_or_default();
    let request: TournamentRequest = serde_json::from_str(&text).map_err(|e| {
        TypedFailure::invalid_argument(
            format!(
                "{} is not a tournament request: {e}",
                args.request.display()
            ),
            "pass a JSON object with `candidates`, as `mem tape tournament --help` shows",
        )
    })?;
    let tape = Tape::load(&tapes_dir(), &args.tape)?;
    let mut report = json!(run_tournament(&tape, &request)?);
    report["ok"] = true.into();
    report["source"] = json!(common::source(&common::command_line()));
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

fn tape_classify(args: MemTapeClassifyArgs) -> Result<ExitCode, TypedFailure> {
    let text = batch_text(None, Some(&args.request))?.unwrap_or_default();
    let request: PropertyRequest = serde_json::from_str(&text).map_err(|e| {
        TypedFailure::invalid_argument(
            format!("{} is not a property request: {e}", args.request.display()),
            "pass a JSON object with `candidates`, as `mem tape classify --help` shows",
        )
    })?;
    let tape = Tape::load(&tapes_dir(), &args.tape)?;
    let mut report = json!(classify_properties(&tape, &request)?);
    report["ok"] = true.into();
    report["source"] = json!(common::source(&common::command_line()));
    common::print_json(&report)?;
    Ok(ExitCode::SUCCESS)
}

/// The most operations of one `mem batch`.
const MAX_BATCH_OPS: usize = 32;

/// An address or offset of a batch file: `"0x10"`, `"16"`, or `16`.
#[derive(Deserialize)]
#[serde(untagged)]
enum BatchNumber {
    Number(u64),
    Text(String),
}

impl BatchNumber {
    fn get(&self) -> WbResult<u64> {
        match self {
            Self::Number(number) => Ok(*number),
            Self::Text(text) => parse_num(text),
        }
    }
}

fn default_type() -> String {
    "u32".into()
}

fn default_len() -> u64 {
    256
}

fn default_unity_limit() -> usize {
    64
}

fn default_unreal_limit() -> usize {
    64
}

fn default_max_nodes() -> usize {
    4096
}

fn default_compare_width() -> usize {
    DEFAULT_COMPARE_WIDTH
}

fn default_compare_samples() -> usize {
    DEFAULT_COMPARE_SAMPLES
}

fn default_compare_interval() -> u64 {
    DEFAULT_COMPARE_INTERVAL_MS
}

fn default_compare_rows() -> usize {
    DEFAULT_COMPARE_ROWS
}

/// One operation as a batch file gives it. The fields are the options of the command it is
/// named after. The variants without fields have braces so that serde refuses extra ones.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum RawOp {
    Read {
        module: Option<String>,
        rva: Option<BatchNumber>,
        addr: Option<BatchNumber>,
        #[serde(rename = "type", default = "default_type")]
        ty: String,
        #[serde(default = "default_len")]
        len: u64,
    },
    Ptr {
        base: String,
        module: Option<String>,
        #[serde(default)]
        offsets: Vec<BatchNumber>,
        #[serde(rename = "type", default = "default_type")]
        ty: String,
        #[serde(default = "default_len")]
        len: u64,
    },
    Struct {
        layout: Option<String>,
        #[serde(rename = "struct")]
        struct_name: Option<String>,
        ptr: Option<String>,
        module: Option<String>,
        rva: Option<BatchNumber>,
        addr: Option<BatchNumber>,
    },
    Compare {
        bases: Vec<BatchNumber>,
        #[serde(default = "default_len")]
        len: u64,
        #[serde(default = "default_compare_width")]
        width: usize,
        #[serde(default = "default_compare_samples")]
        samples: usize,
        #[serde(default = "default_compare_interval")]
        interval_ms: u64,
        from: Option<BatchNumber>,
        #[serde(default = "default_compare_rows")]
        limit: usize,
    },
    Modules {},
    Regions {},
    #[serde(rename = "unity_objects")]
    UnityObjects {
        name: Option<String>,
        #[serde(default = "default_unity_limit")]
        limit: usize,
    },
    #[serde(rename = "unity_object")]
    UnityObject {
        addr: BatchNumber,
    },
    #[serde(rename = "unity_gameobjects")]
    UnityGameObjects {
        gom: Option<BatchNumber>,
        module: Option<String>,
        rva: Option<BatchNumber>,
        #[serde(default)]
        lists: Vec<BatchNumber>,
        name: Option<String>,
        #[serde(default = "default_unity_limit")]
        limit: usize,
        #[serde(default = "default_max_nodes")]
        max_nodes: usize,
    },
    #[serde(rename = "unity_gameobject")]
    UnityGameObject {
        addr: BatchNumber,
    },
    #[serde(rename = "unity_cameras")]
    UnityCameras {
        gom: Option<BatchNumber>,
        module: Option<String>,
        rva: Option<BatchNumber>,
        #[serde(default = "default_unity_limit")]
        limit: usize,
    },
    #[serde(rename = "unity_managed")]
    UnityManaged {
        addr: BatchNumber,
    },
    #[serde(rename = "roblox_character")]
    RobloxCharacter {
        layout: PathBuf,
    },
    #[serde(rename = "roblox_camera")]
    RobloxCamera {
        layout: PathBuf,
    },
    #[serde(rename = "indexed_entity")]
    IndexedEntity {
        layout: PathBuf,
        index: u32,
        serial: u32,
    },
    #[serde(rename = "unreal_list")]
    UnrealList {
        layout: PathBuf,
        layout_binary_sha256: Option<String>,
        layout_runtime_session: Option<String>,
        name: Option<String>,
        class: Option<String>,
        package: Option<String>,
        outer: Option<BatchNumber>,
        address: Option<BatchNumber>,
        index: Option<BatchNumber>,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_unreal_limit")]
        limit: usize,
    },
    #[serde(rename = "unreal_object")]
    UnrealObject {
        layout: PathBuf,
        layout_binary_sha256: Option<String>,
        layout_runtime_session: Option<String>,
        addr: BatchNumber,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_unreal_limit")]
        limit: usize,
    },
    #[serde(rename = "unreal_refs")]
    UnrealRefs {
        layout: PathBuf,
        layout_binary_sha256: Option<String>,
        layout_runtime_session: Option<String>,
        addr: BatchNumber,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_unreal_limit")]
        limit: usize,
    },
}

/// One checked operation. Only what the target holds can still make it fail.
enum BatchOp {
    Read(BatchEntry),
    Ptr {
        path: PointerPath,
        ty: ValueType,
        len: usize,
    },
    Struct {
        base: AddressRef,
        /// Whether the base was given as a module and an RVA, which `mem struct` checks
        /// against the session's binary.
        checked: bool,
        layout: Option<String>,
        struct_name: Option<String>,
    },
    Compare(CompareBases),
    Modules,
    Regions,
    UnityObjects {
        name: Option<String>,
        limit: usize,
    },
    UnityObject(u64),
    UnityGameObjects(GameObjectList),
    UnityGameObject(u64),
    UnityCameras(CameraList),
    UnityManaged(u64),
    RobloxCharacter(RobloxLayout),
    RobloxCamera(RobloxLayout),
    IndexedEntity {
        layout: IndexedLayout,
        index: u32,
        serial: u32,
    },
    UnrealList(UnrealListQuery),
    UnrealObject(UnrealQuery),
    UnrealRefs(UnrealQuery),
}

/// The Unity scene role of the session's binary, or why there is none. It is looked up when
/// the first operation needs it, and only then.
type SceneRole<'a> = LazyCell<WbResult<ReadyRole>, Box<dyn FnOnce() -> WbResult<ReadyRole> + 'a>>;

impl BatchOp {
    fn name(&self) -> &'static str {
        match self {
            Self::Read(_) => "read",
            Self::Ptr { .. } => "ptr",
            Self::Struct { .. } => "struct",
            Self::Compare(_) => "compare",
            Self::Modules => "modules",
            Self::Regions => "regions",
            Self::UnityObjects { .. } => "unity_objects",
            Self::UnityObject(_) => "unity_object",
            Self::UnityGameObjects(_) => "unity_gameobjects",
            Self::UnityGameObject(_) => "unity_gameobject",
            Self::UnityCameras(_) => "unity_cameras",
            Self::UnityManaged(_) => "unity_managed",
            Self::RobloxCharacter(_) => "roblox_character",
            Self::RobloxCamera(_) => "roblox_camera",
            Self::IndexedEntity { .. } => "indexed_entity",
            Self::UnrealList(_) => "unreal_list",
            Self::UnrealObject(_) => "unreal_object",
            Self::UnrealRefs(_) => "unreal_refs",
        }
    }

    fn check(raw: RawOp) -> WbResult<Self> {
        Ok(match raw {
            RawOp::Read {
                module,
                rva,
                addr,
                ty,
                len,
            } => Self::Read(BatchEntry {
                ty: parse_type(&ty)?,
                address: batch_address(module, rva, addr)?,
                len: batch_len(len)?,
            }),
            RawOp::Ptr {
                base,
                module,
                offsets,
                ty,
                len,
            } => Self::Ptr {
                path: PointerPath::new(
                    parse_base(&base, module.as_deref())?,
                    offsets
                        .iter()
                        .map(BatchNumber::get)
                        .collect::<WbResult<_>>()?,
                ),
                ty: parse_type(&ty)?,
                len: batch_len(len)?,
            },
            RawOp::Struct {
                layout,
                struct_name,
                ptr,
                module,
                rva,
                addr,
            } => {
                match (&layout, &struct_name) {
                    (Some(layout), _) => drop(parse_layout(layout)?),
                    (None, Some(class)) if !class.trim().is_empty() => {}
                    _ => {
                        return Err(TypedFailure::invalid_argument(
                            "no struct layout was given",
                            "give `layout` as name=offset:type,... or `struct` as a class",
                        ));
                    }
                }
                let checked = ptr.is_none();
                let base = match ptr {
                    Some(_) if rva.is_some() || addr.is_some() => {
                        return Err(TypedFailure::invalid_argument(
                            "`ptr` was given with `rva` or `addr`",
                            "give one base",
                        ));
                    }
                    Some(ptr) => parse_base(&ptr, module.as_deref())?,
                    None => batch_address(module, rva, addr)?,
                };
                Self::Struct {
                    base,
                    checked,
                    layout,
                    struct_name,
                }
            }
            RawOp::Compare {
                bases,
                len,
                width,
                samples,
                interval_ms,
                from,
                limit,
            } => {
                let plan = ComparePlan::new(bases.len(), len, width, samples, interval_ms)?;
                let from = from.as_ref().map_or(Ok(0), BatchNumber::get)?;
                let bases = bases.iter().map(|base| match base {
                    BatchNumber::Number(address) => Ok(AddressRef::absolute(*address)),
                    BatchNumber::Text(text) => parse_base(text, None),
                });
                Self::Compare(CompareBases {
                    bases: bases.collect::<WbResult<_>>()?,
                    plan,
                    page: ComparePage::new(&plan, from, limit)?,
                })
            }
            RawOp::Modules {} => Self::Modules,
            RawOp::Regions {} => Self::Regions,
            RawOp::UnityObjects { name, limit } => {
                check_unity_limit(limit, "give a `limit` from 1 to 256")?;
                Self::UnityObjects { name, limit }
            }
            RawOp::UnityObject { addr } => Self::UnityObject(addr.get()?),
            RawOp::UnityGameObjects {
                gom,
                module,
                rva,
                lists,
                name,
                limit,
                max_nodes,
            } => {
                let manager = ManagerAt::from_batch(gom, module, rva)?;
                let lists = lists.iter().map(BatchNumber::get);
                Self::UnityGameObjects(
                    GameObjectList {
                        manager,
                        lists: lists.collect::<WbResult<_>>()?,
                        name,
                        limit,
                        max_nodes,
                    }
                    .checked()?,
                )
            }
            RawOp::UnityGameObject { addr } => Self::UnityGameObject(addr.get()?),
            RawOp::UnityCameras {
                gom,
                module,
                rva,
                limit,
            } => {
                let manager = ManagerAt::from_batch(gom, module, rva)?;
                Self::UnityCameras(CameraList { manager, limit }.checked()?)
            }
            RawOp::UnityManaged { addr } => Self::UnityManaged(managed_address(addr.get()?)?),
            RawOp::RobloxCharacter { layout } => {
                Self::RobloxCharacter(RobloxLayout::parse(&read_layout(&layout)?)?)
            }
            RawOp::RobloxCamera { layout } => {
                Self::RobloxCamera(RobloxLayout::parse(&read_layout(&layout)?)?)
            }
            RawOp::IndexedEntity {
                layout,
                index,
                serial,
            } => {
                let layout = IndexedLayout::parse(&read_layout(&layout)?)?;
                layout.check_entity(index, serial)?;
                Self::IndexedEntity {
                    layout,
                    index,
                    serial,
                }
            }
            RawOp::UnrealList {
                layout,
                layout_binary_sha256: build,
                layout_runtime_session: session,
                name,
                class,
                package,
                outer,
                address,
                index,
                offset,
                limit,
            } => {
                let number = |given: Option<BatchNumber>| given.map(|n| n.get()).transpose();
                let filter = UnrealObjectFilter {
                    name,
                    class,
                    outer: number(outer)?,
                    package,
                    address: number(address)?,
                    index: number(index)?.map(unreal_index).transpose()?,
                };
                Self::UnrealList(UnrealListQuery::new(
                    &layout,
                    (build.as_deref(), session.as_deref()),
                    filter,
                    offset,
                    limit,
                )?)
            }
            RawOp::UnrealObject {
                layout,
                layout_binary_sha256: build,
                layout_runtime_session: session,
                addr,
                offset,
                limit,
            } => Self::UnrealObject(UnrealQuery::new(
                &layout,
                (build.as_deref(), session.as_deref()),
                addr.get()?,
                offset,
                limit,
            )?),
            RawOp::UnrealRefs {
                layout,
                layout_binary_sha256: build,
                layout_runtime_session: session,
                addr,
                offset,
                limit,
            } => Self::UnrealRefs(UnrealQuery::new(
                &layout,
                (build.as_deref(), session.as_deref()),
                addr.get()?,
                offset,
                limit,
            )?),
        })
    }

    /// This checked operation with the numbers of its references, which are in `fields` now. A
    /// layout stays the one that was checked before the target was opened.
    fn with_numbers(&self, fields: Map<String, Value>) -> WbResult<Self> {
        // Every number of a reference is a JSON number. What is text was checked with the rest.
        let number = |name: &str| fields.get(name).and_then(Value::as_u64);
        match (self, number("addr")) {
            (Self::UnrealList(query), _) => Ok(Self::UnrealList(query.with_numbers(
                number("outer"),
                number("address"),
                number("index"),
            )?)),
            (Self::UnrealObject(query), Some(object)) => Ok(Self::UnrealObject(query.at(object)?)),
            (Self::UnrealRefs(query), Some(object)) => Ok(Self::UnrealRefs(query.at(object)?)),
            _ => checked_op(fields),
        }
    }

    fn run(
        &self,
        root: &mut ListedOnce,
        binaries: &mut Binaries,
        scene: &SceneRole,
    ) -> WbResult<Value> {
        match self {
            Self::Read(entry) => {
                let va = binaries.resolve(root, &entry.address)?;
                read_typed(root, va, &entry.address, entry.ty, entry.len, |module| {
                    binaries.id(module)
                })
            }
            Self::Ptr { path, ty, len } => {
                ptr_report(root, path, *ty, *len, |module| binaries.id(module))
            }
            Self::Struct {
                base,
                checked,
                layout,
                struct_name,
            } => {
                if *checked {
                    binaries.resolve(root, base)?;
                }
                struct_report(
                    root,
                    base,
                    layout.as_deref(),
                    struct_name.as_deref(),
                    || binaries.session.map(|b| b.sha256.clone()),
                )
            }
            Self::Compare(wanted) => wanted.report(root, binaries),
            Self::Modules => modules_report(root),
            Self::Regions => regions_report(root),
            Self::UnityObjects { name, limit } => {
                let role = LazyCell::force(scene).as_ref().map_err(Clone::clone)?;
                makingrest_access::evaluate::inspect_unity_objects(
                    root,
                    role,
                    name.as_deref(),
                    *limit,
                )
            }
            Self::UnityObject(address) => {
                makingrest_access::evaluate::inspect_unity_object(root, *address)
            }
            Self::UnityGameObjects(wanted) => {
                wanted.report(root, |slot| binaries.resolve(root, slot))
            }
            Self::UnityGameObject(address) => Ok(inspect_game_object(root, *address)),
            Self::UnityCameras(wanted) => wanted.report(root, |slot| binaries.resolve(root, slot)),
            Self::UnityManaged(address) => Ok(inspect_managed_object(root, *address)),
            Self::RobloxCharacter(layout) => Ok(json!(read_roblox_character(root, layout)?)),
            Self::RobloxCamera(layout) => Ok(json!(read_roblox_camera(root, layout)?)),
            Self::IndexedEntity {
                layout,
                index,
                serial,
            } => Ok(json!(resolve_indexed(root, layout, *index, *serial)?)),
            Self::UnrealList(query) => Ok(json!(query.list(root)?)),
            Self::UnrealObject(query) => Ok(json!(inspect_unreal_object(
                root,
                &query.layout,
                query.object,
                query.page
            )?)),
            Self::UnrealRefs(query) => Ok(json!(unreal_refs(
                root,
                &query.layout,
                query.object,
                query.page
            )?)),
        }
    }
}

fn batch_address(
    module: Option<String>,
    rva: Option<BatchNumber>,
    addr: Option<BatchNumber>,
) -> WbResult<AddressRef> {
    match (module, rva, addr) {
        (Some(module), Some(rva), None) if !module.trim().is_empty() => {
            Ok(AddressRef::module_rva(module, rva.get()?))
        }
        (None, None, Some(addr)) => Ok(AddressRef::absolute(addr.get()?)),
        _ => Err(TypedFailure::invalid_argument(
            "the address is incomplete or ambiguous",
            "give `module` and `rva`, or `addr` without `module`",
        )),
    }
}

fn batch_len(len: u64) -> WbResult<usize> {
    if !(1..=MAX_ENTRY_LEN).contains(&len) {
        return Err(TypedFailure::invalid_argument(
            format!("length {len} is not between 1 and {MAX_ENTRY_LEN}"),
            "give a shorter `len`",
        ));
    }
    Ok(len as usize)
}

/// One operation of a checked batch.
struct Planned {
    id: Option<String>,
    /// Ready to run, unless there are references: then a placeholder stands for each.
    op: BatchOp,
    /// The same operation as JSON, which is checked again with the numbers filled in.
    fields: Map<String, Value>,
    references: Vec<Reference>,
    /// The parts of its value to report, or none for all of it.
    select: Option<Selection>,
}

impl Planned {
    /// The reference that stands for every item of a list. Only `unity_object`,
    /// `unity_gameobject`, `unity_managed` and `unreal_object` can have one, and then they have no
    /// other.
    fn wildcard(&self) -> Option<&Reference> {
        self.references.iter().find(|r| r.is_wildcard())
    }

    /// Runs the operation with the numbers its references name in what was `done` earlier.
    fn run(
        &self,
        done: &[Done],
        root: &mut ListedOnce,
        binaries: &mut Binaries,
        scene: &SceneRole,
    ) -> Done {
        let mut about = json!({"index": done.len(), "op": self.op.name()});
        if let Some(id) = &self.id {
            about["id"] = id.as_str().into();
        }
        if let Some(each) = self.wildcard() {
            return self.run_each(each, about, done, root, binaries, scene);
        }
        let outcome = if self.references.is_empty() {
            self.op.run(root, binaries, scene)
        } else {
            let resolved: Vec<_> = self.references.iter().map(|r| r.resolve(done)).collect();
            let mut pairs = self.references.iter().zip(&resolved);
            about["references"] = pairs.clone().map(|(r, found)| r.report(found)).collect();
            let mut fields = self.fields.clone();
            pairs
                .try_for_each(|(reference, found)| reference.put(&mut fields, found))
                .and_then(|()| {
                    // The rest was checked before, so what is wrong now is a number.
                    self.op
                        .with_numbers(fields)
                        .map_err(|e| bad_reference(e.message))
                })
                .and_then(|op| op.run(root, binaries, scene))
        };
        self.done(about, outcome)
    }

    /// Runs the operation once for every item that `each` stands for, in order.
    fn run_each(
        &self,
        each: &Reference,
        mut about: Value,
        done: &[Done],
        root: &mut ListedOnce,
        binaries: &mut Binaries,
        scene: &SceneRole,
    ) -> Done {
        let resolved = each.resolve_each(done);
        about["references"] = json!([each.report_each(&resolved)]);
        let numbers = match resolved {
            Ok(numbers) => numbers,
            Err(e) => {
                return Done {
                    result: ErrorEnvelope::from(e.failure()).with_result(about),
                    full: None,
                };
            }
        };
        let mut fields = self.fields.clone();
        let items: Vec<Done> = numbers
            .iter()
            .enumerate()
            .map(|(index, number)| {
                let outcome = each
                    .put(&mut fields, number)
                    .and_then(|()| {
                        self.op
                            .with_numbers(fields.clone())
                            .map_err(|e| bad_reference(e.message))
                    })
                    .and_then(|op| op.run(root, binaries, scene));
                self.done(json!({"index": index}), outcome)
            })
            .collect();
        let count = items.len();
        let succeeded = items.iter().filter(|i| i.result["ok"] == true).count();
        let report = |items: Vec<Value>| {
            json!({
                "count": count,
                "succeeded": succeeded,
                "failed": count - succeeded,
                "items": items,
            })
        };
        let full = self.select.is_some().then(|| {
            let whole = items.iter().map(|item| {
                let mut result = item.result.clone();
                if let Some(full) = &item.full {
                    result["value"] = full.clone();
                }
                result
            });
            report(whole.collect())
        });
        about["value"] = report(items.into_iter().map(|item| item.result).collect());
        if succeeded == 0 {
            let failure = TypedFailure::new(
                "BatchItemsFailed",
                format!("none of the {count} items succeeded"),
                "see `value.items` for what is wrong with each",
            );
            return Done {
                result: ErrorEnvelope::from(failure).with_result(about),
                full: None,
            };
        }
        about["ok"] = true.into();
        Done {
            result: about,
            full,
        }
    }

    /// Adds the outcome to `about`, with only the selected parts of a value.
    fn done(&self, mut about: Value, outcome: WbResult<Value>) -> Done {
        let value = match outcome {
            Ok(value) => value,
            Err(e) => {
                return Done {
                    result: ErrorEnvelope::from(e).with_result(about),
                    full: None,
                };
            }
        };
        about["ok"] = true.into();
        let Some(select) = &self.select else {
            about["value"] = value;
            return Done {
                result: about,
                full: None,
            };
        };
        let (selected, missing) = select.of(&value);
        about["value"] = selected;
        if !missing.is_empty() {
            about["missing"] = missing.into();
        }
        Done {
            result: about,
            full: Some(value),
        }
    }
}

fn checked_op(fields: Map<String, Value>) -> WbResult<BatchOp> {
    let raw = serde_json::from_value(Value::Object(fields))
        .map_err(|e| TypedFailure::invalid_argument(e.to_string(), BATCH_FIX))?;
    BatchOp::check(raw)
}

const BATCH_FIX: &str = "pass a file with a JSON array like [{\"id\": \"p\", \"op\": \"read\", \"module\": \"game.exe\", \"rva\": \"0x10\", \"type\": \"ptr\"}, {\"op\": \"struct\", \"addr\": \"$p.value\", \"layout\": \"health=0x4:u32\"}, {\"op\": \"ptr\", \"base\": \"game.exe+0x10\", \"offsets\": [\"0x8\"]}, {\"op\": \"compare\", \"bases\": [\"$p.value\", \"game.exe+0x10\"], \"len\": 256}, {\"op\": \"modules\"}, {\"op\": \"regions\"}, {\"id\": \"units\", \"op\": \"unity_objects\", \"limit\": 64}, {\"op\": \"unity_object\", \"addr\": \"$units.objects[*].view\", \"select\": [\"view\", \"hierarchy.nodes[0].name\"]}, {\"op\": \"unity_managed\", \"addr\": \"$units.objects[*].view\", \"select\": [\"type\", \"fields[0].value\"]}, {\"id\": \"all\", \"op\": \"unity_gameobjects\", \"module\": \"UnityPlayer.dll\", \"rva\": \"0x10\"}, {\"id\": \"go\", \"op\": \"unity_gameobject\", \"addr\": \"$all.objects[0].object\"}, {\"op\": \"unity_managed\", \"addr\": \"$go.components[*].managed\"}, {\"op\": \"unity_cameras\", \"module\": \"UnityPlayer.dll\", \"rva\": \"0x10\"}, {\"op\": \"roblox_character\", \"layout\": \"roblox.json\"}, {\"op\": \"roblox_camera\", \"layout\": \"roblox.json\"}, {\"op\": \"indexed_entity\", \"layout\": \"entities.json\", \"index\": 3, \"serial\": 7}, {\"id\": \"actor\", \"op\": \"unreal_object\", \"layout\": \"unreal.json\", \"addr\": \"$p.value\", \"limit\": 64}, {\"op\": \"unreal_refs\", \"layout\": \"unreal.json\", \"addr\": \"$actor.outer.address\"}, {\"id\": \"list\", \"op\": \"unreal_list\", \"layout\": \"unreal.json\", \"class\": \"Actor\", \"outer\": \"$actor.outer.address\", \"limit\": 64}, {\"op\": \"unreal_object\", \"layout\": \"unreal.json\", \"addr\": \"$list.objects[*].address\", \"select\": [\"name\", \"properties[0].value\"]}]";

/// Parses and checks the whole batch, so that a mistake in it is found before the target is
/// opened.
fn parse_batch(text: &str) -> WbResult<Vec<Planned>> {
    let invalid = |message: String| TypedFailure::invalid_argument(message, BATCH_FIX);
    // Objects first: serde would also take an array for an operation.
    let mut raw: Vec<Map<String, Value>> = serde_json::from_str(text)
        .map_err(|e| invalid(format!("the batch is not a JSON array of objects: {e}")))?;
    if raw.is_empty() {
        return Err(invalid("the batch has no operations".into()));
    }
    if raw.len() > MAX_BATCH_OPS {
        return Err(invalid(format!(
            "the batch has {} operations, and at most {MAX_BATCH_OPS} are allowed",
            raw.len()
        )));
    }
    let at = |index: usize, e: TypedFailure| {
        TypedFailure::invalid_argument(format!("batch operation {index}: {}", e.message), e.fix)
    };
    let mut ids: Vec<Option<String>> = Vec::with_capacity(raw.len());
    for (index, op) in raw.iter_mut().enumerate() {
        let id = take_id(op).map_err(|e| at(index, e))?;
        if let Some(id) = &id
            && let Some(first) = ids.iter().position(|known| known.as_ref() == Some(id))
        {
            return Err(invalid(format!(
                "batch operation {index}: id `{id}` is already that of operation {first}"
            )));
        }
        ids.push(id);
    }
    let mut planned: Vec<Planned> = Vec::with_capacity(raw.len());
    for (index, mut fields) in raw.into_iter().enumerate() {
        let select = take_selection(&mut fields).map_err(|e| at(index, e))?;
        let references = take_references(&mut fields, index, &ids).map_err(|e| at(index, e))?;
        for reference in &references {
            let source = &planned[reference.from()];
            reference
                .check_list(source.op.name(), source.wildcard().is_some())
                .map_err(|e| at(index, e))?;
        }
        planned.push(Planned {
            id: ids[index].clone(),
            op: checked_op(fields.clone()).map_err(|e| at(index, e))?,
            fields,
            references,
            select,
        });
    }
    let waits: Duration = planned
        .iter()
        .map(|planned| match &planned.op {
            BatchOp::Compare(wanted) => wanted.plan.waits(),
            _ => Duration::ZERO,
        })
        .sum();
    if waits > MAX_BATCH_WAIT {
        return Err(TypedFailure::invalid_argument(
            format!(
                "the comparisons of the batch wait {} ms in all, which is more than {}",
                waits.as_millis(),
                MAX_BATCH_WAIT.as_millis()
            ),
            "give them fewer `samples` or a shorter `interval_ms`, or run them in several batches",
        ));
    }
    Ok(planned)
}

/// Runs the operations of a batch in order on one open target. When none succeeds the report
/// is a `BatchReadFailed` envelope with the same fields.
fn batch_report(
    text: &str,
    open: impl FnOnce() -> WbResult<(u32, Box<dyn MemoryAccess>)>,
    session_binary: impl FnOnce() -> Option<BinaryInfo>,
    scene_role: impl FnOnce() -> WbResult<ReadyRole>,
) -> WbResult<Value> {
    let ops = parse_batch(text)?;
    let (pid, root) = open()?;
    let mut root = ListedOnce::new(root);
    let session_binary = session_binary();
    let mut binaries = Binaries::new(session_binary.as_ref());
    let scene: SceneRole = LazyCell::new(Box::new(scene_role));
    let mut done: Vec<Done> = Vec::with_capacity(ops.len());
    for op in &ops {
        let result = op.run(&done, &mut root, &mut binaries, &scene);
        done.push(result);
    }
    let results: Vec<Value> = done.into_iter().map(|d| d.result).collect();
    let succeeded = results.iter().filter(|r| r["ok"] == true).count();
    let report = json!({
        "ok": true,
        "pid": pid,
        "root": root.info(),
        "count": results.len(),
        "succeeded": succeeded,
        "failed": results.len() - succeeded,
        "results": results,
    });
    if succeeded == 0 {
        let failure = TypedFailure::new(
            "BatchReadFailed",
            "no operation of the batch succeeded",
            "see `results` for what is wrong with each",
        );
        return Ok(ErrorEnvelope::from(failure).with_result(report));
    }
    Ok(report)
}

fn batch(args: MemBatchArgs) -> Result<ExitCode, TypedFailure> {
    let text = batch_text(None, Some(&args.batch_file))?.unwrap_or_default();
    let report = batch_report(
        &text,
        || args.target.open(),
        || common::load_session().ok().flatten().and_then(|s| s.binary),
        unity_scene_role,
    )?;
    common::print_json(&report)?;
    Ok(if report["ok"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn scan(args: MemScanArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let ty = parse_type(&args.ty)?;
    let needle = makingrest_access::encode(ty, &args.value)?;
    let sig = makingrest_static::Signature {
        bytes: needle.clone(),
        mask: vec![0xFF; needle.len()],
    };
    let modules = root.modules().unwrap_or_default();
    let ranges: Vec<(u64, u64)> = if let Some(name) = &args.module {
        let m = makingrest_access::find_module(&modules, name)?;
        vec![(m.base, m.size)]
    } else {
        root.regions()?
            .into_iter()
            .filter(|r| r.readable())
            .map(|r| (r.base, r.size))
            .collect()
    };
    let overlap = needle.len().saturating_sub(1);
    let chunk = 1024 * 1024usize;
    let mut scanned = 0u64;
    let mut matches = Vec::new();
    let mut truncated = false;
    'outer: for (base, size) in ranges {
        let mut offset = 0u64;
        while offset < size {
            if scanned >= args.max_bytes {
                truncated = true;
                break 'outer;
            }
            let want = ((size - offset) as usize).min(chunk + overlap);
            let want = want.min((args.max_bytes - scanned) as usize + overlap);
            let Ok(bytes) = root.read(base + offset, want) else {
                offset += chunk as u64;
                continue;
            };
            if bytes.is_empty() {
                offset += chunk as u64;
                continue;
            }
            for pos in find_all(&bytes, &sig) {
                let addr = base + offset + pos as u64;
                if let Some(align) = args.alignment
                    && align > 0
                    && !addr.is_multiple_of(align)
                {
                    continue;
                }
                if matches
                    .iter()
                    .any(|m: &Value| m["address"] == format!("0x{addr:x}"))
                {
                    continue;
                }
                let module = module_at(&modules, addr);
                matches.push(json!({
                    "address": format!("0x{addr:x}"),
                    "module": module.as_ref().map(|m| m.name.clone()),
                    "rva": module.as_ref().map(|m| format!("0x{:x}", addr - m.base)),
                }));
                if matches.len() >= args.max {
                    truncated = true;
                    break 'outer;
                }
            }
            scanned += bytes.len() as u64;
            if want < chunk {
                break;
            }
            offset += chunk as u64;
        }
    }
    common::print_json(&json!({
        "ok": !matches.is_empty(),
        "empty": matches.is_empty(),
        "type": ty.to_string(),
        "encoded_hex": makingrest_wbcore::ids::hex(&needle),
        "scanned_bytes": scanned,
        "truncated": truncated,
        "count": matches.len(),
        "matches": matches,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn snap(args: MemSnapArgs) -> Result<ExitCode, TypedFailure> {
    let path = common::snapshot_path(&args.tag)?;
    let (pid, root) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    let target = common::open_snapshot_root(root, pid, args.target.dma_root.as_deref())?;
    let session = common::load_session().ok().flatten();
    let binary_id = session.and_then(|s| s.binary.map(|b| b.sha256));
    let mut snapshot = makingrest_access::snapshot(
        target.root.as_ref(),
        &args.tag,
        binary_id,
        args.module.as_deref(),
        args.max_region_bytes,
        args.max_total_bytes,
    )?;
    snapshot.process_start_time = target.start_time;
    snapshot.provider = Some(target.provider.into());
    snapshot.save(&path)?;
    let skipped_bytes: u64 = snapshot.skipped.iter().map(|s| s.size).sum();
    common::print_json(&json!({
        "ok": true,
        "tag": args.tag,
        "pid": pid,
        "process_start_time": snapshot.process_start_time,
        "provider": snapshot.provider,
        "path": path,
        "regions": snapshot.regions.len(),
        "bytes": snapshot.bytes,
        "truncated": snapshot.truncated,
        "skipped_ranges": snapshot.skipped.len(),
        "skipped_bytes": skipped_bytes,
        "warning": (skipped_bytes > 0).then_some(
            "some memory could not be read and is not in the snapshot; its `skipped` list says where",
        ),
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn diff(args: MemDiffArgs) -> Result<ExitCode, TypedFailure> {
    let before = Snapshot::load(&common::snapshot_path(&args.before)?)?;
    let after = Snapshot::load(&common::snapshot_path(&args.after)?)?;
    let filter = DiffFilter {
        int_delta_min: args.int_delta_min,
        float_eps: args.float_eps,
        pointers: !args.no_pointers,
        max_results: args.max,
        module: args.module,
    };
    let result = makingrest_access::diff(&before, &after, &filter)?;
    common::print_json(&json!({
        "ok": !result.changes.is_empty(),
        "empty": result.changes.is_empty(),
        "before": args.before,
        "after": args.after,
        "warning": result.launch.warning(),
        "result": result,
    }))?;
    Ok(ExitCode::SUCCESS)
}

/// Lists the direct calls, jumps and RIP-relative instructions that name the address. The scan
/// does not tell a write from a read, and it cannot see a write through a computed pointer.
fn trace_writer(args: MemTraceArgs) -> Result<ExitCode, TypedFailure> {
    let (_pid, root) = args.target.open()?;
    let (va, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let modules = root.modules()?;
    let module = module_at(&modules, va).ok_or_else(|| {
        TypedFailure::new(
            "AddressNotInModule",
            format!("0x{va:x} is not inside a loaded module, so no code refers to it directly"),
            "pass an address inside a module, such as the static pointer the value is reached through",
        )
    })?;
    let path = module_file(module)?;
    let bytes = std::fs::read(&path).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "check file permissions",
        )
    })?;
    let pe = makingrest_static::PeFile::parse(bytes)?;
    let candidates: Vec<Value> = makingrest_static::xref_hint(&pe, va - module.base)
        .xrefs
        .into_iter()
        .map(|x| {
            json!({
                "from": x.as_address_ref(&module.name),
                "from_rva": x.from_rva,
                "kind": x.kind,
            })
        })
        .collect();
    common::print_json(&json!({
        "ok": !candidates.is_empty(),
        "empty": candidates.is_empty(),
        "pid": root.info().pid,
        "address": format!("0x{va:x}"),
        "address_ref": reference,
        "via": "static_xrefs",
        "count": candidates.len(),
        "candidates": candidates,
        "hint": if candidates.is_empty() {
            "no direct references found; the value may be written through a computed pointer"
        } else {
            "references include reads; disassemble each one to see whether it writes"
        },
        "traced_at": now_ms(),
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn native_watch(args: MemNativeWatchArgs) -> Result<ExitCode, TypedFailure> {
    let access = match args.access {
        NativeAccessArg::Read => NativeAccess::Read,
        NativeAccessArg::Write => NativeAccess::Write,
        NativeAccessArg::ReadWrite => NativeAccess::ReadWrite,
        NativeAccessArg::Execute => NativeAccess::Execute,
    };
    let size = args.size.unwrap_or(match access {
        NativeAccess::Execute => 1,
        _ => 4,
    });
    let (pid, kind) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    // Before the mount is opened: no mount would help.
    if kind == "dma" {
        return Err(native_probe_unsupported(kind));
    }
    let root = common::open_root(kind, pid, None)?;
    let (address, reference) = resolve_from_args(
        root.as_ref(),
        args.module.as_deref(),
        args.rva.as_deref(),
        args.addr.as_deref(),
    )?;
    let ttl = Duration::from_millis(args.ttl_ms);
    let plan = NativeWatchPlan::new(address, size, access, ttl, args.max_hits)?;
    let modules = root.modules()?;
    let mut probe = open_native_probe(&root.info())?;
    interrupt::install()?;
    let watch = watch_native(probe.as_mut(), plan, &modules, &interrupt::requested)?;
    print_native(root.as_ref(), pid, &reference, &watch)
}

fn native_probe(args: MemNativeProbeArgs) -> Result<ExitCode, TypedFailure> {
    let (pid, kind) =
        common::resolve_target(args.target.pid, args.target.session, &args.target.root)?;
    // Before the mount is opened: no mount would help.
    if kind == "dma" {
        return Err(native_probe_unsupported(kind));
    }
    let root = common::open_root(kind, pid, None)?;
    let (address, reference) =
        resolve_from_args(root.as_ref(), Some(&args.module), Some(&args.rva), None)?;
    let ttl = Duration::from_millis(args.ttl_ms);
    let plan = NativeWatchPlan::new(address, 1, NativeAccess::Execute, ttl, args.max_hits)?;
    let modules = root.modules()?;
    let helper = common::payload()?
        .resolve("frida")
        .map_err(common::payload_error)?;
    interrupt::install()?;
    let mut probe = open_entry_probe(&root.info(), helper.path, interrupt::requested)?;
    let watch = watch_native(probe.as_mut(), plan, &modules, &interrupt::requested)?;
    print_native(root.as_ref(), pid, &reference, &watch)
}

fn print_native(
    root: &dyn MemoryAccess,
    pid: u32,
    reference: &AddressRef,
    watch: &NativeWatch,
) -> Result<ExitCode, TypedFailure> {
    let totals = &watch.totals;
    let warning = if watch.coverage.threads_unarmed > 0 {
        Some("some threads could not be watched, so accesses of theirs are missing")
    } else if totals.without_context > 0 {
        Some(
            "there were more contexts than the limits allow; `totals.without_context` counts the hits left out",
        )
    } else if totals.events_dropped > 0 || totals.dropped_by_probe > 0 {
        Some("`events` does not list every hit; see `totals`")
    } else if totals.hits == 0 {
        Some("nothing touched the address in this time; that does not show that nothing does")
    } else {
        None
    };
    let report = json!({
        "ok": true,
        "pid": pid,
        "process_start_time": root.start_time(),
        "address_ref": reference,
        "warning": warning,
        "result": watch,
    });
    // A target that was not let go cleanly matters more than why the watch ended.
    let (failure, other) = match (&watch.detach_error, &watch.error) {
        (Some(detach), other) => (Some(detach), other.as_ref()),
        (None, error) => (error.as_ref(), None),
    };
    let Some(failure) = failure else {
        common::print_json(&report)?;
        return Ok(ExitCode::SUCCESS);
    };
    let mut report = ErrorEnvelope::from(failure.clone()).with_result(report);
    if let Some(other) = other {
        report["probe_failure"] = json!(ErrorEnvelope::from(other.clone()));
    }
    common::print_json(&report)?;
    Ok(ExitCode::from(1))
}

/// Turns Ctrl+C into a request, so that a watch can detach first. Ending at once would leave
/// the watchpoint in the target, which then ends at the next hit.
mod interrupt {
    use super::WbResult;
    use std::sync::atomic::{AtomicBool, Ordering};

    static REQUESTED: AtomicBool = AtomicBool::new(false);

    pub fn requested() -> bool {
        REQUESTED.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    pub fn install() -> WbResult<()> {
        use windows::Win32::System::Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
        };
        use windows::core::BOOL;

        unsafe extern "system" fn handler(event: u32) -> BOOL {
            REQUESTED.store(true, Ordering::Relaxed);
            // When the console closes, Windows ends the process once this returns.
            if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
                std::thread::sleep(std::time::Duration::from_secs(4));
            }
            true.into()
        }

        unsafe { SetConsoleCtrlHandler(Some(handler), true) }.map_err(|e| {
            makingrest_wbcore::TypedFailure::new(
                "NativeProbeFailed",
                format!("could not prepare for Ctrl+C: {e}"),
                "run the command again",
            )
        })
    }

    #[cfg(not(windows))]
    pub fn install() -> WbResult<()> {
        // No probe can be opened here, so there is nothing to detach.
        let _ = &REQUESTED;
        Ok(())
    }
}

/// The module's file. A DMA target's path is on the other machine, so the session's binary
/// stands in when it is a file here with the same name. Otherwise the file is copied from the
/// declared game, and must still be the session's binary if that is what it was.
fn module_file(module: &ModuleInfo) -> WbResult<PathBuf> {
    let path = PathBuf::from(&module.path);
    if path.is_file() {
        return Ok(path);
    }
    let binary = common::load_session().ok().flatten().and_then(|s| s.binary);
    if let Some(file) = binary
        .as_ref()
        .and_then(|b| common::session_stand_in(b, module))
    {
        return Ok(file);
    }
    let source = local_copy(&path)?;
    if !source.is_copy() {
        return Err(TypedFailure::new(
            "FileReadFailed",
            format!("the file of module {} is not on this machine", module.name),
            "use `re_decompile` with view `callers` and the RVA as `address` on a local copy of the module",
        ));
    }
    if let Some(binary) = binary
        && same_file(&binary.path, &source.origin.to_string_lossy())
        && let Ok(current) = BinaryId::of_file(&source.file)
        && !current.0.eq_ignore_ascii_case(&binary.sha256)
    {
        return Err(TypedFailure::binary_changed(&binary.sha256, &current.0));
    }
    Ok(source.file)
}

#[cfg(test)]
#[path = "../../../makingrest-access/tests/support/unity_memory.rs"]
mod unity_memory;

#[cfg(test)]
#[path = "../../../makingrest-access/tests/support/unreal_memory.rs"]
mod unreal_memory;

#[cfg(test)]
mod tests {
    use super::unity_memory::*;
    use super::*;
    use crate::envelope_check::assert_failed_result;
    use makingrest_access::evaluate::{inspect_unity_object, inspect_unity_objects};
    use makingrest_bindb::visual::Location;
    use makingrest_wbcore::FactStatus;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_stored_static_is_in_the_module_of_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dump.cs");
        let dump = "// Image 0: Assembly-CSharp.dll - 0\n\n// Namespace: \n\
            public class World // TypeDefIndex: 0\n{\n\t// Fields\n\
            \tprivate static World current; // 0x0\n}\n";
        std::fs::write(&file, dump).unwrap();
        let mut db = makingrest_bindb::BinaryDb::open_in_memory().unwrap();
        let binary = "a".repeat(64);
        let model = makingrest_dump::import_file(&file).unwrap();
        makingrest_dump::apply_to_db(&mut db, &binary, &model, None).unwrap();
        let mut facts = db.facts_of_kind(&binary, "field").unwrap();
        for (module, base) in [
            (None, Some("GameAssembly.dll+0x5000")),
            (Some("Game.exe"), Some("Game.exe+0x5000")),
            (Some("../Game.exe"), None),
        ] {
            let mut path = json!({"base_rva": "0x5000", "offsets": ["0xb8", "0x0"]});
            if let Some(module) = module {
                path["module"] = module.into();
            }
            facts[0].value["static_path"] = path;
            let Ok(Some(class)) = stored_class(&db, &binary, &facts, "World") else {
                panic!("no class");
            };
            assert_eq!(class.statics, ["current"]);
            let found = class.static_paths.first();
            assert_eq!(found.and_then(|path| path["base"].as_str()), base);
        }
    }

    #[derive(Default)]
    struct Calls {
        modules: AtomicUsize,
        regions: AtomicUsize,
        reads: AtomicUsize,
    }

    /// A 16-byte module at 0x1000 that holds 0, 1, 2, and so on.
    struct FakeRoot(Arc<Calls>);

    impl MemoryAccess for FakeRoot {
        fn info(&self) -> RootInfo {
            RootInfo {
                kind: "process".into(),
                pid: Some(1),
                writable: false,
                detail: None,
            }
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            self.0.regions.fetch_add(1, Ordering::Relaxed);
            Ok(vec![Region {
                base: 0x1000,
                size: 16,
                protection: "r".into(),
                state: "commit".into(),
                kind: "image".into(),
            }])
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            self.0.modules.fetch_add(1, Ordering::Relaxed);
            Ok(vec![ModuleInfo {
                name: "fake.dll".into(),
                base: 0x1000,
                size: 16,
                path: "no-such-folder/fake.dll".into(),
            }])
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            self.0.reads.fetch_add(1, Ordering::Relaxed);
            if !(0x1000..0x1010).contains(&addr) {
                return Err(TypedFailure::read_failed(addr, len, "unmapped"));
            }
            Ok((addr - 0x1000..16).take(len).map(|b| b as u8).collect())
        }

        fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
            panic!("a read wrote memory");
        }
    }

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: MemCmd,
    }

    fn game_objects_args(args: &[&str]) -> MemUnityGameObjectsArgs {
        let words = ["mem", "unity-gameobjects"].iter().chain(args);
        match <Cli as clap::Parser>::try_parse_from(words) {
            Ok(Cli {
                cmd: MemCmd::UnityGameObjects(args),
            }) => args,
            Ok(_) => panic!("another command"),
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn game_objects_need_only_a_module_and_an_rva() {
        let args = game_objects_args(&["--module", "fake.dll", "--rva", "0x8"]);
        assert_eq!((args.limit, args.max_nodes), (64, 4096));
        let calls = Arc::new(Calls::default());
        let open = || Ok(Box::new(FakeRoot(calls.clone())) as Box<dyn MemoryAccess>);
        let report = game_objects_report(&args, open).unwrap();
        // The pointer at the RVA is followed to a manager that is not there.
        assert_eq!(report["ok"], false);
        assert_eq!(report["gom_pointer"], "0x1008");
        assert_eq!(report["gom"], "0xf0e0d0c0b0a0908");
        let offsets = |report: &Value| -> Vec<String> {
            let lists = report["lists"].as_array().unwrap();
            lists
                .iter()
                .map(|list| list["offset"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(offsets(&report), ["0x18", "0x28", "0x8", "0x20", "0x30"]);
        assert_eq!(report["lists"][0]["error"]["stage"], "list_first");

        let args = game_objects_args(&["--gom", "0x9000", "--list", "0x30", "--list", "24"]);
        let report = game_objects_report(&args, open).unwrap();
        assert_eq!(report["gom"], "0x9000");
        assert!(report.get("gom_pointer").is_none(), "{report}");
        assert_eq!(offsets(&report), ["0x30", "0x18"]);
    }

    fn cameras_args(args: &[&str]) -> MemUnityCamerasArgs {
        let words = ["mem", "unity-cameras"].iter().chain(args);
        match <Cli as clap::Parser>::try_parse_from(words) {
            Ok(Cli {
                cmd: MemCmd::UnityCameras(args),
            }) => args,
            Ok(_) => panic!("another command"),
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn bad_camera_arguments_do_not_open_the_target() {
        for args in [
            &[][..],
            &["--module", "fake.dll"],
            &["--rva", "0x8"],
            &["--module", "fake.dll", "--rva", "zz"],
            &["--gom", "zz"],
            &["--gom", "0x9000", "--limit", "0"],
            &["--gom", "0x9000", "--limit", "257"],
        ] {
            let failure = cameras_report(&cameras_args(args), || panic!("opened for {args:?}"));
            assert_eq!(failure.unwrap_err().code, "InvalidArgument", "{args:?}");
        }
    }

    #[test]
    fn a_batch_lists_all_cameras_as_the_command_does_and_refers_to_them() {
        let scene = || {
            let mut memory = unity_scene();
            let natives = memory.cameras();
            let objects = memory.objects_global();
            let [object, camera] = memory.camera_object(natives[0], 0, objects, 700, 5);
            // It is disabled, so the first of the other GameObject is the main one.
            memory.put(camera + 0x28, &[0]);
            memory.put(ENTRY_OBJECT + 0x44, &[5, 0, 1, 1]);
            memory.tagged(&[object, ENTRY_OBJECT]);
            (memory, object, camera)
        };
        let (gom, rva) = (format!("0x{GOM:x}"), format!("0x{GOM_RVA:x}"));
        let player = "UnityPlayer.dll";
        let cases = [
            (
                json!({"id": "all", "op": "unity_cameras", "module": player, "rva": rva}),
                &["--module", player, "--rva", &rva][..],
            ),
            (
                json!({"op": "unity_cameras", "gom": gom, "limit": 2}),
                &["--gom", &gom, "--limit", "2"],
            ),
            (
                json!({"op": "unity_cameras", "gom": "0x10"}),
                &["--gom", "0x10"],
            ),
        ];
        let mut ops: Vec<Value> = cases.iter().map(|(op, _)| op.clone()).collect();
        ops.push(json!({"op": "unity_cameras", "gom": "$all.gom", "select": ["main.instance_id", "cameras[2].enabled"]}));
        ops.push(json!({"op": "unity_managed", "addr": "$all.cameras[*].managed", "select": ["camera.main"]}));
        ops.push(json!({"op": "unity_gameobject", "addr": "$all.cameras[2].game_object.object", "select": ["name"]}));
        let (memory, object, camera) = scene();
        let (report, loaded) = unity_batch(&json!(ops), Box::new(memory), Ok(scene_role()));
        assert_eq!(loaded, 0);
        assert_eq!(report["failed"], 0, "{report:#}");
        let results = &report["results"];
        for (index, (op, args)) in cases.iter().enumerate() {
            let open = || Ok(Box::new(scene().0) as Box<dyn MemoryAccess>);
            let single = cameras_report(&cameras_args(args), open).unwrap();
            assert_eq!(results[index]["op"], "unity_cameras");
            assert_eq!(results[index]["value"], single, "{op}");
        }
        let all = &results[0]["value"];
        assert_eq!(all["ok"], true, "{all:#}");
        assert_eq!(all["camera_count"], 5);
        assert_eq!(all["main"]["instance_id"], CAMERA_IDS[0]);
        assert_eq!(address_of(&all["cameras"][2]["native"]), camera);
        assert_eq!(
            address_of(&all["cameras"][2]["game_object"]["object"]),
            object
        );
        assert_eq!(results[1]["value"]["cameras"].as_array().unwrap().len(), 2);
        assert_eq!(results[1]["value"]["truncated"], true);
        assert_eq!(results[2]["value"]["ok"], false);
        assert_eq!(
            results[3]["value"],
            json!({"main.instance_id": CAMERA_IDS[0], "cameras[2].enabled": false})
        );
        let items = results[4]["value"]["items"].as_array().unwrap();
        let main: Vec<_> = items
            .iter()
            .map(|item| &item["value"]["camera.main"])
            .collect();
        // Two of them have no state that can be read.
        assert_eq!(json!(main), json!([true, null, false, false, null]));
        assert_eq!(results[5]["value"]["name"], "Camera 700");
    }

    #[test]
    fn a_bad_managed_address_does_not_open_the_target() {
        for address in ["", "zz", "0", "0x10", "0x10004", "0x7fffffff0000"] {
            let failure = managed_report(address, || panic!("opened for {address:?}"));
            assert_eq!(failure.unwrap_err().code, "InvalidArgument", "{address:?}");
        }
    }

    #[test]
    fn bad_game_object_arguments_do_not_open_the_target() {
        for args in [
            &[][..],
            &["--module", "fake.dll"],
            &["--rva", "0x8"],
            &["--module", "fake.dll", "--rva", "zz"],
            &["--gom", "zz"],
            &["--gom", "0x9000", "--list", "0"],
            &["--gom", "0x9000", "--limit", "0"],
            &["--gom", "0x9000", "--limit", "257"],
            &["--gom", "0x9000", "--max-nodes", "65537"],
        ] {
            let parsed = game_objects_args(args);
            let failure = game_objects_report(&parsed, || panic!("opened for {args:?}"));
            assert_eq!(failure.unwrap_err().code, "InvalidArgument", "{args:?}");
        }
    }

    fn parsed(entries: &[&str]) -> Vec<(String, WbResult<BatchEntry>)> {
        entries
            .iter()
            .map(|text| (text.to_string(), parse_entry(text)))
            .collect()
    }

    #[test]
    fn a_batch_lists_modules_and_regions_once_and_keeps_the_entry_order() {
        let calls = Arc::new(Calls::default());
        let root = ListedOnce::new(Box::new(FakeRoot(calls.clone())));
        let entries = parsed(&[
            "u8:fake.dll+0x3",
            "nope:fake.dll+0x0",
            "u16:0x1004",
            "u32:missing.dll+0x0",
            "bytes:fake+0x8:2",
            "u8:0x9000",
            "u8:fake.dll+0xffffffffffffffff",
        ]);
        let results = read_entries(&root, &entries, None);

        assert_eq!(calls.modules.load(Ordering::Relaxed), 1);
        assert_eq!(calls.regions.load(Ordering::Relaxed), 1);
        // Only the entries that resolved are read.
        assert_eq!(calls.reads.load(Ordering::Relaxed), 4);
        for (index, (result, (text, _))) in results.iter().zip(&entries).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["entry"], text.as_str());
        }
        assert_eq!(results[0]["value"], 3);
        assert_eq!(results[0]["module"]["rva"], "0x3");
        assert_eq!(results[2]["value"], 0x0504);
        assert_eq!(results[2]["raw_hex"], "0405");
        assert_eq!(results[4]["value"], "0809");
        for (index, code) in [
            (1, "InvalidArgument"),
            (3, "ModuleNotFound"),
            (5, "ReadFailed"),
            (6, "InvalidArgument"),
        ] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], code, "{}", results[index]);
        }
        assert_eq!(results[3]["address_ref"]["module"], "missing.dll");
    }

    #[test]
    fn a_mixed_batch_opens_the_target_once_and_keeps_the_order() {
        let calls = Arc::new(Calls::default());
        let opened = AtomicUsize::new(0);
        let ops = json!([
            {"op": "regions"},
            {"op": "read", "module": "fake.dll", "rva": "0x3", "type": "u8"},
            {"op": "read", "addr": "0x9000"},
            {"op": "ptr", "base": "fake.dll+0x4", "type": "u16"},
            {"op": "ptr", "base": "0x1000", "offsets": ["0x8", 16]},
            {"op": "struct", "addr": 0x1000, "layout": "a=0x1:u8,b=0x100:u8"},
            {"op": "struct", "ptr": "missing.dll+0x0", "layout": "a=0:u8"},
            {"op": "modules"},
        ]);
        let report = batch_report(
            &ops.to_string(),
            || {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok((7, Box::new(FakeRoot(calls.clone()))))
            },
            || None,
            no_scene,
        )
        .unwrap();

        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(calls.modules.load(Ordering::Relaxed), 1);
        assert_eq!(calls.regions.load(Ordering::Relaxed), 1);
        let keys: Vec<&String> = report.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "count",
                "failed",
                "ok",
                "pid",
                "results",
                "root",
                "succeeded"
            ]
        );
        assert_eq!(report["ok"], true);
        assert_eq!(report["pid"], 7);
        assert_eq!(report["count"], 8);
        assert_eq!(report["succeeded"], 5);
        assert_eq!(report["failed"], 3);
        let results = report["results"].as_array().unwrap();
        for (index, (result, op)) in results.iter().zip(ops.as_array().unwrap()).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["op"], op["op"]);
        }
        assert_eq!(results[0]["value"]["count"], 1);
        assert_eq!(results[1]["value"]["value"], 3);
        assert_eq!(results[3]["value"]["value"], 0x0504);
        let fields = &results[5]["value"]["fields"];
        assert_eq!(fields[0]["value"], 1);
        assert_failed_result(&fields[1]);
        assert_eq!(results[7]["value"]["modules"][0]["name"], "fake.dll");
        for (index, code) in [
            (2, "ReadFailed"),
            (4, "PointerUnreadable"),
            (6, "ModuleNotFound"),
        ] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], code, "{}", results[index]);
            assert!(results[index].get("value").is_none());
        }
    }

    #[test]
    fn a_batch_where_everything_fails_keeps_its_results() {
        let calls = Arc::new(Calls::default());
        let report = batch_report(
            r#"[{"op": "read", "addr": "0x10"}, {"op": "ptr", "base": "no.dll+0x1"}]"#,
            || Ok((7, Box::new(FakeRoot(calls)))),
            || None,
            no_scene,
        )
        .unwrap();
        assert_failed_result(&report);
        assert_eq!(report["code"], "BatchReadFailed");
        assert_eq!(report["pid"], 7);
        assert_eq!(report["succeeded"], 0);
        assert_eq!(report["failed"], 2);
        assert_eq!(report["results"][0]["code"], "ReadFailed");
        assert_eq!(report["results"][1]["code"], "ModuleNotFound");
    }

    /// For batches that must not look the Unity scene up.
    fn no_scene() -> WbResult<ReadyRole> {
        panic!("the scene role was loaded")
    }

    fn no_scene_role() -> WbResult<ReadyRole> {
        Err(TypedFailure::unsupported("no scene is bound", "bind one"))
    }

    fn scene_role() -> ReadyRole {
        let location = Location::Address {
            address: AddressRef::absolute(BASE),
        };
        ReadyRole {
            role: "entity_list",
            at: location.to_string(),
            location,
            ty: Some(ROBRUN_ENTITIES.into()),
            min: None,
            max: None,
            max_age_ms: None,
            sparse: false,
            source: None,
            status: FactStatus::Confirmed,
            carried_from: None,
        }
    }

    fn unity_scene() -> UnityMemory {
        let mut memory = UnityMemory::new();
        memory.hierarchy();
        memory.scene();
        memory
    }

    impl MemoryAccess for UnityMemory {
        fn info(&self) -> RootInfo {
            FakeRoot(Arc::default()).info()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(Vec::new())
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            let player = ("UnityPlayer.dll", (GOM_POINTER - GOM_RVA, GOM_RVA + 8));
            let assembly = self.game_assembly().map(|at| ("GameAssembly.dll", at));
            Ok([player]
                .into_iter()
                .chain(assembly)
                .map(|(name, (base, size))| ModuleInfo {
                    name: name.into(),
                    base,
                    size,
                    path: format!("no-such-folder/{name}"),
                })
                .collect())
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            addr.checked_sub(BASE)
                .and_then(|at| self.0.get(at as usize..))
                .filter(|rest| !rest.is_empty())
                .map(|rest| rest.iter().take(len).copied().collect())
                .ok_or_else(|| TypedFailure::read_failed(addr, len, "unmapped"))
        }

        fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
            panic!("a read wrote memory");
        }
    }

    /// Runs `ops` on `root`, and returns the report with how often the scene role was loaded.
    fn unity_batch(
        ops: &Value,
        root: Box<dyn MemoryAccess>,
        role: WbResult<ReadyRole>,
    ) -> (Value, usize) {
        let (opened, loaded) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let report = batch_report(
            &ops.to_string(),
            || {
                opened.fetch_add(1, Ordering::Relaxed);
                Ok((7, root))
            },
            || None,
            || {
                loaded.fetch_add(1, Ordering::Relaxed);
                role
            },
        )
        .unwrap();
        assert_eq!(opened.into_inner(), 1);
        (report, loaded.into_inner())
    }

    #[test]
    fn unity_operations_report_what_the_inspections_do() {
        let ops = json!([
            {"id": "units", "op": "unity_objects"},
            {"op": "unity_object", "addr": "$units.objects[0].view"},
            {"op": "unity_object", "addr": VIEW},
            {"op": "unity_objects", "name": "head", "limit": 256},
            {"op": "unity_objects", "name": "other", "limit": 1},
            {"op": "read", "addr": "$units.objects[0].id"},
        ]);
        let (report, loaded) = unity_batch(&ops, Box::new(unity_scene()), Ok(scene_role()));
        assert_eq!(loaded, 1);
        assert_eq!(report["succeeded"], 5, "{report:#}");
        let results = report["results"].as_array().unwrap();
        for (result, op) in results.iter().zip(ops.as_array().unwrap()) {
            assert_eq!(result["op"], op["op"]);
        }

        let memory = unity_scene();
        let objects =
            |name, limit| inspect_unity_objects(&memory, &scene_role(), name, limit).unwrap();
        let view = format!("0x{VIEW:x}");
        assert_eq!(results[0]["value"], objects(None, 64));
        assert_eq!(results[0]["value"]["objects"][0]["view"], view.as_str());
        let object = inspect_unity_object(&memory, VIEW).unwrap();
        assert_eq!(object["hierarchy"]["ok"], true, "{object}");
        assert_eq!(results[1]["value"], object);
        assert_eq!(results[2]["value"], object);
        assert_eq!(
            results[1]["references"],
            json!([{"at": "addr", "from": "units", "from_index": 0, "path": "objects[0].view", "resolved": view}])
        );
        assert_eq!(results[3]["value"], objects(Some("head"), 256));
        assert_eq!(results[4]["value"]["objects"], json!([]));
        // The id is a number, but there is no memory at 42.
        assert_eq!(results[5]["code"], "ReadFailed");

        // One object needs no scene role.
        let ops = json!([{"op": "unity_object", "addr": VIEW}]);
        let (report, loaded) = unity_batch(&ops, Box::new(unity_scene()), Ok(scene_role()));
        assert_eq!((loaded, &report["succeeded"]), (0, &json!(1)));
    }

    #[test]
    fn a_missing_scene_role_fails_only_what_needs_it() {
        let missing = || Err(TypedFailure::unsupported("no scene is bound", "bind one"));
        let listed = json!([
            {"id": "units", "op": "unity_objects"},
            {"op": "unity_object", "addr": "$units.objects[0].view"},
            {"op": "unity_objects", "limit": 1},
            {"op": "unity_object", "addr": VIEW},
        ]);
        let (report, loaded) = unity_batch(&listed, Box::new(unity_scene()), missing());
        assert_eq!(loaded, 1);
        assert_eq!(report["ok"], true);
        assert_eq!(report["succeeded"], 1, "{report:#}");
        let results = &report["results"];
        for index in [0, 2] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], missing().unwrap_err().code);
            assert_eq!(results[index]["fix"], "bind one");
        }
        assert_eq!(results[1]["code"], "BadReference");
        assert_eq!(results[1]["references"][0]["reason"], "source_failed");

        let alone = json!([listed[0], listed[1]]);
        let (report, _) = unity_batch(&alone, Box::new(unity_scene()), missing());
        assert_failed_result(&report);
        assert_eq!(report["code"], "BatchReadFailed");
    }

    #[test]
    fn a_unity_path_that_breaks_off_keeps_its_report() {
        let mut memory = unity_scene();
        memory.pointer(GAME + 0x88, UNREADABLE);
        let ops = json!([
            {"id": "units", "op": "unity_objects"},
            {"op": "unity_object", "addr": "$units.objects[0].view"},
            {"op": "unity_object", "addr": UNREADABLE},
            {"op": "unity_object", "addr": "$units.game"},
            {"op": "unity_object", "addr": VIEW},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(memory), Ok(scene_role()));
        assert_eq!(report["succeeded"], 4, "{report:#}");
        let results = &report["results"];
        let units = &results[0]["value"];
        assert_eq!(units["ok"], false);
        assert_eq!(units["error"]["stage"], "processor_screen_manager");
        assert_eq!(results[1]["code"], "BadReference");
        assert_eq!(results[1]["references"][0]["reason"], "missing");
        assert_eq!(results[2]["value"]["error"]["stage"], "view_movement");
        assert_eq!(results[3]["value"]["view"], units["game"]);
        assert_eq!(results[4]["value"]["hierarchy"]["ok"], true);

        // A scene whose root is gone has no report at all.
        let empty = Box::new(UnityMemory::new());
        let (report, _) = unity_batch(&json!([ops[0]]), empty, Ok(scene_role()));
        assert_failed_result(&report);
        assert_failed_result(&report["results"][0]);
    }

    #[test]
    fn a_unity_batch_reads_the_same_from_a_process_and_through_dma() {
        let memory = unity_scene();
        let dir = tempfile::tempdir().unwrap();
        let process = dir.path().join("pid").join("7");
        std::fs::create_dir_all(&process).unwrap();
        // A file offset is an address.
        let mut bytes = vec![0; BASE as usize];
        bytes.extend(&memory.0);
        std::fs::write(process.join("memory.pmem"), bytes).unwrap();
        let size = memory.0.len();
        let maps = format!("0x{BASE:x} 0x{size:x} rw private\n");
        std::fs::write(process.join("maps.txt"), maps).unwrap();
        let (base, size) = (GOM_POINTER - GOM_RVA, GOM_RVA + 8);
        let modules = format!("UnityPlayer.dll 0x{base:x} 0x{size:x} C:\\g\\UnityPlayer.dll\n");
        std::fs::write(process.join("modules.txt"), modules).unwrap();
        let target = TargetArgs {
            pid: Some(7),
            root: "dma".into(),
            dma_root: Some(dir.path().into()),
            ..Default::default()
        };

        let ops = json!([
            {"id": "units", "op": "unity_objects", "name": "head"},
            {"op": "unity_object", "addr": "$units.objects[0].view"},
            {"op": "unity_object", "addr": "$units.objects[1].view"},
            {"op": "unity_object", "addr": "$units.objects[*].view", "select": SELECTED},
        ]);
        let (dma, _) = unity_batch(&ops, target.open().unwrap().1, Ok(scene_role()));
        let (local, _) = unity_batch(&ops, Box::new(memory), Ok(scene_role()));
        assert_eq!(dma["root"]["kind"], "dma");
        assert_eq!(local["root"]["kind"], "process");
        assert_eq!(local["succeeded"], 3, "{local:#}");
        assert_eq!(dma["results"], local["results"]);
    }

    /// What the enumerate, inspect and select workflow asks for.
    const SELECTED: [&str; 4] = [
        "view",
        "native_transform",
        "hierarchy.nodes[0].name",
        "hierarchy.nodes[0].translation",
    ];

    /// What `select` leaves of the report on a healthy object.
    fn selected(object: &Value) -> Value {
        let node = &object["hierarchy"]["nodes"][0];
        json!({
            "view": object["view"],
            "native_transform": object["native_transform"],
            "hierarchy.nodes[0].name": node["name"],
            "hierarchy.nodes[0].translation": node["translation"],
        })
    }

    #[test]
    fn a_wildcard_inspects_every_object_on_one_target() {
        let crowd = || {
            let mut memory = unity_scene();
            memory.crowd(64);
            memory
        };
        let ops = json!([
            {"id": "units", "op": "unity_objects", "limit": 64, "select": ["view_count"]},
            {"id": "all", "op": "unity_object", "addr": "$units.objects[*].view", "select": SELECTED},
            {"op": "unity_object", "addr": {"from": "units", "path": "objects[*].view"}},
            // The parts that were not selected can still be referred to.
            {"op": "unity_object", "addr": "$all.items[*].value.view", "select": ["transform"]},
            {"op": "read", "addr": "$all.items[63].value.transform", "type": "u8"},
        ]);
        // This also asserts that the target is opened once.
        let (report, loaded) = unity_batch(&ops, Box::new(crowd()), Ok(scene_role()));
        assert_eq!(loaded, 1);
        assert_eq!(report["succeeded"], 5, "{report:#}");
        let results = &report["results"];
        assert_eq!(results[0]["value"], json!({"view_count": 64}));
        assert_eq!(
            results[1]["references"],
            json!([{"at": "addr", "from": "units", "from_index": 0, "path": "objects[*].view", "count": 64}])
        );

        let memory = crowd();
        let listed = inspect_unity_objects(&memory, &scene_role(), None, 64).unwrap();
        let listed = listed["objects"].as_array().unwrap();
        assert_eq!(listed.len(), 64);
        for index in [1, 2, 3] {
            let value = &results[index]["value"];
            assert_eq!(value["count"], 64);
            assert_eq!(value["succeeded"], 64);
            assert_eq!(value["failed"], 0);
            assert_eq!(value["items"].as_array().unwrap().len(), 64);
        }
        for (index, entry) in listed.iter().enumerate() {
            let view = parse_num(entry["view"].as_str().unwrap()).unwrap();
            let object = inspect_unity_object(&memory, view).unwrap();
            assert_eq!(
                object["hierarchy"]["nodes"][0]["name"],
                format!("unit_{index}")
            );
            let row = |op: usize| &results[op]["value"]["items"][index];
            let item = |value: Value| json!({"index": index, "ok": true, "value": value});
            assert_eq!(row(1), &item(selected(&object)));
            assert_eq!(row(3), &item(json!({"transform": object["transform"]})));
            assert_eq!(row(2), &item(object));
        }
    }

    #[test]
    fn an_item_that_fails_does_not_stop_the_others() {
        let mut memory = unity_scene();
        // A view, null, an address with nothing there, and the same view again.
        let table = BASE + 0x3800;
        for (index, word) in [VIEW, 0, UNREADABLE, VIEW].into_iter().enumerate() {
            memory.pointer(table + index as u64 * 8, word);
        }
        let layout = "a=0:ptr,b=8:ptr,c=0x10:ptr,d=0x18:ptr,e=0x900000:ptr,f=0:f32";
        let ops = json!([
            {"id": "s", "op": "struct", "addr": table, "layout": layout},
            {"id": "each", "op": "unity_object", "addr": "$s.fields[*].value", "select": ["view", "native_transform"]},
            {"op": "unity_object", "addr": "$each.items[*].value.view", "select": ["view"]},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(memory), no_scene_role());
        assert_eq!(report["succeeded"], 3, "{report:#}");
        let each = &report["results"][1];
        assert_eq!(each["references"][0]["count"], 6);
        let value = &each["value"];
        assert_eq!(
            (&value["count"], &value["succeeded"], &value["failed"]),
            (&json!(6), &json!(3), &json!(3))
        );
        let good =
            json!({"view": format!("0x{VIEW:x}"), "native_transform": format!("0x{NATIVE:x}")});
        for (index, item) in value["items"].as_array().unwrap().iter().enumerate() {
            assert_eq!(item["index"], index);
            match index {
                0 | 3 => assert_eq!(item, &json!({"index": index, "ok": true, "value": good})),
                // The path breaks off, which is a report as in the single command.
                2 => {
                    assert_eq!(item["ok"], true);
                    assert_eq!(item["value"], json!({"view": "0x10"}));
                    let missing = item["missing"].as_array().unwrap();
                    assert_eq!(missing.len(), 1);
                    assert_eq!(missing[0]["path"], "native_transform");
                    let message = missing[0]["message"].as_str().unwrap();
                    assert!(
                        message.contains("broke off at `view_movement`"),
                        "{message}"
                    );
                }
                _ => {
                    assert_failed_result(item);
                    assert_eq!(item["code"], "BadReference");
                    assert!(item.get("value").is_none());
                    let message = item["message"].as_str().unwrap();
                    assert!(
                        message.contains(&format!("fields[{index}].value")),
                        "{message}"
                    );
                }
            }
        }
        // What failed there fails again here, at the same places.
        let again = &report["results"][2]["value"];
        assert_eq!(again["succeeded"], 3);
        assert_eq!(again["items"][1]["code"], "BadReference");
        assert_eq!(again["items"][3]["value"], json!({"view": good["view"]}));
    }

    #[test]
    fn a_wildcard_without_a_good_item_fails() {
        let mut memory = unity_scene();
        memory.pointer(GAME + 0x88, UNREADABLE);
        let ops = json!([
            {"id": "units", "op": "unity_objects"},
            {"id": "s", "op": "struct", "addr": BASE, "layout": "a=0:ptr,b=8:ptr"},
            {"op": "unity_object", "addr": "$units.objects[*].view"},
            {"id": "none", "op": "unity_object", "addr": "$s.fields[*].value", "select": ["view"]},
            {"op": "unity_object", "addr": "$none.items[*].value.view"},
            {"op": "unity_object", "addr": "$s.fields[0].name[*]"},
            {"op": "unity_object", "addr": "$s.fields[0].list[*]"},
            {"op": "unity_object", "addr": "$s.fields[*]"},
            {"id": "gone", "op": "struct", "ptr": "no.dll+0x0", "layout": "a=0:ptr"},
            {"op": "unity_object", "addr": "$gone.fields[*].value"},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(memory), Ok(scene_role()));
        assert_eq!(report["succeeded"], 2, "{report:#}");
        let results = &report["results"];
        for (index, reason) in [
            (2, "empty"),
            (4, "source_failed"),
            (5, "wrong_type"),
            (6, "missing"),
            (9, "source_failed"),
        ] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], "BadReference");
            let reference = &results[index]["references"][0];
            assert_eq!(reference["reason"], reason, "{reference}");
            assert!(reference.get("count").is_none());
            assert!(results[index].get("value").is_none());
        }
        for index in [3, 7] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], "BatchItemsFailed");
            assert_eq!(results[index]["references"][0]["count"], 2);
            assert_eq!(results[index]["value"]["failed"], 2);
            for item in results[index]["value"]["items"].as_array().unwrap() {
                assert_failed_result(item);
                assert_eq!(item["code"], "BadReference");
            }
        }
    }

    /// As many modules as it says, and no memory.
    struct ManyModules(usize);

    impl MemoryAccess for ManyModules {
        fn info(&self) -> RootInfo {
            FakeRoot(Arc::default()).info()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(Vec::new())
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok((1..=self.0)
                .map(|number| ModuleInfo {
                    name: format!("{number}.dll"),
                    base: number as u64 * 0x1000,
                    size: 16,
                    path: String::new(),
                })
                .collect())
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            assert!(self.0 <= 256, "an item of a list that is too long was read");
            Err(TypedFailure::read_failed(addr, len, "unmapped"))
        }

        fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
            panic!("a read wrote memory");
        }
    }

    #[test]
    fn a_wildcard_takes_256_items_and_refuses_more() {
        let ops = json!([
            {"id": "list", "op": "modules", "select": ["count"]},
            {"op": "unity_object", "addr": "$list.modules[*].base", "select": ["view"]},
        ]);
        let run = |count| unity_batch(&ops, Box::new(ManyModules(count)), no_scene_role()).0;
        let report = run(256);
        let value = &report["results"][1]["value"];
        assert_eq!(value["succeeded"], 256, "{report:#}");
        assert_eq!(value["items"][255]["value"]["view"], "0x100000");

        let report = run(257);
        assert_eq!(report["succeeded"], 1);
        assert_eq!(report["results"][0]["value"], json!({"count": 257}));
        let refused = &report["results"][1];
        assert_failed_result(refused);
        assert_eq!(refused["code"], "TooManyItems");
        assert_eq!(refused["references"][0]["reason"], "too_many");
        assert!(refused["message"].as_str().unwrap().contains("257 items"));
        assert!(refused.get("value").is_none());
    }

    const INT: u32 = 0x08 << 16;
    const VALUE: u32 = 0x11 << 16;
    const CLASS: u32 = 0x12 << 16;

    /// A scene of `count` views that are managed objects, by turns a `Soldier` with a `health` and
    /// a `peer`, which is the first view, and a `Drone` with a `fuel`.
    fn managed_crowd(count: u64) -> UnityMemory {
        let mut memory = unity_scene();
        memory.crowd(count);
        let soldier = memory.class("Game", "Soldier", 0);
        memory.fields(
            soldier,
            &[("health", 0x10, INT, 0), ("peer", 0x18, CLASS, 0)],
        );
        let drone = memory.class("Game", "Drone", 0);
        memory.fields(drone, &[("fuel", 0x10, INT, 0)]);
        let views = crowd_views(&memory, count as usize);
        for (index, &view) in views.iter().enumerate() {
            memory.instance_at(view, [soldier, drone][index % 2]);
            memory.put(view + 0x10, &(index as i32 + 100).to_le_bytes());
            if index % 2 == 0 {
                memory.pointer(view + 0x18, views[0]);
            }
        }
        memory
    }

    fn crowd_views(memory: &UnityMemory, count: usize) -> Vec<u64> {
        let listed = inspect_unity_objects(memory, &scene_role(), None, count).unwrap();
        let listed = listed["objects"].as_array().unwrap();
        assert_eq!(listed.len(), count);
        let view = |entry: &Value| parse_num(entry["view"].as_str().unwrap()).unwrap();
        listed.iter().map(view).collect()
    }

    #[test]
    fn a_managed_operation_reports_what_the_inspection_does() {
        let memory = managed_crowd(2);
        let views = crowd_views(&memory, 2);
        let ops = json!([
            {"op": "unity_managed", "addr": views[0]},
            {"id": "units", "op": "unity_objects", "select": ["view_count"]},
            {"id": "drone", "op": "unity_managed", "addr": "$units.objects[1].view", "select": ["type.name"]},
            {"id": "one", "op": "unity_object", "addr": format!("0x{:x}", views[0])},
            {"id": "soldier", "op": "unity_managed", "addr": {"from": "one", "path": "view"}},
            {"op": "unity_managed", "addr": "$soldier.fields[1].value.address"},
            // A `select` does not hide the rest of a managed report from a reference.
            {"op": "unity_managed", "addr": "$drone.object"},
            // The int has no address, and the other field has one.
            {"op": "unity_managed", "addr": "$soldier.fields[*].value.address"},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(managed_crowd(2)), Ok(scene_role()));
        assert_eq!(report["succeeded"], 8, "{report:#}");
        let results = &report["results"];
        let soldier = inspect_managed_object(&memory, views[0]);
        let drone = inspect_managed_object(&memory, views[1]);
        assert_eq!(soldier["type"]["name"], "Soldier", "{soldier:#}");
        assert_eq!(soldier["fields"][0]["value"], 100);
        assert_eq!(drone["fields"][0]["value"], 101, "{drone:#}");
        assert_eq!(results[0]["op"], "unity_managed");
        for index in [0, 4, 5] {
            assert_eq!(results[index]["value"], soldier);
        }
        assert_eq!(results[2]["value"], json!({"type.name": "Drone"}));
        assert_eq!(results[6]["value"], drone);
        let each = &results[7]["value"];
        assert_eq!(
            (&each["succeeded"], &each["failed"]),
            (&json!(1), &json!(1))
        );
        assert_eq!(each["items"][0]["code"], "BadReference");
        assert_eq!(each["items"][1]["value"], soldier);

        // Without a reference to the scene, its role is not needed.
        let ops = json!([{"op": "unity_managed", "addr": views[0]}]);
        let (_, loaded) = unity_batch(&ops, Box::new(managed_crowd(2)), Ok(scene_role()));
        assert_eq!(loaded, 0);
    }

    #[test]
    fn a_wildcard_inspects_1_to_256_managed_objects_on_one_target() {
        const PARTS: [&str; 3] = [
            "type",
            "fields[0].value",
            "fields[1].value.managed_type.name",
        ];
        for count in [1, 256] {
            let ops = json!([
                {"id": "units", "op": "unity_objects", "limit": count},
                {"op": "unity_managed", "addr": "$units.objects[*].view"},
                {"id": "some", "op": "unity_managed", "addr": "$units.objects[*].view", "select": PARTS},
                {"op": "unity_managed", "addr": "$some.items[*].value.object", "select": ["ok"]},
            ]);
            let memory = managed_crowd(count);
            let views = crowd_views(&memory, count as usize);
            // This also asserts that the target is opened once.
            let (report, loaded) =
                unity_batch(&ops, Box::new(managed_crowd(count)), Ok(scene_role()));
            assert_eq!((loaded, &report["succeeded"]), (1, &json!(4)));
            for index in [1, 2, 3] {
                let result = &report["results"][index];
                assert_eq!(result["references"][0]["count"], count);
                assert_eq!(result["value"]["succeeded"], count);
                assert_eq!(
                    result["value"]["items"].as_array().unwrap().len(),
                    views.len()
                );
            }
            for (index, view) in views.into_iter().enumerate() {
                let item = |op: usize| &report["results"][op]["value"]["items"][index];
                let object = inspect_managed_object(&memory, view);
                let whole = json!({"index": index, "ok": true, "value": object});
                assert_eq!(item(1), &whole);
                let part = item(2);
                assert_eq!(part["value"]["type"], object["type"]);
                assert_eq!(part["value"]["fields[0].value"], index + 100);
                // A class without the field does not fail, and says so.
                if index % 2 == 0 {
                    assert_eq!(part["value"][PARTS[2]], "Soldier", "{part:#}");
                    assert!(part.get("missing").is_none());
                } else {
                    assert_eq!(part["value"].as_object().unwrap().len(), 2);
                    assert_eq!(part["missing"][0]["path"], PARTS[2]);
                }
            }
        }

        let ops = json!([
            {"id": "list", "op": "modules", "select": ["count"]},
            {"op": "unity_managed", "addr": "$list.modules[*].base"},
        ]);
        // That root panics if it is read.
        let (report, _) = unity_batch(&ops, Box::new(ManyModules(257)), no_scene_role());
        let refused = &report["results"][1];
        assert_failed_result(refused);
        assert_eq!(refused["code"], "TooManyItems");
        assert!(refused.get("value").is_none());
    }

    #[test]
    fn a_managed_address_that_is_not_one_fails_alone() {
        let mut memory = managed_crowd(2);
        let view = crowd_views(&memory, 2)[0];
        let table = memory.allocate(0x40);
        for (index, word) in [view, 0, 0x10, view + 4, NATIVE, view]
            .into_iter()
            .enumerate()
        {
            memory.pointer(table + index as u64 * 8, word);
        }
        let native = inspect_managed_object(&memory, NATIVE);
        assert_eq!(native["ok"], false);
        assert!(native["type_error"].is_object(), "{native:#}");
        let soldier = inspect_managed_object(&memory, view);
        let layout = "a=0:ptr,b=8:ptr,c=0x10:ptr,d=0x18:ptr,e=0x20:ptr,f=0x28:ptr";
        let ops = json!([
            {"id": "s", "op": "struct", "addr": table, "layout": layout},
            {"op": "unity_managed", "addr": "$s.fields[*].value"},
            {"op": "unity_managed", "addr": "$s.fields[3].value"},
            {"id": "one", "op": "unity_object", "addr": view},
            {"op": "unity_managed", "addr": "$one.native_transform"},
            {"op": "unity_managed", "addr": NATIVE, "select": ["type", "ok"]},
            {"op": "unity_managed", "addr": view},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(memory), no_scene_role());
        assert_eq!(
            (&report["succeeded"], &report["failed"]),
            (&json!(6), &json!(1))
        );
        let results = &report["results"];
        let items = &results[1]["value"]["items"];
        for index in [0, 5] {
            assert_eq!(items[index]["value"], soldier);
        }
        for bad in [&items[1], &items[2], &items[3], &results[2]] {
            assert_failed_result(bad);
            assert_eq!(bad["code"], "BadReference", "{bad}");
        }
        let message = items[3]["message"].as_str().unwrap();
        assert!(message.contains("not an aligned user-space address"));
        // What is there has no class, which is a report as in the single command.
        assert_eq!(items[4], json!({"index": 4, "ok": true, "value": native}));
        let value = &results[4]["value"];
        assert_eq!(value["ok"], false, "{value}");
        assert!(value["type_error"].is_object(), "{value}");
        assert_eq!(results[5]["value"], json!({"ok": false}));
        assert_eq!(results[5]["missing"][0]["path"], "type");
        assert_eq!(results[6]["value"], soldier);
    }

    /// A scene whose manager lists `count` GameObjects `Unit_n` instead. Each has a component
    /// without a managed object and then one with a `Soldier`, whose `health` is `100 + n`.
    fn object_crowd(count: u64) -> UnityMemory {
        let mut memory = unity_scene();
        let soldier = memory.class("Game", "Soldier", 0);
        memory.fields(soldier, &[("health", 0x10, INT, 0)]);
        let mut link = GOM + 0x18;
        for index in 0..count {
            let at = memory.allocate(0x200);
            let [object, name, components, bare, native, handle] =
                [0x20, 0x80, 0xc0, 0x100, 0x140, 0x180].map(|offset| at + offset);
            let managed = memory.instance(soldier);
            memory.put(managed + 0x10, &(index as i32 + 100).to_le_bytes());
            memory.put(name, format!("Unit_{index}\0").as_bytes());
            memory.put(object + 0x30, &2u32.to_le_bytes());
            for (address, value) in [
                (link, at),
                (at + 0x10, object),
                (object + 0x20, components),
                (object + 0x50, name),
                (components + 8, bare),
                (components + 0x18, native),
                (native + 0x18, handle),
                (handle, managed),
            ] {
                memory.pointer(address, value);
            }
            link = at + 8;
        }
        memory
    }

    fn address_of(value: &Value) -> u64 {
        parse_num(value.as_str().unwrap()).unwrap()
    }

    #[test]
    fn a_game_object_list_reports_what_the_command_does() {
        let (gom, rva) = (format!("0x{GOM:x}"), format!("0x{GOM_RVA:x}"));
        let player = "UnityPlayer.dll";
        let cases = [
            (
                json!({"op": "unity_gameobjects", "module": player, "rva": rva}),
                &["--module", player, "--rva", &rva][..],
            ),
            (
                json!({"op": "unity_gameobjects", "gom": GOM}),
                &["--gom", &gom],
            ),
            (
                json!({"op": "unity_gameobjects", "gom": gom, "name": "Unit_1", "limit": 256}),
                &["--gom", &gom, "--name", "Unit_1", "--limit", "256"],
            ),
            (
                json!({"op": "unity_gameobjects", "gom": gom, "name": "nobody"}),
                &["--gom", &gom, "--name", "nobody"],
            ),
            (
                json!({"op": "unity_gameobjects", "gom": gom, "limit": 2}),
                &["--gom", &gom, "--limit", "2"],
            ),
            (
                json!({"op": "unity_gameobjects", "gom": gom, "lists": ["0x28", 24], "max_nodes": 3}),
                &[
                    "--gom",
                    &gom,
                    "--list",
                    "0x28",
                    "--list",
                    "24",
                    "--max-nodes",
                    "3",
                ],
            ),
            // No manager is there, which is a report as in the single command.
            (
                json!({"op": "unity_gameobjects", "gom": "0x10"}),
                &["--gom", "0x10"],
            ),
        ];
        let mut ops: Vec<Value> = cases.iter().map(|(op, _)| op.clone()).collect();
        ops.push(json!({"id": "p", "op": "read", "module": player, "rva": rva, "type": "ptr"}));
        ops.push(json!({"op": "unity_gameobjects", "gom": "$p.value"}));
        ops.push(json!({"op": "unity_gameobjects", "module": "no.dll", "rva": 8}));
        ops.push(json!({"op": "unity_gameobjects", "gom": gom, "select": ["ok", "objects[11].name", "lists[0].stopped", "objects[12].name"]}));
        let (report, loaded) =
            unity_batch(&json!(ops), Box::new(object_crowd(12)), Ok(scene_role()));
        assert_eq!(loaded, 0);
        let results = &report["results"];
        for (index, (op, args)) in cases.iter().enumerate() {
            let open = || Ok(Box::new(object_crowd(12)) as Box<dyn MemoryAccess>);
            let single = game_objects_report(&game_objects_args(args), open).unwrap();
            assert_eq!(results[index]["op"], "unity_gameobjects");
            assert_eq!(results[index]["value"], single, "{op}");
        }
        let count = |index: usize| {
            let value = &results[index]["value"];
            (
                value["objects"].as_array().unwrap().len(),
                value["truncated"] == true,
            )
        };
        // `Unit_1`, `Unit_10` and `Unit_11` have the name.
        assert_eq!(
            [0, 1, 2, 3, 4, 5, 6].map(count),
            [
                (12, false),
                (12, false),
                (3, false),
                (0, false),
                (2, true),
                (3, true),
                (0, false)
            ]
        );
        assert_eq!(
            results[0]["value"]["gom_pointer"],
            format!("0x{GOM_POINTER:x}")
        );
        assert_eq!(results[6]["value"]["ok"], false);
        assert_eq!(results[8]["value"], results[1]["value"]);
        assert_eq!(results[9]["code"], "ModuleNotFound");
        assert_eq!(
            results[10]["value"],
            json!({"ok": true, "objects[11].name": "Unit_11", "lists[0].stopped": "null"})
        );
        assert_eq!(results[10]["missing"][0]["path"], "objects[12].name");
        assert_eq!(report["failed"], 1, "{report:#}");
    }

    #[test]
    fn a_game_object_is_inspected_directly_and_by_reference() {
        let scene = || {
            let mut memory = unity_scene();
            memory.classless_component();
            memory
        };
        let ops = json!([
            {"op": "unity_gameobject", "addr": ENTRY_OBJECT},
            {"id": "all", "op": "unity_gameobjects", "gom": GOM, "select": ["ok"]},
            {"id": "go", "op": "unity_gameobject", "addr": "$all.objects[0].object", "select": ["name", "components[1].managed_type.name"]},
            {"op": "unity_gameobject", "addr": {"from": "go", "path": "object"}},
            {"op": "unity_gameobject", "addr": UNREADABLE},
            // A component is not turned into its GameObject.
            {"op": "unity_gameobject", "addr": "$go.components[1].native"},
            {"op": "unity_managed", "addr": "$go.components[*].managed"},
            {"op": "unity_managed", "addr": "$all.objects[0].components[1].managed"},
            {"op": "unity_gameobject", "addr": "$all.objects[1].object"},
        ]);
        let (report, loaded) = unity_batch(&ops, Box::new(scene()), Ok(scene_role()));
        assert_eq!(
            (loaded, &report["succeeded"], &report["failed"]),
            (0, &json!(8), &json!(1)),
            "{report:#}"
        );
        let memory = scene();
        let entry = inspect_game_object(&memory, ENTRY_OBJECT);
        let components = &entry["components"];
        // The staged failure of one component stays in the report.
        assert_eq!(
            components[0]["managed_type_error"]["stage"],
            "managed_class"
        );
        let results = &report["results"];
        assert_eq!(results[0]["op"], "unity_gameobject");
        assert_eq!(results[0]["value"], entry);
        assert_eq!(
            results[2]["value"],
            json!({"name": "UnityEntry", "components[1].managed_type.name": "EntryBehaviour"})
        );
        assert_eq!(results[3]["value"], entry);
        let nothing = &results[4]["value"];
        assert_eq!(nothing, &inspect_game_object(&memory, UNREADABLE));
        assert_eq!(nothing["ok"], false);
        assert_eq!(nothing["name_error"]["stage"], "gameobject_name");
        let native = address_of(&components[1]["native"]);
        assert_eq!(results[5]["value"], inspect_game_object(&memory, native));
        for index in [0, 1] {
            let managed = address_of(&components[index]["managed"]);
            let item = &results[6]["value"]["items"][index];
            let object = inspect_managed_object(&memory, managed);
            assert_eq!(item["value"], object);
            assert_eq!(object["ok"], index == 1, "{object}");
        }
        assert_eq!(
            results[7]["value"],
            results[6]["value"]["items"][1]["value"]
        );
        assert_eq!(results[8]["code"], "BadReference");
    }

    #[test]
    fn a_batch_projects_the_properties_of_game_objects() {
        let scene = || {
            let mut memory = object_crowd(3);
            let query = GameObjectQuery {
                manager: GameObjectManager::At(GOM),
                lists: &GAME_OBJECT_LISTS,
                name: None,
                limit: 3,
                max_nodes: 16,
            };
            let listed = inspect_game_objects(&memory, &query).unwrap();
            // The second has a layer and a state that Unity does not allow.
            for (index, (layer, tag, active)) in [(31u32, 0u16, 1u8), (32, 20000, 2), (0, 6, 0)]
                .into_iter()
                .enumerate()
            {
                let object = address_of(&listed["objects"][index]["object"]);
                memory.put(object + 0x40, &layer.to_le_bytes());
                memory.put(object + 0x44, &tag.to_le_bytes());
                memory.put(object + 0x46, &[active]);
            }
            memory
        };
        let select = ["layer", "tag", "active_self"];
        let ops = json!([
            {"id": "all", "op": "unity_gameobjects", "gom": GOM},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object"},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object", "select": select},
            {"op": "unity_gameobjects", "gom": GOM, "select": ["objects[1].layer_error.value", "objects[2].active_self"]},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(scene()), no_scene_role());
        assert_eq!(report["succeeded"], 4, "{report:#}");
        let results = &report["results"];
        let memory = scene();
        for index in 0..3 {
            let listed = &results[0]["value"]["objects"][index];
            let single = inspect_game_object(&memory, address_of(&listed["object"]));
            assert_eq!(single["ok"], true, "{single}");
            assert_eq!(results[1]["value"]["items"][index]["value"], single);
            for name in select.iter().chain(&["layer_error", "active_error"]) {
                assert_eq!(listed.get(name), single.get(name), "{name}");
            }
        }
        let picked = |index: usize| &results[2]["value"]["items"][index];
        assert_eq!(
            [0, 1, 2].map(|index| picked(index)["value"].clone()),
            [
                json!({"layer": 31, "tag": 0, "active_self": true}),
                json!({"tag": 20000}),
                json!({"layer": 0, "tag": 6, "active_self": false}),
            ]
        );
        assert_eq!(picked(1)["missing"][0]["path"], "layer");
        assert_eq!(picked(1)["missing"][1]["path"], "active_self");
        assert_eq!(
            results[3]["value"],
            json!({"objects[1].layer_error.value": 32, "objects[2].active_self": false})
        );
    }

    #[test]
    fn a_batch_projects_the_identity_and_state_of_components() {
        let scene = || {
            let mut memory = unity_scene();
            memory.classless_component();
            memory.behaviours();
            memory
        };
        let select = [
            "instance_id",
            "components[1].instance_id",
            "components[1].enabled",
            "components[2].enabled",
            "components[3].enabled",
            "components[4].enabled_error.value",
        ];
        let ops = json!([
            {"id": "all", "op": "unity_gameobjects", "gom": GOM},
            {"op": "unity_gameobject", "addr": "$all.objects[0].object"},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object", "select": select},
            {"op": "unity_gameobjects", "gom": GOM, "select": ["objects[0].components[2].enabled"]},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(scene()), no_scene_role());
        assert_eq!(report["succeeded"], 4, "{report:#}");
        let results = &report["results"];
        let single = inspect_game_object(&scene(), ENTRY_OBJECT);
        assert_eq!(results[1]["value"], single);
        let listed = &results[0]["value"]["objects"][0];
        for name in ["instance_id", "components"] {
            assert_eq!(listed[name], single[name], "{name}");
        }
        let picked = &results[2]["value"]["items"][0];
        assert_eq!(
            picked["value"],
            json!({
                select[0]: -70000,
                select[1]: 4242,
                select[2]: true,
                select[3]: false,
                select[5]: 7,
            })
        );
        // The fourth is a Renderer.
        assert_eq!(picked["missing"][0]["path"], select[4], "{picked}");
        assert_eq!(
            results[3]["value"],
            json!({"objects[0].components[2].enabled": false})
        );
    }

    #[test]
    fn a_batch_projects_the_hierarchy_state_of_game_objects() {
        let scene = || {
            let mut memory = unity_scene();
            memory.family();
            memory
        };
        let select = ["name", "active_self", "active_in_hierarchy"];
        let reason = [
            "active_hierarchy_error.stage",
            "active_hierarchy_error.active_self",
        ];
        let ops = json!([
            {"id": "all", "op": "unity_gameobjects", "gom": GOM},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object"},
            {"op": "unity_gameobject", "addr": "$all.objects[*].object", "select": select},
            {"op": "unity_gameobject", "addr": "$all.objects[4].object", "select": reason},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(scene()), no_scene_role());
        assert_eq!(report["succeeded"], 4, "{report:#}");
        let results = &report["results"];
        let memory = scene();
        let listed = results[0]["value"]["objects"].as_array().unwrap();
        assert_eq!(listed.len(), 5);
        for (index, listed) in listed.iter().enumerate() {
            let single = inspect_game_object(&memory, address_of(&listed["object"]));
            assert_eq!(results[1]["value"]["items"][index]["value"], single);
            for name in ["active_in_hierarchy", "active_hierarchy_error"] {
                assert_eq!(listed.get(name), single.get(name), "{name}");
            }
        }
        let picked = |index: usize| &results[2]["value"]["items"][index];
        assert_eq!(
            [0, 1, 2, 3, 4].map(|index| picked(index)["value"].clone()),
            [
                json!({"name": "UnityEntry", "active_self": true, "active_in_hierarchy": true}),
                json!({"name": "Root", "active_self": true, "active_in_hierarchy": true}),
                json!({"name": "Off", "active_self": false, "active_in_hierarchy": false}),
                json!({"name": "Child", "active_self": true, "active_in_hierarchy": false}),
                json!({"name": "Stray", "active_self": true}),
            ]
        );
        assert_eq!(picked(4)["missing"][0]["path"], "active_in_hierarchy");
        assert_eq!(
            results[3]["value"],
            json!({reason[0]: "active_hierarchy", reason[1]: true})
        );
    }

    #[test]
    fn a_batch_projects_the_scene_of_game_objects() {
        for offset in [0x88, 0xa0] {
            let fixture = || {
                let mut memory = unity_scene();
                memory.family();
                let scene = memory.family_scene(offset);
                (memory, scene)
            };
            let select = ["name", "scene.name", "scene.loaded"];
            let ops = json!([
                {"id": "all", "op": "unity_gameobjects", "gom": GOM},
                {"op": "unity_gameobject", "addr": "$all.objects[3].object"},
                {"op": "unity_gameobject", "addr": "$all.objects[*].object", "select": select},
                {"op": "unity_gameobjects", "gom": GOM, "select": ["objects[3].scene"]},
            ]);
            let (memory, _) = fixture();
            let (report, _) = unity_batch(&ops, Box::new(memory), no_scene_role());
            assert_eq!(report["succeeded"], 4, "{report:#}");
            let results = &report["results"];
            let scene = json!({
                "handle": -1234,
                "name": "B\u{e4}ttle",
                "path": FAMILY_SCENE_PATH,
                "build_index": 3,
                "loading_state": 2,
                "loaded": true,
            });
            let listed = results[0]["value"]["objects"].as_array().unwrap();
            assert_eq!(listed.len(), 5);
            for (index, listed) in listed.iter().enumerate() {
                assert_eq!(listed["scene"], scene);
                assert_eq!(
                    results[2]["value"]["items"][index]["value"],
                    json!({"name": listed["name"], select[1]: "B\u{e4}ttle", select[2]: true})
                );
            }
            assert_eq!(results[1]["value"]["scene"], scene);
            assert_eq!(results[3]["value"], json!({"objects[3].scene": scene}));

            // Without its name, the scene still has its handle and its state.
            let (mut memory, at) = fixture();
            memory.put(at + 0x38 + 0x1f, &[0x3f]);
            let reason = ["stage", "handle", "loaded"].map(|name| format!("scene_error.{name}"));
            let ops = json!([
                {"id": "all", "op": "unity_gameobjects", "gom": GOM},
                {"op": "unity_gameobject", "addr": "$all.objects[3].object", "select": reason},
            ]);
            let (report, _) = unity_batch(&ops, Box::new(memory), no_scene_role());
            assert_eq!(
                report["results"][1]["value"],
                json!({&reason[0]: "scene_name", &reason[1]: -1234, &reason[2]: true})
            );
        }
    }

    #[test]
    fn a_batch_goes_from_a_scene_to_components_to_fields() {
        for count in [1, 256] {
            let ops = json!([
                {"id": "all", "op": "unity_gameobjects", "module": "UnityPlayer.dll", "rva": GOM_RVA, "limit": count, "select": ["ok"]},
                {"id": "go", "op": "unity_gameobject", "addr": "$all.objects[*].object", "select": ["name"]},
                {"op": "unity_gameobject", "addr": "$all.objects[*].object"},
                {"op": "unity_managed", "addr": "$go.items[*].value.components[1].managed", "select": ["type.name", "fields[0].value"]},
                {"op": "unity_managed", "addr": "$all.objects[*].components[1].managed"},
            ]);
            // This also asserts that the target is opened once.
            let (report, loaded) =
                unity_batch(&ops, Box::new(object_crowd(count)), Ok(scene_role()));
            assert_eq!((loaded, &report["succeeded"]), (0, &json!(5)));
            let results = &report["results"];
            assert_eq!(results[0]["value"], json!({"ok": true}));
            for index in 1..5 {
                assert_eq!(results[index]["references"][0]["count"], count);
                let value = &results[index]["value"];
                assert_eq!(value["succeeded"], count, "{index}");
                assert_eq!(value["items"].as_array().unwrap().len(), count as usize);
            }
            let memory = object_crowd(count);
            for index in 0..count as usize {
                let value = |op: usize| &results[op]["value"]["items"][index]["value"];
                let object = value(2);
                assert_eq!(object["name"], format!("Unit_{index}"));
                let single = inspect_game_object(&memory, address_of(&object["object"]));
                assert_eq!(object, &single);
                assert_eq!(value(1), &json!({"name": object["name"]}));
                assert_eq!(
                    value(3),
                    &json!({"type.name": "Soldier", "fields[0].value": index + 100})
                );
                let managed = address_of(&object["components"][1]["managed"]);
                assert_eq!(value(4), &inspect_managed_object(&memory, managed));
            }
        }

        let ops = json!([
            {"id": "list", "op": "modules", "select": ["count"]},
            {"op": "unity_gameobject", "addr": "$list.modules[*].base"},
        ]);
        // That root panics if it is read.
        let (report, _) = unity_batch(&ops, Box::new(ManyModules(257)), no_scene_role());
        let refused = &report["results"][1];
        assert_failed_result(refused);
        assert_eq!(refused["code"], "TooManyItems");
        assert!(refused.get("value").is_none());
    }

    #[test]
    fn a_bad_game_object_or_component_fails_alone() {
        let mut memory = object_crowd(1);
        let gom = GameObjectQuery {
            manager: GameObjectManager::At(GOM),
            lists: &GAME_OBJECT_LISTS,
            name: None,
            limit: 1,
            max_nodes: 16,
        };
        let listed = inspect_game_objects(&memory, &gom).unwrap();
        let listed = &listed["objects"][0];
        let object = address_of(&listed["object"]);
        let array = address_of(&listed["component_array"]);
        // After the bare and the good component: a handle with null, one with a number that is no
        // address, and a handle that cannot be read.
        let extra = memory.allocate(0x180);
        for (index, handle) in [(0, extra + 0x140), (1, extra + 0x148), (2, UNREADABLE)] {
            let native = extra + index * 0x40;
            memory.pointer(array + (index + 2) * 0x10 + 8, native);
            memory.pointer(native + 0x18, handle);
        }
        memory.pointer(extra + 0x148, 0x10);
        memory.put(object + 0x30, &5u32.to_le_bytes());
        let table = memory.allocate(0x40);
        for (index, word) in [object, 0, UNREADABLE, NATIVE, object]
            .into_iter()
            .enumerate()
        {
            memory.pointer(table + index as u64 * 8, word);
        }
        let single = |address| inspect_game_object(&memory, address);
        let (good, native) = (single(object), single(NATIVE));
        let unreadable = single(UNREADABLE);
        let components = &good["components"];
        assert_eq!(components.as_array().unwrap().len(), 5, "{good:#}");
        let soldier = inspect_managed_object(&memory, address_of(&components[1]["managed"]));

        let layout = "a=0:ptr,b=8:ptr,c=0x10:ptr,d=0x18:ptr,e=0x20:ptr";
        let ops = json!([
            {"id": "s", "op": "struct", "addr": table, "layout": layout},
            {"id": "each", "op": "unity_gameobject", "addr": "$s.fields[*].value", "select": ["name"]},
            {"op": "unity_gameobject", "addr": "$s.fields[*].value"},
            {"op": "unity_gameobject", "addr": "$s.fields[1].value"},
            {"id": "go", "op": "unity_gameobject", "addr": object},
            {"op": "unity_managed", "addr": "$go.components[*].managed"},
            // Native addresses are taken as they are, and have no class.
            {"op": "unity_managed", "addr": "$go.components[*].native", "select": ["ok"]},
            {"op": "unity_managed", "addr": "$each.items[*].value.components[1].managed"},
        ]);
        let (report, _) = unity_batch(&ops, Box::new(memory), no_scene_role());
        assert_eq!(
            (&report["succeeded"], &report["failed"]),
            (&json!(7), &json!(1)),
            "{report:#}"
        );
        let results = &report["results"];
        let items = |op: usize| &results[op]["value"]["items"];
        for (index, expected) in [(0, &good), (2, &unreadable), (3, &native), (4, &good)] {
            assert_eq!(&items(2)[index]["value"], expected, "{index}");
        }
        for bad in [&items(1)[1], &items(2)[1], &results[3]] {
            assert_failed_result(bad);
            assert_eq!(bad["code"], "BadReference", "{bad}");
        }
        assert_eq!(items(1)[2]["missing"][0]["path"], "name");

        assert_eq!(results[4]["value"], good);
        assert_eq!(items(5)[1]["value"], soldier);
        for index in [0, 2, 3, 4] {
            assert_failed_result(&items(5)[index]);
            assert_eq!(items(5)[index]["code"], "BadReference");
        }
        for index in 0..5 {
            assert_eq!(items(6)[index]["value"], json!({"ok": false}));
        }
        for index in [0, 4] {
            assert_eq!(items(7)[index]["value"], soldier);
        }
        for index in [1, 2, 3] {
            assert_eq!(items(7)[index]["code"], "BadReference");
        }
    }

    #[test]
    fn bad_game_object_references_do_not_open_the_target() {
        for (op, why) in [
            (
                json!({"op": "unity_gameobject", "addr": "$all.components[*].native"}),
                "has lists only in objects, lists",
            ),
            (
                json!({"op": "unity_managed", "addr": "$go.objects[*].managed"}),
                "has lists only in components",
            ),
            (
                json!({"op": "unity_managed", "addr": "$each.components[*].managed"}),
                "has lists only in items",
            ),
            (
                json!({"op": "unity_managed", "addr": "$all.objects[*].components[*].managed"}),
                "more than one index [*]",
            ),
            (
                json!({"op": "unity_gameobjects", "gom": "$all.objects[*].object"}),
                "`unity_gameobject`",
            ),
            (
                json!({"op": "unity_gameobjects", "gom": "$all.gom", "limit": 257}),
                "limit 257",
            ),
            (
                json!({"op": "unity_gameobjects", "gom": "$all.gom", "rva": 8}),
                "ambiguous",
            ),
            (
                json!({"op": "unity_gameobjects", "gom": 1, "lists": ["$all.gom"]}),
                "",
            ),
        ] {
            let ops = json!([
                {"id": "all", "op": "unity_gameobjects", "gom": GOM},
                {"id": "go", "op": "unity_gameobject", "addr": "$all.objects[0].object"},
                {"id": "each", "op": "unity_gameobject", "addr": "$all.objects[*].object"},
                op,
            ])
            .to_string();
            let failure =
                batch_report(&ops, || panic!("opened for {ops}"), || None, no_scene).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{ops}");
            let message = &failure.message;
            assert!(message.starts_with("batch operation 3: "), "{message}");
            assert!(message.contains(why), "{ops}: {message}");
        }
    }

    #[test]
    fn managed_operations_do_not_share_a_class_index() {
        // Each has an enum that is looked up by its handle, that of `Broken` without success.
        // `Plain` needs no lookup.
        let mut memory = unity_scene();
        let base = memory.class("System", "Object", 0);
        let value = memory.class("System", "ValueType", base);
        let parent = memory.class("System", "Enum", value);
        let metadata = memory.metadata(600);
        memory.load(&metadata, 0, base, 0x1c << 16);
        let mut objects = Vec::new();
        for (slot, name, mode) in [
            (1, "First", "FirstMode"),
            (3, "Broken", "BrokenMode"),
            (5, "Second", "SecondMode"),
        ] {
            let owner = memory.class("Game", name, base);
            let class = memory.class("Game", mode, parent);
            memory.load(&metadata, slot, owner, CLASS);
            let handle = memory.load(&metadata, slot + 1, class, VALUE);
            memory.fields(class, &[("value__", 0x10, INT, 0)]);
            memory.fields(owner, &[("mode", 0x10, VALUE, handle)]);
            if name == "Broken" {
                memory.pointer(class + 0x78, 0);
            }
            let object = memory.instance(owner);
            memory.put(object + 0x10, &[slot as u8]);
            objects.push(object);
        }
        let plain = memory.class("Game", "Plain", base);
        memory.fields(plain, &[("mode", 0x10, INT, 0)]);
        objects.push(memory.instance(plain));

        let alone: Vec<Value> = objects
            .iter()
            .map(|object| inspect_managed_object(&memory, *object))
            .collect();
        let enum_name = |report: &Value| report["fields"][0]["value"]["enum_type"]["name"].clone();
        assert_eq!(enum_name(&alone[0]), "FirstMode", "{:#}", alone[0]);
        assert_eq!(enum_name(&alone[2]), "SecondMode", "{:#}", alone[2]);
        let state = &alone[1]["fields"][0]["value_state"];
        assert_eq!(state, "value_type_unresolved");
        assert!(alone[1]["class_index"]["errors"].is_array());
        assert!(alone[2]["class_index"].is_object());
        assert!(alone[2]["class_index"].get("errors").is_none());
        assert!(alone[3].get("class_index").is_none());

        // In any order and however often, each is reported as if it was the only one.
        let order = [1, 0, 3, 2, 1, 2, 0, 3];
        let table = memory.allocate(order.len() * 8);
        let mut layout = Vec::new();
        for (at, index) in order.into_iter().enumerate() {
            memory.pointer(table + at as u64 * 8, objects[index]);
            layout.push(format!("f{at}={}:ptr", at * 8));
        }
        let mut ops = vec![
            json!({"id": "s", "op": "struct", "addr": table, "layout": layout.join(",")}),
            json!({"op": "unity_managed", "addr": "$s.fields[*].value"}),
        ];
        ops.extend(order.map(|index| json!({"op": "unity_managed", "addr": objects[index]})));
        let (report, _) = unity_batch(&json!(ops), Box::new(memory), no_scene_role());
        assert_eq!(report["failed"], 0, "{report:#}");
        let results = &report["results"];
        for (at, index) in order.into_iter().enumerate() {
            let item = &results[1]["value"]["items"][at];
            assert_eq!(item["value"], alone[index], "{at}");
            assert_eq!(results[at + 2]["value"], alone[index], "{at}");
        }
    }

    #[test]
    fn select_keeps_nulls_and_names_what_is_missing() {
        let report = linked(&json!([
            {"id": "s", "op": "struct", "addr": "0x1020", "layout": "n=0:u32,far=0x9000:u32",
             "select": ["fields[0].value", "struct", "nope", "fields[1].value", "fields[2]", "fields[0]", "ok.x"]},
            {"op": "read", "addr": "$s.fields[0].value", "select": ["value"]},
            {"op": "read", "addr": "$s.base_address", "type": "u32", "select": ["value", "type"]},
        ]));
        let results = &report["results"];
        let value = results[0]["value"].as_object().unwrap();
        assert_eq!(value.len(), 3, "{report:#}");
        assert_eq!(value["fields[0].value"], 7);
        assert_eq!(value["struct"], Value::Null);
        assert_eq!(value["fields[0]"]["value"], 7);
        let missing = results[0]["missing"].as_array().unwrap();
        for (entry, (path, why)) in missing.iter().zip([
            ("nope", "its value has no `nope`"),
            ("fields[1].value", "`fields[1]` failed with ReadFailed"),
            ("fields[2]", "`fields` has 2 items and no [2]"),
            ("ok.x", "`ok` is not an object"),
        ]) {
            assert_eq!(entry["path"], path);
            let message = entry["message"].as_str().unwrap();
            assert!(message.contains(why), "{message}");
        }
        assert_eq!(missing.len(), 4);
        // A failed operation has nothing to select from.
        assert_eq!(results[1]["code"], "ReadFailed");
        assert!(results[1].get("missing").is_none());
        // `base_address` was not selected, but it is still there for a reference.
        assert_eq!(results[2]["value"], json!({"value": 7, "type": "u32"}));
        assert!(results[2].get("missing").is_none());
    }

    /// Words at 0x1000: a pointer to 0x1020, null, -1, and 0x10. At 0x1020: 7, a pointer to
    /// 0x1040, and 1.5 as an f32. At 0x1040: 42, and the text `hi`.
    struct LinkedRoot(Vec<u8>);

    impl LinkedRoot {
        fn new() -> Self {
            let mut bytes = vec![0; 0x60];
            for (at, word) in [
                (0x00, 0x1020),
                (0x10, u64::MAX),
                (0x18, 0x10),
                (0x20, 7),
                (0x28, 0x1040),
                (0x30, 1.5f32.to_bits().into()),
                (0x40, 42),
                (0x48, u64::from_le_bytes(*b"hi\0\0\0\0\0\0")),
            ] {
                bytes[at..at + 8].copy_from_slice(&u64::to_le_bytes(word));
            }
            Self(bytes)
        }
    }

    impl MemoryAccess for LinkedRoot {
        fn info(&self) -> RootInfo {
            FakeRoot(Arc::default()).info()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            Ok(Vec::new())
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            Ok(vec![ModuleInfo {
                name: "fake.dll".into(),
                base: 0x1000,
                size: 0x60,
                path: "no-such-folder/fake.dll".into(),
            }])
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            assert_ne!(addr, 0, "a missing address was made up");
            addr.checked_sub(0x1000)
                .and_then(|at| self.0.get(at as usize..))
                .filter(|rest| !rest.is_empty())
                .map(|rest| rest.iter().take(len).copied().collect())
                .ok_or_else(|| TypedFailure::read_failed(addr, len, "unmapped"))
        }

        fn write(&self, _addr: u64, _bytes: &[u8]) -> WbResult<()> {
            panic!("a read wrote memory");
        }
    }

    fn linked(ops: &Value) -> Value {
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            Ok((7, Box::new(LinkedRoot::new()) as Box<dyn MemoryAccess>))
        };
        let report = batch_report(&ops.to_string(), open, || None, no_scene).unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        let results = report["results"].as_array().unwrap();
        for (index, (result, op)) in results.iter().zip(ops.as_array().unwrap()).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["op"], op["op"]);
            assert_eq!(result.get("id"), op.get("id"));
        }
        report
    }

    /// The word of a `LayoutRoot` that is one more each time it is read, from 9 on. It is the
    /// serial of entity 2.
    const TICKING: u64 = 0x1348;

    /// A Character, a camera and an array of entities in a `LinkedRoot`.
    struct LayoutRoot {
        memory: LinkedRoot,
        ticks: AtomicUsize,
        calls: Arc<Calls>,
    }

    impl LayoutRoot {
        fn new(calls: Arc<Calls>) -> Self {
            let mut bytes = vec![0; 0x400];
            for (at, word) in [
                (0x00, 7),      // The generation.
                (0x08, 0x1020), // The local player.
                (0x10, 0x1200), // The current camera.
                (0x20, 0x1040), // The Character of the player.
                (0x30, 0x1100), // The RootPart of the Humanoid.
                (0x40, 0x1030), // The Humanoid of the Character, its parent, and its rig.
                (0x48, 0x1018),
                (0x50, 15),
                (0x108, 0x1040), // The parent of the RootPart.
                (0x328, 5),      // The serial and the value of entity 1.
                (0x330, 0x1122),
            ] {
                bytes[at..at + 8].copy_from_slice(&u64::to_le_bytes(word));
            }
            for n in 0..16 {
                for (at, first) in [(0x120, 1.0), (0x220, 101.0)] {
                    let number = first + n as f32;
                    bytes[at + n * 4..][..4].copy_from_slice(&number.to_le_bytes());
                }
            }
            Self {
                memory: LinkedRoot(bytes),
                ticks: AtomicUsize::new(9),
                calls,
            }
        }
    }

    impl MemoryAccess for LayoutRoot {
        fn info(&self) -> RootInfo {
            self.memory.info()
        }

        fn regions(&self) -> WbResult<Vec<Region>> {
            self.memory.regions()
        }

        fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
            self.calls.modules.fetch_add(1, Ordering::Relaxed);
            self.memory.modules()
        }

        fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
            self.calls.reads.fetch_add(1, Ordering::Relaxed);
            if addr == TICKING {
                let now = self.ticks.fetch_add(1, Ordering::Relaxed) as u64;
                return Ok(now.to_le_bytes()[..len].to_vec());
            }
            self.memory.read(addr, len)
        }

        fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
            self.memory.write(addr, bytes)
        }
    }

    fn roblox_layout() -> Value {
        json!({
            "module": "fake.dll", "data_model_rva": 0x18, "local_player_rva": 8,
            "current_camera_rva": 0x10, "generation_rva": 0, "character_offset": 0,
            "humanoid_offset": 0, "root_part_offset": 0, "parent_offset": 8,
            "class_offset": 0x10, "cframe_offset": 0x20,
        })
    }

    fn entity_layout() -> Value {
        json!({
            "module": "fake.dll", "array_rva": "0x300", "stride": "0x20", "max_entities": 4,
            "serial_offset": 8, "value_offset": "0x10", "value_len": 8,
        })
    }

    /// Writes `layout` with `changes` to a file, and returns its path.
    fn layout_file(
        dir: &tempfile::TempDir,
        name: &str,
        mut layout: Value,
        changes: &[(&str, Value)],
    ) -> String {
        for (field, value) in changes {
            layout[*field] = value.clone();
        }
        let path = dir.path().join(name);
        std::fs::write(&path, layout.to_string()).unwrap();
        path.to_str().unwrap().into()
    }

    #[test]
    fn batch_layout_operations_share_one_target_and_fail_alone() {
        let dir = tempfile::tempdir().unwrap();
        let roblox = layout_file(&dir, "roblox.json", roblox_layout(), &[]);
        let ticking = [("generation_rva", json!(TICKING - 0x1000))];
        let stale = layout_file(&dir, "stale.json", roblox_layout(), &ticking);
        let missing = [("module", json!("missing.dll"))];
        let no_game = layout_file(&dir, "no_game.json", roblox_layout(), &missing);
        let entities = layout_file(&dir, "entities.json", entity_layout(), &[]);
        let no_array = layout_file(&dir, "no_array.json", entity_layout(), &missing);
        let ops = json!([
            {"id": "camera", "op": "roblox_camera", "layout": roblox},
            {"op": "indexed_entity", "layout": entities, "index": 1, "serial": 4},
            {"op": "indexed_entity", "layout": entities, "index": 2, "serial": 9},
            {"op": "indexed_entity", "layout": entities, "index": 1, "serial": 5},
            {"op": "indexed_entity", "layout": no_array, "index": 1, "serial": 5},
            {"op": "roblox_character", "layout": stale},
            {"op": "roblox_camera", "layout": stale},
            {"op": "roblox_character", "layout": no_game},
            {"op": "roblox_character", "layout": roblox, "select": ["rig", "matrix[15]"]},
            {"op": "struct", "addr": "$camera.address", "layout": "x=0x20:f32"},
            {"op": "roblox_character", "layout": roblox},
        ]);
        let calls = Arc::new(Calls::default());
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            Ok((
                7,
                Box::new(LayoutRoot::new(calls.clone())) as Box<dyn MemoryAccess>,
            ))
        };
        let report = batch_report(&ops.to_string(), open, || None, no_scene).unwrap();

        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(calls.modules.load(Ordering::Relaxed), 1);
        assert_eq!(report["succeeded"], 5, "{report:#}");
        assert_eq!(report["failed"], 6);
        let results = report["results"].as_array().unwrap();
        assert_eq!(results.len(), 11);
        for (index, (result, op)) in results.iter().zip(ops.as_array().unwrap()).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["op"], op["op"]);
        }
        for (index, code) in [
            (1, "StaleSerial"),
            (2, "TornRead"),
            (4, "ModuleNotFound"),
            (5, "RobloxStaleGeneration"),
            (6, "RobloxStaleGeneration"),
            (7, "ModuleNotFound"),
        ] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], code, "{}", results[index]);
            assert!(results[index].get("value").is_none());
        }

        // The values are what the single commands report as their `result`.
        let root = LayoutRoot::new(Arc::default());
        let layout = RobloxLayout::parse(&roblox_layout().to_string()).unwrap();
        let camera = json!(read_roblox_camera(&root, &layout).unwrap());
        let character = json!(read_roblox_character(&root, &layout).unwrap());
        let layout = IndexedLayout::parse(&entity_layout().to_string()).unwrap();
        let entity = json!(resolve_indexed(&root, &layout, 1, 5).unwrap());
        assert_eq!(results[0]["value"], camera);
        assert_eq!(camera["address"], 0x1200);
        assert_eq!(results[3]["value"], entity);
        assert_eq!(entity["bytes"], "2211000000000000");
        assert_eq!(
            results[8]["value"],
            json!({"rig": "R15", "matrix[15]": 16.0})
        );
        assert_eq!(results[9]["value"]["fields"][0]["value"], 101.0);
        assert_eq!(results[10]["value"], character);
    }

    #[test]
    fn batch_layouts_are_checked_before_the_target_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let roblox = layout_file(&dir, "roblox.json", roblox_layout(), &[]);
        let unnamed = [("module", json!(" "))];
        let bad_roblox = layout_file(&dir, "bad_roblox.json", roblox_layout(), &unnamed);
        let entities = layout_file(&dir, "entities.json", entity_layout(), &[]);
        let outside = [("serial_offset", json!(29))];
        let bad_entities = layout_file(&dir, "bad_entities.json", entity_layout(), &outside);
        let absent = dir.path().join("absent.json");
        let mut cases = vec![
            json!({"op": "indexed_entity", "layout": absent, "index": 1, "serial": 5}),
            json!({"op": "indexed_entity", "layout": bad_entities, "index": 1, "serial": 5}),
            json!({"op": "indexed_entity", "index": 1, "serial": 5}),
            json!({"op": "indexed_entity", "layout": entities, "serial": 5}),
            json!({"op": "indexed_entity", "layout": entities, "index": 1}),
            json!({"op": "indexed_entity", "layout": entities, "index": -1, "serial": 5}),
            json!({"op": "indexed_entity", "layout": entities, "index": 4, "serial": 5}),
            json!({"op": "indexed_entity", "layout": entities, "index": 1, "serial": 0}),
            json!({"op": "indexed_entity", "layout": entities, "index": 1, "serial": 5, "x": 1}),
        ];
        for op in ["roblox_character", "roblox_camera"] {
            cases.extend([
                json!({"op": op}),
                json!({"op": op, "layout": 1}),
                json!({"op": op, "layout": roblox, "pid": 1}),
                json!({"op": op, "layout": absent}),
                json!({"op": op, "layout": bad_roblox}),
            ]);
        }
        for op in cases {
            // A good operation before it does not get the target opened either.
            let ops = json!([{"op": "roblox_camera", "layout": roblox}, op]).to_string();
            let failure =
                batch_report(&ops, || panic!("opened for {ops}"), || None, no_scene).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{ops}");
            let message = &failure.message;
            assert!(message.starts_with("batch operation 1: "), "{message}");
        }
    }

    #[test]
    fn batch_unreal_operations_share_one_target_and_fail_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (memory, game, layout) = unreal_memory::mounted();
        let (expected, ..) = unreal_memory::mounted();
        let parsed = UnrealLayout::parse(&layout.to_string()).unwrap();
        let build = "ab".repeat(32);
        let session = json!({
            "schema": 2,
            "binary_sha256": build,
            "runtime_session": "launch-1",
            "layout": layout,
        });
        let missing = [("module", json!("missing.dll"))];
        let no_game = layout_file(&dir, "no_game.json", layout.clone(), &missing);
        let plain = layout_file(&dir, "plain.json", layout, &[]);
        let pinned = layout_file(&dir, "pinned.json", session, &[]);
        let hero = format!("0x{:x}", game.hero);
        let target = game.hero + unreal_memory::TARGET;
        let ops = json!([
            {"id": "hero", "op": "unreal_object", "layout": plain, "addr": hero, "select": ["name"]},
            {"op": "unreal_refs", "layout": plain, "addr": game.hero, "offset": 1, "limit": 1},
            {"id": "level", "op": "unreal_object", "layout": pinned, "addr": "$hero.outer.address",
             "layout_binary_sha256": build, "layout_runtime_session": "launch-1", "limit": 2},
            {"op": "unreal_object", "layout": plain, "addr": game.hero + 8},
            {"op": "unreal_refs", "layout": no_game, "addr": hero},
            {"id": "target", "op": "read", "addr": target, "type": "ptr"},
            {"op": "unreal_refs", "layout": plain, "addr": {"from": "target", "path": "value"}},
            {"id": "world", "op": "unreal_object", "layout": plain, "addr": "$level.outer.address"},
            {"op": "unreal_object", "layout": plain, "addr": "$world.outer.address"},
            {"op": "unreal_refs", "layout": plain, "addr": "$hero.index"},
            {"op": "modules"},
        ]);
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            // The layouts were read before, also those of operations with a reference.
            for file in [&plain, &pinned, &no_game] {
                std::fs::remove_file(file).unwrap();
            }
            Ok((1234, Box::new(memory) as Box<dyn MemoryAccess>))
        };
        let report = batch_report(&ops.to_string(), open, || None, no_scene).unwrap();

        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(report["succeeded"], 7, "{report:#}");
        assert_eq!(report["failed"], 4);
        let results = report["results"].as_array().unwrap();
        for (index, (result, op)) in results.iter().zip(ops.as_array().unwrap()).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["op"], op["op"]);
        }
        for (index, code) in [
            (3, "UnrealObjectNotFound"),
            (4, "ModuleNotFound"),
            (8, "BadReference"),
            (9, "BadReference"),
        ] {
            assert_failed_result(&results[index]);
            assert_eq!(results[index]["code"], code, "{}", results[index]);
            assert!(results[index].get("value").is_none());
        }

        // The values are what the single commands report as their `result`.
        let page = |offset, limit| UnrealPage::new(offset, limit).unwrap();
        let object = |at, page| json!(inspect_unreal_object(&expected, &parsed, at, page).unwrap());
        let refs = |at, page| json!(unreal_refs(&expected, &parsed, at, page).unwrap());
        assert_eq!(results[0]["value"], json!({"name": "Hero"}));
        assert_eq!(results[1]["value"], refs(game.hero, page(1, 1)));
        assert_eq!(results[1]["value"]["incoming"]["next_offset"], 2);
        assert_eq!(results[2]["value"], object(game.level, page(0, 2)));
        assert_eq!(results[2]["value"]["complete"], false);
        assert_eq!(results[6]["value"], refs(game.rival, page(0, 64)));
        assert_eq!(results[7]["value"], object(game.world, page(0, 64)));
    }

    /// Runs a batch on `memory`. The layout files are gone once the target is open.
    fn unreal_batch(ops: &Value, memory: unreal_memory::UnrealMemory, files: &[&str]) -> Value {
        let opened = AtomicUsize::new(0);
        let open = || {
            opened.fetch_add(1, Ordering::Relaxed);
            for file in files {
                std::fs::remove_file(file).unwrap();
            }
            Ok((1234, Box::new(memory) as Box<dyn MemoryAccess>))
        };
        let report = batch_report(&ops.to_string(), open, || None, no_scene).unwrap();
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        let results = report["results"].as_array().unwrap();
        assert_eq!(results.len(), ops.as_array().unwrap().len());
        for (index, (result, op)) in results.iter().zip(ops.as_array().unwrap()).enumerate() {
            assert_eq!(result["index"], index);
            assert_eq!(result["op"], op["op"]);
            assert_eq!(result.get("id"), op.get("id"));
        }
        report
    }

    /// The flat target with inline names, and the same one with chunks and a name pool.
    fn unreal_forms() -> [(unreal_memory::UnrealMemory, Value); 2] {
        let (flat, _, layout) = unreal_memory::mounted();
        let (mut parts, ..) = unreal_memory::mounted();
        parts.chunk(3);
        parts.pool(32);
        let other = unreal_memory::pooled(unreal_memory::chunked(layout.clone(), 3), 32);
        [(flat, layout), (parts, other)]
    }

    /// The indexes of the objects in the `value` of an `unreal_list`.
    fn listed(result: &Value) -> Vec<u64> {
        let objects = result["value"]["objects"].as_array();
        let objects = objects.unwrap_or_else(|| panic!("no objects: {result:#}"));
        objects
            .iter()
            .map(|object| object["index"].as_u64().unwrap())
            .collect()
    }

    /// The objects are the classes Class, World, Level and Actor, then Arena, Main, Hero and Rivalin.
    #[test]
    fn a_batch_discovers_unreal_objects_and_inspects_them_on_one_target() {
        let (expected, game, layout) = unreal_memory::mounted();
        let parsed = UnrealLayout::parse(&layout.to_string()).unwrap();
        let build = "ab".repeat(32);
        let mut reports = Vec::new();
        for (memory, layout) in unreal_forms() {
            let dir = tempfile::tempdir().unwrap();
            let missing = [("module", json!("missing.dll"))];
            let no_game = layout_file(&dir, "no_game.json", layout.clone(), &missing);
            let plain = layout_file(&dir, "plain.json", layout.clone(), &[]);
            let session = json!({
                "schema": 2,
                "binary_sha256": build,
                "runtime_session": "launch-1",
                "layout": layout,
            });
            let pinned = layout_file(&dir, "pinned.json", session, &[]);
            let ops = json!([
                {"id": "actors", "op": "unreal_list", "layout": plain, "class": "actor",
                 "select": ["objects[0].name"]},
                {"op": "unreal_object", "layout": plain, "addr": "$actors.objects[0].address"},
                {"op": "unreal_object", "layout": pinned, "addr": "$actors.objects[*].address",
                 "layout_binary_sha256": build, "layout_runtime_session": "launch-1", "limit": 2},
                {"id": "broken", "op": "unreal_list", "layout": no_game},
                {"op": "unreal_object", "layout": plain, "addr": "$broken.objects[*].address"},
                {"id": "all", "op": "unreal_list", "layout": pinned,
                 "layout_binary_sha256": build, "layout_runtime_session": "launch-1"},
                {"id": "outers", "op": "unreal_object", "layout": plain,
                 "addr": "$all.objects[*].outer.address", "select": ["name"]},
                {"id": "none", "op": "unreal_list", "layout": plain, "class": "Act"},
                {"op": "unreal_object", "layout": plain, "addr": "$none.objects[*].address"},
                {"op": "unreal_object", "layout": plain, "addr": "$none.objects[0].address"},
                {"op": "unreal_refs", "layout": plain, "addr": "$actors.objects[1].address"},
                {"op": "unreal_object", "layout": no_game, "addr": "$actors.objects[*].address"},
                {"op": "modules"},
            ]);
            let report = unreal_batch(&ops, memory, &[&plain, &pinned, &no_game]);
            assert_eq!(report["succeeded"], 8, "{report:#}");
            let results = &report["results"];
            for (index, code) in [
                (3, "ModuleNotFound"),
                (4, "BadReference"),
                (8, "BadReference"),
                (9, "BadReference"),
                (11, "BatchItemsFailed"),
            ] {
                assert_failed_result(&results[index]);
                assert_eq!(results[index]["code"], code, "{}", results[index]);
            }
            assert_eq!(results[4]["references"][0]["reason"], "source_failed");
            assert_eq!(results[8]["references"][0]["reason"], "empty");
            assert_eq!(results[11]["value"]["items"][1]["code"], "ModuleNotFound");

            // The values are what the single commands report as their `result`.
            let page = |limit| UnrealPage::new(0, limit).unwrap();
            let object =
                |at, page| json!(inspect_unreal_object(&expected, &parsed, at, page).unwrap());
            let everything = UnrealObjectFilter::default();
            let all = list_unreal_objects(&expected, &parsed, page(64), &everything, &|| false);
            assert_eq!(results[0]["value"], json!({"objects[0].name": "Hero"}));
            assert_eq!(results[1]["value"], object(game.hero, page(64)));
            let each = &results[2];
            assert_eq!(each["references"][0]["count"], 2);
            assert_eq!(each["value"]["succeeded"], 2);
            for (index, at) in [game.hero, game.rival].into_iter().enumerate() {
                let item = &each["value"]["items"][index];
                assert_eq!(item["index"], index);
                assert_eq!(item["value"], object(at, page(2)));
            }
            assert_eq!(results[5]["value"], json!(all.unwrap()));
            assert_eq!(listed(&results[7]), [0; 0]);
            let refs = unreal_refs(&expected, &parsed, game.rival, page(64)).unwrap();
            assert_eq!(results[10]["value"], json!(refs));

            // An object without an outer fails alone.
            let outers = &results[6]["value"];
            assert_eq!(
                (&outers["count"], &outers["failed"]),
                (&json!(8), &json!(5))
            );
            assert_eq!(outers["items"][4]["code"], "BadReference");
            for (index, name) in [(5, "Arena"), (6, "Main"), (7, "Main")] {
                assert_eq!(outers["items"][index]["value"], json!({"name": name}));
            }
            reports.push(report);
        }
        assert_eq!(reports[0], reports[1]);
    }

    #[test]
    fn a_batch_filters_and_pages_unreal_objects_also_by_reference() {
        let (_, game, _) = unreal_memory::mounted();
        let hex = |address: u64| format!("0x{address:x}");
        let mut reports = Vec::new();
        for (memory, layout) in unreal_forms() {
            let dir = tempfile::tempdir().unwrap();
            let plain = layout_file(&dir, "plain.json", layout, &[]);
            let none = Value::Null;
            // What the operation has, the indexes it lists, and where the next page starts.
            let lists = [
                (
                    json!({"id": "all"}),
                    &[0, 1, 2, 3, 4, 5, 6, 7][..],
                    none.clone(),
                ),
                (json!({"name": "ER"}), &[6], none.clone()),
                (
                    json!({"id": "actors", "class": "actor"}),
                    &[6, 7],
                    none.clone(),
                ),
                (json!({"package": "arena"}), &[5, 6, 7], none.clone()),
                (json!({"outer": 0}), &[0, 1, 2, 3, 4], none.clone()),
                (json!({"outer": hex(game.level)}), &[6, 7], none.clone()),
                (json!({"address": game.hero}), &[6], none.clone()),
                (json!({"index": "4"}), &[4], none.clone()),
                (json!({"index": 8}), &[], none.clone()),
                (json!({"limit": 3}), &[0, 1, 2], json!(3)),
                (json!({"offset": 3, "limit": 3}), &[3, 4, 5], json!(6)),
                (json!({"class": "Actor", "limit": 1}), &[6], json!(7)),
                (
                    json!({"class": "Actor", "offset": 7, "limit": 1}),
                    &[7],
                    none.clone(),
                ),
                (
                    json!({"outer": "$actors.objects[0].outer.address"}),
                    &[6, 7],
                    none.clone(),
                ),
                (
                    json!({"address": "$actors.objects[1].address"}),
                    &[7],
                    none.clone(),
                ),
                (
                    json!({"index": {"from": "all", "path": "objects[0].index"}}),
                    &[0],
                    none.clone(),
                ),
                // Text beside references stays, and all of them have to fit.
                (
                    json!({
                        "name": "hero", "outer": "$actors.objects[0].outer.address",
                        "address": hex(game.hero), "index": "$actors.objects[0].index",
                    }),
                    &[6],
                    none.clone(),
                ),
                (
                    json!({
                        "address": hex(game.hero), "index": "$actors.objects[1].index",
                    }),
                    &[],
                    none.clone(),
                ),
                // The world has no outer, so these are the objects that have none either.
                (
                    json!({"outer": "$null.value"}),
                    &[0, 1, 2, 3, 4],
                    none.clone(),
                ),
            ];
            let health = game.hero + unreal_memory::HEALTH;
            let mut ops = vec![
                json!({"id": "null", "op": "read", "addr": game.world + 0x18, "type": "ptr"}),
                json!({"id": "large", "op": "read", "addr": health, "type": "u64"}),
            ];
            let first = ops.len();
            let refused = [
                json!({"address": "$null.value"}),
                json!({"address": "$large.value"}),
                json!({"outer": "$large.value"}),
                json!({"index": "$large.value"}),
                json!({"index": "$all.objects[8].index"}),
                json!({"outer": "$all.objects[0].outer.address"}),
            ];
            for fields in lists.iter().map(|list| &list.0).chain(&refused) {
                let mut op = fields.clone();
                op["op"] = json!("unreal_list");
                op["layout"] = json!(plain);
                ops.push(op);
            }
            let report = unreal_batch(&json!(ops), memory, &[&plain]);
            let results = report["results"].as_array().unwrap();
            let (good, bad) = results[first..].split_at(lists.len());
            for ((fields, expected, next), result) in lists.iter().zip(good) {
                assert_eq!(listed(result), *expected, "{fields}");
                assert_eq!(result["value"]["next_offset"], *next, "{fields}");
                assert_eq!(result["value"]["complete"], true, "{fields}");
            }
            for (fields, result) in refused.iter().zip(bad) {
                assert_failed_result(result);
                assert_eq!(result["code"], "BadReference", "{fields}: {result}");
            }
            assert_eq!(report["failed"], refused.len());
            reports.push(report);
        }
        assert_eq!(reports[0], reports[1]);
    }

    #[test]
    fn a_wildcard_takes_256_discovered_objects_and_refuses_more() {
        for (count, code) in [(256, Value::Null), (257, json!("TooManyItems"))] {
            let dir = tempfile::tempdir().unwrap();
            let mut memory = unreal_memory::UnrealMemory::new(0x1_0100, 0x2_0000);
            let game = unreal_memory::game(&mut memory);
            while memory.objects.len() < count {
                let name = format!("Extra{}", memory.objects.len());
                memory.object(&name, game.actor_class, game.level);
            }
            memory.finish(game.world);
            let layout = unreal_memory::layout("game.exe", 0x100);
            let plain = layout_file(&dir, "plain.json", layout, &[]);
            let ops = json!([
                {"id": "list", "op": "unreal_list", "layout": plain, "limit": 1024,
                 "select": ["objects_scanned"]},
                {"op": "unreal_object", "layout": plain, "addr": "$list.objects[*].address",
                 "select": ["index"]},
            ]);
            let report = unreal_batch(&ops, memory, &[&plain]);
            let [list, each] = [&report["results"][0], &report["results"][1]];
            assert_eq!(list["value"], json!({"objects_scanned": count}));
            assert_eq!(each["code"], code, "{each}");
            if code.is_null() {
                assert_eq!(each["value"]["succeeded"], count);
                assert_eq!(each["value"]["items"][255]["value"]["index"], 255);
            } else {
                assert_failed_result(each);
                assert!(each.get("value").is_none());
            }
        }
    }

    #[test]
    fn batch_unreal_lists_are_checked_before_the_target_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let (_, _, layout) = unreal_memory::mounted();
        let build = "ab".repeat(32);
        let session = json!({
            "schema": 2,
            "binary_sha256": build,
            "runtime_session": "launch-1",
            "layout": layout,
        });
        let wrong = [("object", json!({"class": 16, "name": 32, "outer": 16}))];
        let bad = layout_file(&dir, "bad.json", layout.clone(), &wrong);
        let plain = layout_file(&dir, "plain.json", layout, &[]);
        let pinned = layout_file(&dir, "pinned.json", session, &[]);
        let absent = dir.path().join("absent.json");
        let list = |fields: Value| {
            let mut op = json!({"op": "unreal_list", "layout": plain});
            for (name, value) in fields.as_object().unwrap() {
                op[name] = value.clone();
            }
            op
        };
        let pins = |layout: &str, build: &str, session: &str| {
            list(json!({
                "layout": layout, "layout_binary_sha256": build, "layout_runtime_session": session,
            }))
        };
        let other = "cd".repeat(32);
        let good = json!([list(json!({})), pins(&pinned, &build, "launch-1")]);
        assert_eq!(parse_batch(&good.to_string()).unwrap().len(), 2);

        let object = |addr: &str| json!({"op": "unreal_object", "layout": plain, "addr": addr});
        for (op, why) in [
            (json!({"op": "unreal_list"}), "layout"),
            (list(json!({"layout": absent})), "could not read"),
            (list(json!({"layout": bad})), "overlaps"),
            (list(json!({"layout": pinned})), "not valid"),
            (list(json!({"layout_binary_sha256": build})), "only one of"),
            (
                list(json!({"layout_runtime_session": "launch-1"})),
                "only one of",
            ),
            (pins(&pinned, &other, "launch-1"), "not for this build"),
            (
                pins(&pinned, &build, "launch-2"),
                "not for this runtime session",
            ),
            (pins(&plain, &build, "launch-1"), "not for this build"),
            (list(json!({"limit": 0})), "limit of 0"),
            (list(json!({"limit": 1025})), "limit of 1025"),
            (list(json!({"limit": "$first.count"})), "invalid type"),
            (list(json!({"offset": -1})), "invalid value"),
            (list(json!({"name": 1})), "invalid type"),
            (list(json!({"class": 1})), "invalid type"),
            (list(json!({"package": 1})), "invalid type"),
            (list(json!({"outer": "zz"})), "zz"),
            (list(json!({"outer": "0x20004"})), "aligned"),
            (list(json!({"address": "zz"})), "zz"),
            (list(json!({"address": 0})), "aligned"),
            (list(json!({"address": 0x20004})), "aligned"),
            (list(json!({"index": "zz"})), "zz"),
            (list(json!({"index": -1})), ""),
            (list(json!({"index": 1_u64 << 32})), "too large"),
            (list(json!({"addr": 0x20000})), "unknown field"),
            (list(json!({"pid": 1})), "unknown field"),
            (
                list(json!({"outer": "$nope.value"})),
                "no operation has the id",
            ),
            (list(json!({"index": "$later.count"})), "runs later"),
            (
                list(json!({"address": "$first.modules[*].base"})),
                "which only",
            ),
            // What is wrong beside a good reference.
            (
                list(json!({"outer": "$first.modules[0].base", "limit": 0})),
                "limit of 0",
            ),
            (
                list(json!({"index": "$first.count", "address": 4})),
                "aligned",
            ),
            (
                list(json!({"index": "$first.count", "layout": bad})),
                "overlaps",
            ),
            (
                object("$list.names[*].address"),
                "has lists only in objects, gaps",
            ),
            (object("$list.objects[*].x[*]"), "more than one index [*]"),
            (
                json!({"op": "unreal_refs", "layout": plain, "addr": "$list.objects[*].address"}),
                "which only",
            ),
        ] {
            let ops = json!([
                {"id": "first", "op": "modules"},
                {"id": "list", "op": "unreal_list", "layout": plain},
                op,
                {"id": "later", "op": "modules"},
            ])
            .to_string();
            let failure =
                batch_report(&ops, || panic!("opened for {ops}"), || None, no_scene).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{ops}");
            let message = &failure.message;
            assert!(message.starts_with("batch operation 2: "), "{message}");
            assert!(message.contains(why), "{ops}: {message}");
        }
    }

    #[test]
    fn batch_unreal_arguments_are_checked_before_the_target_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let (_, _, layout) = unreal_memory::mounted();
        let build = "ab".repeat(32);
        let session = json!({
            "schema": 2,
            "binary_sha256": build,
            "runtime_session": "launch-1",
            "layout": layout,
        });
        let wrong = [("object", json!({"class": 16, "name": 32, "outer": 16}))];
        let bad = layout_file(&dir, "bad.json", layout.clone(), &wrong);
        let plain = layout_file(&dir, "plain.json", layout, &[]);
        let pinned = layout_file(&dir, "pinned.json", session, &[]);
        let absent = dir.path().join("absent.json");
        for op in ["unreal_object", "unreal_refs"] {
            let good = json!({"op": op, "layout": plain, "addr": "0x20000"});
            let pins = json!({
                "op": op, "layout": pinned, "addr": "0x20000",
                "layout_binary_sha256": build, "layout_runtime_session": "launch-1",
            });
            let defaults = parse_batch(&json!([good, pins]).to_string()).unwrap();
            for planned in &defaults {
                let (BatchOp::UnrealObject(query) | BatchOp::UnrealRefs(query)) = &planned.op
                else {
                    panic!("{op} is {}", planned.op.name());
                };
                assert_eq!(query.object, 0x20000);
                assert_eq!(planned.op.name(), op);
            }

            // Null takes a field away.
            for (from, field, value, why) in [
                (&good, "layout", Value::Null, "layout"),
                (&good, "layout", json!(absent), "could not read"),
                (&good, "layout", json!(bad), ""),
                (&good, "layout", json!(pinned), ""),
                (&good, "addr", Value::Null, "addr"),
                (&good, "addr", json!("zz"), "zz"),
                (&good, "addr", json!(0), "aligned"),
                (&good, "addr", json!("0x20004"), "aligned"),
                (
                    &good,
                    "addr",
                    json!("$nope.value"),
                    "no operation has the id",
                ),
                (
                    &good,
                    "addr",
                    json!("$first.regions[*].base"),
                    // Only `unreal_object` takes one, but not from that list.
                    match op {
                        "unreal_object" => "has lists only in modules",
                        _ => "has the index [*], which only",
                    },
                ),
                (&good, "offset", json!(-1), "invalid value"),
                (&good, "limit", json!(0), "limit of 0"),
                (&good, "limit", json!(1025), "limit of 1025"),
                (&good, "limit", json!("$first.count"), "invalid type"),
                (&good, "pid", json!(1), "unknown field"),
                (&good, "layout_binary_sha256", json!(build), "only one of"),
                (
                    &good,
                    "layout_runtime_session",
                    json!("launch-1"),
                    "only one of",
                ),
                (&pins, "layout_binary_sha256", Value::Null, "only one of"),
                (&pins, "layout_runtime_session", Value::Null, "only one of"),
                (&pins, "layout_binary_sha256", json!("cd".repeat(32)), ""),
                (&pins, "layout_runtime_session", json!("launch-2"), ""),
                (&pins, "layout", json!(plain), ""),
            ] {
                let mut op = from.clone();
                if value.is_null() {
                    op.as_object_mut().unwrap().remove(field);
                } else {
                    op[field] = value;
                }
                let ops = json!([{"id": "first", "op": "modules"}, op]).to_string();
                let failure = batch_report(&ops, || panic!("opened for {ops}"), || None, no_scene)
                    .unwrap_err();
                assert_eq!(failure.code, "InvalidArgument", "{ops}");
                let message = &failure.message;
                assert!(message.starts_with("batch operation 1: "), "{message}");
                assert!(message.contains(why), "{ops}: {message}");
            }

            // What is wrong beside a good reference.
            let mut op = good.clone();
            op["addr"] = json!("$first.modules[0].base");
            op["layout"] = json!(bad);
            let ops = json!([{"id": "first", "op": "modules"}, op]).to_string();
            let failure = batch_report(&ops, || panic!("opened"), || None, no_scene).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument");
        }
    }

    #[test]
    fn later_operations_take_numbers_from_earlier_ones() {
        let report = linked(&json!([
            {"id": "root", "op": "read", "addr": "0x1000", "type": "ptr"},
            {"id": "obj", "op": "struct", "addr": "$root.value", "layout": "n=0:u32,next=8:ptr"},
            {"op": "read", "addr": "$obj.fields[1].value"},
            {"op": "struct", "ptr": {"from": "obj", "path": "fields[1].value"}, "layout": "n=0:u32"},
            {"id": "path", "op": "ptr", "base": "0x1000", "offsets": ["0x8", 0], "type": "u32"},
            {"op": "read", "addr": "$path.steps[1].pointer"},
            {"op": "read", "addr": "$path.address"},
            {"op": "ptr", "base": "$obj.base_address", "type": "u32"},
            {"id": "list", "op": "modules"},
            {"id": "size", "op": "read", "addr": "0x1018"},
            {"op": "ptr", "base": "$list.modules[0].base", "offsets": ["$size.value"], "type": "f32"},
            {"op": "read", "module": "fake.dll", "rva": "$size.value", "type": "bytes", "len": "$size.value"},
        ]));
        assert_eq!(report["succeeded"], 12, "{report:#}");
        let value = |index: usize| &report["results"][index]["value"];
        assert_eq!(value(1)["base_address"], "0x1020");
        assert_eq!(value(1)["fields"][0]["value"], 7);
        assert_eq!(value(2)["value"], 42);
        assert_eq!(value(3)["fields"][0]["value"], 42);
        assert_eq!(value(5)["value"], 42);
        assert_eq!(value(6)["value"], 42);
        assert_eq!(value(7)["value"], 7);
        assert_eq!(value(10)["value"], 1.5);
        assert_eq!(value(11)["address"], "0x1010");
        assert_eq!(value(11)["bytes"], 16);

        let results = &report["results"];
        assert!(results[0].get("references").is_none());
        assert_eq!(
            results[3]["references"],
            json!([{"at": "ptr", "from": "obj", "from_index": 1, "path": "fields[1].value", "resolved": "0x1040"}])
        );
        assert_eq!(results[10]["references"][1]["at"], "offsets[0]");
        assert_eq!(results[11]["references"].as_array().unwrap().len(), 2);

        // The same operations with the numbers written out.
        let plain = linked(&json!([
            {"op": "struct", "addr": "0x1020", "layout": "n=0:u32,next=8:ptr"},
            {"op": "ptr", "base": "0x1000", "offsets": ["0x10"], "type": "f32"},
        ]));
        assert_eq!(&plain["results"][0]["value"], value(1));
        assert_eq!(plain["results"][1]["value"]["steps"], value(10)["steps"]);
    }

    #[test]
    fn a_reference_without_a_number_fails_only_what_depends_on_it() {
        let cases = [
            ("$gone.value", "source_failed"),
            ("$root.nope", "missing"),
            ("$root.value.x", "missing"),
            ("$root.region[0]", "missing"),
            ("$obj.fields[9].value", "missing"),
            ("$obj.fields[2].value", "missing"),
            ("$obj.struct", "null"),
            ("$obj.fields", "wrong_type"),
            ("$obj.fields[0]", "wrong_type"),
            ("$obj.ok", "wrong_type"),
            ("$obj.fields[1].value", "wrong_type"),
            ("$negative.value", "wrong_type"),
            ("$text.value", "wrong_type"),
            ("$zero.value", "null_pointer"),
        ];
        let sources = json!([
            {"id": "gone", "op": "read", "addr": "0x9000"},
            {"id": "root", "op": "read", "addr": "0x1000", "type": "ptr"},
            {"id": "obj", "op": "struct", "addr": "$root.value", "layout": "n=0:u32,f=0x10:f32,far=0x9000:u32"},
            {"id": "negative", "op": "read", "addr": "0x1010", "type": "i64"},
            {"id": "text", "op": "read", "addr": "0x1048", "type": "cstr"},
            {"id": "zero", "op": "read", "addr": "0x1008", "type": "ptr"},
        ]);
        let mut ops = sources.as_array().unwrap().clone();
        let first = ops.len();
        for (reference, _) in cases {
            ops.push(json!({"id": format!("op{}", ops.len()), "op": "read", "addr": reference}));
        }
        // A chain passes the failure on, and what does not depend on it still runs.
        ops.push(json!({"op": "ptr", "base": format!("$op{first}.value")}));
        ops.push(json!({"op": "struct", "ptr": "$zero.value", "layout": "n=0:u32"}));
        ops.push(json!({"op": "read", "addr": "0x1000", "len": "$zero.value"}));
        ops.push(json!({"op": "read", "module": "fake.dll", "rva": "$zero.value", "type": "ptr"}));
        ops.push(json!({"op": "read", "addr": "0x1040"}));
        let report = linked(&ops.into());
        assert_eq!(report["ok"], true);
        assert_eq!(report["succeeded"], 7, "{report:#}");
        let results = report["results"].as_array().unwrap();
        let reasons = cases.iter().map(|(_, reason)| *reason);
        let after = ["source_failed", "null_pointer"];
        for (result, reason) in results[first..].iter().zip(reasons.chain(after)) {
            assert_failed_result(result);
            assert_eq!(result["code"], "BadReference", "{result}");
            assert_eq!(result["references"][0]["reason"], reason, "{result}");
            assert!(result["references"][0].get("resolved").is_none());
            assert!(result.get("value").is_none());
        }
        let message = |index: usize| results[first + index]["message"].as_str().unwrap();
        assert!(message(0).contains("ReadFailed"), "{}", message(0));
        assert!(message(5).contains("`fields[2]` failed with ReadFailed"));
        let end = results.len();
        // The number is there, but no length can be zero.
        assert_eq!(results[end - 3]["code"], "BadReference");
        assert_eq!(results[end - 3]["references"][0]["resolved"], "0x0");
        // Zero is an offset like any other.
        assert_eq!(results[end - 2]["value"]["value"], 0x1020);
        assert_eq!(results[end - 1]["value"]["value"], 42);
    }

    #[test]
    fn a_batch_of_failed_dependents_is_a_failed_batch() {
        let report = linked(&json!([
            {"id": "a", "op": "read", "addr": "0x9000"},
            {"id": "b", "op": "struct", "addr": "$a.value", "layout": "n=0:u32"},
            {"op": "ptr", "base": "$b.fields[0].value"},
        ]));
        assert_failed_result(&report);
        assert_eq!(report["code"], "BatchReadFailed");
        assert_eq!(report["failed"], 3);
        assert_eq!(report["results"][0]["code"], "ReadFailed");
        for index in [1, 2] {
            assert_eq!(report["results"][index]["code"], "BadReference");
        }
    }

    #[test]
    fn a_bad_id_or_reference_does_not_open_the_target() {
        let first = json!({"id": "a", "op": "read", "addr": 1});
        let read = |addr: Value| json!({"id": "b", "op": "read", "addr": addr});
        let long = format!("$a.{}", "x".repeat(300));
        let deep = format!("$a.x{}", "[0]".repeat(16));
        for (op, why) in [
            (json!({"id": "a", "op": "modules"}), "already"),
            (json!({"id": "", "op": "modules"}), "id "),
            (json!({"id": "1a", "op": "modules"}), "id "),
            (json!({"id": "a.b", "op": "modules"}), "id "),
            (json!({"id": 1, "op": "modules"}), "id "),
            (json!({"id": null, "op": "modules"}), "id "),
            (json!({"id": "a".repeat(33), "op": "modules"}), "id "),
            (read(json!("$nope.value")), "no operation has the id"),
            (read(json!("$b.value")), "its own"),
            (read(json!("$c.value")), "runs later"),
            (read(json!({"from": "c", "path": "value"})), "runs later"),
            (read(json!("$a")), "not a reference"),
            (read(json!("$a[0]")), "not a reference"),
            (read(json!("$a.")), "path"),
            (read(json!("$a.x..y")), "path"),
            (read(json!("$a.x[")), "index"),
            (read(json!("$a.x[]")), "index"),
            (read(json!("$a.x[*]")), "index"),
            (read(json!("$a.x[-1]")), "index"),
            (read(json!("$a.x[0]y")), "index"),
            (read(json!("$a.value+0x8")), "path"),
            (read(json!(long)), "longer"),
            (read(json!(deep)), "parts"),
            (read(json!({"from": "a"})), "not a reference"),
            (read(json!({"from": "a", "path": 1})), "not a reference"),
            (
                read(json!({"from": "a", "path": "value", "x": 1})),
                "not a reference",
            ),
            // What is wrong beside a good reference.
            (
                json!({"op": "read", "addr": "$a.value", "type": "nope"}),
                "nope",
            ),
            (
                json!({"op": "read", "addr": "$a.value", "len": 0}),
                "length",
            ),
            (
                json!({"op": "read", "addr": "$a.value", "rva": 1}),
                "ambiguous",
            ),
            (
                json!({"op": "read", "addr": "$a.value", "x": 1}),
                "unknown field",
            ),
            (
                json!({"op": "ptr", "base": "$a.value", "offsets": ["zz"]}),
                "zz",
            ),
            (
                json!({"op": "struct", "addr": "$a.value", "layout": "n"}),
                "",
            ),
            (json!({"op": "struct", "addr": "$a.value"}), "layout"),
            // Where no number goes.
            (json!({"op": "read", "addr": 1, "type": "$a.type"}), ""),
            (
                json!({"op": "read", "module": "$a.module", "rva": 1}),
                "does not take",
            ),
            (
                json!({"op": "modules", "addr": "$a.value"}),
                "unknown field",
            ),
            (
                json!({"op": "unity_object", "addr": "$nope.objects[0].view"}),
                "no operation has the id",
            ),
            (
                json!({"op": "unity_object", "addr": "$c.objects[0].view"}),
                "runs later",
            ),
            (
                json!({"op": "unity_object", "addr": "$a.objects[*].view"}),
                "a `read` operation has no list",
            ),
            (
                json!({"op": "unity_object", "addr": "$a.objects[*].nodes[*].view"}),
                "more than one index [*]",
            ),
            (
                json!({"op": "unity_object", "addr": "$a[*].view"}),
                "no operation has the id",
            ),
            (
                json!({"op": "unity_object", "addr": "$a.objects.*.view"}),
                "path",
            ),
            (
                json!({"op": "unity_object", "addr": "$a.objects[**]"}),
                "index",
            ),
            (
                json!({"op": "unity_object", "addr": "$c.modules[*].base"}),
                "runs later",
            ),
            (
                json!({"op": "ptr", "base": 1, "offsets": ["$a.x[*]"]}),
                "only `addr` of `unity_object`",
            ),
            (json!({"op": "modules", "select": []}), "no paths"),
            (json!({"op": "modules", "select": null}), "not an array"),
            (json!({"op": "modules", "select": "count"}), "not an array"),
            (json!({"op": "modules", "select": [1]}), "not text"),
            (json!({"op": "modules", "select": [""]}), "select[0]"),
            (
                json!({"op": "modules", "select": ["ok", "a..b"]}),
                "select[1]",
            ),
            (json!({"op": "modules", "select": ["$a.b"]}), "select[0]"),
            (json!({"op": "modules", "select": ["a[x]"]}), "index"),
            (
                json!({"op": "modules", "select": ["modules[*].base"]}),
                "index [*]",
            ),
            (
                json!({"op": "modules", "select": ["a[0]", "a[00]"]}),
                "twice",
            ),
            (
                json!({"op": "modules", "select": ["x".repeat(300)]}),
                "longer",
            ),
            (
                json!({"op": "modules", "select": [format!("x{}", "[0]".repeat(16))]}),
                "parts",
            ),
            (
                json!({"op": "modules", "select": vec!["a"; 33]}),
                "33 paths",
            ),
            (
                json!({"op": "unity_object", "addr": "$a.value", "limit": 1}),
                "unknown field",
            ),
            (
                json!({"op": "unity_objects", "limit": "$a.value"}),
                "invalid type",
            ),
        ] {
            let ops = json!([first, op, {"id": "c", "op": "modules"}]).to_string();
            let failure =
                batch_report(&ops, || panic!("opened for {ops}"), || None, no_scene).unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{ops}");
            let message = &failure.message;
            assert!(message.starts_with("batch operation 1: "), "{message}");
            assert!(message.contains(why), "{ops}: {message}");
        }
    }

    #[test]
    fn a_bad_batch_does_not_open_the_target() {
        let refused = |text: &str| {
            let failure = batch_report(text, || panic!("opened for {text}"), || None, no_scene);
            let failure = failure.unwrap_err();
            assert_eq!(failure.code, "InvalidArgument", "{text}");
            failure.message
        };
        for text in ["", "{", "{}", "[]", "[1]", r#"[["modules"]]"#] {
            refused(text);
        }
        for op in [
            json!({}),
            json!({"op": "write", "addr": "0x10", "value": "1"}),
            json!({"op": "snap", "tag": "a"}),
            json!({"op": "Read", "addr": "0x10"}),
            json!({"op": "modules", "pid": 1}),
            json!({"op": "regions", "x": 1}),
            json!({"op": "read"}),
            json!({"op": "read", "addr": "zz"}),
            json!({"op": "read", "addr": -1}),
            json!({"op": "read", "module": "a.dll"}),
            json!({"op": "read", "module": "", "rva": 1}),
            json!({"op": "read", "module": "a.dll", "rva": 1, "addr": 1}),
            json!({"op": "read", "addr": 1, "type": "nope"}),
            json!({"op": "read", "addr": 1, "len": 0}),
            json!({"op": "read", "addr": 1, "len": MAX_ENTRY_LEN + 1}),
            json!({"op": "read", "addr": 1, "value": 1}),
            json!({"op": "ptr"}),
            json!({"op": "ptr", "base": "+0x1"}),
            json!({"op": "ptr", "base": "0x1", "offsets": ["zz"]}),
            json!({"op": "ptr", "base": "0x1", "type": "nope"}),
            json!({"op": "struct", "addr": 1}),
            json!({"op": "struct", "addr": 1, "struct": " "}),
            json!({"op": "struct", "addr": 1, "layout": "a"}),
            json!({"op": "struct", "layout": "a=0:u8"}),
            json!({"op": "struct", "ptr": "0x1", "addr": 1, "layout": "a=0:u8"}),
            json!({"op": "unity_objects", "limit": 0}),
            json!({"op": "unity_objects", "limit": 257}),
            json!({"op": "unity_objects", "limit": -1}),
            json!({"op": "unity_objects", "name": 1}),
            json!({"op": "unity_objects", "addr": 1}),
            json!({"op": "unityobjects"}),
            json!({"op": "unity_object"}),
            json!({"op": "unity_object", "addr": "zz"}),
            json!({"op": "unity_object", "addr": null}),
            json!({"op": "unity_object", "addr": 1, "module": "a.dll"}),
            json!({"op": "unity_gameobjects"}),
            json!({"op": "unity-gameobjects", "gom": 8}),
            json!({"op": "unity_gameobjects", "gom": "zz"}),
            json!({"op": "unity_gameobjects", "module": "a.dll"}),
            json!({"op": "unity_gameobjects", "module": " ", "rva": 8}),
            json!({"op": "unity_gameobjects", "rva": 8}),
            json!({"op": "unity_gameobjects", "gom": 8, "module": "a.dll", "rva": 8}),
            json!({"op": "unity_gameobjects", "gom": 8, "lists": [0]}),
            json!({"op": "unity_gameobjects", "gom": 8, "lists": ["zz"]}),
            json!({"op": "unity_gameobjects", "gom": 8, "lists": vec![8; 17]}),
            json!({"op": "unity_gameobjects", "gom": 8, "limit": 0}),
            json!({"op": "unity_gameobjects", "gom": 8, "limit": 257}),
            json!({"op": "unity_gameobjects", "gom": 8, "max_nodes": 0}),
            json!({"op": "unity_gameobjects", "gom": 8, "max_nodes": 65537}),
            json!({"op": "unity_gameobjects", "gom": 8, "name": 1}),
            json!({"op": "unity_gameobjects", "gom": 8, "addr": 1}),
            json!({"op": "unity_cameras"}),
            json!({"op": "unity-cameras", "gom": 8}),
            json!({"op": "unity_cameras", "gom": "zz"}),
            json!({"op": "unity_cameras", "module": "a.dll"}),
            json!({"op": "unity_cameras", "module": " ", "rva": 8}),
            json!({"op": "unity_cameras", "gom": 8, "module": "a.dll", "rva": 8}),
            json!({"op": "unity_cameras", "gom": 8, "limit": 0}),
            json!({"op": "unity_cameras", "gom": 8, "limit": 257}),
            json!({"op": "unity_cameras", "gom": 8, "lists": [8]}),
            json!({"op": "unity_gameobject"}),
            json!({"op": "unity_gameobject", "addr": "zz"}),
            json!({"op": "unity_gameobject", "addr": null}),
            json!({"op": "unity_gameobject", "addr": 1, "limit": 1}),
            json!({"op": "unity_managed"}),
            json!({"op": "unity-managed", "addr": "0x10000"}),
            json!({"op": "unity_managed", "addr": "zz"}),
            json!({"op": "unity_managed", "addr": ""}),
            json!({"op": "unity_managed", "addr": null}),
            json!({"op": "unity_managed", "addr": 0}),
            json!({"op": "unity_managed", "addr": "0x10"}),
            json!({"op": "unity_managed", "addr": "0x10004"}),
            json!({"op": "unity_managed", "addr": "0x7fffffff0000"}),
            json!({"op": "unity_managed", "addr": "0x10000", "limit": 1}),
        ] {
            // A good operation before it does not get the target opened either.
            let message = refused(&json!([{"op": "modules"}, op]).to_string());
            assert!(message.starts_with("batch operation 1: "), "{message}");
        }

        let many = |count: usize| json!(vec![json!({"op": "modules"}); count]).to_string();
        assert!(refused(&many(MAX_BATCH_OPS + 1)).contains("33"));
        assert_eq!(parse_batch(&many(MAX_BATCH_OPS)).unwrap().len(), 32);
    }

    #[test]
    fn entries_take_a_type_a_location_and_an_optional_length() {
        let ok = |text: &str| {
            let entry = parse_entry(text).unwrap_or_else(|e| panic!("{text}: {}", e.message));
            (entry.ty, entry.address, entry.len)
        };
        assert_eq!(
            ok("u32:my game.exe+0x10"),
            (
                ValueType::U32,
                AddressRef::module_rva("my game.exe", 0x10),
                256
            )
        );
        assert_eq!(
            ok("cstr:0x1000:0x40"),
            (ValueType::CStr, AddressRef::absolute(0x1000), 64)
        );
        let by_path = AddressRef::module_rva("C:\\g\\game.exe", 0x10);
        assert_eq!(ok("u8:C:\\g\\game.exe+0x10").1, by_path);
        assert_eq!(ok("u8:C:\\g\\game.exe+0x10:8").1, by_path);
        for text in [
            "",
            "u32",
            "u32:",
            "nope:0x10",
            "u32:+0x10",
            "u32:game.exe",
            "u32:game.exe+zz",
            "bytes:0x10:",
            "bytes:0x10:zz",
            "bytes:0x10:0",
            "bytes:0x10:0xffffffffffff",
        ] {
            let failure = parse_entry(text).err().unwrap_or_else(|| panic!("{text}"));
            assert_eq!(failure.code, "InvalidArgument", "{text}");
        }
    }
}
