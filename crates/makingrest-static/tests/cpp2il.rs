//! Reading what Cpp2IL writes about each method into its `dll_il_recovery` assemblies.

mod cpp2il_dll;

use cpp2il_dll::*;
use makingrest_static::clr::ClrAssembly;
use makingrest_static::clr::cpp2il::{BodyState, RecoveredMethod};

fn read(file: &str, bytes: &[u8]) -> Option<Vec<RecoveredMethod>> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file);
    std::fs::write(&path, bytes).unwrap();
    ClrAssembly::open(&path).unwrap().recovered_methods(file)
}

fn bodies(file: &str) -> Vec<Option<BodyState>> {
    let methods = [recovered(), stub(), failed(), getter()]
        .map(|il| method("M", &[&[INT]]).body(il))
        .into_iter()
        .chain([method("M", &[&[INT]])])
        .collect();
    let dll = assembly("Any", true, vec![ty("Game", "Player", methods)]);
    read(file, &dll).unwrap().iter().map(|m| m.body).collect()
}

#[test]
fn a_method_keeps_its_old_token_and_native_address() {
    let methods = vec![
        method("Hit", &[&[BOOL], &[FLOAT], &class(0)])
            .token(0x0600_0A01)
            .at(0x1200, 0x4C)
            .body(with_issue()),
        method("Plain", &[&[VOID]]).body(stub()),
    ];
    let dll = assembly("Game", true, vec![ty("Game", "Player", methods)]);
    let read = read("Game.dll", &dll).unwrap();
    // The methods Cpp2IL injects are not the game's.
    assert_eq!(read.len(), 2);
    let hit = &read[0];
    assert_eq!(hit.class.full(), "Game.Player");
    assert_eq!(hit.name, "Hit");
    assert_eq!(hit.result.as_deref(), Some("bool"));
    assert_eq!(hit.params, ["float", "Player"]);
    assert_eq!(hit.output_token, 0x0600_0004);
    assert_eq!(hit.original_token, Some(0x0600_0A01));
    assert_eq!(hit.native_rva, Some(0x1200));
    assert_eq!(hit.native_offset, Some(0x600));
    assert_eq!(hit.native_length, Some(0x4C));
    assert_eq!(hit.body, Some(BodyState::Recovered));
    assert_eq!(hit.issues, 1);
    assert!(!hit.malformed);

    let plain = &read[1];
    assert_eq!((plain.original_token, plain.native_rva), (None, None));
    assert!(!plain.malformed);
}

#[test]
fn bodies_are_told_apart() {
    use BodyState::*;
    assert_eq!(
        bodies("Game.dll"),
        [
            Some(Recovered),
            Some(Stub),
            Some(Failed),
            None,
            Some(NoBody)
        ]
    );
    // Cpp2IL does not try to recover Unity's own modules.
    assert_eq!(
        bodies("UnityEngine.UI.dll"),
        [None, Some(Stub), Some(Failed), Some(Stub), Some(NoBody)]
    );
}

#[test]
fn a_token_that_is_not_a_method_is_malformed() {
    for text in ["0x02000001", "0x06000000", "06000001", "0x+6000001", "0x"] {
        let methods = vec![method("Hit", &[&[VOID]]).token_text(text).body(stub())];
        let dll = assembly("Game", true, vec![ty("Game", "Player", methods)]);
        let read = read("Game.dll", &dll).unwrap();
        assert!(read[0].malformed, "{text}");
        assert_eq!(read[0].original_token, None, "{text}");
    }
}

#[test]
fn other_assemblies_are_not_taken_for_recovered_ones() {
    let dll = assembly("Game", false, vec![ty("Game", "Player", Vec::new())]);
    assert!(read("Game.dll", &dll).is_none());
}
