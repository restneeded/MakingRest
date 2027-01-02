//! Every error a tool answers with, held to the one envelope: its fields and types, a
//! stable code, and whether the same call may work again. The shell and its background
//! jobs have theirs beside them, in `shell` and `jobs`.

#[cfg(windows)]
use crate::ToolResult;
use crate::failure::check;
use crate::github::GitHub;
use crate::testserver::serve;
use crate::{Cancel, ResearchKeys, Tool, ToolContext, Toolbox};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

const INVALID: &str = "InvalidArgument";

/// A call and the code of the error it must give, with whether that is retryable.
type Case = (&'static str, Value, &'static str, bool);

/// Makes each call, holds its error to the envelope, and returns the tools covered.
fn refuse(tools: &Toolbox, ctx: &ToolContext, cases: Vec<Case>) -> BTreeSet<&'static str> {
    let mut covered = BTreeSet::new();
    for (tool, args, code, retryable) in cases {
        let result = tools.call(ctx, tool, &args.to_string());
        assert!(!result.ok, "{tool} {args}: {}", result.content);
        println!("{tool} {args}: {}", result.content);
        check::error(&result, code, retryable);
        covered.insert(tool);
    }
    covered
}

fn folder() -> (tempfile::TempDir, ToolContext) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = ToolContext::new(dir.path());
    (dir, ctx)
}

/// A folder with one commit on `main`.
fn repository() -> (tempfile::TempDir, ToolContext) {
    let (dir, ctx) = folder();
    fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.com"],
        &["config", "commit.gpgsign", "false"],
        &["add", "--all"],
        &["commit", "-q", "-m", "init"],
    ] {
        crate::git::git(&ctx, args).unwrap();
    }
    (dir, ctx)
}

fn git_tools() -> Toolbox {
    Toolbox::standard().with_git(true, None, true)
}

fn file_cases(dir: &Path) -> Vec<Case> {
    fs::create_dir_all(dir.join("folder")).unwrap();
    fs::write(dir.join("text.txt"), "red green red\n").unwrap();
    fs::write(dir.join("empty.txt"), "").unwrap();
    fs::write(dir.join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
    fs::write(dir.join("latin.txt"), b"caf\xe9\n").unwrap();
    let huge = fs::File::create(dir.join("huge.log")).unwrap();
    std::io::Write::write_all(&mut &huge, &[0xFF, 0xFE]).unwrap();
    huge.set_len(33 * 1024 * 1024).unwrap();
    let read = |args| ("read_file", args);
    let edit = |path: &str, old: &str| {
        (
            "edit_file",
            json!({"path": path, "old_text": old, "new_text": "x"}),
        )
    };
    let write = |path: &str| ("write_file", json!({"path": path, "content": "x"}));
    [
        (read(json!({})), INVALID, false),
        (read(json!({"path": 5})), INVALID, false),
        (read(json!({"path": " "})), INVALID, false),
        (read(json!({"path": "../x"})), "PathOutsideWorkdir", false),
        (read(json!({"path": "none.txt"})), "NotFound", false),
        (read(json!({"path": "bin.dat"})), "BinaryFile", false),
        (read(json!({"path": "huge.log"})), "FileTooLarge", false),
        (
            read(json!({"path": "text.txt", "offset": 9})),
            "LineOutOfRange",
            false,
        ),
        (
            read(json!({"path": "empty.txt", "lines": "1-2"})),
            "LineOutOfRange",
            false,
        ),
        (
            read(json!({"path": "text.txt", "lines": "3-1"})),
            INVALID,
            false,
        ),
        (
            read(json!({"path": "text.txt", "lines": [1]})),
            INVALID,
            false,
        ),
        (
            read(json!({"path": "text.txt", "lines": "1", "limit": 4})),
            INVALID,
            false,
        ),
        (
            read(json!({"path": "text.txt", "since": 0})),
            INVALID,
            false,
        ),
        (
            read(json!({"path": "text.txt", "since": 1, "limit": 4})),
            INVALID,
            false,
        ),
        (
            read(json!({"path": "folder", "lines": "1"})),
            "IsDirectory",
            false,
        ),
        (
            read(json!({"path": "text.txt", "since": 1})),
            "StepsUnavailable",
            false,
        ),
        (("write_file", json!({})), INVALID, false),
        (("write_file", json!({"path": "a.txt"})), INVALID, false),
        (write("../x"), "PathOutsideWorkdir", false),
        (write("theirs/a.txt"), "PathNotOwned", false),
        (("edit_file", json!({"path": "text.txt"})), INVALID, false),
        (edit("text.txt", ""), INVALID, false),
        (edit("../x", "a"), "PathOutsideWorkdir", false),
        (edit("theirs/a.txt", "a"), "PathNotOwned", false),
        (edit("none.txt", "a"), "NotFound", false),
        (edit("text.txt", "blue"), "TextNotFound", false),
        (edit("text.txt", "red"), "TextNotUnique", false),
        (edit("latin.txt", "a"), "NotText", false),
        (edit("huge.log", "a"), "FileTooLarge", false),
    ]
    .into_iter()
    .map(|((tool, args), code, retryable)| (tool, args, code, retryable))
    .collect()
}

fn search_cases() -> Vec<Case> {
    vec![
        ("grep", json!({}), INVALID, false),
        ("grep", json!({"pattern": ""}), INVALID, false),
        ("grep", json!({"pattern": "a("}), INVALID, false),
        ("grep", json!({"pattern": "a", "max": 0}), INVALID, false),
        ("grep", json!({"pattern": "a", "path": 3}), INVALID, false),
        ("grep", json!({"pattern": "a", "glob": "!"}), INVALID, false),
        (
            "grep",
            json!({"pattern": "a", "glob": "[a"}),
            INVALID,
            false,
        ),
        (
            "grep",
            json!({"pattern": "a", "glob": "{a"}),
            INVALID,
            false,
        ),
        (
            "grep",
            json!({"pattern": "a", "glob": "[z-a]"}),
            INVALID,
            false,
        ),
        (
            "grep",
            json!({"pattern": "a", "path": "none"}),
            "NotFound",
            false,
        ),
        (
            "grep",
            json!({"pattern": "a", "path": ".."}),
            "PathOutsideWorkdir",
            false,
        ),
        ("list_dir", json!({"depth": 0}), INVALID, false),
        ("list_dir", json!({"path": ["a"]}), INVALID, false),
        ("list_dir", json!({"path": "none"}), "NotFound", false),
        (
            "list_dir",
            json!({"path": "text.txt"}),
            "NotADirectory",
            false,
        ),
        (
            "list_dir",
            json!({"path": ".."}),
            "PathOutsideWorkdir",
            false,
        ),
        ("diff_since", json!({}), INVALID, false),
        ("diff_since", json!({"step": "last"}), INVALID, false),
        ("diff_since", json!({"step": 1}), "StepsUnavailable", false),
        ("finish", json!({}), INVALID, false),
        ("finish", json!({"summary": " "}), INVALID, false),
    ]
}

#[test]
fn file_and_search_errors_are_envelopes() {
    let (dir, mut ctx) = folder();
    ctx.keep_out = vec!["theirs/".into()];
    let tools = Toolbox::standard();
    let mut covered = refuse(&tools, &ctx, file_cases(dir.path()));
    covered.extend(refuse(&tools, &ctx, search_cases()));
    // The shell and its jobs have their own tests.
    covered.extend(["shell", "job_output", "job_kill"]);
    assert_eq!(covered, tools.names().into_iter().collect());
}

/// A file another program has open, which Windows refuses to share, is the one file error
/// that passes by itself.
#[cfg(windows)]
#[test]
fn a_file_in_use_is_a_retryable_envelope() {
    use std::os::windows::fs::OpenOptionsExt;
    let (dir, ctx) = folder();
    let path = dir.path().join("held.txt");
    fs::write(&path, "one\n").unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let tools = Toolbox::standard();
    let cases = || {
        vec![
            ("read_file", json!({"path": "held.txt"})),
            (
                "write_file",
                json!({"path": "held.txt", "content": "two\n"}),
            ),
            (
                "edit_file",
                json!({"path": "held.txt", "old_text": "two", "new_text": "three"}),
            ),
        ]
    };
    for (tool, args) in cases() {
        check::error(&tools.call(&ctx, tool, &args.to_string()), "FileBusy", true);
    }
    drop(held);
    for (tool, args) in cases() {
        assert!(tools.call(&ctx, tool, &args.to_string()).ok, "{tool}");
    }
}

#[test]
fn step_errors_are_envelopes() {
    let (dir, mut ctx) = folder();
    let run = dir.path().join("run");
    let game = dir.path().join("game");
    ctx.workdir = dir.path().join("work");
    for path in [&run, &game, &ctx.workdir] {
        fs::create_dir_all(path).unwrap();
    }
    let unread = game.join("settings.ini");
    fs::write(&unread, "fov=90\n").unwrap();
    fs::write(ctx.workdir.join("gone.txt"), "x\n").unwrap();
    let log = json!({"seq": 0, "at_ms": 0, "kind": "model_message", "data": {"step": 2}});
    fs::write(run.join("events.jsonl"), format!("{log}\n")).unwrap();
    ctx.run_dir = Some(run);
    ctx.game_dir = Some(game);
    let tools = Toolbox::standard();
    assert!(tools.call(&ctx, "read_file", r#"{"path": "gone.txt"}"#).ok);
    fs::remove_file(ctx.workdir.join("gone.txt")).unwrap();
    let since = |path: &str, step: u32| json!({"path": path, "since": step});
    refuse(
        &tools,
        &ctx,
        vec![
            ("diff_since", json!({"step": 3}), INVALID, false),
            ("read_file", since("gone.txt", 3), INVALID, false),
            ("read_file", since("gone.txt", 2), "NotFound", false),
            ("read_file", since("never.txt", 1), "NotFound", false),
            (
                "read_file",
                since(unread.to_str().unwrap(), 1),
                "NoEarlierText",
                false,
            ),
        ],
    );
}

#[test]
fn calls_the_toolbox_cannot_make_are_envelopes() {
    let (_dir, ctx) = folder();
    let tools = git_tools().with_research(ResearchKeys::default());
    let unknown = check::error(&tools.call(&ctx, "launch", "{}"), "UnknownTool", false);
    assert!(unknown["fix"].as_str().unwrap().contains("read_file"));
    for name in tools.names() {
        for args in ["{not json", "[1, 2]", "\"text\"", "null"] {
            check::error(&tools.call(&ctx, name, args), INVALID, false);
        }
    }
}

#[test]
fn git_errors_are_envelopes() {
    let (dir, ctx) = repository();
    let tools = git_tools();
    let covered = refuse(
        &tools,
        &ctx,
        vec![
            ("git_diff", json!({"base": "--output=x"}), INVALID, false),
            ("git_diff", json!({"base": "nope"}), "RefNotFound", false),
            ("git_diff", json!({"paths": 4}), INVALID, false),
            ("git_diff", json!({"paths": ["a", 4]}), INVALID, false),
            (
                "git_diff",
                json!({"paths": ["../x"]}),
                "PathOutsideWorkdir",
                false,
            ),
            ("git_log", json!({"ref": "nope"}), "RefNotFound", false),
            (
                "git_log",
                json!({"path": "../x"}),
                "PathOutsideWorkdir",
                false,
            ),
            ("git_show", json!({"ref": "a b"}), INVALID, false),
            ("git_show", json!({"ref": "nope"}), "RefNotFound", false),
            ("git_show", json!({"path": "none.txt"}), "GitFailed", false),
            (
                "git_show",
                json!({"path": "../x"}),
                "PathOutsideWorkdir",
                false,
            ),
            ("git_branch", json!({"action": "delete"}), INVALID, false),
            ("git_branch", json!({"action": "create"}), INVALID, false),
            ("git_branch", json!({"action": "switch"}), INVALID, false),
            (
                "git_branch",
                json!({"action": "create", "name": "-f"}),
                INVALID,
                false,
            ),
            (
                "git_branch",
                json!({"action": "switch", "name": "nope"}),
                "RefNotFound",
                false,
            ),
            ("git_commit", json!({}), INVALID, false),
            (
                "git_commit",
                json!({"message": "x"}),
                "NothingStaged",
                false,
            ),
            ("git_push", json!({}), "PushRefused", false),
            ("git_push", json!({"branch": "+work"}), "PushRefused", false),
            ("git_push", json!({"branch": "a b"}), INVALID, false),
            ("git_push", json!({"branch": "work"}), "GitFailed", false),
        ],
    );
    let missing: Vec<&str> = tools
        .names()
        .into_iter()
        .filter(|name| name.starts_with("git_") && !covered.contains(name))
        .collect();
    assert_eq!(missing, ["git_status"], "it takes no arguments");

    let locked = Toolbox::standard().with_git(false, None, false);
    let create = json!({"action": "create", "name": "work"});
    refuse(
        &locked,
        &ctx,
        vec![("git_branch", create, "BranchLocked", false)],
    );

    // Another git command holds the index: this one passes by itself.
    let lock = dir.path().join(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let commit = json!({"message": "x", "all": true});
    refuse(
        &tools,
        &ctx,
        vec![("git_commit", commit, "GitFailed", true)],
    );
    fs::remove_file(&lock).unwrap();

    crate::git::git(&ctx, &["checkout", "-q", "--detach"]).unwrap();
    refuse(
        &tools,
        &ctx,
        vec![("git_push", json!({}), "DetachedHead", false)],
    );
}

#[test]
fn git_that_cannot_run_or_is_cut_short_is_an_envelope() {
    let (_dir, ctx) = repository();
    let tools = git_tools();
    let switch = json!({"action": "create", "name": "work"});

    let mut slow = ctx.clone();
    slow.shell_timeout = Duration::ZERO;
    refuse(
        &tools,
        &slow,
        vec![
            ("git_status", json!({}), "Timeout", true),
            // It may have happened before it was cut short.
            ("git_branch", switch.clone(), "Timeout", false),
        ],
    );

    // A hook that holds the commit up long enough to be stopped in it.
    let hook = ctx.workdir.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\nsleep 20\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(ctx.workdir.join("b.txt"), "two\n").unwrap();
    let mut stopping = ctx.clone();
    stopping.cancel = Some(Cancel::new(|| true));
    let commit = json!({"message": "x", "all": true});
    refuse(
        &tools,
        &stopping,
        vec![("git_commit", commit, "Cancelled", false)],
    );

    let mut lost = ctx.clone();
    lost.workdir = ctx.workdir.join("gone");
    refuse(
        &tools,
        &lost,
        vec![("git_status", json!({}), "LaunchFailed", false)],
    );

    let (_bare, bare) = folder();
    refuse(
        &tools,
        &bare,
        vec![("git_status", json!({}), "NotARepository", false)],
    );
}

#[test]
fn github_errors_are_envelopes() {
    let page = "text/plain";
    let kind = "application/json";
    let said = |text: &str| json!({ "message": text }).to_string();
    let server = serve(vec![
        ("/repos/o/token", 401, kind, said("Bad credentials")),
        (
            "/repos/o/denied",
            403,
            kind,
            said("Resource not accessible"),
        ),
        (
            "/repos/o/burst",
            403,
            kind,
            said("You have exceeded a secondary rate limit"),
        ),
        ("/repos/o/many", 429, kind, said("slow down")),
        ("/repos/o/none", 404, kind, said("Not Found")),
        ("/repos/o/bad", 422, kind, said("Validation Failed")),
        ("/repos/o/down", 502, page, "bad gateway".into()),
        ("/repos/o/html", 200, page, "<html>".into()),
        ("/repos/o/r/pulls/1", 200, kind, "{}".into()),
        (
            "/repos/o/r",
            200,
            kind,
            json!({"default_branch": "main"}).to_string(),
        ),
    ]);
    let (_dir, ctx) = folder();
    let hub = GitHub::at(server.base.clone(), Some("t".into()), true);
    let refuse = |hub: &GitHub, args: Value, code: &str, retryable: bool| {
        println!("{args}");
        check::error(&hub.call(&ctx, &args), code, retryable)
    };
    let on = |action: &str, repo: &str| json!({"action": action, "repo": repo, "number": 3, "body": "x", "title": "x", "head": "work", "base": "main"});
    for (repo, code, retryable) in [
        ("o/token", "TokenRefused", false),
        ("o/denied", "AccessDenied", false),
        ("o/burst", "RateLimited", true),
        ("o/many", "RateLimited", true),
        ("o/none", "NotFound", false),
        ("o/bad", "RequestRejected", false),
        ("o/down", "ServiceUnavailable", true),
        ("o/html", "BadResponse", false),
    ] {
        refuse(&hub, on("repo", repo), code, retryable);
        // A write that may have been done is never sent again without a look.
        for write in ["comment", "create_issue", "create_pull"] {
            let value = refuse(&hub, on(write, repo), code, code == "RateLimited");
            let looks = value["fix"].as_str().unwrap().contains("look for it");
            assert_eq!(looks, ["o/down", "o/html"].contains(&repo), "{value}");
        }
    }
    for args in [
        json!({}),
        json!({"action": "merge", "repo": "o/r"}),
        json!({"action": "repo", "repo": "a/../b"}),
        json!({"action": "issues", "repo": "o/r", "state": "new"}),
        json!({"action": "issue", "repo": "o/r"}),
        json!({"action": "pull", "repo": "o/r"}),
        json!({"action": "pull_diff", "repo": "o/r"}),
        json!({"action": "checks", "repo": "o/r", "ref": "a b"}),
        json!({"action": "file", "repo": "o/r"}),
        json!({"action": "file", "repo": "o/r", "path": "../x"}),
        json!({"action": "file", "repo": "o/r", "path": "x", "ref": "-x"}),
        json!({"action": "search_issues", "repo": "o/r"}),
        json!({"action": "comment", "repo": "o/r", "number": 3}),
        json!({"action": "create_issue", "repo": "o/r"}),
        json!({"action": "create_pull", "repo": "o/r"}),
        json!({"action": "create_pull", "repo": "o/r", "title": "x", "head": "main"}),
    ] {
        refuse(&hub, args, INVALID, false);
    }
    let checks = json!({"action": "checks", "repo": "o/r", "number": 1});
    refuse(&hub, checks, "BadResponse", false);
    let pull = json!({"action": "create_pull", "repo": "o/r", "title": "x"});
    refuse(&hub, pull, "DetachedHead", false);
    refuse(&hub, json!({"action": "repo"}), "NoRepository", false);

    let comment = on("comment", "o/r");
    let quiet = GitHub::at(server.base.clone(), Some("t".into()), false);
    refuse(&quiet, comment.clone(), "WritesDisabled", false);
    let tokenless = GitHub::at(server.base.clone(), None, true);
    refuse(&tokenless, comment.clone(), "TokenRequired", false);
    let search = json!({"action": "search_code", "repo": "o/r", "query": "x"});
    refuse(&tokenless, search, "TokenRequired", false);

    let nowhere = GitHub::at("http://127.0.0.1:1", Some("t".into()), true);
    refuse(&nowhere, on("repo", "o/r"), "NetworkFailed", true);
    refuse(&nowhere, comment, "NetworkFailed", false);

    let (_repo, elsewhere) = repository();
    crate::git::git(&elsewhere, &["remote", "add", "origin", "nowhere"]).unwrap();
    let local = hub.call(&elsewhere, &json!({"action": "repo"}));
    check::error(&local, "NoRepository", false);
}

#[test]
fn web_errors_are_envelopes() {
    let kind = "text/html";
    let server = serve(vec![
        ("/pdf", 200, "application/pdf", "%PDF-1.4".into()),
        ("/image", 200, "image/png", "xx".into()),
        (
            "/blank",
            200,
            kind,
            "<html><script>x</script></html>".into(),
        ),
        ("/page", 200, "text/plain", "words".into()),
        ("/denied", 403, kind, "no".into()),
        ("/many", 429, kind, "no".into()),
        ("/none", 404, kind, "no".into()),
        ("/teapot", 418, kind, "no".into()),
        ("/down", 503, kind, "no".into()),
    ]);
    let (_dir, ctx) = folder();
    let tools = Toolbox::standard().with_research(ResearchKeys::default());
    let at = |path: &str| json!({"url": format!("{}{path}", server.base)});
    let mut past = at("/page");
    past["start"] = json!(99);
    let covered = refuse(
        &tools,
        &ctx,
        vec![
            ("web_search", json!({}), INVALID, false),
            ("web_search", json!({"query": " "}), INVALID, false),
            ("web_fetch", json!({}), INVALID, false),
            ("web_fetch", json!({"url": "ftp://x/y"}), INVALID, false),
            ("web_fetch", json!({"url": "http://"}), INVALID, false),
            ("web_fetch", past, INVALID, false),
            ("web_fetch", at("/pdf"), "UnsupportedContent", false),
            ("web_fetch", at("/image"), "UnsupportedContent", false),
            ("web_fetch", at("/blank"), "NoReadableText", false),
            ("web_fetch", at("/denied"), "AccessDenied", false),
            ("web_fetch", at("/many"), "RateLimited", true),
            ("web_fetch", at("/none"), "NotFound", false),
            ("web_fetch", at("/teapot"), "RequestRejected", false),
            ("web_fetch", at("/down"), "ServiceUnavailable", true),
            (
                "web_fetch",
                json!({"url": "http://127.0.0.1:1/"}),
                "NetworkFailed",
                true,
            ),
        ],
    );
    assert_eq!(covered, BTreeSet::from(["web_fetch", "web_search"]));
}

#[test]
fn a_failed_search_says_whether_trying_again_may_help() {
    use crate::research::{Endpoints, WebSearch};
    let blocked = "<div class='anomaly-modal'></div>";
    let server = serve(vec![
        ("/nothing", 200, "text/html", "<html></html>".into()),
        ("/blocked", 200, "text/html", blocked.into()),
        ("/down", 503, "text/html", "no".into()),
        ("/text", 200, "application/json", "not json".into()),
    ]);
    let (_dir, ctx) = folder();
    let keys = ResearchKeys {
        brave: Some("b".into()),
        tavily: Some("t".into()),
    };
    for (page, code, retryable) in [
        ("nothing", "NoResults", false),
        ("blocked", "SearchFailed", true),
        ("down", "SearchFailed", true),
    ] {
        let at = |path: &str| format!("{}/{path}", server.base);
        let search = WebSearch::with_endpoints(
            keys.clone(),
            Endpoints {
                duckduckgo_html: at(page),
                duckduckgo_lite: at(page),
                brave: at("down"),
                tavily: at("text"),
                parallel: at("text"),
                stack_overflow: at("down"),
                wikipedia: at("text"),
            },
        );
        let result = search.call(&ctx, &json!({"query": "x"}));
        let value = check::error(&result, code, retryable);
        let message = value["message"].as_str().unwrap();
        for service in [
            "Tavily",
            "Brave",
            "DuckDuckGo",
            "Parallel",
            "Stack Overflow",
            "Wikipedia",
        ] {
            assert!(message.contains(service), "{message}");
        }
    }
}

#[cfg(feature = "re")]
#[test]
fn reverse_engineering_errors_are_envelopes() {
    use crate::re::{ReConfig, ReToolkit};
    let (dir, ctx) = folder();
    fs::write(dir.path().join("a.txt"), "plain words\n").unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.cache_dir = dir.path().join("cache");
    let tools = Toolbox::standard().with_re(std::sync::Arc::new(ReToolkit::new(cfg)));
    let text = |key: &str, value: &str| json!({"path": "a.txt", key: value});
    let covered = refuse(
        &tools,
        &ctx,
        vec![
            ("re_probe", json!({}), INVALID, false),
            ("re_probe", json!({"path": "none.exe"}), "NotFound", false),
            ("re_inspect", json!({}), INVALID, false),
            ("re_inspect", text("view", "x"), INVALID, false),
            (
                "re_inspect",
                text("view", "types"),
                "UnsupportedTarget",
                false,
            ),
            (
                "re_inspect",
                text("view", "imports"),
                "UnsupportedTarget",
                false,
            ),
            ("re_search", text("kind", "strings"), INVALID, false),
            (
                "re_search",
                json!({"path": "a.txt", "query": "x", "kind": "x"}),
                INVALID,
                false,
            ),
            (
                "re_search",
                json!({"path": "a.txt", "query": "zz", "kind": "bytes"}),
                INVALID,
                false,
            ),
            ("re_decompile", text("view", "x"), INVALID, false),
            ("re_decompile", text("view", "assembly"), INVALID, false),
            ("re_decompile", text("address", "x"), INVALID, false),
            (
                "re_decompile",
                text("address", "0x10"),
                "UnsupportedTarget",
                false,
            ),
            ("re_binary_diff", json!({}), INVALID, false),
            (
                "re_binary_diff",
                json!({"old_path": "a.txt", "new_path": "a.txt", "view": "pair"}),
                INVALID,
                false,
            ),
            (
                "re_binary_diff",
                json!({"old_path": "a.txt", "new_path": "none.dll"}),
                "NotFound",
                false,
            ),
            (
                "re_binary_diff",
                json!({"old_path": "a.txt", "new_path": "a.txt", "old_sha256": "0000000000000000"}),
                "WrongBinary",
                false,
            ),
            ("re_evidence", json!({}), INVALID, false),
            ("re_evidence", json!({"handle": "rs_x"}), "NotFound", false),
            (
                "re_evidence",
                json!({"evidence_id": "ev_x"}),
                "NotFound",
                false,
            ),
            (
                "re_evidence",
                json!({"path": "a.txt"}),
                "StoreUnavailable",
                false,
            ),
            ("re_evidence_query", json!({}), INVALID, false),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "path": "a[?]"}),
                INVALID,
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "sort": [{"path": "a"}]}),
                INVALID,
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "group": "a", "distinct": true}),
                INVALID,
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "join": {"handle": "rs_000000000001"}}),
                INVALID,
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "diff": {"handle": "rs_000000000001"}}),
                INVALID,
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000", "path": "$[*]",
                    "diff": {"handle": "rs_000000000001", "path": "$[*]", "on": "id"}}),
                "NotFound",
                false,
            ),
            (
                "re_evidence_query",
                json!({"handle": "rs_000000000000"}),
                "NotFound",
                false,
            ),
            ("re_analysis_case", json!({}), INVALID, false),
            (
                "re_analysis_case",
                json!({"action": "update", "case_id": "case_x", "changes": []}),
                INVALID,
                false,
            ),
            (
                "re_analysis_case",
                json!({"action": "show", "case_id": "case_x"}),
                "StoreUnavailable",
                false,
            ),
            ("re_analysis_schema", json!({"op": "re_x"}), INVALID, false),
            ("re_analysis_compose", json!({}), INVALID, false),
            (
                "re_analysis_compose",
                json!({"steps": [{"id": "a", "op": "re_probe", "args": {"path": "$b.path"}}]}),
                INVALID,
                false,
            ),
            ("re_analysis_start", json!({}), INVALID, false),
            (
                "re_analysis_start",
                json!({"steps": [{"id": "a", "op": "re_probe", "args": {"path": "a.txt"}}]}),
                "StoreUnavailable",
                false,
            ),
            ("re_analysis_collect", json!({}), INVALID, false),
            (
                "re_analysis_collect",
                json!({"job_id": "job_x"}),
                "StoreUnavailable",
                false,
            ),
            ("re_crash_analyze", json!({}), INVALID, false),
            (
                "re_crash_analyze",
                json!({"path": "a.txt"}),
                "UnsupportedTarget",
                false,
            ),
            ("re_crash_correlate", json!({}), INVALID, false),
            (
                "re_crash_correlate",
                json!({"module": "a.dll", "rva": "x"}),
                INVALID,
                false,
            ),
        ],
    );
    let missing: Vec<&str> = crate::re::TOOL_NAMES
        .into_iter()
        .filter(|name| !covered.contains(name))
        .collect();
    assert_eq!(missing, ["re_crash_logs"], "it has no errors of its own");

    // A failed composition is an envelope beside what it did, and so is the step's error.
    let steps = json!({"steps": [
        {"id": "a", "op": "re_probe", "args": {"path": "a.txt"}},
        {"id": "b", "op": "re_probe", "args": {"path": "none.exe"}},
    ]});
    let result = tools.call(&ctx, "re_analysis_compose", &steps.to_string());
    let value = check::error_with_results(&result, "StepFailed", false);
    assert_eq!(value["steps"][0]["status"], "ok");
    assert_eq!(value["steps"][1]["failure"]["code"], "NotFound");
    assert_eq!(value["steps"][1]["failure"]["ok"], false);
}

/// The built-in engine, not a stand-in, turns down work once the run is stopped.
#[cfg(feature = "re")]
#[test]
fn the_analysis_engine_reports_a_stopped_run_as_cancelled() {
    use crate::re::{ReConfig, ReToolkit};
    let (dir, mut ctx) = folder();
    fs::write(dir.path().join("a.txt"), "plain words\n").unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.cache_dir = dir.path().join("cache");
    let tools = Toolbox::standard().with_re(std::sync::Arc::new(ReToolkit::new(cfg)));
    let strings = json!({"path": "a.txt", "view": "strings"});
    let result = tools.call(&ctx, "re_inspect", &strings.to_string());
    assert!(result.ok, "{}", result.content);
    ctx.cancel = Some(Cancel::new(|| true));
    refuse(
        &tools,
        &ctx,
        vec![
            ("re_inspect", strings, "Cancelled", false),
            (
                "re_search",
                json!({"path": "a.txt", "kind": "strings", "query": "words"}),
                "Cancelled",
                false,
            ),
        ],
    );
}

/// The run's stop reaches an analysis that is already under way, and comes back as an
/// envelope. The engine is a stand-in that asks about the stop a few times as it works.
#[cfg(feature = "re")]
#[test]
fn stopping_the_run_cancels_an_inspection_under_way() {
    use crate::re::{Analysis, DecompileRequest, ReConfig, ReToolkit};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug)]
    struct Steps;

    impl Analysis for Steps {
        fn tools(&self) -> Value {
            json!({})
        }

        fn inspect(
            &self,
            _path: &Path,
            _view: &str,
            _filter: Option<&str>,
            _limit: Option<usize>,
            cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            for _ in 0..3 {
                if cancel() {
                    return Err("analysis was cancelled".into());
                }
            }
            Ok(json!({"steps": 3}))
        }

        fn search(
            &self,
            _path: &Path,
            _kind: &str,
            _query: &str,
            _limit: Option<usize>,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            unreachable!()
        }

        fn decompile(
            &self,
            _req: &DecompileRequest,
            _cancel: &dyn Fn() -> bool,
        ) -> Result<Value, String> {
            unreachable!()
        }
    }

    let (dir, mut ctx) = folder();
    fs::write(dir.path().join("a.txt"), "plain words\n").unwrap();
    let mut cfg = ReConfig::new(dir.path().join("scratch"));
    cfg.cache_dir = dir.path().join("cache");
    let kit = ReToolkit::with_analysis(cfg, Arc::new(Steps));
    let tools = Toolbox::standard().with_re(Arc::new(kit));
    let args = json!({"path": "a.txt"});

    // The same call works while the run goes on, so only the stop can refuse it.
    ctx.cancel = Some(Cancel::new(|| false));
    let result = tools.call(&ctx, "re_inspect", &args.to_string());
    assert!(result.ok, "{}", result.content);

    let asked = Arc::new(AtomicUsize::new(0));
    let seen = asked.clone();
    ctx.cancel = Some(Cancel::new(move || seen.fetch_add(1, Ordering::SeqCst) > 0));
    refuse(&tools, &ctx, vec![("re_inspect", args, "Cancelled", false)]);
    assert_eq!(asked.load(Ordering::SeqCst), 2, "it stopped part way");
}

mod workbench {
    use super::*;
    use crate::workbench::context_for;
    use makingrest_wbcore::{ProfileInputs, resolve};

    fn setup(helper: &Path) -> (tempfile::TempDir, ToolContext, Toolbox) {
        let (dir, mut ctx) = folder();
        let profile = resolve(&ProfileInputs::default());
        let tools = Toolbox::standard().with_workbench(&profile);
        let state = dir.path().join("state");
        let out = dir.path().join("wb");
        ctx.workbench = Some(context_for(helper, state, out, None, profile));
        (dir, ctx, tools)
    }

    #[test]
    fn commands_that_do_not_run_are_envelopes() {
        let (_dir, mut ctx, tools) = setup(Path::new("no-such-helper.exe"));
        let run = |command: &str| json!({ "command": command });
        refuse(
            &tools,
            &ctx,
            vec![
                ("workbench", json!({}), INVALID, false),
                ("workbench", run(" "), INVALID, false),
                ("workbench", run("mem \"open"), INVALID, false),
                ("workbench", run("mem --cap"), INVALID, false),
                ("workbench", run("mem --cap lots"), INVALID, false),
                ("workbench", run("nosuch x"), "CommandNotAllowed", false),
                ("workbench", run("target probe"), "HelperMissing", false),
            ],
        );
        ctx.workbench = None;
        let target = run("target probe");
        refuse(
            &tools,
            &ctx,
            vec![("workbench", target, "WorkbenchUnavailable", false)],
        );
    }

    /// Runs `target probe` with a helper that does what `script` says.
    #[cfg(windows)]
    fn call(script: &str, printed: &str, change: impl Fn(&mut ToolContext)) -> ToolResult {
        let place = tempfile::tempdir().unwrap();
        let helper = place.path().join("fake-wb.bat");
        fs::write(&helper, format!("@echo off\r\n{script}\r\n")).unwrap();
        let (dir, mut ctx, tools) = setup(&helper);
        fs::write(dir.path().join("body.txt"), printed).unwrap();
        change(&mut ctx);
        tools.call(&ctx, "workbench", r#"{"command": "target probe"}"#)
    }

    #[cfg(windows)]
    #[test]
    fn an_error_the_helper_printed_is_passed_on_flat_with_its_result_fields() {
        let body = json!({
            "ok": false, "code": "Timeout", "message": "no answer", "fix": "try again",
            "retryable": true, "passed": false,
        });
        let script = "type body.txt\r\necho a warning 1>&2\r\nexit /b 2";
        for printed in [
            body.to_string(),
            serde_json::to_string_pretty(&body).unwrap(),
        ] {
            let result = call(script, &printed, |_| {});
            let value = check::error_with_results(&result, "Timeout", true);
            assert_eq!(value["fix"], "try again");
            assert_eq!(value["passed"], false);
            assert_eq!(value["exit_code"], 2);
            assert!(value["stderr"].as_str().unwrap().contains("a warning"));
        }
        // One too long to send whole keeps the envelope in its preview.
        let mut long = body.clone();
        long["message"] = json!("line\n".repeat(3000));
        let value =
            check::error_with_results(&call(script, &long.to_string(), |_| {}), "Timeout", true);
        assert_eq!(value["overflow"], true);
        assert!(value["path"].is_string());
    }

    #[cfg(windows)]
    #[test]
    fn a_helper_that_fails_in_any_other_way_is_an_envelope_with_its_output() {
        let script = "type body.txt\r\necho oops 1>&2\r\nexit /b 3";
        // What only looks like an envelope is not taken for one.
        for printed in ["plain words", r#"{"ok": false, "code": "X"}"#] {
            let result = call(script, printed, |_| {});
            let value = check::error_with_results(&result, "HelperFailed", false);
            assert_eq!(value["stdout"], printed);
            assert!(value["stderr"].as_str().unwrap().contains("oops"));
        }
        let slow = "echo begun\r\nping -n 20 127.0.0.1 >nul";
        let timed_out = call(slow, "", |ctx| {
            ctx.shell_timeout = Duration::from_millis(1500);
        });
        let value = check::error_with_results(&timed_out, "Timeout", false);
        assert!(value["stdout"].as_str().unwrap().contains("begun"));
        let stopped = call(slow, "", |ctx| {
            ctx.cancel = Some(Cancel::new(|| true));
        });
        check::error_with_results(&stopped, "Cancelled", false);
        let lost = call("exit /b 0", "", |ctx| {
            ctx.workdir = ctx.workdir.join("gone");
        });
        check::error(&lost, "LaunchFailed", false);
    }
}
