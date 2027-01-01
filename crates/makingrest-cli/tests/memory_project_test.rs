//! Memory v2 phase 1 end to end: a state folder holding a store written by the schema
//! v2 code, and a run in a folder named `app`. The store is backed up and migrated, the
//! run gets a project id, and the legacy `project:app` records are claimed by it.

mod common;

use makingrest_memory::{ProjectIdentity, RecordId, Scope, SqliteStore};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn makingrest(args: &[&str], state: &Path) -> Output {
    let mut args = args.to_vec();
    let external = args
        .windows(2)
        .find(|pair| pair[0] == "--mode")
        .is_none_or(|pair| pair[1] == "external");
    if args.first() == Some(&"run") && external {
        args.splice(1..1, ["--runtime-driver", "ironshield"]);
    }
    if args.first() == Some(&"run") {
        common::offline(state);
    }
    Command::new(env!("CARGO_BIN_EXE_makingrest"))
        .args(args)
        .arg("--state-dir")
        .arg(state)
        .env_remove("OPENROUTER_API_KEY")
        .env("MAKINGREST_KEY_STORE", "none")
        .env_remove("OPENROUTER_BASE_URL")
        .env_remove("MAKINGREST_CONFIG")
        .env_remove("MAKINGREST_HOME")
        .output()
        .expect("the makingrest binary runs")
}

fn shown(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Exit code of a run the model finished with nothing to prove it: no checks here.
const NEEDS_REVIEW: Option<i32> = Some(8);

#[test]
fn a_run_migrates_a_v2_store_and_claims_its_folder_records() {
    let base = tempfile::tempdir().unwrap();
    let work = base.path().join("app");
    fs::create_dir_all(&work).unwrap();
    let state = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/memory/v2/memory.db");
    let db = state.path().join("memory.db");
    fs::copy(fixture, &db).unwrap();

    let script = base.path().join("script.json");
    fs::write(
        &script,
        r#"[{"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}]"#,
    )
    .unwrap();
    let model = format!("fake:{}", script.display());
    let out = makingrest(
        &[
            "run",
            "--goal",
            "say done",
            "--model",
            &model,
            "--quiet",
            "--workdir",
            work.to_str().unwrap(),
        ],
        state.path(),
    );
    assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let identity = ProjectIdentity::resolve(&work);
    assert!(
        stderr.contains(&format!("memory project app ({})", identity.id)),
        "{stderr}"
    );

    assert!(SqliteStore::backup_path_for(&db).exists());
    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(store.schema_version().unwrap(), 6);
    let lesson = store.get(RecordId(2)).unwrap();
    assert_eq!(lesson.body.scope, Scope::Project(identity.id.clone()));
    assert_eq!(
        store.unclaimed_projects().unwrap(),
        vec![("other".to_string(), 2)]
    );
    let projects = store.projects().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "app");

    let stats = makingrest(&["memory", "stats"], state.path());
    assert!(stats.status.success(), "{}", shown(&stats));
    let text = String::from_utf8_lossy(&stats.stdout);
    assert!(
        text.contains(&format!("project:app: 7 (id {})", identity.id)),
        "{text}"
    );
    assert!(text.contains("project:other: 2"), "{text}");
}
