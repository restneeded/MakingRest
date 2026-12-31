use makingrest_access::evaluate::{
    inspect_unity_object, inspect_unity_objects, inspect_unity_transform,
};
use makingrest_access::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_bindb::visual::{Location, ROBRUN_ENTITIES, ReadyRole};
use makingrest_wbcore::{AddressRef, FactStatus, TypedFailure, WbResult};

const BASE: u64 = 0x1000_0000;
const NATIVE: u64 = BASE + 0x200;
const HIERARCHY: u64 = BASE + 0x300;
const TRANSFORMS: u64 = BASE + 0x400;
const PARENTS: u64 = BASE + 0x800;
const POINTERS: u64 = BASE + 0x900;
const OBJECT: u64 = BASE + 0xa00;
const NAME: u64 = BASE + 0xb00;

/// Where UnityPlayer.dll has the pointer to its game object manager.
const GOM_RVA: u64 = 0x2277bb8;
const GOM_POINTER: u64 = BASE + 0x2000;
const GAME: u64 = BASE + 0x2800;
const BATTLE: u64 = BASE + 0x2a00;
const UPDATER: u64 = BASE + 0x2c00;
const DICTIONARY: u64 = BASE + 0x2e00;
const ENTRIES: u64 = BASE + 0x2f00;
const VIEW: u64 = BASE + 0x1000;
const UNREADABLE: u64 = 0x10;

struct UnityMemory(Vec<u8>);

impl UnityMemory {
    fn new() -> Self {
        Self(vec![0; 0x4000])
    }

    /// The path from UnityEntry to a view dictionary with a null view, then `VIEW` as id 42.
    fn scene(&mut self) {
        let [gom, node, object, components, component, handle, entry] =
            [0, 1, 2, 3, 4, 5, 6].map(|index| BASE + 0x2100 + index * 0x80);
        let [class, model, entities, processor, manager] =
            [0, 1, 2, 3, 4].map(|index| BASE + 0x3000 + index * 0x100);
        for (address, value) in [
            (GOM_POINTER, gom),
            (gom + 0x18, node),
            (node + 0x10, object),
            (object + 0x20, components),
            (object + 0x50, object + 0x60),
            (components + 8, component),
            (component + 0x18, handle),
            (handle, entry),
            (entry + 0x28, GAME),
            (GAME, class),
            (class + 0x10, class + 0x20),
            (GAME + 0xd0, model),
            (model + 0x50, BATTLE),
            (BATTLE + 0xc0, entities),
            (GAME + 0x88, processor),
            (processor + 0x50, manager),
            (manager + 0x58, UPDATER),
            (UPDATER + 0x150, entities),
            (UPDATER + 0xe8, DICTIONARY),
            (DICTIONARY + 0x18, ENTRIES),
            // The managed array header is 0x20 bytes, and an entry is 0x18.
            (ENTRIES + 0x20 + 0x18 + 0x10, VIEW),
            (VIEW + 0x20, BASE + 0x1100),
            (BASE + 0x1100 + 0x20, BASE + 0x1200),
            (BASE + 0x1200 + 0x10, NATIVE),
        ] {
            self.pointer(address, value);
        }
        self.put(object + 0x30, &1u32.to_le_bytes());
        self.put(object + 0x60, b"UnityEntry\0");
        self.put(class + 0x20, b"ago\0");
        self.put(DICTIONARY + 0x20, &2i32.to_le_bytes());
        for (index, id) in [(0, 7i32), (1, 42)] {
            let entry = ENTRIES + 0x20 + index * 0x18;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
        }
    }

    fn objects(&self, name: Option<&str>) -> serde_json::Value {
        let location = Location::Address {
            address: AddressRef::Absolute { address: BASE },
        };
        let role = ReadyRole {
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
        };
        inspect_unity_objects(self, &role, name, 16).unwrap()
    }

    fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - BASE) as usize;
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn pointer(&mut self, address: u64, value: u64) {
        self.put(address, &value.to_le_bytes());
    }

    fn hierarchy(&mut self) {
        self.pointer(NATIVE + 0x28, HIERARCHY);
        self.put(NATIVE + 0x30, &0i32.to_le_bytes());
        self.put(HIERARCHY + 0x10, &2i32.to_le_bytes());
        self.pointer(HIERARCHY + 0x18, TRANSFORMS);
        self.pointer(HIERARCHY + 0x20, PARENTS);
        self.pointer(HIERARCHY + 0x30, POINTERS);
        self.put(PARENTS, &(-1i32).to_le_bytes());
        self.put(PARENTS + 4, &0i32.to_le_bytes());
        self.pointer(POINTERS, NATIVE);
        self.pointer(POINTERS + 8, NATIVE);
        self.pointer(NATIVE + 0x20, OBJECT);
        self.pointer(OBJECT + 0x50, NAME);
        self.put(NAME, b"M_head_1_jnt\0");
        let mut trs = [0u8; 48];
        for (offset, value) in [
            (0, 1.0f32),
            (4, 2.0),
            (8, 3.0),
            (24, 1.0),
            (28, 1.0),
            (32, 1.0),
            (36, 1.0),
        ] {
            trs[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.put(TRANSFORMS, &trs);
    }
}

impl MemoryAccess for UnityMemory {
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
        Ok(vec![ModuleInfo {
            name: "UnityPlayer.dll".into(),
            base: GOM_POINTER - GOM_RVA,
            size: GOM_RVA + 8,
            path: "UnityPlayer.dll".into(),
        }])
    }

    fn read(&self, address: u64, len: usize) -> WbResult<Vec<u8>> {
        let bytes = address
            .checked_sub(BASE)
            .and_then(|at| self.0.get(at as usize..))
            .ok_or_else(|| TypedFailure::read_failed(address, len, "out of range"))?;
        Ok(bytes[..len.min(bytes.len())].to_vec())
    }

    fn write(&self, address: u64, _: &[u8]) -> WbResult<()> {
        Err(TypedFailure::write_failed(address, "read only"))
    }
}

#[test]
fn native_transform_names_parents_and_trs_are_observable() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    let report = inspect_unity_transform(&memory, NATIVE, 16).unwrap();
    assert_eq!(report["ok"], true);
    let node = &report["candidates"][0]["nodes"][0];
    assert_eq!(node["name"], "M_head_1_jnt");
    assert_eq!(node["parent"], -1);
    assert_eq!(node["translation"], serde_json::json!([1.0, 2.0, 3.0]));
    assert_eq!(node["rotation"], serde_json::json!([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(node["scale"], serde_json::json!([1.0, 1.0, 1.0]));
    assert_eq!(report["candidates"][0]["nodes"][1]["parent"], 0);
}

#[test]
fn a_character_view_reaches_its_native_transform() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    let view = BASE + 0x1000;
    let movement = BASE + 0x1100;
    let transform = BASE + 0x1200;
    memory.pointer(view + 0x20, movement);
    memory.pointer(movement + 0x20, transform);
    memory.pointer(transform + 0x10, NATIVE);
    let object = inspect_unity_object(&memory, view).unwrap();
    assert_eq!(object["movement"], format!("0x{movement:x}"));
    assert_eq!(object["transform"], format!("0x{transform:x}"));
    assert_eq!(object["native_transform"], format!("0x{NATIVE:x}"));
    let report = inspect_unity_transform(&memory, view, 16).unwrap();
    assert_eq!(report["ok"], true);
    assert!(
        report["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| {
                candidate["native_transform"] == format!("0x{NATIVE:x}") && candidate["ok"] == true
            })
    );
}

#[test]
fn a_single_node_is_the_actual_hierarchy_root() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.put(NATIVE + 0x30, &1i32.to_le_bytes());
    let report = inspect_unity_transform(&memory, NATIVE, 1).unwrap();
    let nodes = report["candidates"][0]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["index"], 1);
}

#[test]
fn a_mismatched_hierarchy_root_is_an_identity_error() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.pointer(POINTERS, NATIVE + 8);
    let report = inspect_unity_transform(&memory, NATIVE, 16).unwrap();
    assert_eq!(
        report["candidates"][0]["error"]["stage"],
        "hierarchy_root_identity"
    );
}

#[test]
fn view_entries_start_after_the_array_header() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    let report = memory.objects(Some("head"));
    assert_eq!(report["ok"], true, "{report}");
    let objects = report["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0]["id"], 42);
    assert_eq!(objects[0]["view"], format!("0x{VIEW:x}"));
    assert_eq!(objects[0]["hierarchy"]["nodes"][0]["name"], "M_head_1_jnt");
    assert_eq!(
        memory.objects(Some("other"))["objects"],
        serde_json::json!([])
    );
}

#[test]
fn the_intermediate_game_class_name_is_not_a_scene_requirement() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.put(BASE + 0x3020, b"zzz\0");
    let report = memory.objects(None);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["objects"][0]["view"], format!("0x{VIEW:x}"));
}

#[test]
fn a_live_view_owner_is_found_without_the_current_screen_slot() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.pointer(BASE + 0x3400 + 0x58, 0);
    memory.pointer(BASE + 0x3400 + 0x38, BASE + 0x3800);
    memory.pointer(BASE + 0x3800 + 0x150, BASE + 0x3200);
    memory.pointer(BASE + 0x3800 + 0xe8, DICTIONARY);
    let report = memory.objects(None);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["view_dictionary"], format!("0x{DICTIONARY:x}"));
    assert_eq!(report["objects"][0]["view"], format!("0x{VIEW:x}"));
}

#[test]
fn a_failed_hop_keeps_the_hops_before_it() {
    for (address, stage, kept) in [
        (GAME + 0xd0, "battle_root", "game"),
        (GAME + 0x88, "processor_screen_manager", "processor"),
        (DICTIONARY + 0x18, "character_view_entries", "view_entries"),
    ] {
        let mut memory = UnityMemory::new();
        memory.scene();
        memory.pointer(address, UNREADABLE);
        let report = memory.objects(None);
        assert_eq!(report["ok"], false, "{report}");
        assert_eq!(report["error"]["stage"], stage);
        assert!(report["error"]["error"]["code"].is_string());
        assert!(report[kept].is_string(), "{report}");
        assert_eq!(report["objects"], serde_json::json!([]));
    }
}

#[test]
fn a_name_filter_keeps_objects_whose_name_is_unreadable() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.scene();
    memory.pointer(OBJECT + 0x50, UNREADABLE);
    let report = memory.objects(Some("head"));
    let node = &report["objects"][0]["hierarchy"]["nodes"][0];
    assert_eq!(node["name_error"]["stage"], "gameobject_name");

    memory.pointer(NATIVE + 0x28, UNREADABLE);
    let report = memory.objects(Some("head"));
    let hierarchy = &report["objects"][0]["hierarchy"];
    assert_eq!(hierarchy["error"]["stage"], "hierarchy_header");
}

#[test]
fn an_unresolved_candidate_reports_its_failed_hop() {
    let mut memory = UnityMemory::new();
    memory.pointer(VIEW + 0x20, UNREADABLE);
    let report = inspect_unity_transform(&memory, VIEW, 16).unwrap();
    assert_eq!(report["ok"], false);
    let view = report["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["form"] == "character_view")
        .unwrap();
    assert_eq!(view["error"]["stage"], "movement_transform");
    assert_eq!(
        view["error"]["address"],
        format!("0x{:x}", UNREADABLE + 0x20)
    );
}

#[test]
fn a_failed_trs_read_keeps_its_error() {
    let mut memory = UnityMemory::new();
    memory.hierarchy();
    memory.pointer(HIERARCHY + 0x18, BASE + 0x4000 - 16);
    let report = inspect_unity_transform(&memory, NATIVE, 1).unwrap();
    let error = &report["candidates"][0]["nodes"][0]["trs_error"];
    assert_eq!(error["stage"], "local_trs");
    assert_eq!(error["error"]["code"], "PartialRead");
}

#[test]
fn an_extreme_address_does_not_overflow() {
    let memory = UnityMemory::new();
    let report = inspect_unity_transform(&memory, u64::MAX, 16).unwrap();
    assert_eq!(report["ok"], false);
}

#[test]
fn an_invalid_hierarchy_reports_its_header() {
    let mut memory = UnityMemory::new();
    memory.pointer(NATIVE + 0x28, HIERARCHY);
    memory.put(NATIVE + 0x30, &0i32.to_le_bytes());
    let report = inspect_unity_transform(&memory, NATIVE, 16).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(
        report["candidates"][0]["error"]["stage"],
        "hierarchy_header"
    );
    assert_eq!(
        report["candidates"][0]["error"]["error"]["code"],
        "InvalidUnityHierarchy"
    );
}
