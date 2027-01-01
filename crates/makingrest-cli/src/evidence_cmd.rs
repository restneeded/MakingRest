//! `makingrest evidence`: reads stored results by handle, outside a run.

use crate::{load_config, memory_path, re_tools, state_dir_or_default};
use clap::{Args, Subcommand};
use makingrest_core::paths;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Args)]
pub struct EvidenceArgs {
    #[command(subcommand)]
    action: EvidenceAction,
}

#[derive(Subcommand)]
enum EvidenceAction {
    /// Query a stored JSON result: pick rows by path, filter them, and choose fields.
    /// Prints one page as JSON, the same answer the re_evidence_query tool gives.
    Query(QueryArgs),
}

#[derive(Args)]
struct QueryArgs {
    /// The result's handle: rs_ and 12 hex digits.
    handle: String,
    /// Path to the rows, such as frames[*].actors[*]. Without it, the whole result.
    #[arg(long)]
    path: Option<String>,
    /// A field to print, as a path inside a row. Repeat for more.
    #[arg(long, value_name = "PATH")]
    select: Vec<String>,
    /// Keep rows where a field equals a value, as PATH=VALUE. The value is read as JSON
    /// when it is JSON, and as text otherwise. Repeat for more.
    #[arg(long, value_name = "PATH=VALUE")]
    eq: Vec<String>,
    /// Keep rows where a field is null or absent. Repeat for more.
    #[arg(long, value_name = "PATH")]
    null: Vec<String>,
    /// Keep rows where a field is present and not null. Repeat for more.
    #[arg(long, value_name = "PATH")]
    not_null: Vec<String>,
    /// Most rows to print, up to 200.
    #[arg(long)]
    limit: Option<usize>,
    /// The next_cursor of the last page, to go on from there.
    #[arg(long)]
    cursor: Option<String>,
    /// Also keep every matching row as a new stored result.
    #[arg(long)]
    save: bool,
    /// Look in this run's folder first, and save there.
    #[arg(long)]
    run: Option<String>,
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Config file to read instead of config.toml in the state folder.
    #[arg(long)]
    config: Option<PathBuf>,
}

impl QueryArgs {
    /// The arguments as the tool takes them.
    fn tool_args(&self) -> Result<Value, String> {
        let mut filters = Vec::new();
        for text in &self.eq {
            let (path, value) = text
                .split_once('=')
                .ok_or_else(|| format!("--eq takes PATH=VALUE, not `{text}`"))?;
            let value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
            filters.push(json!({"path": path, "eq": value}));
        }
        filters.extend(self.null.iter().map(|p| json!({"path": p, "null": true})));
        filters.extend(
            self.not_null
                .iter()
                .map(|p| json!({"path": p, "null": false})),
        );
        Ok(json!({
            "handle": self.handle,
            "path": self.path,
            "select": self.select,
            "where": filters,
            "limit": self.limit,
            "cursor": self.cursor,
            "save": self.save,
        }))
    }
}

pub fn cmd_evidence(args: EvidenceArgs) -> Result<ExitCode, String> {
    let EvidenceAction::Query(args) = args.action;
    println!("{}", query(&args)?);
    Ok(ExitCode::SUCCESS)
}

fn query(args: &QueryArgs) -> Result<String, String> {
    let tool_args = args.tool_args()?;
    let state_dir = state_dir_or_default(args.state_dir.clone())?;
    let (config, _) = load_config(args.config.clone(), &state_dir)?;
    // A query outside a run keeps its saved results beside the runs, in the same index.
    let (folder, run_id) = match &args.run {
        Some(run) => {
            let dir = paths::run_dir(&state_dir, run);
            if !dir.is_dir() {
                return Err(format!("no run {run} under {}", state_dir.display()));
            }
            (dir, run.as_str())
        }
        None => (state_dir.join("evidence"), "cli"),
    };
    // Looking something up does not create a memory database.
    let memory = Some(memory_path(&state_dir, &config)).filter(|db| db.is_file());
    let cfg = re_tools::re_config(&config, &state_dir, memory.as_deref(), &folder, run_id);
    let out = makingrest_tools::re::ReToolkit::new(cfg).call(
        "re_evidence_query",
        &tool_args,
        &state_dir,
        &|| false,
    );
    if out.ok {
        Ok(out.content)
    } else {
        Err(out.content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::Parser;
    use makingrest_memory::SqliteStore;
    use std::path::Path;

    fn ask(state: &Path, rest: &[&str]) -> Result<Value, String> {
        let state = state.display().to_string();
        let mut line = vec!["makingrest", "evidence", "query", "--state-dir", &state];
        line.extend(rest);
        let Command::Evidence(args) = Cli::try_parse_from(line).unwrap().command else {
            panic!("not an evidence command");
        };
        let EvidenceAction::Query(args) = args.action;
        query(&args).map(|text| serde_json::from_str(&text).unwrap())
    }

    #[test]
    fn a_stored_result_is_queried_and_saved_from_the_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let missing = ask(state, &["rs_000000000000"]).unwrap_err();
        assert!(missing.contains("no stored result"), "{missing}");
        let db = state.join(crate::MEMORY_DB);
        assert!(!db.exists());

        drop(SqliteStore::open(&db).unwrap());
        let text = json!({"rows": [
            {"id": 1, "name": "a", "owner": null},
            {"id": 2, "name": "b", "owner": "x"},
            {"id": 3, "name": "b"},
        ]})
        .to_string();
        let file = state.join("body.json");
        std::fs::write(&file, &text).unwrap();
        let handle =
            makingrest_tools::re::spill::index_file(&db, &file, &text, "workbench mem").unwrap();

        let out = ask(
            state,
            &[
                &handle, "--path", "rows[*]", "--select", "id", "--eq", "name=b", "--null",
                "owner", "--save",
            ],
        )
        .unwrap();
        assert_eq!(out["rows"], json!([{"id": 3}]));
        assert_eq!(out["source"]["tool"], "workbench mem");
        let saved = out["saved"]["handle"].as_str().unwrap();
        let again = ask(state, &[saved, "--path", "rows[*].id"]).unwrap();
        assert_eq!(again["rows"], json!([3]));
        assert_eq!(again["source"]["derived_from"], json!(handle));

        let set = ask(
            state,
            &[&handle, "--path", "rows[*]", "--not-null", "owner"],
        )
        .unwrap();
        assert_eq!(set["total"], 1);
        assert!(ask(state, &[&handle, "--eq", "name"]).is_err());
        assert!(ask(state, &[&handle, "--path", "rows["]).is_err());
        assert!(ask(state, &[&handle, "--run", "none"]).is_err());
    }
}
