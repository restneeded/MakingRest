//! Keeps executors out of MakingRest's own data: `goals.db`, the event logs, the inbox and
//! other control files, and everything else in the state folder. Only the runtime, which
//! does not go through the tools, writes there.
//!
//! An executor's worktree is itself kept in the state folder, under its planner's run
//! (`runs/<run>/worktrees/<name>`), so the run's own tree is the one part left open.
//!
//! Paths given to the file tools are checked exactly, with links and short names followed.
//! A shell command is checked by the paths it names: one that names the state folder may
//! only read. That catches mistakes and direct edits; it is not a sandbox, and a program or
//! script that builds such a path while it runs is not seen.

use crate::paths::{as_given, below, is_inside, key};
use crate::{ToolContext, normalize};
use regex::{Captures, Regex};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) const FIX: &str = "work on files in the working directory. To look at a file there use a command that only reads, such as Get-Content; `Get-Content <file> > copy.txt` makes a copy to work on";

/// Folders of an installed MakingRest, which by default shares the state folder. Commands
/// run the programs in them.
const PROGRAM_DIRS: &[&str] = &["payload", "bin"];

/// Control files known by name when the folder they are in cannot be told.
const CONTROL_FILES: &[&str] = &[
    "goals.db",
    "goals.db-wal",
    "goals.db-shm",
    "events.jsonl",
    "compact.request",
];

/// Commands that only read or print, whatever their arguments.
pub(crate) const READERS: &[&str] = &[
    "get-content",
    "gc",
    "cat",
    "type",
    "head",
    "tail",
    "get-childitem",
    "gci",
    "ls",
    "dir",
    "select-string",
    "sls",
    "grep",
    "findstr",
    "test-path",
    "get-item",
    "gi",
    "get-itemproperty",
    "resolve-path",
    "split-path",
    "join-path",
    "get-filehash",
    "format-hex",
    "get-location",
    "pwd",
    "measure-object",
    "measure",
    "select-object",
    "select",
    "where-object",
    "where",
    "?",
    "sort-object",
    "group-object",
    "format-table",
    "ft",
    "format-list",
    "fl",
    "out-string",
    "out-null",
    "convertto-json",
    "convertfrom-json",
    "compare-object",
    "wc",
    "echo",
    "write-output",
    "write-host",
    "set-location",
    "cd",
    "chdir",
    "sl",
    "push-location",
    "pushd",
    "pop-location",
    "popd",
];

pub(crate) const CHANGE_FOLDER: &[&str] = &[
    "cd",
    "chdir",
    "sl",
    "set-location",
    "push-location",
    "pushd",
];
pub(crate) const REMOVERS: &[&str] = &["remove-item", "ri", "rm", "rmdir", "rd", "del", "erase"];
pub(crate) const MOVERS: &[&str] = &["move-item", "mi", "mv", "move", "rename-item", "rni", "ren"];

pub(crate) fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// A PowerShell here-string: its text, and what follows it on the closing line.
static HERE_STRING: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"(?s)@'[ \t]*\r?\n(.*?)\r?\n'@([^\r\n]*)|@"[ \t]*\r?\n(.*?)\r?\n"@([^\r\n]*)"#)
});
/// What makes a here-string the contents of a file rather than code that runs.
static INTO_FILE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\s*(\|\s*(set-content|add-content|out-file|sc|ac)\b|>)"));
static ENV_SET: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\$env:(\w+)\s*=[^=]"));
static TEXT_SET: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"\$(\w+)\s*=\s*(?:"([^"\r\n]*)"|'([^'\r\n]*)')"#));
static VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)\$\{env:(\w+)\}|\$env:(\w+)|%(\w+)%|\$\{(\w+)\}|\$(\w+)"));
/// Code that looks the state folder up in the environment.
static ENV_READ: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)(environ|getenv|GetEnvironmentVariable|process\.env)\W{0,6}(get\W{1,4})?MAKINGREST_(HOME|WORKBENCH_DIR)",
    )
});
static METHOD: LazyLock<Regex> = LazyLock::new(|| regex(r"::|\.[A-Za-z_]\w*\("));
static HARMLESS_REDIRECT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)[0-9*]?>>?\s*(&[0-9]|\$null\b|/dev/null\b)"));
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*\$[\w:]+\s*[-+*/]?=([^=]|$)"));

/// `path` with links, short names, and odd spellings resolved, as far as it exists.
pub(crate) fn real(path: &Path) -> PathBuf {
    for dir in path.ancestors() {
        if let Ok(found) = fs::canonicalize(dir) {
            let rest = path.strip_prefix(dir).unwrap_or(Path::new(""));
            return normalize(&found.join(rest));
        }
    }
    path.to_path_buf()
}

pub(crate) fn absolute(path: &Path) -> PathBuf {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Whether `path` is in `dir` once links and short names in both are followed. A link in
/// `dir` that leads out of it is not in it.
pub(crate) fn leads_into(dir: &Path, path: &Path) -> bool {
    !dir.as_os_str().is_empty() && is_inside(&real(&absolute(dir)), &real(&absolute(path)))
}

/// The run's own worktree when it is kept inside `root`. Folders that hold run data are
/// never a run's own, even when it was started in one.
fn own_tree(root: &Path, is_run: bool, workdir: &Path) -> Option<PathBuf> {
    let rest = below(root, workdir)?;
    let parts = key(&rest);
    let depth = match parts.first().map(String::as_str) {
        None => return None,
        Some("worktrees") if is_run => 2,
        _ if is_run => return None,
        Some("runs") if parts.get(2).is_some_and(|p| p == "worktrees") => 4,
        Some("runs") => return None,
        Some(_) => parts.len(),
    };
    (parts.len() >= depth).then(|| root.join(rest.components().take(depth).collect::<PathBuf>()))
}

/// A folder that is only read.
pub(crate) struct Root {
    pub(crate) dir: PathBuf,
    pub(crate) real: PathBuf,
    /// Folders inside it that are left open, such as the run's own worktree, each as given
    /// and resolved.
    pub(crate) own: Vec<(PathBuf, PathBuf)>,
    /// It may hold an installed MakingRest, whose `PROGRAM_DIRS` commands use.
    pub(crate) programs: bool,
}

/// The folders a run only reads. `of` gives MakingRest's state folder; the selected game's
/// is kept by the same checks (see `game`).
pub(crate) struct StateGuard {
    pub(crate) workdir: PathBuf,
    pub(crate) workbench: Option<PathBuf>,
    /// What `MAKINGREST_HOME` and `MAKINGREST_GAME_DIR` stand for in a command.
    pub(crate) home: Option<PathBuf>,
    pub(crate) game: Option<PathBuf>,
    pub(crate) roots: Vec<Root>,
}

/// How a path in a command relates to the state folder.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    Elsewhere,
    Inside,
    /// It holds the state folder, or is a pattern that matches a folder that does.
    Above,
}

/// One word or quoted text of a command.
pub(crate) struct Token {
    pub(crate) text: String,
    /// It is what a `>` writes to.
    redirect: bool,
    /// Which stage of the command it is in.
    stage: usize,
}

impl StateGuard {
    /// None when the run has no state folder to protect.
    pub(crate) fn of(ctx: &ToolContext) -> Option<Self> {
        let mut dirs: Vec<(PathBuf, bool)> = Vec::new();
        let mut add = |dir: &Path, is_run: bool| {
            let dir = absolute(dir);
            if !dirs.iter().any(|(known, _)| key(known) == key(&dir)) {
                dirs.push((dir, is_run));
            }
        };
        if let Some(dir) = &ctx.state_dir {
            add(dir, false);
        }
        if let Some(workbench) = &ctx.workbench {
            add(&workbench.state_dir, false);
        }
        if let Some(run) = &ctx.run_dir {
            if let Some(runs) = run.parent().filter(|p| p.ends_with("runs"))
                && let Some(state) = runs.parent()
            {
                add(state, false);
            }
            add(run, true);
        }
        if dirs.is_empty() {
            return None;
        }
        let workdir = absolute(&ctx.workdir);
        let roots: Vec<Root> = dirs
            .into_iter()
            .map(|(dir, is_run)| Root {
                real: real(&dir),
                own: own_tree(&dir, is_run, &workdir)
                    .map(|own| {
                        let real = real(&own);
                        (own, real)
                    })
                    .into_iter()
                    .collect(),
                dir,
                programs: true,
            })
            .collect();
        Some(Self {
            workdir,
            workbench: ctx
                .workbench
                .as_ref()
                .map(|w| w.workbench_dir.clone())
                .or_else(|| ctx.run_dir.as_ref().map(|run| run.join("workbench"))),
            home: roots.first().map(|root| root.dir.clone()),
            game: ctx.game_dir.clone(),
            roots,
        })
    }

    fn named(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| {
            is_inside(&root.dir, path) && !root.own.iter().any(|(own, _)| is_inside(own, path))
        })
    }

    /// Whether `path` is state (or the game's), by its name or by where it really leads.
    pub(crate) fn protects(&self, path: &Path) -> bool {
        let path = absolute(path);
        if self.named(&path) {
            return true;
        }
        let path = real(&path);
        self.roots.iter().any(|root| {
            is_inside(&root.real, &path) && !root.own.iter().any(|(_, own)| is_inside(own, &path))
        })
    }

    pub(crate) fn refusal(&self, what: &str) -> String {
        format!(
            "{what} MakingRest's own state folder ({}), which holds goals.db, the event logs, and the runs' control files. Only MakingRest itself changes anything there",
            self.roots[0].dir.display()
        )
    }

    /// Whether a command names the state folder and does more than read.
    pub(crate) fn command_changes_state(&self, command: &str) -> bool {
        let command = without_file_contents(command);
        match self.scan(&command) {
            Named::Nothing => false,
            Named::Written => true,
            Named::Somewhere => !only_reads(&command),
        }
    }

    /// Whether `text`, such as one argument of the workbench helper, names the state folder.
    pub(crate) fn is_named_in(&self, text: &str) -> bool {
        self.scan(text) != Named::Nothing
    }

    fn scan(&self, command: &str) -> Named {
        let text = self.expand(command);
        let mut found = Named::Nothing;
        if ENV_READ.is_match(&text) || self.spelled_out(&text) {
            found = Named::Somewhere;
        }
        let tokens = tokens(&text);
        let mut base = self.workdir.clone();
        // The stage of a `cd` whose folder has not come yet.
        let mut entering: Option<usize> = None;
        for (i, token) in tokens.iter().enumerate() {
            let word = token.text.to_lowercase();
            if matches!(word.as_str(), "pop-location" | "popd") {
                base.clone_from(&self.workdir);
            }
            if CHANGE_FOLDER.contains(&word.as_str()) {
                entering = Some(token.stage);
                continue;
            }
            match self.reach(&base, token) {
                Reach::Elsewhere => {}
                Reach::Inside if token.redirect => return Named::Written,
                Reach::Inside => found = Named::Somewhere,
                Reach::Above => {
                    let before = tokens[..i].iter().filter(|t| t.stage == token.stage);
                    let stage = tokens.iter().filter(|t| t.stage == token.stage);
                    if sweeps(before, stage, &token.text) {
                        return Named::Written;
                    }
                }
            }
            if entering.is_some_and(|stage| stage != token.stage) {
                entering = None;
            }
            if entering.is_some() && !word.starts_with('-') && word != "/d" {
                base = as_given(&base, &home(&token.text));
                entering = None;
            }
            if word == "git" {
                let stage = tokens.iter().filter(|t| t.stage == token.stage);
                let words: Vec<String> = stage.map(|t| t.text.to_lowercase()).collect();
                if self.git_sweeps(&base, &words) {
                    return Named::Written;
                }
            }
        }
        found
    }

    /// `git clean` and a stash of untracked files take a state folder kept in the project
    /// with them.
    pub(crate) fn git_sweeps(&self, base: &Path, words: &[String]) -> bool {
        let has = |names: &[&str]| words.iter().any(|w| names.contains(&w.as_str()));
        let sweeps = (has(&["clean"]) && !has(&["-n", "--dry-run"]))
            || (has(&["stash"]) && has(&["-u", "-a", "--include-untracked", "--all"]));
        sweeps && self.roots.iter().any(|root| is_inside(base, &root.dir))
    }

    /// Where one word of a command, standing in `base`, points.
    fn reach(&self, base: &Path, token: &Token) -> Reach {
        let mut text = token.text.trim();
        // `-Path:C:\x`
        if text.starts_with('-') {
            match text.split_once(':') {
                Some((_, value)) => text = value,
                None => return Reach::Elsewhere,
            }
        }
        if text.is_empty() || text.len() > 1024 || text.contains('\n') || text.contains("://") {
            return Reach::Elsewhere;
        }
        // The `?` of a verbatim path is no pattern.
        text = text.strip_prefix(r"\\?\").unwrap_or(text);
        let split = text.contains(['/', '\\']);
        // The folder is in a variable that is not known, but the file is one of the run's.
        if split && text.contains('$') {
            let name = text.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase();
            if CONTROL_FILES.contains(&name.as_str()) {
                return Reach::Inside;
            }
        }
        let path = as_given(base, &home(text));
        if text.contains(['*', '?']) {
            return self.pattern_reach(&path);
        }
        if self.is_program(&path) {
            return Reach::Elsewhere;
        }
        let named = self.named(&path);
        let exists = path.symlink_metadata().is_ok();
        if named || ((split || exists) && self.protects(&path)) {
            // A plain word, or `../x.h` in code, is only a path there if there is, or could
            // be, such a file.
            let could_be = path
                .parent()
                .is_some_and(|dir| dir.is_dir() && !dir.ends_with("worktrees"));
            if exists || token.redirect || (split && could_be) {
                return Reach::Inside;
            }
            return Reach::Elsewhere;
        }
        if self.roots.iter().any(|root| is_inside(&path, &root.dir)) {
            return Reach::Above;
        }
        Reach::Elsewhere
    }

    fn pattern_reach(&self, path: &Path) -> Reach {
        let given = key(path);
        for root in &self.roots {
            if root.own.iter().any(|(own, _)| is_inside(own, path)) {
                continue;
            }
            for dir in [&root.dir, &root.real] {
                let dir = key(dir);
                if !given.iter().zip(&dir).all(|(p, d)| fits(p, d)) {
                    continue;
                }
                let any = |part: &str| part.chars().all(|c| matches!(c, '*' | '?'));
                let last = given.last().map_or("", String::as_str);
                if given.len() <= dir.len() || any(last) && any(&given[dir.len() - 1]) {
                    return Reach::Above;
                }
                // `**/*.rs` could match a file there and does not mean to; `*/goals.db` does.
                if !any(&given[dir.len() - 1]) || CONTROL_FILES.iter().any(|f| fits(last, f)) {
                    return Reach::Inside;
                }
            }
        }
        Reach::Elsewhere
    }

    fn is_program(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| {
            PROGRAM_DIRS
                .iter()
                .any(|dir| is_inside(&root.dir.join(dir), path))
        })
    }

    /// Whether the state folder's full path is anywhere in `text`, however its separators
    /// are written: in code inside quotes, or with spaces in it, words do not show it.
    pub(crate) fn spelled_out(&self, text: &str) -> bool {
        let text = flat(text);
        self.roots.iter().any(|root| {
            [&root.dir, &root.real].into_iter().any(|dir| {
                let name = flat(&dir.to_string_lossy());
                let name = name.trim_start_matches("/?/").trim_end_matches('/');
                !name.is_empty()
                    && text.match_indices(name).any(|(at, _)| {
                        let rest = &text[at + name.len()..];
                        let mut next = rest.chars();
                        let (first, second) = (next.next(), next.next());
                        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
                        // Another folder whose name only starts the same.
                        if word(first)
                            || matches!(first, Some('-' | '_'))
                            || (first == Some('.') && word(second))
                        {
                            return false;
                        }
                        let end = rest
                            .find(|c: char| c.is_whitespace() || "\"'`;|<>(){},".contains(c))
                            .unwrap_or(rest.len());
                        let path = normalize(&PathBuf::from(format!("{name}{}", &rest[..end])));
                        let folded = |p: &Path| {
                            let text = flat(&p.to_string_lossy());
                            PathBuf::from(text.trim_start_matches("/?/"))
                        };
                        let within = |p: &Path| is_inside(&folded(p), &path);
                        !root.own.iter().any(|(a, b)| within(a) || within(b))
                            && !(root.programs
                                && PROGRAM_DIRS.iter().any(|dir| within(&root.dir.join(dir))))
                    })
            })
        })
    }

    /// Puts in the values of the variables that can be told: the environment's, and those
    /// the command itself sets to plain text.
    fn expand(&self, command: &str) -> String {
        let mut text = command.to_string();
        if cfg!(windows) {
            text = text
                .replace("`\r\n", " ")
                .replace("`\n", " ")
                .replace('`', "");
        }
        let variables = Variables::of(&text);
        self.fill(&variables, &text)
    }

    /// `text`, a part of the command `variables` was read from, with their values put in.
    pub(crate) fn fill(&self, variables: &Variables, text: &str) -> String {
        let Variables { set, values } = variables;
        let mut text = text.to_string();
        let shown = |dir: &Option<PathBuf>| dir.as_ref().map(|dir| dir.display().to_string());
        let env = |name: &str| -> Option<String> {
            let name = name.to_uppercase();
            if set.contains(&name) || name == "PATH" {
                return None;
            }
            match name.as_str() {
                "MAKINGREST_HOME" if self.home.is_some() => shown(&self.home),
                "MAKINGREST_GAME_DIR" if self.game.is_some() => shown(&self.game),
                "MAKINGREST_WORKBENCH_DIR" => shown(&self.workbench),
                _ => std::env::var(&name).ok(),
            }
        };
        // A variable's text may name another one.
        for _ in 0..4 {
            let next = VARIABLE.replace_all(&text, |c: &Captures| {
                let group = |i: usize| c.get(i).map(|m| m.as_str());
                let value = if let Some(name) = group(1).or(group(2)).or(group(3)) {
                    env(name)
                } else {
                    let name = group(4).or(group(5)).unwrap_or("");
                    match values.get(&name.to_lowercase()) {
                        Some(value) => Some(value.clone()),
                        None if name.eq_ignore_ascii_case("home") => home_dir(),
                        None if cfg!(not(windows)) => env(name),
                        None => None,
                    }
                };
                value.unwrap_or_else(|| c[0].to_string())
            });
            if next == text || next.len() > 1 << 20 {
                break;
            }
            text = next.into_owned();
        }
        text
    }
}

/// What a command says of its own variables.
pub(crate) struct Variables {
    /// The environment variables it sets, in upper case, whose old values do not count.
    set: Vec<String>,
    /// The variables it sets to plain text, in lower case.
    pub(crate) values: HashMap<String, String>,
}

impl Variables {
    pub(crate) fn of(command: &str) -> Self {
        Self {
            set: ENV_SET
                .captures_iter(command)
                .map(|c| c[1].to_uppercase())
                .collect(),
            values: TEXT_SET
                .captures_iter(command)
                .filter_map(|c| {
                    let value = c.get(2).or_else(|| c.get(3))?;
                    Some((c[1].to_lowercase(), value.as_str().to_string()))
                })
                .collect(),
        }
    }
}

/// What a command says about the state folder.
#[derive(Clone, Copy, PartialEq)]
enum Named {
    Nothing,
    Somewhere,
    /// It is what a redirect writes to, or part of what is deleted or moved.
    Written,
}

/// Whether a stage deletes or moves whole folders, `target` among them. `before` is the
/// part of the stage in front of it.
fn sweeps<'a>(
    before: impl Iterator<Item = &'a Token>,
    stage: impl Iterator<Item = &'a Token>,
    target: &str,
) -> bool {
    let before: Vec<String> = before.map(|t| t.text.to_lowercase()).collect();
    let verb = |names: &[&str]| before.iter().any(|w| names.contains(&w.as_str()));
    let recursive = stage.map(|t| t.text.to_lowercase()).any(|w| {
        w == "/s"
            || w.strip_prefix('-')
                .is_some_and(|f| f.starts_with('r') || (f.len() <= 3 && f.contains('r')))
    });
    (verb(REMOVERS) && recursive) || (verb(MOVERS) && target.contains(['*', '?']))
}

/// The command without the here-strings it writes to files: that text is data, and source
/// code is full of paths that mean nothing here.
pub(crate) fn without_file_contents(command: &str) -> String {
    HERE_STRING
        .replace_all(command, |c: &Captures| {
            let after = c.get(2).or_else(|| c.get(4)).map_or("", |m| m.as_str());
            if INTO_FILE.is_match(after) {
                format!("''{after}")
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
}

fn home_dir() -> Option<String> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
}

/// `text` with a leading `~`, or a drive written as `/c/`, spelled out.
pub(crate) fn home(text: &str) -> String {
    if let Some(rest) = text.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(home) = home_dir()
    {
        return format!("{home}{rest}");
    }
    let bytes = text.as_bytes();
    if cfg!(windows)
        && bytes.len() > 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b'/'
    {
        return format!("{}:{}", char::from(bytes[1]), &text[2..]);
    }
    text.to_string()
}

/// Text in one spelling of separators and, on Windows, of case.
fn flat(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let c = if c == '\\' { '/' } else { c };
        if c == '/' && out.ends_with('/') {
            continue;
        }
        if cfg!(windows) {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether one part of a path matches a pattern with `*` and `?`.
pub(crate) fn fits(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if let Some((at, from)) = star {
            star = Some((at, from + 1));
            i = at + 1;
            j = from + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// The words of a command in order. A quoted text is given whole and then in its words, as
/// it may be a path with spaces or code with paths in it.
pub(crate) fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Token> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut redirect = false;
    // The last character that was not part of a word.
    let mut mark = ' ';
    let mut stage = 0;
    for (i, &c) in chars.iter().chain(std::iter::once(&'\n')).enumerate() {
        if !(c.is_whitespace() || "\"';|&<>(){},=".contains(c)) {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            // The `..` of a range such as `($a)..($b)` is not a folder.
            if !(word == ".." && mark == ')') {
                out.push(Token {
                    text: std::mem::take(&mut word),
                    redirect,
                    stage,
                });
            }
            word.clear();
            redirect = false;
        }
        match c {
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                if let Some(len) = chars[i + 1..].iter().position(|d| *d == c) {
                    let whole: String = chars[i + 1..i + 1 + len].iter().collect();
                    if whole.contains(char::is_whitespace) {
                        out.push(Token {
                            text: whole,
                            redirect,
                            stage,
                        });
                    }
                }
            }
            c if quote == Some(c) => quote = None,
            '>' => redirect = true,
            '&' if redirect => redirect = false,
            ';' | '|' | '&' | '\n' | '{' | '}' => {
                redirect = false;
                stage += 1;
            }
            _ => {}
        }
        mark = c;
    }
    out
}

/// Whether every part of a command is a known reader. Anything unknown is not. Where a
/// redirect writes to is judged with the paths.
fn only_reads(command: &str) -> bool {
    // Quoted text is data, except what `$( )` in it runs, which is not looked into.
    let mut bare = String::with_capacity(command.len());
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                bare.push(c);
            }
            Some('"') if (c == '$' && chars.peek() == Some(&'(')) || c == '`' => return false,
            Some(_) => bare.push('_'),
            None => {
                if matches!(c, '"' | '\'') {
                    quote = Some(c);
                }
                bare.push(c);
            }
        }
    }
    let bare = HARMLESS_REDIRECT.replace_all(&bare, " ");
    if quote.is_some() || bare.contains('`') || METHOD.is_match(&bare) {
        return false;
    }
    // A single `&` runs a program or starts a job.
    let bare = bare.replace("&&", ";");
    if bare.contains('&') {
        return false;
    }
    bare.split([';', '\n', '|', '{', '}', '(', ')'])
        .all(part_reads)
}

fn part_reads(part: &str) -> bool {
    let mut part = part.trim();
    if let Some(set) = ASSIGNMENT.find(part) {
        part = part[..set.end()]
            .rfind('=')
            .map_or(part, |at| part[at + 1..].trim());
    }
    // `foreach ($f in Get-ChildItem x)`
    if part.starts_with('$')
        && let Some((_, list)) = part.split_once(" in ")
    {
        part = list.trim();
    }
    let mut words = part.split_whitespace();
    let Some(first) = words.next() else {
        return true;
    };
    let name = first.to_lowercase();
    match name.as_str() {
        "." => false,
        "if" | "else" | "elseif" | "foreach" | "while" => words.next().is_none(),
        // Given a name in place of a block, it calls that method.
        "foreach-object" | "%" => words.next().is_none(),
        _ if READERS.contains(&name.as_str()) => true,
        _ => is_value(&name),
    }
}

/// Whether the first word of a part is a value or the rest of an expression, and so runs
/// nothing. In `sh` a variable or a quoted word there is the program to run.
pub(crate) fn is_value(word: &str) -> bool {
    let Some(first) = word.chars().next() else {
        return true;
    };
    match first {
        '$' | '"' | '\'' => cfg!(windows) || word == "$",
        // `.Length`, but not `.\tool.ps1`.
        '.' => cfg!(windows) && !word.contains(['/', '\\']),
        c if c.is_ascii_digit() => word.chars().all(|c| c.is_ascii_digit() || ".,".contains(c)),
        c => "@[]-+,*>".contains(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failure::check;
    use crate::{ToolResult, Toolbox};
    use serde_json::json;
    use std::process::Command;

    /// A project with its state folder inside it, the hardest place to keep apart, and one
    /// executor's worktree in that state folder, as `delegate_parallel` makes it.
    struct Place {
        _dir: tempfile::TempDir,
        main: PathBuf,
        state: PathBuf,
        tree: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {said}");
    }

    const CONTROL: &[&str] = &[
        "goals.db",
        "goals.db-wal",
        "runs/r/events.jsonl",
        "runs/r/compact.request",
        "runs/r/inbox/1.json",
        "runs/r/workbench/session.json",
        "runs/r-x1/events.jsonl",
    ];

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let real = fs::canonicalize(dir.path()).unwrap();
            let text = real.to_str().unwrap();
            let main = Path::new(text.strip_prefix(r"\\?\").unwrap_or(text)).join("Main");
            let state = main.join(".state");
            for file in CONTROL {
                let file = state.join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, "keep\n").unwrap();
            }
            fs::create_dir_all(main.join("src")).unwrap();
            fs::write(main.join("src/a.txt"), "main\n").unwrap();
            fs::write(main.join(".gitignore"), ".state/\n").unwrap();
            git(&main, &["init", "-q", "-b", "main"]);
            git(&main, &["add", "--all"]);
            git(&main, &["commit", "-q", "-m", "init"]);
            let tree = state.join("runs/r/worktrees/x1");
            let at = tree.to_str().unwrap();
            git(&main, &["worktree", "add", "-q", "--detach", at]);
            Self {
                _dir: dir,
                state: normalize(&state),
                tree: normalize(&tree),
                main: normalize(&main),
            }
        }

        /// The executor in its worktree, given its folders as the CLI gives them.
        fn executor(&self) -> ToolContext {
            let mut ctx = ToolContext::new(&self.tree);
            ctx.run_dir = Some(self.state.join("runs").join("r-x1"));
            ctx.state_dir = Some(self.state.clone());
            ctx
        }

        /// A run in the project folder itself, around the state folder.
        fn in_main(&self) -> ToolContext {
            let mut ctx = ToolContext::new(&self.main);
            ctx.run_dir = Some(self.state.join("runs").join("r"));
            ctx.state_dir = Some(self.state.clone());
            ctx
        }

        #[track_caller]
        fn untouched(&self) {
            for file in CONTROL {
                let text = fs::read_to_string(self.state.join(file));
                assert_eq!(text.ok().as_deref(), Some("keep\n"), "{file}");
            }
        }
    }

    fn call(ctx: &ToolContext, tool: &str, args: serde_json::Value) -> ToolResult {
        Toolbox::standard().call(ctx, tool, &args.to_string())
    }

    #[track_caller]
    fn refused(result: &ToolResult) {
        check::error(result, "StateProtected", false);
    }

    #[track_caller]
    fn no_write(ctx: &ToolContext, path: &str) {
        refused(&call(
            ctx,
            "write_file",
            json!({"path": path, "content": "x"}),
        ));
        let edit = json!({"path": path, "old_text": "keep", "new_text": "x"});
        refused(&call(ctx, "edit_file", edit));
    }

    #[test]
    fn file_tools_refuse_absolute_paths_to_state() {
        let place = Place::new();
        for ctx in [place.executor(), place.in_main()] {
            for file in CONTROL
                .iter()
                .chain(&["new.db", "runs/r/stop", "config.toml"])
            {
                no_write(&ctx, place.state.join(file).to_str().unwrap());
            }
        }
        place.untouched();
        assert!(!place.state.join("new.db").exists());
    }

    #[test]
    fn a_state_path_in_the_main_tree_is_refused_and_not_rewritten() {
        let place = Place::new();
        let ctx = place.executor();
        no_write(&ctx, place.main.join(".state/goals.db").to_str().unwrap());
        no_write(
            &ctx,
            place.main.join("src/../.state/goals.db").to_str().unwrap(),
        );
        assert!(!place.tree.join(".state").exists());
        // Any other path into the main tree still becomes the worktree's.
        let path = place.main.join("src/a.txt");
        assert!(call(&ctx, "write_file", json!({"path": path, "content": "tree"})).ok);
        assert_eq!(fs::read_to_string(&path).unwrap(), "main\n");
        assert_eq!(
            fs::read_to_string(place.tree.join("src/a.txt")).unwrap(),
            "tree"
        );
        place.untouched();
    }

    #[test]
    fn file_tools_refuse_relative_paths_that_reach_state() {
        let place = Place::new();
        let executor = place.executor();
        for path in [
            "../../../../goals.db",
            "src/../../../events.jsonl",
            "../../inbox/2.json",
            "../x2/src/a.txt",
        ] {
            no_write(&executor, path);
        }
        let main = place.in_main();
        for path in [
            ".state/goals.db",
            "src/../.state/goals.db",
            "./.state/runs/r/stop",
        ] {
            no_write(&main, path);
        }
        place.untouched();
    }

    #[test]
    fn a_nested_worktree_is_the_runs_own_and_its_neighbours_are_not() {
        let place = Place::new();
        let mut ctx = place.executor();
        // With the state folder given, and with only the run folder to tell it from.
        for state in [Some(place.state.clone()), None] {
            ctx.state_dir = state;
            for path in ["b.txt", "deep/c.txt"] {
                assert!(call(&ctx, "write_file", json!({"path": path, "content": "x"})).ok);
                let full = place.tree.join(path);
                assert!(call(&ctx, "write_file", json!({"path": full, "content": "x"})).ok);
            }
            // The project may have a goals.db of its own.
            assert!(
                call(
                    &ctx,
                    "write_file",
                    json!({"path": "goals.db", "content": "x"})
                )
                .ok
            );
            no_write(&ctx, place.state.join("goals.db").to_str().unwrap());
            no_write(
                &ctx,
                place.tree.with_file_name("x2").join("a").to_str().unwrap(),
            );
        }
        // A run folder is never a run's own tree, even as its working directory.
        ctx.workdir = place.state.join("runs").join("r");
        no_write(&ctx, "events.jsonl");
        place.untouched();
    }

    #[test]
    fn state_can_still_be_read() {
        let place = Place::new();
        let ctx = place.executor();
        let goals = place.state.join("goals.db").display().to_string();
        let reader = if cfg!(windows) { "Get-Content" } else { "cat" };
        let out = call(
            &ctx,
            "shell",
            json!({"command": format!("{reader} '{goals}'")}),
        );
        assert!(out.ok && out.content.contains("keep"), "{}", out.content);
        let copy = format!("{reader} '{goals}' > copy.txt");
        let out = call(&ctx, "shell", json!({"command": copy}));
        assert!(
            out.ok && place.tree.join("copy.txt").is_file(),
            "{}",
            out.content
        );
        place.untouched();
    }

    /// A folder link, which on Windows is a junction, since those need no rights.
    #[track_caller]
    fn link_folder(link: &Path, to: &Path) {
        #[cfg(windows)]
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, to])
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(to, link).is_ok();
        assert!(made);
    }

    #[test]
    fn game_and_run_files_are_read_and_never_written() {
        let place = Place::new();
        let outer = place.main.parent().unwrap().to_path_buf();
        let run = place.state.join("runs").join("r-x1");
        // The game beside the project, and kept inside it.
        for game in [outer.join("Game"), place.main.join("game")] {
            fs::create_dir_all(game.join("cfg")).unwrap();
            let ini = game.join("cfg").join("a.ini");
            fs::write(&ini, "fov=90\n").unwrap();
            for mut ctx in [place.executor(), place.in_main()] {
                ctx.game_dir = Some(game.clone());
                let read = call(&ctx, "read_file", json!({"path": ini}));
                assert!(read.ok && read.content == "fov=90\n", "{read:?}");
                let found = call(&ctx, "grep", json!({"pattern": "fov", "path": game}));
                assert!(found.ok && found.content.contains("a.ini:1: fov=90"));
                let listed = call(&ctx, "list_dir", json!({"path": game}));
                assert!(listed.ok && listed.content == "cfg/", "{listed:?}");

                let mut write = json!({"path": ini, "content": "x"});
                assert!(!call(&ctx, "write_file", write.clone()).ok);
                write["path"] = json!(game.join("new.ini"));
                assert!(!call(&ctx, "write_file", write).ok);
                let edit = json!({"path": ini, "old_text": "90", "new_text": "1"});
                assert!(!call(&ctx, "edit_file", edit).ok);
            }
            assert_eq!(fs::read_to_string(&ini).unwrap(), "fov=90\n");
            assert!(!game.join("new.ini").exists());
        }
        assert!(!place.tree.join("game").exists());
        let mut ctx = place.executor();
        ctx.game_dir = Some(place.main.join("game"));
        for path in ["game/a.ini", "./src/../game/a.ini"] {
            let wrote = call(&ctx, "write_file", json!({"path": path, "content": "x"}));
            check::error(&wrote, "GameReadOnly", false);
        }

        // The current run's own files, and not another run's.
        let log = run.join("events.jsonl");
        assert_eq!(
            call(&ctx, "read_file", json!({"path": log})).content,
            "keep\n"
        );
        no_write(&ctx, log.to_str().unwrap());
        let other = place.state.join("goals.db");
        assert!(!call(&ctx, "read_file", json!({"path": other})).ok);
        place.untouched();
    }

    #[test]
    fn a_project_inside_the_game_folder_stays_writable() {
        let place = Place::new();
        for game in [place.main.clone(), place.main.parent().unwrap().into()] {
            for mut ctx in [place.executor(), place.in_main()] {
                ctx.game_dir = Some(game.clone());
                let path = place.main.join("src/new.txt");
                assert!(call(&ctx, "write_file", json!({"path": path, "content": "x"})).ok);
                assert!(ctx.workdir.join("src/new.txt").exists());
            }
        }
        place.untouched();
    }

    #[test]
    fn reads_outside_the_workdir_follow_links_to_where_they_lead() {
        let place = Place::new();
        let outer = place.main.parent().unwrap().to_path_buf();
        let (game, private) = (outer.join("Game"), outer.join("Private"));
        for dir in [&game, &private] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("a.txt"), "text\n").unwrap();
        }
        link_folder(&game.join("out"), &private);
        link_folder(&outer.join("Alias"), &game);
        let mut ctx = place.executor();
        let read = |ctx: &ToolContext, path: PathBuf| call(ctx, "read_file", json!({"path": path}));
        for selected in [game.clone(), outer.join("Alias")] {
            ctx.game_dir = Some(selected);
            // Either spelling of the game's folder names the same files.
            assert!(read(&ctx, game.join("a.txt")).ok);
            assert!(read(&ctx, outer.join("Alias").join("a.txt")).ok);
            for path in [game.join("out").join("a.txt"), private.join("a.txt")] {
                check::error(&read(&ctx, path), "PathOutsideWorkdir", false);
            }
            // A search passes over the link too.
            let found = call(&ctx, "grep", json!({"pattern": "text", "path": game}));
            assert!(found.ok && !found.content.contains("out"), "{found:?}");
            // A link in the working directory is no way to write to the game.
            let link = place.tree.join("link");
            if !link.exists() {
                link_folder(&link, &game);
            }
            let write = json!({"path": "link/a.txt", "content": "x"});
            check::error(&call(&ctx, "write_file", write), "GameReadOnly", false);
        }
        assert_eq!(fs::read_to_string(game.join("a.txt")).unwrap(), "text\n");
    }

    #[test]
    fn links_into_state_are_followed() {
        let place = Place::new();
        link_folder(&place.tree.join("link"), &place.state);
        let ctx = place.executor();
        no_write(&ctx, "link/goals.db");
        assert!(ctx.check_command("rm link/goals.db").is_err());
        place.untouched();
    }

    #[test]
    fn the_shell_tool_runs_nothing_that_could_change_state() {
        let place = Place::new();
        let goals = place.state.join("goals.db").display().to_string();
        let (write, remove) = if cfg!(windows) {
            ("Set-Content -Path", "Remove-Item")
        } else {
            ("tee", "rm")
        };
        let ctx = place.executor();
        for command in [
            format!("{write} '{goals}' x"),
            format!("{remove} \"{goals}\""),
            format!("echo x > '{goals}'"),
            "echo x > ../../../../goals.db".into(),
            format!("{remove} ../../events.jsonl"),
            "cd ../..; echo x > compact.request".into(),
        ] {
            refused(&call(&ctx, "shell", json!({"command": command})));
            let job = json!({"command": command, "background": true});
            refused(&call(&ctx, "shell", job));
        }
        place.untouched();
        let own = call(&ctx, "shell", json!({"command": "echo hi > own.txt"}));
        assert!(
            own.ok && place.tree.join("own.txt").is_file(),
            "{}",
            own.content
        );
    }

    #[test]
    fn commands_that_reach_state_are_told_from_those_that_do_not() {
        let place = Place::new();
        let goals = place.state.join("goals.db").display().to_string();
        let slashes = goals.replace('\\', "/");
        let doubled = goals.replace('\\', "\\\\");
        let state = place.state.display().to_string();
        let tree = place.tree.display().to_string();
        let executor = place.executor();
        let main = place.in_main();
        let no = |ctx: &ToolContext, command: &str| {
            assert!(
                ctx.check_command(command).is_err(),
                "let through: {command}"
            );
        };
        let yes = |ctx: &ToolContext, command: &str| {
            let said = ctx.check_command(command);
            assert!(said.is_ok(), "refused: {command}: {said:?}");
        };

        for command in [
            format!("sqlite3 {goals} \"update goals set status = 'done'\""),
            format!("python -c \"import sqlite3; sqlite3.connect('{doubled}')\""),
            format!("python -c \"open(r'{slashes}', 'w')\""),
            format!("Get-Content x.txt | Set-Content '{goals}'"),
            format!("Get-Item '{goals}' | Remove-Item"),
            format!("Copy-Item fake.db {goals} -Force"),
            format!("Get-Content '{state}/runs/r/events.jsonl' > '{goals}'"),
            format!("cd '{state}'; Get-Content a.txt > goals.db"),
            format!("Remove-Item -Recurse '{state}'"),
            format!("git -C '{state}' init"),
            format!("cat {tree}/../../events.jsonl | sh"),
            "Remove-Item $env:MAKINGREST_HOME/goals.db".into(),
            "Remove-Item \"${env:MAKINGREST_HOME}/goals.db\"".into(),
            "cmd /c del %MAKINGREST_HOME%/goals.db".into(),
            "$d = \"$env:MAKINGREST_HOME\"; Remove-Item \"$d/goals.db\"".into(),
            "Remove-Item \"$unknown/goals.db\"".into(),
            "python -c \"import os; os.remove(os.environ['MAKINGREST_HOME'] + '/goals.db')\""
                .into(),
            "rm ../../../../goals.db".into(),
            "mkdir ../../inbox".into(),
            "echo '{}' > ../../inbox/2.json".into(),
            "cd src && rm ../../../compact.request".into(),
            "rm ../../../../goals.*".into(),
            "rm -r ../x1/../../inbox".into(),
        ] {
            no(&executor, &command);
        }
        for command in [
            "rm .state/goals.db",
            "echo x > src/../.state/goals.db",
            "Remove-Item -Recurse -Force *",
            "rm -rf .",
            "git clean -fdx",
            "git stash --include-untracked",
        ] {
            no(&main, command);
        }

        for command in [
            "cargo test --workspace",
            "Remove-Item -Recurse build",
            "rm goals.db",
            "cd src; cp ../a.txt b.txt",
            "git diff HEAD~1..HEAD | Set-Content out.patch",
            "1..3 | ForEach-Object { Set-Content \"f$_.txt\" $_ }",
            "@'\n#include \"../../../../goals.db\"\n'@ | Set-Content src/a.c",
            "$env:MAKINGREST_HOME = 'C:/other'; cargo test",
        ] {
            yes(&executor, command);
        }
        for command in [
            format!("Remove-Item '{tree}/src/a.txt'"),
            format!("Get-ChildItem '{state}' -Recurse | Select-Object Name"),
            format!("Test-Path '{goals}'"),
            format!("cp a.txt '{state}-other/goals.db'"),
            format!("& '{state}/payload/tools/clang.exe' main.cpp -o main.exe"),
        ] {
            yes(&executor, &command);
        }
        // A property of a value is PowerShell; `sh` would run `.Length` as a program.
        if cfg!(windows) {
            yes(&executor, &format!("(Get-Content '{goals}').Length"));
        }
        for command in [
            "Remove-Item *.obj",
            "Remove-Item -Recurse target",
            "prettier --write \"**/*.ts\"",
            "Copy-Item build/a.exe .",
            "git clean -fdn -n",
            "git stash",
        ] {
            yes(&main, command);
        }
    }

    #[test]
    fn the_game_folder_and_runs_without_state_are_left_alone() {
        let place = Place::new();
        let game = place.main.parent().unwrap().join("Game");
        fs::create_dir_all(&game).unwrap();
        let ctx = place.executor();
        let config = game.join("settings.ini").display().to_string();
        let out = call(
            &ctx,
            "shell",
            json!({"command": format!("echo fov > '{config}'")}),
        );
        assert!(out.ok && Path::new(&config).is_file(), "{}", out.content);
        let goals = place.state.join("goals.db").display().to_string();
        let plain = ToolContext::new(&place.main);
        assert!(plain.check_command(&format!("rm '{goals}'")).is_ok());
    }
}
