use makingrest_access::driver::{DriverConfig, DriverIo, DriverRoot};
use makingrest_access::roots::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_access::snapshot::{
    DiffFilter, LaunchMatch, Snapshot, SnapshotRegion, diff, snapshot,
};
use makingrest_access::value::{decode, encode};
use makingrest_wbcore::ids::ValueType;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A small in-memory root for snapshot/diff tests.
struct FakeRoot {
    base: u64,
    data: Arc<Mutex<Vec<u8>>>,
    modules: Vec<ModuleInfo>,
}

impl MemoryAccess for FakeRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "fake".into(),
            pid: Some(42),
            writable: true,
            detail: None,
        }
    }

    fn regions(&self) -> Result<Vec<Region>, makingrest_wbcore::TypedFailure> {
        Ok(vec![Region {
            base: self.base,
            size: self.data.lock().unwrap().len() as u64,
            protection: "rw".into(),
            state: "commit".into(),
            kind: "private".into(),
        }])
    }

    fn modules(&self) -> Result<Vec<ModuleInfo>, makingrest_wbcore::TypedFailure> {
        Ok(self.modules.clone())
    }

    fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, makingrest_wbcore::TypedFailure> {
        let data = self.data.lock().unwrap();
        if addr < self.base || addr >= self.base + data.len() as u64 {
            return Err(makingrest_wbcore::TypedFailure::read_failed(
                addr,
                len,
                "out of range",
            ));
        }
        let start = (addr - self.base) as usize;
        let end = (start + len).min(data.len());
        Ok(data[start..end].to_vec())
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), makingrest_wbcore::TypedFailure> {
        let mut data = self.data.lock().unwrap();
        let start = (addr - self.base) as usize;
        if start + bytes.len() > data.len() {
            return Err(makingrest_wbcore::TypedFailure::write_failed(
                addr,
                "out of range",
            ));
        }
        data[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn snapshot_diff_finds_a_changed_integer_with_module_rva() {
    let mut bytes = vec![0u8; 128];
    bytes[16..20].copy_from_slice(&100u32.to_le_bytes());
    let data = Arc::new(Mutex::new(bytes));
    let module = ModuleInfo {
        name: "game.exe".into(),
        base: 0x1000,
        size: 0x80,
        path: "C:\\game.exe".into(),
    };
    let root = FakeRoot {
        base: 0x1000,
        data: data.clone(),
        modules: vec![module],
    };
    let before = snapshot(&root, "before", Some("abc".into()), None, 1024, 4096).unwrap();
    assert_eq!(before.regions.len(), 1);
    assert_eq!(before.bytes, 128);

    // The game changes health 100 -> 85.
    data.lock().unwrap()[16..20].copy_from_slice(&85u32.to_le_bytes());
    let after = snapshot(&root, "after", Some("abc".into()), None, 1024, 4096).unwrap();
    let result = diff(&before, &after, &DiffFilter::default()).unwrap();
    let change = result
        .changes
        .iter()
        .find(|c| c.address == 0x1010)
        .expect("health change found");
    assert_eq!(change.old, 100);
    assert_eq!(change.new, 85);
    assert_eq!(change.delta, -15);
    assert_eq!(change.module.as_deref(), Some("game.exe"));
    assert_eq!(change.rva, Some(0x10));
    assert!(result.no_change.is_none());
    assert_eq!(result.regions_scanned, 1);

    // Identical snapshots return an explicit NoChange, not a false candidate.
    let again = snapshot(&root, "again", Some("abc".into()), None, 1024, 4096).unwrap();
    let same = diff(&after, &again, &DiffFilter::default()).unwrap();
    assert!(same.changes.is_empty());
    let no_change = same.no_change.unwrap();
    assert_eq!(no_change.regions_scanned, 1);
    assert_eq!(no_change.bytes_compared, 128);
}

#[test]
fn snapshot_can_be_limited_to_one_module() {
    let data = Arc::new(Mutex::new(vec![0u8; 64]));
    let root = FakeRoot {
        base: 0x2000,
        data,
        modules: vec![ModuleInfo {
            name: "mod.dll".into(),
            base: 0x2000,
            size: 0x20,
            path: "mod.dll".into(),
        }],
    };
    let snap = snapshot(&root, "m", None, Some("mod.dll"), 1024, 4096).unwrap();
    assert_eq!(snap.regions.len(), 1);
    assert_eq!(snap.regions[0].base, 0x2000);
    assert!(snap.regions[0].bytes.len() <= 0x20);
    let err = snapshot(&root, "m", None, Some("missing.dll"), 1024, 4096).unwrap_err();
    assert_eq!(err.code, "ModuleNotFound");
    // Snapshot files round-trip bytes.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snap.json");
    snap.save(&path).unwrap();
    let loaded = Snapshot::load(&path).unwrap();
    assert_eq!(loaded, snap);
    // Saving over an existing snapshot replaces it and leaves no temporary file.
    snap.save(&path).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    // A save that cannot replace its target cleans up after itself.
    let blocked = dir.path().join("blocked.json");
    std::fs::create_dir(&blocked).unwrap();
    let err = snap.save(&blocked).unwrap_err();
    assert_eq!(err.code, "SnapshotWriteFailed");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn snapshot_bytes_survive_a_diff_through_disk() {
    let before_data = Arc::new(Mutex::new(vec![0u8; 32]));
    let root_a = FakeRoot {
        base: 0x3000,
        data: before_data.clone(),
        modules: vec![],
    };
    let before = snapshot(&root_a, "b", None, None, 1024, 4096).unwrap();
    before_data.lock().unwrap()[8..12].copy_from_slice(&7u32.to_le_bytes());
    let after = snapshot(&root_a, "a", None, None, 1024, 4096).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.json");
    before.save(&path).unwrap();
    let loaded = Snapshot::load(&path).unwrap();
    let result = diff(&loaded, &after, &DiffFilter::default()).unwrap();
    assert!(
        result
            .changes
            .iter()
            .any(|c| c.address == 0x3008 && c.new == 7)
    );
}

#[test]
fn snapshot_diff_rejects_cross_target_schema_and_module_identity() {
    let root = FakeRoot {
        base: 0x3000,
        data: Arc::new(Mutex::new(vec![0u8; 32])),
        modules: vec![ModuleInfo {
            name: "game.exe".into(),
            base: 0x3000,
            size: 0x20,
            path: "game.exe".into(),
        }],
    };
    let before = snapshot(&root, "before", Some("abc".into()), None, 1024, 4096).unwrap();

    let mut other_pid = before.clone();
    other_pid.tag = "other-pid".into();
    other_pid.pid += 1;
    let err = diff(&before, &other_pid, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotTargetMismatch");

    let mut other_binary = before.clone();
    other_binary.binary_id = Some("def".into());
    let err = diff(&before, &other_binary, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotTargetMismatch");

    let mut other_schema = before.clone();
    other_schema.schema += 1;
    let err = diff(&before, &other_schema, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotSchemaMismatch");

    let mut other_module = before.clone();
    other_module.modules[0].base += 0x1000;
    let err = diff(&before, &other_module, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotModuleMismatch");
}

#[test]
fn snapshot_diff_tells_launches_apart_and_never_assumes_an_unknown_one_matches() {
    let root = FakeRoot {
        base: 0x3000,
        data: Arc::new(Mutex::new(vec![0u8; 32])),
        modules: vec![],
    };
    let taken = |start_time: Option<u64>| {
        let mut snap = snapshot(&root, "s", Some("abc".into()), None, 1024, 4096).unwrap();
        snap.process_start_time = start_time;
        snap
    };
    let compare = |before: &Snapshot, after: &Snapshot| diff(before, after, &DiffFilter::default());

    let same = compare(&taken(Some(100)), &taken(Some(100))).unwrap();
    assert_eq!(same.launch, LaunchMatch::Verified);
    assert!(same.launch.warning().is_none());

    // Same pid and binary, but the process started at another time.
    let err = compare(&taken(Some(100)), &taken(Some(200))).unwrap_err();
    assert_eq!(err.code, "SnapshotLaunchMismatch");

    // A file written before start times were recorded still loads and compares.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.json");
    taken(None).save(&path).unwrap();
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("process_start_time")
    );
    let old = Snapshot::load(&path).unwrap();
    assert_eq!(old.process_start_time, None);
    let new = taken(Some(100));
    for (before, after) in [(&old, &new), (&new, &old), (&old, &old)] {
        let result = compare(before, after).unwrap();
        assert_eq!(result.launch, LaunchMatch::Unverified);
        assert!(result.launch.warning().is_some());
    }

    new.save(&path).unwrap();
    assert_eq!(Snapshot::load(&path).unwrap(), new);
}

#[test]
fn snapshot_diff_rejects_two_known_providers_that_differ() {
    let taken = |provider: Option<&str>| {
        let mut snap = capture("s", &[], &[(0x1000, "private", vec![0; 16])]);
        snap.provider = provider.map(Into::into);
        snap
    };
    let compare = |before: &Snapshot, after: &Snapshot| diff(before, after, &DiffFilter::default());
    let known = ["process", "configured_bridge", "dma"];
    for first in known {
        for second in known {
            let result = compare(&taken(Some(first)), &taken(Some(second)));
            if first == second {
                assert_eq!(result.unwrap().launch, LaunchMatch::Verified);
            } else {
                assert_eq!(result.unwrap_err().code, "SnapshotProviderMismatch");
            }
        }
        // An unknown provider is accepted, but the other identity rules still apply.
        for (before, after) in [(None, Some(first)), (Some(first), None), (None, None)] {
            let (before, mut after) = (taken(before), taken(after));
            assert_eq!(
                compare(&before, &after).unwrap().launch,
                LaunchMatch::Verified
            );
            after.process_start_time = Some(200);
            let err = compare(&before, &after).unwrap_err();
            assert_eq!(err.code, "SnapshotLaunchMismatch");
            after.pid += 1;
            let err = compare(&before, &after).unwrap_err();
            assert_eq!(err.code, "SnapshotTargetMismatch");
        }
    }
}

#[test]
fn provider_metadata_has_stable_names_and_safe_defaults() {
    use makingrest_access::{
        AttemptOutcome, AttemptStage, ProviderAttempt, ProviderId, ProviderStatus,
    };
    use serde_json::{from_value, json, to_value};

    assert_eq!(ProviderId::default(), ProviderId::Process);
    assert_eq!(ProviderStatus::default(), ProviderStatus::Unprobed);
    for (id, name) in [
        (ProviderId::Process, "process"),
        (ProviderId::ConfiguredBridge, "configured_bridge"),
    ] {
        assert_eq!(to_value(id).unwrap(), name);
        assert_eq!(from_value::<ProviderId>(json!(name)).unwrap(), id);
    }
    assert!(from_value::<ProviderId>(json!("dma")).is_err());
    for (status, name) in [
        (ProviderStatus::Unprobed, "unprobed"),
        (ProviderStatus::Validated, "validated"),
        (ProviderStatus::Failed, "failed"),
        (ProviderStatus::Unsupported, "unsupported"),
        (ProviderStatus::NotConfigured, "not_configured"),
    ] {
        assert_eq!(to_value(status).unwrap(), name);
        assert_eq!(from_value::<ProviderStatus>(json!(name)).unwrap(), status);
    }

    let failed = ProviderAttempt {
        provider: ProviderId::ConfiguredBridge,
        stage: AttemptStage::Handshake,
        outcome: AttemptOutcome::Failed,
        error: Some(makingrest_wbcore::TypedFailure::new("Code", "what", "fix")),
    };
    let value = to_value(&failed).unwrap();
    assert_eq!(
        value,
        json!({
            "provider": "configured_bridge",
            "stage": "handshake",
            "outcome": "failed",
            "error": {"code": "Code", "message": "what", "fix": "fix"},
        })
    );
    assert_eq!(from_value::<ProviderAttempt>(value).unwrap(), failed);

    // An attempt without an error leaves the field out and loads without it.
    let read = json!({"provider": "process", "stage": "read", "outcome": "succeeded"});
    let loaded: ProviderAttempt = from_value(read.clone()).unwrap();
    assert_eq!(loaded.error, None);
    assert_eq!(to_value(&loaded).unwrap(), read);
}

#[test]
fn only_a_successful_target_read_makes_a_provider_available() {
    use makingrest_access::{
        AttemptOutcome, AttemptStage, ProviderAttempt, ProviderId, ProviderStatus,
    };

    assert!(!ProviderStatus::default().is_available());
    for provider in [ProviderId::Process, ProviderId::ConfiguredBridge] {
        let status = |stage, outcome| {
            ProviderAttempt {
                provider,
                stage,
                outcome,
                error: None,
            }
            .status()
        };
        // Installed, opened, or answering a handshake is still unprobed.
        for stage in [
            AttemptStage::Configure,
            AttemptStage::Open,
            AttemptStage::Handshake,
        ] {
            let status = status(stage, AttemptOutcome::Succeeded);
            assert_eq!(status, ProviderStatus::Unprobed, "{stage:?}");
            assert!(!status.is_available(), "{stage:?}");
        }
        for (outcome, expected) in [
            (AttemptOutcome::Failed, ProviderStatus::Failed),
            (AttemptOutcome::Unsupported, ProviderStatus::Unsupported),
            (AttemptOutcome::NotConfigured, ProviderStatus::NotConfigured),
        ] {
            let status = status(AttemptStage::Read, outcome);
            assert_eq!(status, expected);
            assert!(!status.is_available(), "{outcome:?}");
        }
        let read = status(AttemptStage::Read, AttemptOutcome::Succeeded);
        assert_eq!(read, ProviderStatus::Validated);
        assert!(read.is_available());
    }
}

#[test]
fn an_unconfigured_bridge_fails_without_opening_the_process() {
    use makingrest_access::{AttemptOutcome, AttemptStage, ProviderId, ProviderStatus, open_local};

    // This process can be opened, so a fallback would succeed here.
    let (root, attempt) = open_local(ProviderId::ConfiguredBridge, std::process::id(), None);
    let err = root.err().expect("no process fallback");
    assert_eq!(err.code, "BridgeNotConfigured");
    assert_eq!(attempt.provider, ProviderId::ConfiguredBridge);
    assert_eq!(attempt.stage, AttemptStage::Configure);
    assert_eq!(attempt.outcome, AttemptOutcome::NotConfigured);
    assert_eq!(attempt.status(), ProviderStatus::NotConfigured);
    assert_eq!(attempt.error, Some(err));
}

mod bridge {
    use makingrest_access::roots::bridge::{
        BridgeConfig, BridgeModule, BridgeOp, BridgeRegion, BridgeReply, BridgeRequest,
    };
    use serde_json::{Value, from_value, json, to_value};

    const PROGRAM: &str = if cfg!(windows) {
        r"C:\bridge\bridge.exe"
    } else {
        "/opt/bridge"
    };

    fn config() -> BridgeConfig {
        from_value(json!({ "executable": PROGRAM })).unwrap()
    }

    fn hello() -> BridgeRequest {
        BridgeRequest::new(7, BridgeOp::Hello { pid: 42 })
    }

    fn read(len: usize) -> BridgeRequest {
        let address = 0x7FFF_0000_1000;
        BridgeRequest::new(7, BridgeOp::Read { address, len })
    }

    fn write(data: &[u8]) -> BridgeRequest {
        let data = data.to_vec();
        BridgeRequest::new(
            7,
            BridgeOp::Write {
                address: 0x1000,
                data,
            },
        )
    }

    fn modules() -> BridgeRequest {
        BridgeRequest::new(7, BridgeOp::Modules)
    }

    fn regions() -> BridgeRequest {
        BridgeRequest::new(7, BridgeOp::Regions)
    }

    fn module() -> Value {
        json!({"name": "game.exe", "base": 0x1000, "size": 64, "path": ""})
    }

    fn region() -> Value {
        json!({
            "base": 0x1000,
            "size": 64,
            "protection": "rx+guard",
            "state": "commit",
            "kind": "image",
        })
    }

    fn respond(request: &BridgeRequest, response: Value) -> Result<BridgeReply, String> {
        let line = json!({"version": 2, "id": 7, "response": response}).to_string();
        decode(request, line.as_bytes())
    }

    fn decode(request: &BridgeRequest, line: &[u8]) -> Result<BridgeReply, String> {
        request
            .decode_response(line, &config())
            .map_err(|err| err.code)
    }

    fn code(code: &str) -> Result<BridgeReply, String> {
        Err(code.into())
    }

    #[test]
    fn config_has_safe_defaults_and_round_trips() {
        let config = config();
        config.validate().unwrap();
        assert!(config.args.is_empty());
        assert_eq!(config.timeout_ms, 5_000);
        assert_eq!(config.max_message_bytes, 16 * 1024 * 1024);

        // Arguments stay separate and are never split or unquoted.
        let value = json!({
            "executable": PROGRAM,
            "args": ["--device", "a b & \"c\""],
            "timeout_ms": 250,
            "max_message_bytes": 4096,
        });
        let config: BridgeConfig = from_value(value.clone()).unwrap();
        config.validate().unwrap();
        assert_eq!(config.args, ["--device", "a b & \"c\""]);
        assert_eq!(to_value(&config).unwrap(), value);
    }

    #[test]
    fn config_rejects_unsafe_settings() {
        for change in [
            json!({"executable": "bridge.exe"}),
            json!({"executable": ""}),
            json!({"executable": format!("{PROGRAM}.BAT")}),
            json!({"executable": format!("{PROGRAM}.cmd")}),
            json!({"timeout_ms": 0}),
            json!({"timeout_ms": 300_001}),
            json!({"max_message_bytes": 4095}),
            json!({"max_message_bytes": 64 * 1024 * 1024 + 1}),
        ] {
            let mut value = to_value(config()).unwrap();
            for (key, setting) in change.as_object().unwrap() {
                value[key] = setting.clone();
            }
            let config: BridgeConfig = from_value(value).unwrap();
            let err = config.validate().unwrap_err();
            assert_eq!(err.code, "BridgeConfigInvalid", "{change}");
        }
        // A command line in place of the array, or a misspelled setting, does not load.
        for value in [
            json!({"executable": PROGRAM, "args": "--device 1"}),
            json!({"executable": PROGRAM, "timeout": 1}),
        ] {
            assert!(from_value::<BridgeConfig>(value).is_err());
        }
    }

    #[test]
    fn requests_have_a_stable_one_line_form() {
        for (request, expected) in [
            (hello(), json!({"op": "hello", "pid": 42})),
            (
                read(4),
                json!({"op": "read", "address": 0x7FFF_0000_1000u64, "len": 4}),
            ),
            (
                write(&[0xDE, 0x01]),
                json!({"op": "write", "address": 0x1000, "data": "de01"}),
            ),
            (modules(), json!({"op": "modules"})),
            (regions(), json!({"op": "regions"})),
        ] {
            let line = request.encode(&config()).unwrap();
            assert_eq!(line.iter().position(|b| *b == b'\n'), Some(line.len() - 1));
            let value: Value = serde_json::from_slice(&line).unwrap();
            assert_eq!(value, json!({"version": 2, "id": 7, "request": expected}));
            assert_eq!(from_value::<BridgeRequest>(value).unwrap(), request);
        }
    }

    #[test]
    fn matching_responses_are_accepted() {
        assert_eq!(
            respond(
                &hello(),
                json!({"result": "ready", "writable": false, "modules": true, "regions": false})
            ),
            Ok(BridgeReply::Ready {
                writable: false,
                modules: true,
                regions: false,
            })
        );
        assert_eq!(
            respond(&read(2), json!({"result": "data", "data": "DE01"})),
            Ok(BridgeReply::Data {
                data: vec![0xDE, 0x01]
            })
        );
        assert_eq!(
            respond(&write(&[1, 2]), json!({"result": "written", "len": 2})),
            Ok(BridgeReply::Written { len: 2 })
        );
    }

    #[test]
    fn module_and_region_lists_round_trip() {
        let reply = BridgeReply::Modules {
            modules: vec![BridgeModule {
                name: "game.exe".into(),
                base: 0x1000,
                size: 64,
                path: String::new(),
            }],
        };
        let value = json!({"result": "modules", "modules": [module()]});
        assert_eq!(to_value(&reply).unwrap(), value);
        assert_eq!(respond(&modules(), value), Ok(reply));

        let reply = BridgeReply::Regions {
            regions: vec![BridgeRegion {
                base: 0x1000,
                size: 64,
                protection: "rx+guard".into(),
                state: "commit".into(),
                kind: "image".into(),
            }],
        };
        let value = json!({"result": "regions", "regions": [region()]});
        assert_eq!(to_value(&reply).unwrap(), value);
        assert_eq!(respond(&regions(), value), Ok(reply));
    }

    #[test]
    fn malformed_lists_are_rejected() {
        for (request, list, item, changes) in [
            (
                modules(),
                "modules",
                module(),
                vec![
                    json!({"name": " "}),
                    json!({"size": 0}),
                    json!({"base": u64::MAX, "size": 2}),
                    json!({"base": -1}),
                    json!({"base": "0x1000"}),
                    json!({"more": 1}),
                ],
            ),
            (
                regions(),
                "regions",
                region(),
                vec![
                    json!({"size": 0}),
                    json!({"base": u64::MAX, "size": 2}),
                    // These hold an `r` or `w` without meaning that right.
                    json!({"protection": "unreadable"}),
                    json!({"protection": "write"}),
                    json!({"protection": ""}),
                    json!({"state": "free"}),
                    json!({"kind": "stack"}),
                    json!({"more": 1}),
                ],
            ),
        ] {
            let send = |items: Value| respond(&request, json!({"result": list, list: items}));
            for change in changes {
                let mut bad = item.clone();
                for (key, value) in change.as_object().unwrap() {
                    bad[key] = value.clone();
                }
                // One bad entry spoils the list.
                let result = send(json!([item, bad]));
                assert_eq!(result, code("BridgeMalformed"), "{list} {change}");
            }
            for key in item.as_object().unwrap().keys() {
                let mut bad = item.clone();
                bad.as_object_mut().unwrap().remove(key);
                let result = send(json!([bad]));
                assert_eq!(result, code("BridgeMalformed"), "{list} without {key}");
            }
            assert_eq!(send(json!([])), code("BridgeMalformed"));
            assert_eq!(send(Value::Null), code("BridgeMalformed"));
        }
        // A handshake has to say what the bridge can do.
        for missing in ["writable", "modules", "regions"] {
            let mut ready =
                json!({"result": "ready", "writable": true, "modules": true, "regions": true});
            ready.as_object_mut().unwrap().remove(missing);
            let result = respond(&hello(), ready);
            assert_eq!(result, code("BridgeMalformed"), "{missing}");
        }
    }

    #[test]
    fn malformed_responses_are_rejected() {
        for line in [
            "",
            "ready",
            "[]",
            "{}",
            r#"{"version":2,"id":7}"#,
            r#"{"version":"2","id":7,"response":{"result":"data","data":"00"}}"#,
            r#"{"version":2,"response":{"result":"data","data":"00"}}"#,
            // Cut off, followed by more, and with an unknown field at either level.
            r#"{"version":2,"id":7,"response":{"result":"data","data":"00""#,
            r#"{"version":2,"id":7,"response":{"result":"data","data":"00"}} {}"#,
            r#"{"version":2,"id":7,"response":{"result":"data","data":"00"},"more":1}"#,
            r#"{"version":2,"id":7,"response":{"result":"data","data":"00","more":1}}"#,
        ] {
            let result = decode(&read(1), line.as_bytes());
            assert_eq!(result, code("BridgeMalformed"), "{line}");
        }
        assert_eq!(decode(&read(1), &[0xFF, 0xFE]), code("BridgeMalformed"));

        for data in ["0", "0g", "0x00", "00 ", "+1"] {
            let result = respond(&read(1), json!({"result": "data", "data": data}));
            assert_eq!(result, code("BridgeMalformed"), "{data}");
        }
        // Well formed, but not an answer to what was asked.
        for (request, response) in [
            (
                read(1),
                json!({"result": "ready", "writable": true, "modules": true, "regions": true}),
            ),
            (
                modules(),
                json!({"result": "regions", "regions": [region()]}),
            ),
            (
                regions(),
                json!({"result": "modules", "modules": [module()]}),
            ),
            (read(1), json!({"result": "written", "len": 1})),
            (hello(), json!({"result": "data", "data": "00"})),
            (write(&[1]), json!({"result": "data", "data": "01"})),
            (read(1), json!({"result": "data", "data": "0000"})),
            (write(&[1]), json!({"result": "written", "len": 2})),
        ] {
            let result = respond(&request, response.clone());
            assert_eq!(result, code("BridgeMalformed"), "{response}");
        }
    }

    #[test]
    fn another_version_or_id_is_rejected() {
        let response = json!({"result": "data", "data": "00"});
        for version in [0, 1, 3] {
            let line = json!({"version": version, "id": 7, "response": response}).to_string();
            let result = decode(&read(1), line.as_bytes());
            assert_eq!(result, code("BridgeVersionMismatch"));
        }
        // The version is named even when the rest of the message changed with it.
        let result = decode(&read(1), br#"{"version":3,"reply":"new"}"#);
        assert_eq!(result, code("BridgeVersionMismatch"));

        for id in [0, 6, 8] {
            let line = json!({"version": 2, "id": id, "response": response}).to_string();
            assert_eq!(decode(&read(1), line.as_bytes()), code("BridgeIdMismatch"));
        }
        // An error for another request is not taken as this one's.
        let error = json!({"result": "error", "kind": "failed", "message": "no"});
        let line = json!({"version": 2, "id": 8, "response": error}).to_string();
        assert_eq!(decode(&read(1), line.as_bytes()), code("BridgeIdMismatch"));
    }

    #[test]
    fn oversized_messages_are_rejected_both_ways() {
        let mut config = config();
        config.max_message_bytes = 4096;
        let limit = config.max_data_bytes();

        // The largest read and write fit in both directions.
        let request = write(&vec![0xAB; limit]);
        assert!(request.encode(&config).unwrap().len() <= 4096);
        read(limit).encode(&config).unwrap();
        let mut line = json!({
            "version": 2,
            "id": 7,
            "response": {"result": "data", "data": "ab".repeat(limit)},
        })
        .to_string()
        .into_bytes();
        line.resize(4096, b' ');
        read(limit).decode_response(&line, &config).unwrap();

        line.push(b' ');
        let err = read(limit).decode_response(&line, &config).unwrap_err();
        assert_eq!(err.code, "BridgeTooLarge");
        for request in [
            write(&vec![0; limit + 1]),
            read(limit + 1),
            read(usize::MAX),
        ] {
            assert_eq!(request.encode(&config).unwrap_err().code, "BridgeTooLarge");
        }
    }

    #[test]
    fn short_responses_are_rejected() {
        for data in ["", "000000"] {
            let result = respond(&read(4), json!({"result": "data", "data": data}));
            assert_eq!(result, code("PartialRead"), "{data}");
        }
        let result = respond(&write(&[1, 2]), json!({"result": "written", "len": 1}));
        assert_eq!(result, code("PartialWrite"));
    }

    #[test]
    fn reported_errors_keep_typed_codes() {
        for (request, expected) in [
            (hello(), "BridgeFailed"),
            (read(1), "ReadFailed"),
            (write(&[1]), "WriteFailed"),
            (modules(), "ModulesUnavailable"),
            (regions(), "RegionsUnavailable"),
        ] {
            let error = |kind| json!({"result": "error", "kind": kind, "message": "no"});
            assert_eq!(respond(&request, error("failed")), code(expected));
            assert_eq!(respond(&request, error("unsupported")), code("Unsupported"));
            // The bridge cannot make up a code of its own.
            let result = respond(&request, error("BridgeNotConfigured"));
            assert_eq!(result, code("BridgeMalformed"));
        }
        let long = json!({"result": "error", "kind": "failed", "message": "x".repeat(10_000)});
        let line = json!({"version": 2, "id": 7, "response": long}).to_string();
        let err = read(1)
            .decode_response(line.as_bytes(), &config())
            .unwrap_err();
        assert!(err.message.len() < 500, "{}", err.message.len());
    }
}

/// Runs the fixture as a fake bridge. Its memory is 64 bytes at 0x1000, counting up from 0.
mod bridge_root {
    use makingrest_access::roots::bridge::{BridgeConfig, BridgeRoot};
    use makingrest_access::{
        AttemptOutcome, AttemptStage, KnownBytes, MemoryAccess, ModuleInfo, ProviderAttempt,
        ProviderId, ProviderStatus, Region, open_local, probe_local,
    };
    use std::fs::File;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    struct Fake {
        config: BridgeConfig,
        lock: File,
        dir: TempDir,
    }

    /// The fake holds a lock on a file for as long as it runs. The odd file name shows
    /// that arguments reach the bridge as written.
    fn fake(mode: &str) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a b & %PATH% ^c.lock");
        let lock = File::create(&path).unwrap();
        let config = BridgeConfig {
            executable: env!("CARGO_BIN_EXE_makingrest-target-fixture").into(),
            args: vec![
                "bridge".into(),
                mode.into(),
                path.to_str().unwrap().to_string(),
            ],
            timeout_ms: 20_000,
            max_message_bytes: 4096,
        };
        Fake { config, lock, dir }
    }

    impl Fake {
        fn connect(&self) -> BridgeRoot {
            let root = BridgeRoot::connect(self.config.clone(), 42).unwrap();
            assert!(self.lock.try_lock().is_err(), "the fake is not running");
            root
        }

        fn connect_error(&self) -> String {
            // This process can be opened, so a fallback would succeed here.
            BridgeRoot::connect(self.config.clone(), std::process::id())
                .unwrap_err()
                .code
        }

        /// Probes this process, which can be opened, so a fallback would succeed here.
        fn probe(&self, known: Option<&KnownBytes>) -> (ProviderStatus, Vec<ProviderAttempt>) {
            probe_local(
                ProviderId::ConfiguredBridge,
                std::process::id(),
                Some(&self.config),
                known,
            )
        }

        /// Every request the fake got. It must have ended.
        fn requests(&self) -> Vec<String> {
            self.assert_stopped();
            self.lock.unlock().unwrap();
            let text = std::fs::read_to_string(&self.config.args[2]).unwrap();
            text.lines().map(str::to_string).collect()
        }

        /// The fake itself would run for a minute more. Windows may release the lock of an
        /// ended process a little late.
        fn assert_stopped(&self) {
            let start = Instant::now();
            while self.lock.try_lock().is_err() {
                assert!(start.elapsed() < Duration::from_secs(5), "still running");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn reads_and_writes_round_trip() {
        let fake = fake("ok");
        let root = fake.connect();
        let info = root.info();
        assert_eq!((info.kind.as_str(), info.pid), ("bridge", Some(42)));
        assert!(info.writable);

        assert_eq!(root.read(0x1002, 3).unwrap(), [2, 3, 4]);
        root.write(0x1003, &[0xAA, 0xBB]).unwrap();
        assert_eq!(root.read_exact(0x1002, 4).unwrap(), [2, 0xAA, 0xBB, 5]);
        assert!(root.read(0x1000, 0).unwrap().is_empty());
        root.write(0x1000, &[]).unwrap();

        // An error the bridge reports leaves it usable.
        assert_eq!(root.read(0x9000, 1).unwrap_err().code, "ReadFailed");
        assert_eq!(root.write(0x9000, &[1]).unwrap_err().code, "WriteFailed");
        assert_eq!(root.read(0x1000, 1).unwrap(), [0]);
    }

    #[test]
    fn a_read_only_bridge_refuses_writes() {
        let fake = fake("read-only");
        let root = fake.connect();
        assert!(!root.info().writable);
        assert_eq!(root.write(0x1000, &[9]).unwrap_err().code, "Unsupported");
        assert_eq!(root.read(0x1000, 1).unwrap(), [0]);
    }

    #[test]
    fn modules_and_regions_come_from_the_bridge() {
        let fake = fake("ok");
        let root = fake.connect();
        let module = ModuleInfo {
            name: "game.exe".into(),
            base: 0x1000,
            size: 64,
            path: "C:\\game\\game.exe".into(),
        };
        let region = Region {
            base: 0x1000,
            size: 64,
            protection: "rw".into(),
            state: "commit".into(),
            kind: "image".into(),
        };
        assert_eq!(root.modules().unwrap(), [module]);
        assert_eq!(root.regions().unwrap(), [region]);
        assert_eq!(root.read(0x1000, 2).unwrap(), [0, 1]);
    }

    #[test]
    fn a_list_the_bridge_does_not_offer_is_unsupported() {
        for (mode, modules, regions) in [
            ("no-lists", false, false),
            ("modules-only", true, false),
            ("regions-only", false, true),
        ] {
            let fake = fake(mode);
            // This process can be listed, so a fallback would succeed here.
            let root = BridgeRoot::connect(fake.config.clone(), std::process::id()).unwrap();
            let code = |offered: bool| (!offered).then_some("Unsupported".to_string());
            assert_eq!(root.modules().err().map(|e| e.code), code(modules));
            assert_eq!(root.regions().err().map(|e| e.code), code(regions));
            // The fake ends when asked for a list it did not offer, so it was not asked.
            root.write(0x1000, &[7]).unwrap();
            assert_eq!(root.read(0x1000, 1).unwrap(), [7]);
        }
    }

    #[test]
    fn a_reported_list_failure_leaves_the_bridge_usable() {
        for (mode, modules, regions) in [
            ("list-fails", "ModulesUnavailable", "RegionsUnavailable"),
            ("list-unsupported", "Unsupported", "Unsupported"),
        ] {
            let fake = fake(mode);
            let root = fake.connect();
            assert_eq!(root.modules().unwrap_err().code, modules);
            assert_eq!(root.regions().unwrap_err().code, regions);
            assert_eq!(root.read(0x1000, 1).unwrap(), [0]);
        }
    }

    #[test]
    fn a_bad_list_fails_and_stops_the_bridge() {
        for (mode, code) in [
            ("list-empty", "BridgeMalformed"),
            ("list-bad", "BridgeMalformed"),
            ("list-huge", "BridgeTooLarge"),
        ] {
            let asked = fake(mode);
            let root = asked.connect();
            assert_eq!(root.modules().unwrap_err().code, code, "{mode}");
            asked.assert_stopped();
            assert_eq!(root.modules().unwrap_err().code, "BridgeClosed");

            let asked = fake(mode);
            let root = asked.connect();
            assert_eq!(root.regions().unwrap_err().code, code, "{mode}");
            asked.assert_stopped();
        }
    }

    #[test]
    fn short_reads_and_writes_fail() {
        let fake = fake("short");
        let root = fake.connect();
        assert_eq!(root.read(0x1000, 4).unwrap_err().code, "PartialRead");
        assert_eq!(
            root.write(0x1000, &[1, 2]).unwrap_err().code,
            "PartialWrite"
        );
    }

    #[test]
    fn overflowing_and_oversized_requests_are_never_sent() {
        let fake = fake("ok");
        let root = fake.connect();
        // The fake would answer these with a read or write failure.
        for (addr, len) in [(u64::MAX, 2), (u64::MAX - 2, 4), (1 << 63, 1 << 63 | 1)] {
            let err = root.read(addr, len).unwrap_err();
            assert_eq!(err.code, "InvalidArgument", "{addr:x} {len}");
        }
        let err = root.write(u64::MAX, &[1, 2]).unwrap_err();
        assert_eq!(err.code, "InvalidArgument");
        // The last address itself is a valid one to ask for.
        assert_eq!(root.read(u64::MAX, 1).unwrap_err().code, "ReadFailed");

        let limit = fake.config.max_data_bytes();
        assert_eq!(root.read(0x1000, limit).unwrap_err().code, "ReadFailed");
        let err = root.read(0x1000, limit + 1).unwrap_err();
        assert_eq!(err.code, "BridgeTooLarge");
        let err = root.write(0x1000, &vec![0; limit + 1]).unwrap_err();
        assert_eq!(err.code, "BridgeTooLarge");
        assert_eq!(root.read(0x1000, 1).unwrap(), [0]);
    }

    #[test]
    fn a_silent_bridge_times_out_and_is_stopped() {
        let mut hello = fake("hang-hello");
        hello.config.timeout_ms = 300;
        assert_eq!(hello.connect_error(), "BridgeTimeout");
        hello.assert_stopped();

        let mut read = fake("hang-read");
        read.config.timeout_ms = 3_000;
        let root = read.connect();
        let start = Instant::now();
        assert_eq!(root.read(0x1000, 1).unwrap_err().code, "BridgeTimeout");
        assert!(start.elapsed() < Duration::from_secs(20));
        // It is stopped at once, not when the root is dropped, and stays stopped.
        read.assert_stopped();
        assert_eq!(root.read(0x1000, 1).unwrap_err().code, "BridgeClosed");
    }

    #[test]
    fn a_bad_handshake_fails_and_stops_the_bridge() {
        for (mode, code) in [
            ("banner", "BridgeMalformed"),
            ("old-version", "BridgeVersionMismatch"),
            ("wrong-id", "BridgeIdMismatch"),
            ("endless", "BridgeTooLarge"),
            ("exit", "BridgeClosed"),
            ("refuse", "BridgeFailed"),
        ] {
            let fake = fake(mode);
            assert_eq!(fake.connect_error(), code, "{mode}");
            fake.assert_stopped();
        }
    }

    #[test]
    fn a_bridge_that_cannot_start_fails() {
        let mut fake = fake("ok");
        fake.config.executable = fake.dir.path().join("missing.exe");
        assert_eq!(fake.connect_error(), "BridgeStartFailed");
        fake.config.executable = "missing.exe".into();
        assert_eq!(fake.connect_error(), "BridgeConfigInvalid");
    }

    #[test]
    fn dropping_the_root_stops_the_bridge() {
        // The second one keeps running after its stdin closes.
        for mode in ["ok", "stubborn"] {
            let fake = fake(mode);
            drop(fake.connect());
            fake.assert_stopped();
        }
    }

    const READY: [(AttemptStage, AttemptOutcome); 3] = [
        (AttemptStage::Configure, AttemptOutcome::Succeeded),
        (AttemptStage::Open, AttemptOutcome::Succeeded),
        (AttemptStage::Handshake, AttemptOutcome::Succeeded),
    ];

    fn known(address: u64, bytes: &[u8]) -> KnownBytes {
        KnownBytes {
            address,
            bytes: bytes.to_vec(),
        }
    }

    fn stages(attempts: &[ProviderAttempt]) -> Vec<(AttemptStage, AttemptOutcome)> {
        assert!(
            attempts
                .iter()
                .all(|a| a.provider == ProviderId::ConfiguredBridge)
        );
        attempts.iter().map(|a| (a.stage, a.outcome)).collect()
    }

    fn last_code(attempts: &[ProviderAttempt]) -> &str {
        &attempts.last().unwrap().error.as_ref().unwrap().code
    }

    #[test]
    fn open_local_opens_the_configured_bridge() {
        let fake = fake("ok");
        let (root, attempt) = open_local(ProviderId::ConfiguredBridge, 42, Some(&fake.config));
        let root = root.unwrap();
        assert_eq!(root.info().kind, "bridge");
        assert_eq!(root.read(0x1001, 2).unwrap(), [1, 2]);
        // An open bridge has only shown that it answers.
        assert_eq!(stages(std::slice::from_ref(&attempt)), READY[2..]);
        assert_eq!(attempt.status(), ProviderStatus::Unprobed);
    }

    #[test]
    fn a_known_byte_read_validates_the_bridge() {
        for mode in ["ok", "read-only", "no-lists"] {
            let fake = fake(mode);
            let (status, attempts) = fake.probe(Some(&known(0x1001, &[1, 2, 3, 4])));
            assert_eq!(status, ProviderStatus::Validated, "{mode}");
            let read = (AttemptStage::Read, AttemptOutcome::Succeeded);
            assert_eq!(stages(&attempts), [&READY[..], &[read]].concat());
            assert!(attempts.iter().all(|a| a.error.is_none()));
            // One read, no lists, and no writes.
            assert_eq!(fake.requests(), ["hello", "read"], "{mode}");
        }
    }

    #[test]
    fn a_handshake_without_usable_known_bytes_stays_unprobed() {
        for known in [
            None,
            Some(known(0x1000, &[])),
            // The first byte really is zero, but a blank buffer would match it too.
            Some(known(0x1000, &[0])),
        ] {
            let fake = fake("ok");
            let (status, attempts) = fake.probe(known.as_ref());
            assert_eq!(status, ProviderStatus::Unprobed, "{known:?}");
            assert!(!status.is_available());
            assert_eq!(stages(&attempts), READY);
            assert_eq!(fake.requests(), ["hello"]);
        }
    }

    #[test]
    fn a_running_bridge_that_cannot_read_the_target_fails() {
        for (mode, address, code) in [
            ("service-only", 0x1001, "ReadFailed"),
            ("ok", 0x9000, "ReadFailed"),
            ("short", 0x1001, "PartialRead"),
            ("blank", 0x1001, "KnownBytesMismatch"),
        ] {
            let fake = fake(mode);
            let (status, attempts) = fake.probe(Some(&known(address, &[1, 2])));
            assert_eq!(status, ProviderStatus::Failed, "{mode}");
            let read = (AttemptStage::Read, AttemptOutcome::Failed);
            assert_eq!(stages(&attempts), [&READY[..], &[read]].concat());
            assert_eq!(last_code(&attempts), code, "{mode}");
            assert_eq!(fake.requests(), ["hello", "read"], "{mode}");
        }
    }

    #[test]
    fn a_failed_bridge_reports_its_stage_and_never_falls_back() {
        // The process provider could read these bytes from this process.
        let bytes = [0x5A_u8, 0xC3, 0x17, 0x88];
        let here = known(bytes.as_ptr() as u64, &bytes);
        #[cfg(windows)]
        assert_eq!(
            probe_local(ProviderId::Process, std::process::id(), None, Some(&here)).0,
            ProviderStatus::Validated
        );

        let mut relative = fake("ok");
        relative.config.executable = "missing.exe".into();
        let mut missing = fake("ok");
        missing.config.executable = missing.dir.path().join("missing.exe");
        for (fake, stage, code) in [
            (relative, AttemptStage::Configure, "BridgeConfigInvalid"),
            (missing, AttemptStage::Open, "BridgeStartFailed"),
            (fake("refuse"), AttemptStage::Handshake, "BridgeFailed"),
            (fake("ok"), AttemptStage::Read, "ReadFailed"),
        ] {
            let (status, attempts) = fake.probe(Some(&here));
            assert_eq!(status, ProviderStatus::Failed, "{code}");
            assert_eq!(last_code(&attempts), code);
            let (last, before) = attempts.split_last().unwrap();
            assert_eq!(last.stage, stage);
            assert_eq!(stages(before), READY[..before.len()]);

            if stage != AttemptStage::Read {
                let bridge = ProviderId::ConfiguredBridge;
                let (root, attempt) = open_local(bridge, std::process::id(), Some(&fake.config));
                assert_eq!(root.err().expect("no process fallback").code, code);
                assert_eq!(attempt.stage, stage);
            }
        }

        let bridge = ProviderId::ConfiguredBridge;
        let (status, attempts) = probe_local(bridge, std::process::id(), None, Some(&here));
        assert_eq!(status, ProviderStatus::NotConfigured);
        assert_eq!(
            stages(&attempts),
            [(AttemptStage::Configure, AttemptOutcome::NotConfigured)]
        );
    }
}

fn image(name: &str, base: u64, size: u64) -> ModuleInfo {
    ModuleInfo {
        name: name.into(),
        base,
        size,
        path: format!("C:\\game\\{name}"),
    }
}

/// A snapshot of one launch with these modules and `(base, kind, bytes)` regions.
fn capture(tag: &str, modules: &[ModuleInfo], regions: &[(u64, &str, Vec<u8>)]) -> Snapshot {
    Snapshot {
        schema: makingrest_access::snapshot::SNAPSHOT_SCHEMA,
        tag: tag.into(),
        pid: 42,
        process_start_time: Some(100),
        provider: None,
        binary_id: Some("abc".into()),
        taken_at: 0,
        modules: modules.to_vec(),
        regions: regions
            .iter()
            .map(|(base, kind, bytes)| SnapshotRegion {
                base: *base,
                size: bytes.len() as u64,
                protection: "rw".into(),
                kind: kind.to_string(),
                bytes: bytes.clone(),
            })
            .collect(),
        bytes: 0,
        truncated: false,
        skipped: Vec::new(),
    }
}

/// `len` bytes of `fill` with a `u32` at each of the offsets.
fn memory(len: usize, fill: u8, values: &[(usize, u32)]) -> Vec<u8> {
    let mut bytes = vec![fill; len];
    for (at, value) in values {
        bytes[*at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn addresses(result: &makingrest_access::DiffResult) -> Vec<u64> {
    result.changes.iter().map(|c| c.address).collect()
}

#[test]
fn a_module_loaded_between_snapshots_does_not_hide_or_fake_changes() {
    let game = image("game.exe", 0x10000, 0x100);
    let old_dll = image("lobby.dll", 0x20000, 0x40);
    let new_dll = image("match.dll", 0x20000, 0x80);
    let before = capture(
        "before",
        &[game.clone(), old_dll.clone()],
        &[
            (0x10000, "image", memory(0x100, 0, &[(0x10, 100)])),
            (0x20000, "image", memory(0x100, 1, &[])),
        ],
    );
    // One DLL left and another took its address. Past both of them a value changed.
    let after = capture(
        "after",
        &[game, new_dll.clone()],
        &[
            (0x10000, "image", memory(0x100, 0, &[(0x10, 85)])),
            (
                0x20000,
                "image",
                [memory(0x80, 9, &[]), memory(0x80, 1, &[(0x20, 7)])].concat(),
            ),
        ],
    );
    let result = diff(&before, &after, &DiffFilter::default()).unwrap();
    assert_eq!(addresses(&result), [0x10010, 0x200A0]);
    assert_eq!(result.changes[0].module.as_deref(), Some("game.exe"));
    assert_eq!(result.changes[0].rva, Some(0x10));
    assert_eq!(result.changes[1].module, None);
    assert_eq!(result.modules_loaded, [new_dll]);
    assert_eq!(result.modules_unloaded, [old_dll]);
    assert_eq!(result.bytes_compared, 0x180);

    // Asking about a module that changed has no answer, and says which one it was.
    let filter = |name: &str| DiffFilter {
        module: Some(name.into()),
        ..DiffFilter::default()
    };
    let err = diff(&before, &after, &filter("MATCH.dll")).unwrap_err();
    assert_eq!(err.code, "SnapshotModuleMismatch");
    assert!(err.message.contains("match.dll"), "{}", err.message);
    let kept = diff(&before, &after, &filter("game.exe")).unwrap();
    assert_eq!(addresses(&kept), [0x10010]);
}

#[test]
fn a_module_change_is_only_allowed_within_one_known_launch() {
    let game = image("game.exe", 0x10000, 0x40);
    let regions = [(0x10000, "image", memory(0x40, 0, &[]))];
    let before = capture("before", std::slice::from_ref(&game), &regions);
    let mut after = capture("after", &[game, image("late.dll", 0x20000, 0x40)], &regions);
    assert!(diff(&before, &after, &DiffFilter::default()).is_ok());
    after.process_start_time = None;
    let err = diff(&before, &after, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotModuleMismatch");
    assert!(err.message.contains("late.dll"), "{}", err.message);

    // A module list that could not be read says nothing about what was unloaded.
    after.process_start_time = before.process_start_time;
    after.modules.clear();
    let err = diff(&before, &after, &DiffFilter::default()).unwrap_err();
    assert_eq!(err.code, "SnapshotModuleMismatch");
}

#[test]
fn changes_are_found_when_a_region_grows_or_splits() {
    // The heap grew downwards, and a protection change split it in two.
    let before = capture(
        "before",
        &[],
        &[(
            0x5000,
            "private",
            memory(0x100, 0, &[(0x20, 100), (0x90, 5)]),
        )],
    );
    let after = capture(
        "after",
        &[],
        &[
            (0x4F00, "private", memory(0x180, 0, &[(0x120, 85)])),
            (0x5080, "private", memory(0x80, 0, &[(0x10, 6)])),
        ],
    );
    let result = diff(&before, &after, &DiffFilter::default()).unwrap();
    assert_eq!(addresses(&result), [0x5020, 0x5090]);
    assert_eq!(result.changes[0].delta, -15);
    assert_eq!(result.bytes_compared, 0x100);

    // Memory that was freed and mapped as something else did not change value.
    let remapped = capture("after", &[], &[(0x5000, "image", memory(0x100, 3, &[]))]);
    let result = diff(&before, &remapped, &DiffFilter::default()).unwrap();
    assert!(result.changes.is_empty());
    assert_eq!(result.no_change.unwrap().bytes_compared, 0);
}

struct MockDriverIo {
    mem: Mutex<HashMap<u64, Vec<u8>>>,
    writable: bool,
}

impl DriverIo for MockDriverIo {
    fn read(&self, addr: u64, len: usize) -> Result<Vec<u8>, String> {
        let mem = self.mem.lock().unwrap();
        let Some(bytes) = mem.get(&addr) else {
            return Err(format!("unmapped 0x{addr:x}"));
        };
        Ok(bytes[..len.min(bytes.len())].to_vec())
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> Result<(), String> {
        if !self.writable {
            return Err("read-only".into());
        }
        self.mem.lock().unwrap().insert(addr, bytes.to_vec());
        Ok(())
    }

    fn writable(&self) -> bool {
        self.writable
    }
}

#[test]
fn driver_root_reads_writes_and_reports_its_limits() {
    let mut mem = HashMap::new();
    mem.insert(0x5000u64, 42u32.to_le_bytes().to_vec());
    let root = DriverRoot::with_io(
        Box::new(MockDriverIo {
            mem: Mutex::new(mem),
            writable: true,
        }),
        7,
    );
    assert_eq!(root.info().kind, "driver");
    assert!(root.info().writable);
    let raw = root.read_exact(0x5000, 4).unwrap();
    let decoded = decode(ValueType::U32, &raw).unwrap();
    assert_eq!(decoded.value, 42);
    root.write(0x5000, &encode(ValueType::U32, "99").unwrap())
        .unwrap();
    let raw = root.read_exact(0x5000, 4).unwrap();
    assert_eq!(decode(ValueType::U32, &raw).unwrap().value, 99);
    assert_eq!(root.regions().unwrap_err().code, "Unsupported");
    assert_eq!(root.modules().unwrap_err().code, "Unsupported");
    assert_eq!(root.read(0x9000, 4).unwrap_err().code, "ReadFailed");

    let readonly = DriverRoot::with_io(
        Box::new(MockDriverIo {
            mem: Mutex::new(HashMap::new()),
            writable: false,
        }),
        7,
    );
    assert_eq!(
        readonly.write(0x5000, &[1]).unwrap_err().code,
        "DriverWriteUnsupported"
    );
    let _ = DriverConfig::default();
}

mod pointer_path {
    use super::*;
    use makingrest_access::resolve_pointer_path;
    use makingrest_wbcore::{AddressRef, PointerPath, WbResult};

    /// 64 bytes of `game.exe` at 0x1000 with a pointer at each of the addresses.
    fn root(pointers: &[(u64, u64)]) -> FakeRoot {
        let mut bytes = vec![0; 0x40];
        for (addr, pointer) in pointers {
            let at = (addr - 0x1000) as usize;
            bytes[at..at + 8].copy_from_slice(&pointer.to_le_bytes());
        }
        FakeRoot {
            base: 0x1000,
            data: Arc::new(Mutex::new(bytes)),
            modules: vec![image("game.exe", 0x1000, 0x40)],
        }
    }

    /// Follows `offsets` from `game.exe+0x8`.
    fn follow(root: &FakeRoot, offsets: &[u64]) -> WbResult<u64> {
        let base = AddressRef::module_rva("game.exe", 0x8);
        resolve_pointer_path(root, &PointerPath::new(base, offsets.to_vec()))
    }

    fn assert_unreadable(result: WbResult<u64>, message: &str) {
        let err = result.unwrap_err();
        assert_eq!(err.code, "PointerUnreadable");
        assert_eq!(err.message, message);
    }

    #[test]
    fn no_offsets_give_the_base_without_a_read() {
        assert_eq!(follow(&root(&[]), &[]).unwrap(), 0x1008);
        // Nothing is mapped here, so a read would fail.
        let path = PointerPath::new(AddressRef::absolute(0x9000), vec![]);
        assert_eq!(resolve_pointer_path(&root(&[]), &path).unwrap(), 0x9000);
    }

    #[test]
    fn every_offset_but_the_last_is_dereferenced() {
        // The final address is not read, so it may be unmapped.
        let one = root(&[(0x1008, 0x9000)]);
        assert_eq!(follow(&one, &[0x10]).unwrap(), 0x9010);

        let chain = root(&[(0x1008, 0x1010), (0x1018, 0x1020), (0x1030, 0x9000)]);
        assert_eq!(follow(&chain, &[0x8, 0x4]).unwrap(), 0x1024);
        assert_eq!(follow(&chain, &[0x8, 0x10, 0x4]).unwrap(), 0x9004);
        let path = PointerPath::new(AddressRef::absolute(0x1008), vec![0x8, 0x4]);
        assert_eq!(resolve_pointer_path(&chain, &path).unwrap(), 0x1024);
    }

    #[test]
    fn a_null_pointer_stops_the_path() {
        assert_unreadable(
            follow(&root(&[]), &[0x10]),
            "pointer step 0 at 0x1008 could not be read: null pointer",
        );
        assert_unreadable(
            follow(&root(&[(0x1008, 0x1010)]), &[0x8, 0x4]),
            "pointer step 1 at 0x1018 could not be read: null pointer",
        );
    }

    #[test]
    fn an_overflowing_offset_is_rejected() {
        let high = root(&[(0x1008, u64::MAX - 1)]);
        assert_eq!(follow(&high, &[1]).unwrap(), u64::MAX);
        let message = "pointer step 1 at 0xfffffffffffffffe could not be read: offset overflowed";
        assert_unreadable(follow(&high, &[2]), message);
        assert_unreadable(follow(&high, &[2, 0]), message);
        assert_unreadable(
            follow(&root(&[(0x1008, 0x1010), (0x1018, u64::MAX)]), &[0x8, 1]),
            "pointer step 2 at 0xffffffffffffffff could not be read: offset overflowed",
        );
    }

    #[test]
    fn a_missing_module_keeps_its_own_error() {
        let base = AddressRef::module_rva("other.dll", 0x8);
        for offsets in [vec![], vec![0x10]] {
            let path = PointerPath::new(base.clone(), offsets);
            let err = resolve_pointer_path(&root(&[]), &path).unwrap_err();
            assert_eq!(err.code, "ModuleNotFound");
        }
    }

    #[test]
    fn a_short_or_failed_read_names_its_step() {
        // Only four bytes are left at 0x103c.
        let path = PointerPath::new(AddressRef::absolute(0x103C), vec![0x10]);
        assert_unreadable(
            resolve_pointer_path(&root(&[]), &path),
            "pointer at 0x103c could not be read: wanted 8 bytes at 0x103c, got 4",
        );
        assert_unreadable(
            follow(&root(&[(0x1008, 0x1030)]), &[0xC, 0x4]),
            "pointer step 1 at 0x103c could not be read: wanted 8 bytes at 0x103c, got 4",
        );
        assert_unreadable(
            follow(&root(&[(0x1008, 0x9000)]), &[0x0, 0x4]),
            "pointer step 1 at 0x9000 could not be read: could not read 8 bytes at 0x9000: \
             out of range",
        );
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use makingrest_access::roots::process::{ProcessRoot, find_process};
    use makingrest_wbcore::AddressRef;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};

    struct Fixture {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<std::process::ChildStdout>,
        values: HashMap<String, u64>,
    }

    impl Fixture {
        /// Sends one command and waits for the fixture's `OK` reply.
        fn command(&mut self, line: &str) {
            writeln!(self.stdin, "{line}").unwrap();
            self.stdin.flush().unwrap();
            let mut reply = String::new();
            for _ in 0..10 {
                reply.clear();
                let n = self.stdout.read_line(&mut reply).unwrap();
                assert!(n > 0, "fixture exited while handling {line}");
                if reply.trim_start().starts_with("OK") {
                    return;
                }
            }
            panic!("fixture did not acknowledge {line}");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = writeln!(self.stdin, "quit");
            let _ = self.stdin.flush();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn start_fixture() -> Fixture {
        let exe = env!("CARGO_BIN_EXE_makingrest-target-fixture");
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut values = HashMap::new();
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "fixture exited before READY");
            let line = line.trim().to_string();
            if line == "READY" {
                break;
            }
            let mut parts = line.split_whitespace();
            if let (Some(k), Some(v)) = (parts.next(), parts.next()) {
                let parsed = if let Some(hex) = v.strip_prefix("0x") {
                    u64::from_str_radix(hex, 16).unwrap_or(0)
                } else {
                    v.parse::<u64>().unwrap_or(0)
                };
                values.insert(k.to_string(), parsed);
            }
        }
        assert!(values.contains_key("PID"), "fixture did not print PID");
        Fixture {
            child,
            stdin,
            stdout: reader,
            values,
        }
    }

    #[test]
    fn process_root_reads_writes_regions_modules_and_pointer_chains() {
        let mut fixture = start_fixture();
        let pid = fixture.values["PID"] as u32;
        let root = ProcessRoot::open(pid).unwrap();
        assert_eq!(root.info().kind, "process");
        let modules = root.modules().unwrap();
        let module =
            makingrest_access::roots::find_module(&modules, "makingrest-target-fixture").unwrap();
        assert_eq!(module.base, fixture.values["BASE"]);

        let data_va = makingrest_access::roots::module_rva(
            &modules,
            "makingrest-target-fixture",
            fixture.values["DATA_RVA"],
        )
        .unwrap();
        assert_eq!(data_va, fixture.values["DATA"]);

        let read = |rva_key: &str, ty: ValueType| -> Vec<u8> {
            let va = makingrest_access::roots::module_rva(
                &modules,
                "makingrest-target-fixture",
                fixture.values[rva_key],
            )
            .unwrap();
            let size = ty.fixed_size().unwrap_or(16);
            root.read_exact(va, size).unwrap()
        };
        assert_eq!(
            decode(ValueType::U32, &read("HEALTH_RVA", ValueType::U32))
                .unwrap()
                .value,
            100
        );
        assert_eq!(
            decode(ValueType::F32, &read("SPEED_RVA", ValueType::F32))
                .unwrap()
                .value,
            12.5
        );
        assert_eq!(
            decode(ValueType::CStr, &read("NAME_RVA", ValueType::CStr))
                .unwrap()
                .value,
            "makingrest"
        );
        let wide_va = makingrest_access::roots::module_rva(
            &modules,
            "makingrest-target-fixture",
            fixture.values["WIDE_RVA"],
        )
        .unwrap();
        let wide = root.read(wide_va, 32).unwrap();
        assert_eq!(decode(ValueType::WStr, &wide).unwrap().value, "fixture");

        // Pointer chain: data+0x10 -> inner, then inner+0x4 = score.
        let ptr_va = makingrest_access::roots::module_rva(
            &modules,
            "makingrest-target-fixture",
            fixture.values["NEXT_RVA"],
        )
        .unwrap();
        let inner = u64::from_le_bytes(root.read_exact(ptr_va, 8).unwrap().try_into().unwrap());
        assert_eq!(inner, fixture.values["INNER"]);
        let score = root.read_exact(inner + 4, 4).unwrap();
        assert_eq!(decode(ValueType::U32, &score).unwrap().value, 777);

        // AddressRef resolution uses module+RVA.
        let health_ref =
            AddressRef::module_rva("makingrest-target-fixture", fixture.values["HEALTH_RVA"]);
        let health_va = makingrest_access::roots::resolve_address(&root, &health_ref).unwrap();
        assert_eq!(health_va, fixture.values["DATA"] + 4);

        // Regions include the committed data page, readable.
        let regions = root.regions().unwrap();
        let region = regions
            .iter()
            .find(|r| r.contains(health_va))
            .expect("region contains data");
        assert!(region.readable());
        assert_eq!(region.state, "commit");

        // Write through the handle, confirm with a second read.
        root.write(health_va, &85u32.to_le_bytes()).unwrap();
        assert_eq!(
            decode(ValueType::U32, &root.read_exact(health_va, 4).unwrap())
                .unwrap()
                .value,
            85
        );

        // The process itself sees the same bytes: setting health via stdin shows up here.
        fixture.command("set 120");
        let v = decode(ValueType::U32, &root.read_exact(health_va, 4).unwrap()).unwrap();
        assert_eq!(v.value, 120);

        // `touch` calls the writer at the printed RVA.
        fixture.command("touch");
        let v = decode(ValueType::U32, &root.read_exact(health_va, 4).unwrap()).unwrap();
        assert_eq!(v.value, 119);
        let writer_va = makingrest_access::roots::module_rva(
            &modules,
            "makingrest-target-fixture",
            fixture.values["WRITER_RVA"],
        )
        .unwrap();
        assert_eq!(writer_va, fixture.values["WRITER"]);

        // The process name lookup finds the fixture.
        assert!(find_process("makingrest-target-fixture").is_ok());
    }

    #[test]
    fn wrong_pid_is_process_not_found() {
        let err = ProcessRoot::open(0xFFF0_0000).unwrap_err();
        assert_eq!(err.code, "ProcessNotFound", "{err}");
    }

    #[test]
    fn open_local_opens_the_process_and_reports_the_attempt() {
        use makingrest_access::{
            AttemptOutcome, AttemptStage, ProviderId, ProviderStatus, open_auto, open_local,
        };

        let fixture = start_fixture();
        let pid = fixture.values["PID"] as u32;
        let (root, attempt) = open_local(ProviderId::Process, pid, None);
        let root = root.unwrap();
        assert_eq!(root.info(), ProcessRoot::open(pid).unwrap().info());
        let health = root.read_exact(fixture.values["DATA"] + 4, 4).unwrap();
        assert_eq!(decode(ValueType::U32, &health).unwrap().value, 100);
        assert_eq!(attempt.provider, ProviderId::Process);
        assert_eq!(attempt.stage, AttemptStage::Open);
        assert_eq!(attempt.outcome, AttemptOutcome::Succeeded);
        assert_eq!(attempt.error, None);
        // Opening is not a read, so it does not count as validated.
        assert_eq!(attempt.status(), ProviderStatus::Unprobed);

        // A failed open keeps the error callers of `open_auto` already see.
        let missing = 0xFFF0_0000;
        let (root, attempt) = open_local(ProviderId::Process, missing, None);
        let err = root.err().unwrap();
        assert_eq!(err, ProcessRoot::open(missing).unwrap_err());
        assert_eq!(open_auto(missing).err().unwrap(), err);
        assert_eq!(attempt.provider, ProviderId::Process);
        assert_eq!(attempt.stage, AttemptStage::Open);
        assert_eq!(attempt.outcome, AttemptOutcome::Failed);
        assert_eq!(attempt.error, Some(err));
    }

    #[test]
    fn probing_the_process_reads_known_bytes() {
        use makingrest_access::{
            AttemptOutcome, AttemptStage, KnownBytes, ProviderId, ProviderStatus, probe_local,
        };

        let fixture = start_fixture();
        let pid = fixture.values["PID"] as u32;
        let probe = |known: Option<&KnownBytes>| {
            let (status, attempts) = probe_local(ProviderId::Process, pid, None, known);
            let stages: Vec<_> = attempts.iter().map(|a| (a.stage, a.outcome)).collect();
            (status, stages)
        };
        let open = (AttemptStage::Open, AttemptOutcome::Succeeded);
        let read = |outcome| (AttemptStage::Read, outcome);
        let health = KnownBytes {
            address: fixture.values["DATA"] + 4,
            bytes: 100u32.to_le_bytes().to_vec(),
        };
        assert_eq!(probe(None), (ProviderStatus::Unprobed, vec![open]));
        assert_eq!(
            probe(Some(&health)),
            (
                ProviderStatus::Validated,
                vec![open, read(AttemptOutcome::Succeeded)]
            )
        );
        let unmapped = KnownBytes {
            address: 0x10,
            ..health
        };
        assert_eq!(
            probe(Some(&unmapped)),
            (
                ProviderStatus::Failed,
                vec![open, read(AttemptOutcome::Failed)]
            )
        );
    }

    #[test]
    fn open_auto_falls_back_to_the_process_handle_without_ce() {
        let root = makingrest_access::open_auto(std::process::id()).unwrap();
        assert!(matches!(root.info().kind.as_str(), "process" | "ce"));
    }
}
