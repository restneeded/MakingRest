//! Profiles stored by version 2.0.7 still load, and match what this version resolves. The
//! fixture is that version's own output and holds names retired since: the capabilities
//! `analysis_call_graph` and `memory_ce_bridge`, the tool `re_trace`, and the helper `ce`.

use makingrest_wbcore::{
    AntiCheatClass, EngineFamily, Mode, ProfileInputs, ToolProfile, WorkbenchSettings, prompt,
    resolve,
};
use serde_json::{Value, json};

const STORED: &str = include_str!("fixtures/stored_profiles_2_0_7.json");

/// The choices each stored profile was resolved from, in the fixture's order.
fn choices() -> [ProfileInputs; 5] {
    let row = |mode, engine, anti_cheat, preferred_mode, on| ProfileInputs {
        mode,
        engine,
        anti_cheat,
        preferred_mode,
        target_kind: None,
        menu_template: on,
        visual_goal: on,
        allow_control: on,
    };
    use {AntiCheatClass as A, EngineFamily as E, Mode as M};
    [
        row(M::External, None, None, None, false),
        row(M::External, Some(E::DotNet), Some(A::UserMode), None, false),
        row(
            M::Internal,
            Some(E::Unreal),
            Some(A::Kernel),
            Some(M::Dma),
            true,
        ),
        row(M::Internal, Some(E::UnityMono), None, None, false),
        row(
            M::Dma,
            Some(E::UnityIl2Cpp),
            Some(A::DmaAware),
            Some(M::External),
            true,
        ),
    ]
}

#[test]
fn the_fixture_holds_the_retired_names() {
    for name in ["analysis_call_graph", "memory_ce_bridge", "re_trace", "ce"] {
        assert!(STORED.contains(&format!("\"{name}\"")), "{name}");
    }
}

#[test]
fn stored_profiles_load_as_this_version_resolves_them() {
    let stored: Vec<Value> = serde_json::from_str(STORED).unwrap();
    assert_eq!(stored.len(), choices().len());
    for (stored, inputs) in stored.into_iter().zip(choices()) {
        let expected = resolve(&inputs);
        let read: ToolProfile = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(read, expected);
        let text = serde_json::to_string(&read).unwrap();
        assert_eq!(serde_json::from_str::<ToolProfile>(&text).unwrap(), read);

        // The same profile inside the settings a run is resumed from.
        let mut settings = serde_json::to_value(WorkbenchSettings {
            enabled: true,
            mode: inputs.mode,
            ..WorkbenchSettings::default()
        })
        .unwrap();
        settings["cheat_engine_lifecycle"] = json!("session");
        settings["cheat_engine_visible"] = json!(false);
        settings["profile"] = stored;
        let settings: WorkbenchSettings = serde_json::from_value(settings).unwrap();
        assert_eq!(settings.profile.as_ref(), Some(&expected));
        let current = WorkbenchSettings {
            profile: Some(expected),
            ..settings.clone()
        };
        assert_eq!(prompt(&settings), prompt(&current));
    }
}

/// A profile that held every tool of its version is resumed with every tool of this one.
#[test]
fn a_whole_profile_gains_the_tools_added_since() {
    let current = resolve(&ProfileInputs::default());
    let added = [
        "re_evidence_query",
        "re_analysis_schema",
        "re_analysis_compose",
        "re_analysis_case",
        "re_analysis_start",
        "re_analysis_collect",
        "re_binary_diff",
    ];
    // Stored before any of them, and by each version that had only the first few.
    for had in 0..added.len() {
        let mut stored = serde_json::to_value(&current).unwrap();
        stored["re_tools"]
            .as_array_mut()
            .unwrap()
            .retain(|name| !added[had..].iter().any(|added| name == added));
        assert_eq!(
            stored["re_tools"].as_array().unwrap().len(),
            current.re_tools.len() - added.len() + had
        );
        let read: ToolProfile = serde_json::from_value(stored).unwrap();
        assert_eq!(read, current);
    }
}

#[test]
fn a_cut_down_profile_keeps_the_rest_of_its_own_choices() {
    let mut stored: Value = serde_json::from_str::<Vec<Value>>(STORED)
        .unwrap()
        .remove(0);
    stored["capabilities"] = json!(["memory_ce_bridge", "static_tools"]);
    stored["re_tools"] = json!(["re_probe", "re_trace"]);
    stored["helper_commands"] = json!(["target", "ce", "build"]);
    stored["notes"] = json!(["A stored note."]);
    let read: ToolProfile = serde_json::from_value(stored).unwrap();
    let current = resolve(&ProfileInputs::default());
    let kept = |names: &[&str], now: &[String]| -> Vec<String> {
        let names = names.iter().map(|name| name.to_string());
        names.filter(|name| now.contains(name)).collect()
    };
    assert_eq!(
        read.re_tools,
        kept(&["re_probe", "re_trace"], &current.re_tools)
    );
    assert_eq!(
        read.helper_commands,
        kept(&["target", "ce", "build"], &current.helper_commands)
    );
    assert_eq!(read.notes, ["A stored note."]);
}

#[test]
fn a_capability_that_never_existed_is_still_an_error() {
    let mut stored: Value = serde_json::from_str::<Vec<Value>>(STORED)
        .unwrap()
        .remove(0);
    stored["capabilities"] = json!(["analysis_native", "analysis_bogus"]);
    let err = serde_json::from_value::<ToolProfile>(stored).unwrap_err();
    assert!(err.to_string().contains("analysis_bogus"), "{err}");
}
