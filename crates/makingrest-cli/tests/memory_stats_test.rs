//! `makingrest memory stats` on a real state folder, made by two fake runs that hit the
//! same failing command.

mod common;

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
fn memory_stats_prints_numbers_for_a_state_folder() {
    let work = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let script = work.path().join("script.json");
    fs::write(
        &script,
        r#"[
            {"tool_calls": [{"name": "shell", "arguments": {"command": "exit 3"}}]},
            {"tool_calls": [{"name": "finish", "arguments": {"summary": "done"}}]}
        ]"#,
    )
    .unwrap();
    let model = format!("fake:{}", script.display());
    for _ in 0..2 {
        let out = makingrest(
            &[
                "run",
                "--goal",
                "try the command",
                "--model",
                &model,
                "--project",
                "demo",
                "--quiet",
                "--workdir",
                work.path().to_str().unwrap(),
            ],
            state.path(),
        );
        assert_eq!(out.status.code(), NEEDS_REVIEW, "{}", shown(&out));
    }

    let out = makingrest(&["memory", "stats"], state.path());
    assert!(out.status.success(), "{}", shown(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("runs: 2"), "{text}");
    assert!(text.contains("memory_tokens: "), "{text}");
    // The second run hit the failure the first one recorded.
    assert!(
        text.contains("repeat_rate: 0.50 (1 of 2 distinct failures"),
        "{text}"
    );
    assert!(text.contains("project:demo: 1"), "{text}");

    let one = makingrest(&["memory", "stats", "--project", "other"], state.path());
    assert!(one.status.success(), "{}", shown(&one));
    assert!(String::from_utf8_lossy(&one.stdout).contains("runs: 0"));

    // The flag form of the memory command still works next to the subcommand.
    let list = makingrest(&["memory"], state.path());
    assert!(list.status.success(), "{}", shown(&list));
    assert!(String::from_utf8_lossy(&list.stdout).contains("exit 3"));
}
