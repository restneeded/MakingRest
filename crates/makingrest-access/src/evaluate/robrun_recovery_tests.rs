//! The lifecycle of ROB RUN's battle: its periodic lookup, and the recovery from an empty roster.
//! The clock is moved by setting the times in the cache back.

use super::*;
use crate::roots::{ModuleInfo, Region, RootInfo};
use makingrest_bindb::visual::Feature;
use makingrest_wbcore::{FactStatus, address::AddressRef};
use std::cell::Cell;

const PLAYER: u64 = 0x1_0000_0000;
const HEAP: u64 = 0x2000_0000;
/// Out of reach of the search around a battle in `HEAP`.
const FAR: u64 = HEAP + 0x4000_0000;
const READ_ONLY: u64 = FAR + 0x100_0000;
const NO_ACCESS: u64 = FAR + 0x200_0000;

/// What UnityEntry leads to, and another battle near it.
const ENTRY_BATTLE: u64 = HEAP + 0x8000;
const NEAR_BATTLE: u64 = HEAP + 0x20000;
const FAR_BATTLE: u64 = FAR + 0x8000;
const MODEL: u64 = HEAP + 0x700;
const BATTLE_CLASS: u64 = HEAP + 0x900;
const LOCAL: u64 = HEAP + 0x1000;
const LOCAL_AT: [f32; 3] = [2.0, 1.0, 20.0];
const CHARACTER_CLASS: u64 = FAR + 0x100;

const CHUNK: usize = 0x10000;
/// The 128 MiB on each side of a battle.
const NEARBY: u64 = 0x1000_0000;

/// Mapped segments, and counts of what is asked of them.
struct Memory {
    segments: Vec<(u64, Vec<u8>)>,
    regions: Vec<Region>,
    lookups: Cell<usize>,
    region_lists: Cell<usize>,
    last_region_list_ms: Cell<u64>,
    searched: Cell<u64>,
}

impl Memory {
    /// UnityEntry leads to an empty battle.
    fn new() -> Self {
        let region = |base, size, protection: &str| Region {
            base,
            size,
            protection: protection.into(),
            state: "commit".into(),
            kind: "private".into(),
        };
        let mut memory = Self {
            segments: vec![
                (PLAYER + ROBRUN_GOM_RVA, vec![0; 8]),
                (HEAP, vec![0; 0x40000]),
                (FAR, vec![0; 0x20000]),
                (READ_ONLY, vec![0; 0x10000]),
                (NO_ACCESS, vec![0; 0x10000]),
            ],
            regions: vec![
                region(READ_ONLY, 0x10000, "r--"),
                region(NO_ACCESS, 0x10000, "---"),
                region(HEAP, 0x40000, "rw-"),
                region(FAR, 0x20000, "rw-"),
            ],
            lookups: Cell::new(0),
            region_lists: Cell::new(0),
            last_region_list_ms: Cell::new(0),
            searched: Cell::new(0),
        };
        let [
            gom,
            node,
            object,
            components,
            component,
            handle,
            entry,
            game,
        ] = [0, 1, 2, 3, 4, 5, 6, 7].map(|index| HEAP + 0x100 + index * 0x80);
        for (address, value) in [
            (PLAYER + ROBRUN_GOM_RVA, gom),
            (gom + 0x18, node),
            (node + 0x10, object),
            (object + 0x20, components),
            (object + 0x50, object + 0x60),
            (components + 8, component),
            (component + 0x18, handle),
            (handle, entry),
            (entry + 0x28, game),
            (game + 0xd0, MODEL),
        ] {
            memory.pointer(address, value);
        }
        memory.put(object + 0x30, &1u32.to_le_bytes());
        memory.put(object + 0x60, b"UnityEntry\0");
        memory.entity(LOCAL, LOCAL_AT);
        memory.battle(ENTRY_BATTLE, &[]);
        memory.enter(ENTRY_BATTLE);
        memory
    }

    fn put(&mut self, address: u64, bytes: &[u8]) {
        let (base, segment) = self
            .segments
            .iter_mut()
            .find(|(base, segment)| (*base..*base + segment.len() as u64).contains(&address))
            .unwrap();
        let at = (address - *base) as usize;
        segment[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn pointer(&mut self, address: u64, value: u64) {
        self.put(address, &value.to_le_bytes());
    }

    fn floats(&mut self, address: u64, values: [f32; 3]) {
        self.put(address, &values.map(f32::to_le_bytes).concat());
    }

    /// Makes UnityEntry lead to `battle`, or to none for 0.
    fn enter(&mut self, battle: u64) {
        self.pointer(MODEL + 0x50, battle);
    }

    fn entity(&mut self, entity: u64, position: [f32; 3]) {
        self.pointer(entity + 0x58, entity + 0x300);
        self.floats(entity + 0x310, position);
    }

    /// A battle with a camera, the local player, and a roster of it and `entities`.
    fn battle(&mut self, battle: u64, entities: &[u64]) {
        let (world, camera, owner) = (battle + 0x600, battle + 0x680, battle + 0x700);
        self.pointer(battle, BATTLE_CLASS);
        self.pointer(battle + 0x60, world);
        self.pointer(world + 0x18, battle + 0x640);
        self.pointer(battle + 0x640 + DICTIONARY_ENTRIES, battle + 0x800);
        self.pointer(battle + 0x360, camera);
        self.floats(camera + ROBRUN_UP, [0.0, 1.0, 0.0]);
        self.floats(camera + ROBRUN_FORWARD, [0.0, 0.0, 1.0]);
        self.floats(camera + ROBRUN_RIGHT, [1.0, 0.0, 0.0]);
        self.pointer(battle + 0x4a0, owner);
        self.pointer(owner + 0x88, owner);
        self.pointer(owner + 0x20, LOCAL);
        self.roster(battle, entities);
    }

    fn roster(&mut self, battle: u64, entities: &[u64]) {
        let mut listed = entities.to_vec();
        if !entities.is_empty() {
            listed.push(LOCAL);
        }
        for (index, entity) in listed.iter().enumerate() {
            let entry = battle + 0x800 + DICTIONARY_FIRST + index as u64 * DICTIONARY_ENTRY_SIZE;
            self.pointer(entry + 16, *entity);
        }
        self.put(
            battle + 0x640 + DICTIONARY_COUNT,
            &(listed.len() as u32).to_le_bytes(),
        );
    }

    /// An entity that only its class tells from the rest of the heap.
    fn character(&mut self, entity: u64, position: [f32; 3]) {
        self.pointer(CHARACTER_CLASS + 0x10, CHARACTER_CLASS + 0x200);
        self.put(CHARACTER_CLASS + 0x200, b"ilb\0");
        self.entity(entity, position);
        self.pointer(entity, CHARACTER_CLASS);
        // One object stands for everything on the way to the name of its role.
        let role = entity + 0x380;
        self.pointer(entity + 0x40, role);
        for (offset, value) in [(0x20, role), (0x18, role), (0x10, 1)] {
            self.pointer(role + offset, value);
        }
    }

    /// The battle lookups, region lists and searched bytes since the last call.
    fn work(&self) -> (usize, usize, u64) {
        (
            self.lookups.take(),
            self.region_lists.take(),
            self.searched.take(),
        )
    }

    /// The bytes of the regions that may be searched.
    fn writable(&self) -> u64 {
        self.regions
            .iter()
            .filter(|region| region.writable())
            .map(|region| region.size)
            .sum()
    }
}

impl MemoryAccess for Memory {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: None,
            writable: false,
            detail: None,
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        self.region_lists.set(self.region_lists.get() + 1);
        // Long enough that the start and the end of a search are different times.
        std::thread::sleep(std::time::Duration::from_millis(5));
        self.last_region_list_ms.set(now_ms());
        Ok(self.regions.clone())
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        self.lookups.set(self.lookups.get() + 1);
        Ok(vec![ModuleInfo {
            name: "UnityPlayer.dll".into(),
            base: PLAYER,
            size: 0x300_0000,
            path: "UnityPlayer.dll".into(),
        }])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        if len == CHUNK {
            // Also when nothing is mapped there, as a real read costs a round trip all the same.
            self.searched.set(self.searched.get() + len as u64);
        }
        let bytes = self
            .segments
            .iter()
            .find_map(|(base, segment)| segment.get(address.checked_sub(*base)? as usize..))
            .filter(|bytes| !bytes.is_empty())
            .ok_or_else(|| TypedFailure::read_failed(address, len, "not mapped"))?;
        Ok(bytes[..len.min(bytes.len())].to_vec())
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

fn visual() -> VisualStatus {
    let ready = |role, location, ty: Option<&str>| ReadyRole {
        role,
        at: String::new(),
        location,
        ty: ty.map(Into::into),
        min: None,
        max: None,
        max_age_ms: None,
        sparse: false,
        source: None,
        status: FactStatus::Confirmed,
        carried_from: None,
    };
    let global = || Location::Address {
        address: AddressRef::absolute(PLAYER),
    };
    VisualStatus {
        status: "READY",
        feature: Feature::Overlay,
        visibility: "READY",
        features: vec![],
        missing: vec![],
        invalid: vec![],
        roles: vec![
            ready("view_matrix", global(), Some(ROBRUN_CAMERA)),
            // Not at an address, so that the views are not looked up and every lookup is one of
            // the battle.
            ready(
                "entity_list",
                Location::Offset { offset: 0 },
                Some(ROBRUN_ENTITIES),
            ),
            ready("list_stride", Location::Stride { stride: 8 }, None),
            ready("local_player", global(), Some(ROBRUN_LOCAL_PLAYER)),
            ready(
                "world_position",
                Location::ComponentPath {
                    offsets: vec![0x58, 0x10],
                },
                Some(BONE_TYPE),
            ),
        ],
    }
}

fn frame(memory: &Memory, cache: &mut SceneEvaluationCache) -> WbResult<SceneFrame> {
    let stamp = FrameStamp {
        sequence: 0,
        timestamp_ms: now_ms(),
    };
    evaluate_scene_at_cached(memory, &visual(), 800, 400, 16, stamp, cache)
}

/// Asserts that a frame has a projected box and head for exactly these entities, and no error.
#[track_caller]
fn assert_streams(memory: &Memory, cache: &mut SceneEvaluationCache, expected: &[(u64, [f32; 3])]) {
    let frame = frame(memory, cache).unwrap();
    assert!(frame.errors.is_empty(), "{:?}", frame.errors);
    let found: Vec<u64> = frame.entities.iter().map(|found| found.entity).collect();
    let wanted: Vec<u64> = expected.iter().map(|(entity, _)| *entity).collect();
    assert_eq!(found, wanted);
    for (found, (_, [x, y, z])) in frame.entities.iter().zip(expected) {
        let bytes = |values: [f32; 3]| values.map(f32::to_le_bytes).concat();
        let head = found.head.as_ref().unwrap();
        assert_eq!(found.world.bytes, bytes([*x, *y, *z]));
        assert_eq!(head.bytes, bytes([*x, *y + 1.75, *z]));
        assert!(found.world_screen.is_some() && found.head_screen.is_some());
    }
}

/// Makes the next lookup of the battle due.
fn expire_battle(cache: &mut SceneEvaluationCache) {
    cache.robrun_battle_refresh_at = now_ms() - 1_000;
}

/// Keeps the battle from being looked up during a slow test.
fn hold_battle(cache: &mut SceneEvaluationCache) {
    cache.robrun_battle_refresh_at = now_ms() + 60_000;
}

const A: (u64, [f32; 3]) = (HEAP + 0x1400, [1.0, 2.0, 30.0]);
const B: (u64, [f32; 3]) = (HEAP + 0x1800, [-2.0, 1.0, 40.0]);
const C: (u64, [f32; 3]) = (FAR + 0x1000, [3.0, -1.0, 50.0]);
const D: (u64, [f32; 3]) = (FAR + 0x1400, [0.0, 0.5, 60.0]);

#[test]
fn the_battle_is_looked_up_at_most_once_a_second() {
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.roster(ENTRY_BATTLE, &[A.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[A]);
    assert_eq!(memory.work(), (1, 0, 0));

    hold_battle(&mut cache);
    for _ in 0..50 {
        assert_streams(&memory, &mut cache, &[A]);
    }
    assert_eq!(memory.work(), (0, 0, 0));

    expire_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[A]);
    assert!(now_ms() - cache.robrun_battle_refresh_at < 1_000);
    // A populated roster is never searched for.
    assert_eq!(memory.work(), (1, 0, 0));
}

#[test]
fn a_new_battle_replaces_everything_cached_of_the_old_one() {
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.entity(B.0, B.1);
    memory.roster(ENTRY_BATTLE, &[A.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[A]);

    memory.battle(NEAR_BATTLE, &[B.0]);
    // The new battle has another local player, which the old one would still stream.
    memory.pointer(NEAR_BATTLE + 0x720, A.0);
    memory.enter(NEAR_BATTLE);
    hold_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[A]);

    expire_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[B, (LOCAL, LOCAL_AT)]);
    assert_eq!(cache.robrun_battle, Some(NEAR_BATTLE));
    assert_eq!(cache.robrun_local, Some(A.0));
    assert!(!cache.world_addresses.contains_key(&A.0));
}

#[test]
fn a_failed_lookup_fails_one_frame_a_second_and_keeps_the_battle() {
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.roster(ENTRY_BATTLE, &[A.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[A]);

    memory.enter(0);
    for _ in 0..2 {
        expire_battle(&mut cache);
        memory.work();
        let error = frame(&memory, &mut cache).unwrap_err();
        assert_eq!(error.code, "PointerUnreadable");
        hold_battle(&mut cache);
        for _ in 0..5 {
            assert_streams(&memory, &mut cache, &[A]);
        }
        assert_eq!(memory.work(), (1, 0, 0));
    }

    memory.enter(ENTRY_BATTLE);
    expire_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[A]);
}

#[test]
fn a_nearby_battle_is_recovered_without_listing_the_regions() {
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.battle(NEAR_BATTLE, &[A.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[A]);
    let (_, lists, searched) = memory.work();
    assert_eq!(lists, 0);
    assert!((1..=NEARBY).contains(&searched), "{searched:#x}");
    assert_eq!(cache.robrun_battle, Some(NEAR_BATTLE));
}

#[test]
fn a_distant_battle_is_recovered_from_the_writable_regions_only() {
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.entity(C.0, C.1);
    memory.battle(READ_ONLY + 0x1000, &[A.0]);
    memory.battle(NO_ACCESS + 0x1000, &[A.0]);
    memory.battle(FAR_BATTLE, &[C.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[C]);
    let (_, lists, searched) = memory.work();
    assert_eq!(lists, 1);
    assert!(
        searched <= NEARBY + CHUNK as u64 + memory.writable(),
        "{searched:#x}"
    );
}

#[test]
fn a_recovered_battle_streams_past_the_next_lookups() {
    let mut memory = Memory::new();
    memory.entity(C.0, C.1);
    memory.battle(FAR_BATTLE, &[C.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[C]);
    memory.work();
    // UnityEntry still leads to the empty battle.
    for _ in 0..3 {
        expire_battle(&mut cache);
        assert_streams(&memory, &mut cache, &[C]);
        assert_eq!(memory.work(), (1, 0, 0));
    }
}

#[test]
fn a_recovered_battle_gives_way_to_the_one_of_unity_entry() {
    // The battle that was empty gets its roster.
    let mut memory = Memory::new();
    memory.entity(A.0, A.1);
    memory.entity(C.0, C.1);
    memory.battle(FAR_BATTLE, &[C.0]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[C]);
    memory.roster(ENTRY_BATTLE, &[A.0]);
    expire_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[A]);
    assert_eq!(cache.robrun_battle, Some(ENTRY_BATTLE));

    // UnityEntry leads to another battle, even one that is still empty.
    memory.roster(ENTRY_BATTLE, &[]);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[C]);
    memory.battle(NEAR_BATTLE, &[]);
    memory.enter(NEAR_BATTLE);
    expire_battle(&mut cache);
    assert_streams(&memory, &mut cache, &[]);
    assert_eq!(cache.robrun_battle, Some(NEAR_BATTLE));
}

#[test]
fn an_empty_roster_is_searched_for_again_only_after_15_seconds() {
    let mut memory = Memory::new();
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[]);
    let (_, lists, searched) = memory.work();
    // For the battle, for the name of the character class, and for the class.
    assert_eq!(lists, 3);
    assert!(
        searched <= NEARBY + CHUNK as u64 + 3 * memory.writable(),
        "{searched:#x}"
    );
    // The time between two searches does not include the first one.
    assert!(cache.robrun_battle_scan_at >= memory.last_region_list_ms.get());

    hold_battle(&mut cache);
    memory.entity(C.0, C.1);
    memory.battle(FAR_BATTLE, &[C.0]);
    for age in [0, 1_000, 10_000] {
        cache.robrun_battle_scan_at = now_ms() - age;
        for _ in 0..5 {
            assert_streams(&memory, &mut cache, &[]);
        }
    }
    assert_eq!(memory.work(), (0, 0, 0));

    cache.robrun_battle_scan_at = now_ms() - 15_000;
    assert_streams(&memory, &mut cache, &[C]);
    assert_eq!(memory.work().1, 1);
}

#[test]
fn heap_characters_stream_between_the_searches() {
    let mut memory = Memory::new();
    memory.character(C.0, C.1);
    memory.character(D.0, D.1);
    // Neither the local character nor one without a role is streamed.
    memory.character(FAR + 0x1800, [1.0; 3]);
    memory.pointer(FAR + 0x1800 + 0x260, 1);
    memory.character(FAR + 0x1c00, [1.0; 3]);
    memory.pointer(FAR + 0x1c00 + 0x390, 0);
    let mut cache = SceneEvaluationCache::default();
    assert_streams(&memory, &mut cache, &[C, D]);
    memory.work();

    for _ in 0..3 {
        expire_battle(&mut cache);
        assert_streams(&memory, &mut cache, &[C, D]);
    }
    let moved = (D.0, [4.0, 1.0, 70.0]);
    memory.entity(D.0, moved.1);
    assert_streams(&memory, &mut cache, &[C, moved]);

    // The memory of a character that is gone can become anything else.
    memory.pointer(C.0, BATTLE_CLASS + 8);
    assert_streams(&memory, &mut cache, &[moved]);
    assert_eq!(memory.work(), (3, 0, 0));

    // The roster is preferred as soon as it has an entity, and does not leave them behind.
    memory.entity(A.0, A.1);
    memory.roster(ENTRY_BATTLE, &[A.0]);
    assert_streams(&memory, &mut cache, &[A]);
    memory.roster(ENTRY_BATTLE, &[]);
    assert_streams(&memory, &mut cache, &[]);
}
