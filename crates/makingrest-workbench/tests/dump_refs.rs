//! `dump refs`: which stored fields of an IL2CPP game lead to a class.

#[path = "support/envelope_check.rs"]
mod envelope_check;

use envelope_check::assert_error;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const DUMP: &str = r#"
// Image 0: TalkSystem.dll - 0
// Image 1: Assembly-CSharp.dll - 1

// Namespace: TalkSystem
public class Speaker // TypeDefIndex: 0
{
	// Fields
	private hzm who; // 0x10
}

// Namespace: 
public class hzm // TypeDefIndex: 1
{
	// Fields
	private hnn <bfmm>k__BackingField; // 0x30
}

// Namespace: 
public class hnn // TypeDefIndex: 2
{}

// Namespace: 
public class hzk // TypeDefIndex: 3
{
	// Fields
	private static hzk bfka; // 0x0
	private Dictionary<int, hzm> bfla; // 0x18
}

// Namespace: One
public class Twin // TypeDefIndex: 4
{}

// Namespace: Two
public class Twin // TypeDefIndex: 5
{}
"#;

fn dump(dir: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_makingrest-wb"))
        .arg("dump")
        .args(args)
        .arg("--binary")
        .arg(dir.join("GameAssembly.dll"))
        .env("MAKINGREST_HOME", dir)
        .env("MAKINGREST_WORKBENCH_DIR", dir.join("wb"))
        .env("MAKINGREST_DB", dir.join("binary.db"))
        .env_remove("MAKINGREST_RUN_ID")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        let stderr = String::from_utf8_lossy(&out.stderr);
        panic!("{args:?}: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    (out.status.code().unwrap_or(-1), value)
}

#[test]
fn a_stored_dump_says_what_leads_to_a_class() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::write(dir.join("GameAssembly.dll"), "a game").unwrap();
    #[track_caller]
    fn refuses(dir: &Path, args: &[&str], code: &str) {
        let (exit, value) = dump(dir, args);
        assert_error(&value);
        assert_eq!((exit, &value["code"]), (1, &json!(code)), "{value}");
    }
    refuses(dir, &["refs", "hzm"], "DumpUnavailable");

    let file = dir.join("dump.cs");
    std::fs::write(&file, DUMP).unwrap();
    let (exit, value) = dump(dir, &["import", "--file", file.to_str().unwrap()]);
    assert_eq!(exit, 0, "{value}");
    // The stored facts answer, not the file.
    std::fs::remove_file(&file).unwrap();

    let (exit, value) = dump(dir, &["refs", "hzm", "--exclude-namespace", "TalkSystem"]);
    assert_eq!((exit, &value["ok"]), (0, &json!(true)), "{value}");
    assert_eq!(value["class"]["name"], "hzm");
    assert_eq!(value["references"], json!([]));
    assert_eq!(value["filtered"], 1);
    assert_eq!(value["by_namespace"], json!({"TalkSystem": 1, "global": 1}));
    assert_eq!(
        value["collections"],
        json!([{"class": "hzk", "field": "bfla", "offset": "0x18",
                "ty": "Dictionary<int, hzm>", "how": "dictionary_value", "key": "int"}])
    );
    assert_eq!(value["owners"][0]["start"], "static");
    assert_eq!(value["owners"][0]["path"][0]["field"], "bfka");

    let (exit, value) = dump(dir, &["refs", "hzm", "--limit", "1"]);
    assert_eq!(exit, 0, "{value}");
    assert_eq!(value["owners"].as_array().unwrap().len(), 1);
    assert_eq!(value["owner_count"], 2);
    assert_eq!(value["truncated"], true);

    let (_, value) = dump(dir, &["refs", "hnn"]);
    assert_eq!(value["references"][0]["class"], "hzm");
    assert_eq!(value["references"][0]["offset"], "0x30");

    refuses(dir, &["refs", "hzz"], "StructNotFound");
    refuses(dir, &["refs", "Twin"], "StructAmbiguous");
}
