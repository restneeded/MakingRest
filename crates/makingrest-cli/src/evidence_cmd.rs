//! `makingrest evidence`: reads stored results by handle, outside a run.

use crate::{load_config, memory_path, re_tools, state_dir_or_default};
use clap::{ArgGroup, Args, Subcommand};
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
    /// Query a stored JSON result: pick rows by path, filter them, join them to or
    /// compare them with another result, choose fields, and sort, deduplicate, or count them.
    /// Prints one page as JSON, the same answer the re_evidence_query tool gives.
    Query(Box<QueryArgs>),
}

#[derive(Args)]
#[command(group(ArgGroup::new("other").args(["join", "diff"])))]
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
    /// Pair each row that passes the filters with rows of this other stored result that
    /// have an equal key. Then --select, --sort, and --group paths start with left. or
    /// right. Whole numbers equal their 0x text; null and absent keys never match.
    #[arg(long, value_name = "HANDLE", requires = "join_path")]
    join: Option<String>,
    /// Path to the other result's rows, such as rows[*].
    #[arg(long, value_name = "PATH", requires = "join")]
    join_path: Option<String>,
    /// Compare the rows, as the state before, with rows of this other stored result, as the
    /// state after. Prints added, removed, changed, and unchanged records, and counts each.
    /// Keys are equal as with --join, and must be unique on both sides. Then --eq, --null,
    /// --select, --sort, and --group paths start with diff, key, changes, before., or after.
    #[arg(long, value_name = "HANDLE", requires = "diff_path")]
    diff: Option<String>,
    /// Path to the other result's rows, such as rows[*].
    #[arg(long, value_name = "PATH", requires = "diff")]
    diff_path: Option<String>,
    /// Compare only this field, as a path inside a row. Repeat for more.
    #[arg(
        long,
        value_name = "PATH",
        requires = "diff",
        conflicts_with = "ignore"
    )]
    compare: Vec<String>,
    /// Compare whole rows except this field. The path may hold *. Repeat for more.
    #[arg(long, value_name = "PATH", requires = "diff")]
    ignore: Vec<String>,
    /// Print only records of this kind. Repeat for more. The counts still cover all.
    #[arg(long, value_name = "KIND", requires = "diff", value_parser = ["added", "removed", "changed", "unchanged"])]
    diff_kind: Vec<String>,
    /// The key to join or compare on, as a path inside both rows.
    #[arg(long, value_name = "PATH", requires = "other", conflicts_with_all = ["left_key", "right_key"])]
    on: Option<String>,
    /// The key inside this result's rows, when the two differ.
    #[arg(long, value_name = "PATH", requires_all = ["other", "right_key"])]
    left_key: Option<String>,
    /// The key inside the other result's rows.
    #[arg(long, value_name = "PATH", requires_all = ["other", "left_key"])]
    right_key: Option<String>,
    /// inner drops rows without a match; left keeps them, with right null.
    #[arg(long, value_name = "KIND", requires = "join", value_parser = ["inner", "left"])]
    join_kind: Option<String>,
    /// Allow repeated keys in the other result, and print every match.
    #[arg(long, requires = "join")]
    join_many: bool,
    /// Order rows by a field, as PATH=asc or PATH=desc. Repeat for later keys. Null and
    /// absent values are always last. With --group, PATH is key or count.
    #[arg(long, value_name = "PATH=ORDER")]
    sort: Vec<String>,
    /// Keep only the first rows or groups, this many. Needs --sort or --group.
    #[arg(long, value_name = "N")]
    top: Option<usize>,
    /// Print each selected value once, with how many rows hold it.
    #[arg(long)]
    distinct: bool,
    /// Count rows by the value of one field, the largest groups first.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["select", "distinct"])]
    group: Option<String>,
    /// Most rows to print, up to 200.
    #[arg(long)]
    limit: Option<usize>,
    /// The next_cursor of the last page, to go on from there.
    #[arg(long)]
    cursor: Option<String>,
    /// Also keep the whole answer, not just this page, as a new stored result.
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
        let mut sort = Vec::new();
        for text in &self.sort {
            // From the end: a quoted key may hold an equals sign.
            let (path, order) = text
                .rsplit_once('=')
                .ok_or_else(|| format!("--sort takes PATH=asc or PATH=desc, not `{text}`"))?;
            sort.push(json!({"path": path, "order": order}));
        }
        let join = self.join.as_ref().map(|handle| {
            json!({
                "handle": handle,
                "path": self.join_path,
                "on": self.on,
                "left_key": self.left_key,
                "right_key": self.right_key,
                "kind": self.join_kind,
                "many": self.join_many,
            })
        });
        let diff = self.diff.as_ref().map(|handle| {
            json!({
                "handle": handle,
                "path": self.diff_path,
                "on": self.on,
                "left_key": self.left_key,
                "right_key": self.right_key,
                "compare": self.compare,
                "ignore": self.ignore,
                "kinds": self.diff_kind,
            })
        });
        Ok(json!({
            "handle": self.handle,
            "join": join,
            "diff": diff,
            "path": self.path,
            "select": self.select,
            "where": filters,
            "sort": sort,
            "top": self.top,
            "distinct": self.distinct,
            "group": self.group,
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
        let rows = [handle.as_str(), "--path", "rows[*]"];
        let with = |more: &[&str]| ask(state, &[&rows[..], more].concat());
        let top = with(&[
            "--select",
            "id",
            "--sort",
            "name=desc",
            "--sort",
            "id=asc",
            "--top",
            "2",
        ])
        .unwrap();
        assert_eq!(top["rows"], json!([{"id": 2}, {"id": 3}]));
        assert_eq!(top["before_top"], 3);
        let names = with(&["--select", "name", "--distinct"]).unwrap();
        assert_eq!(names["rows"], json!([{"name": "a"}, {"name": "b"}]));
        assert_eq!(names["counts"], json!([1, 2]));
        let groups = with(&["--group", "name", "--sort", "key=asc", "--limit", "1"]).unwrap();
        assert_eq!(groups["rows"], json!([{"key": "a", "count": 1}]));
        let cursor = groups["next_cursor"].as_str().unwrap();
        let next = with(&["--group", "name", "--sort", "key=asc", "--cursor", cursor]).unwrap();
        assert_eq!(next["rows"], json!([{"key": "b", "count": 2}]));
        assert!(with(&["--group", "name", "--cursor", cursor]).is_err());
        for bad in [["--sort", "id"], ["--sort", "id=up"], ["--top", "2"]] {
            assert!(with(&bad).is_err(), "{bad:?}");
        }
        let line = [
            "makingrest",
            "evidence",
            "query",
            "rs_0",
            "--group",
            "a",
            "--distinct",
        ];
        assert!(Cli::try_parse_from(line).is_err());

        let text = json!([{"owner": "x", "team": 1}, {"owner": "x", "team": 2}]).to_string();
        let file = state.join("teams.json");
        std::fs::write(&file, &text).unwrap();
        let teams = makingrest_tools::re::spill::index_file(&db, &file, &text, "teams").unwrap();
        let join = ["--join", &teams, "--join-path", "$[*]"];
        let joined = |more: &[&str]| with(&[&join[..], more].concat());
        let out = joined(&[
            "--on",
            "owner",
            "--join-kind",
            "left",
            "--join-many",
            "--select",
            "left.id",
            "--select",
            "right.team",
        ])
        .unwrap();
        assert_eq!(
            out["rows"],
            json!([
                {"left.id": 1, "right": null},
                {"left.id": 2, "right.team": 1},
                {"left.id": 2, "right.team": 2},
                {"left.id": 3, "right": null},
            ])
        );
        assert_eq!(out["right_source"]["tool"], "teams");
        let repeated = joined(&["--on", "owner"]).unwrap_err();
        assert!(repeated.contains("duplicate right key"), "{repeated}");
        let apart = joined(&["--left-key", "id", "--right-key", "team"]).unwrap();
        assert_eq!(apart["join"]["matched"], 2);
        assert!(joined(&[]).is_err());
        for bad in [
            &["--on", "id"][..],
            &["--join", "rs_1", "--on", "id"],
            &["--join", "rs_1", "--join-path", "a", "--left-key", "id"],
            &[
                "--join",
                "rs_1",
                "--join-path",
                "a",
                "--on",
                "id",
                "--join-kind",
                "outer",
            ],
        ] {
            let line = ["makingrest", "evidence", "query", "rs_0"];
            assert!(
                Cli::try_parse_from([&line, bad].concat()).is_err(),
                "{bad:?}"
            );
        }

        let text = json!({"now": [
            {"id": "0x2", "name": "b", "owner": "y"},
            {"id": 3, "name": "c"},
            {"id": 4, "name": "d"},
        ]})
        .to_string();
        let file = state.join("after.json");
        std::fs::write(&file, &text).unwrap();
        let after = makingrest_tools::re::spill::index_file(&db, &file, &text, "after").unwrap();
        let base = ["--diff", &after, "--diff-path", "now[*]"];
        let diff = |more: &[&str]| with(&[&base[..], more].concat());
        let out = diff(&["--on", "id", "--compare", "name", "--compare", "owner"]).unwrap();
        assert_eq!(
            out["rows"],
            json!([
                {"diff": "removed", "key": 1, "before": {"id": 1, "name": "a", "owner": null}},
                {"diff": "changed", "key": 2,
                    "changes": [{"path": "owner", "before": "x", "after": "y"}]},
                {"diff": "changed", "key": 3,
                    "changes": [{"path": "name", "before": "b", "after": "c"}]},
                {"diff": "added", "key": 4, "after": {"id": 4, "name": "d"}},
            ])
        );
        assert_eq!(out["at"], json!(["rows[0]", "rows[1]", "rows[2]", null]));
        assert_eq!(out["right_at"], json!([null, "now[0]", "now[1]", "now[2]"]));
        assert_eq!(out["right_source"]["tool"], "after");
        let some = diff(&[
            "--left-key",
            "id",
            "--right-key",
            "id",
            "--ignore",
            "owner",
            "--ignore",
            "id",
            "--diff-kind",
            "unchanged",
            "--diff-kind",
            "added",
            "--null",
            "before",
        ])
        .unwrap();
        assert_eq!(some["rows"][0]["key"], 4);
        assert_eq!(
            (&some["total"], &some["diff"]["unchanged"]),
            (&json!(1), &json!(1))
        );
        let repeated = diff(&["--on", "name"]).unwrap_err();
        assert!(repeated.contains("duplicate left key"), "{repeated}");
        assert!(diff(&[]).is_err());
        for bad in [
            &["--ignore", "a"][..],
            &["--diff", "rs_1", "--on", "id"],
            &["--diff-path", "a"],
            &["--diff", "rs_1", "--diff-path", "a", "--diff-kind", "moved"],
            &[
                "--diff",
                "rs_1",
                "--diff-path",
                "a",
                "--compare",
                "a",
                "--ignore",
                "b",
            ],
            &[
                "--diff",
                "rs_1",
                "--diff-path",
                "a",
                "--join",
                "rs_1",
                "--join-path",
                "a",
            ],
        ] {
            let line = ["makingrest", "evidence", "query", "rs_0"];
            assert!(
                Cli::try_parse_from([&line, bad].concat()).is_err(),
                "{bad:?}"
            );
        }

        assert!(ask(state, &[&handle, "--eq", "name"]).is_err());
        assert!(ask(state, &[&handle, "--path", "rows["]).is_err());
        assert!(ask(state, &[&handle, "--run", "none"]).is_err());
    }
}
