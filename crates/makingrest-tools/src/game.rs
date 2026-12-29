//! Keeps shell commands from changing the selected game's folder. The file tools refuse to
//! write there on their own (`guard::writable`).
//!
//! It is the check the state folder has (see `state`), with the same paths, links, and
//! variables, but a game's folder is there to be used: a command that names it may read it,
//! copy files out of it, and start the programs in it. A command that names it and does
//! anything else is refused, and so is a program that is not known to only read and is given
//! a path in it.
//!
//! What it cannot see: the command is read, not run. A path is missed when no part of the
//! command spells it out, as when a script or program the command starts has the path in its
//! own code or puts it together while it runs, when the command joins it from pieces
//! (`'C:\Ga' + 'me'`), decodes it, or takes it from a file, or when it goes through a link
//! that the same command makes. What the game itself writes is not stopped either.

use crate::ToolContext;
use crate::paths::{as_given, is_inside, key, locate};
use crate::state::{
    self, CHANGE_FOLDER, MOVERS, READERS, REMOVERS, Root, StateGuard, Variables, absolute, fits,
    home, is_value, real, regex, tokens,
};
use crate::workbench::INPUTS;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub(crate) const FIX: &str = "read files there with a command that only reads, such as Get-Content, Get-ChildItem, Select-String, rg, or dumpbin, or start the game's own program. For anything else copy the file first, as in `Copy-Item <file> .`, and work on the copy; write build output to the working directory too";

/// Commands that change no files, besides `state::READERS`.
const HARMLESS: &[&str] = &[
    "rg",
    "more",
    "less",
    "diff",
    "cmp",
    "stat",
    "file",
    "du",
    "nm",
    "od",
    "hexdump",
    "sha256sum",
    "sha1sum",
    "md5sum",
    "strings",
    "strings64",
    "objdump",
    "readelf",
    "llvm-objdump",
    "llvm-readobj",
    "llvm-nm",
    "dumpbin",
    "get-acl",
    "get-authenticodesignature",
    "get-itempropertyvalue",
    "get-member",
    "gm",
    "get-command",
    "gcm",
    "get-date",
    "get-process",
    "gps",
    "ps",
    "get-unique",
    "import-csv",
    "select-xml",
    "format-wide",
    "fw",
    "write-error",
    "write-warning",
    "write-verbose",
    "write-information",
    "start-sleep",
    "sleep",
    "stop-process",
    "spps",
    "kill",
    "wait-process",
    "tasklist",
    "taskkill",
    "true",
    "false",
    "set-strictmode",
];

/// Words in front of a command that say when it runs.
const KEYWORDS: &[&str] = &[
    "if", "elseif", "else", "while", "until", "do", "then", "try", "catch", "finally", "switch",
    "foreach", "for", "return", "throw", "exit", "break", "continue", "fi", "done", "!",
];

const COPIERS: &[&str] = &["copy-item", "cpi", "cp", "copy", "xcopy", "robocopy"];
/// Commands that write what they are given to a file they name.
const SINKS: &[&str] = &[
    "set-content",
    "sc",
    "add-content",
    "ac",
    "out-file",
    "tee-object",
    "tee",
    "export-csv",
    "export-clixml",
];
const STARTERS: &[&str] = &["start-process", "saps", "start", "invoke-item", "ii"];

/// Options that name where the workbench helper writes. `--to` is also what `db carry` reads.
const HELPER_OUTPUTS: &[&str] = &["--out", "--dest", "--to"];

/// Options of the workbench helper, besides `workbench::INPUTS`, that may name the game's
/// folder: files and folders it reads, and text that is not used as a path.
const HELPER_INPUTS: &[&str] = &[
    "--spec",
    "--template",
    "--from",
    "--pins",
    "--stage",
    "--leechcore",
    "--fake-card",
    "--dma-root",
    "--path",
    "--name",
    "--module",
    "--window",
    "--overlay",
    "--value",
    "--query",
    "--goal",
];

static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| regex(r"^\$[\w:]+[-+*/]?="));
static SH_ASSIGNED: LazyLock<Regex> = LazyLock::new(|| regex(r"^\w+="));
/// Where a path starts that is written against its option, as in `-oC:\x` and `/Fe..\x`.
static ATTACHED: LazyLock<Regex> = LazyLock::new(|| regex(r"[A-Za-z]:[\\/]|\.\.?[\\/]|~[\\/]"));
static OUTPUT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?:--?|/)(?:o|out|outfile|outdir|output[\w-]*|out-[\w-]+|log[\w-]*|redirectstandard\w*)(?:[:=](.*))?$",
    )
});
static CMD_VARIABLE: LazyLock<Regex> = LazyLock::new(|| regex(r"%\w+%"));
/// Methods that change no files.
static SAFE_CALL: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)(?:^\[(?:system\.)?io\.file\]::(?:read\w*|openread|exists|getattributes|getlast\w+)",
        r"|^\[(?:system\.)?io\.directory\]::(?:get\w+|enumerate\w+|exists)",
        r"|^\[(?:system\.)?io\.path\]::\w+",
        r"|^\[(?:system\.)?(?:math|convert|bitconverter|string|datetime)\]::\w+",
        r"|^\[(?:system\.)?text\.encoding\]::\w+\.get\w+",
        r"|^\[(?:system\.)?diagnostics\.fileversioninfo\]::getversioninfo",
        r"|^[^:]*\.(?:kill|waitforexit|closemainwindow|refresh|gettype|tostring|trim\w*|split",
        r"|contains|startswith|endswith|tolower|toupper|substring|indexof|padleft|padright",
        // A stream can only be written when a call that is not here opened it so.
        r"|read|close|dispose))$",
    ))
});
/// `[IO.FileStream]::new`, which opens a file as its arguments say.
static FILE_STREAM: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^\[(?:system\.)?io\.filestream\]::new$"));

/// A .NET method a command calls, with the text of its arguments.
struct Call {
    name: String,
    args: String,
}

impl Call {
    /// Whether it changes no files.
    fn is_safe(&self) -> bool {
        SAFE_CALL.is_match(&self.name) || self.only_opens_to_read()
    }

    /// `[IO.FileStream]::new(path, Open, Read, ReadWrite)`, or with `Read` sharing: it opens
    /// a file that exists and only reads it. Any other mode or access may create or write.
    fn only_opens_to_read(&self) -> bool {
        if !FILE_STREAM.is_match(&self.name) {
            return false;
        }
        let args = split_args(&self.args);
        let [path, mode, access, share] = args.as_slice() else {
            return false;
        };
        !path.is_empty()
            && is_enum(mode, "filemode", &["open"])
            && is_enum(access, "fileaccess", &["read"])
            && is_enum(share, "fileshare", &["read", "readwrite"])
    }
}

/// Whether `text` is one of `values` of the `System.IO` enum `kind`, written as
/// `[IO.FileMode]::Open` or as the name in quotes.
fn is_enum(text: &str, kind: &str, values: &[&str]) -> bool {
    let text = text.to_ascii_lowercase();
    let value = ["[io.", "[system.io."]
        .iter()
        .find_map(|lead| {
            text.strip_prefix(lead)?
                .strip_prefix(kind)?
                .strip_prefix("]::")
        })
        .or_else(|| {
            ['\'', '"']
                .iter()
                .find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q))
        });
    value.is_some_and(|value| values.contains(&value))
}

/// Splits the arguments of a call at the commas outside quotes and brackets.
fn split_args(text: &str) -> Vec<String> {
    let mut args = vec![String::new()];
    let (mut quote, mut depth) = (None, 0usize);
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            (None, ',') if depth == 0 => {
                args.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(arg) = args.last_mut() {
            arg.push(c);
        }
    }
    args.into_iter().map(|arg| arg.trim().to_string()).collect()
}

pub(crate) struct GameGuard {
    folders: StateGuard,
}

impl GameGuard {
    /// None when no game is selected, or when the run works on the game's whole folder. A
    /// project kept inside the game's folder is not part of it, as for the file tools, and
    /// a worktree's copy of the folder is, as it would be merged back.
    pub(crate) fn of(ctx: &ToolContext) -> Option<Self> {
        let game = ctx.game_dir.as_deref()?;
        if game.as_os_str().is_empty() {
            return None;
        }
        let workdir = absolute(&ctx.workdir);
        let game = absolute(game);
        let copy = game.to_str().and_then(|dir| locate(&workdir, dir));
        let state = StateGuard::of(ctx);
        let mut open = vec![(workdir.clone(), real(&workdir))];
        for root in state.iter().flat_map(|state| &state.roots) {
            // A state folder around the game leaves the game what it is.
            if !is_inside(&root.real, &real(&game)) {
                open.push((root.dir.clone(), root.real.clone()));
            }
        }
        let roots: Vec<Root> = [Some(game.clone()), copy]
            .into_iter()
            .flatten()
            .filter_map(|dir| {
                let resolved = real(&dir);
                let own: Vec<_> = open
                    .iter()
                    .filter(|(own, own_real)| {
                        is_inside(&dir, own) || is_inside(&resolved, own_real)
                    })
                    .cloned()
                    .collect();
                let whole = own.iter().any(|(_, own)| is_inside(own, &resolved));
                (!whole).then_some(Root {
                    dir,
                    real: resolved,
                    own,
                    programs: false,
                })
            })
            .collect();
        if roots.is_empty() {
            return None;
        }
        Some(Self {
            folders: StateGuard {
                workdir,
                workbench: state.as_ref().and_then(|state| state.workbench.clone()),
                home: state.and_then(|state| state.home),
                game: Some(game),
                roots,
            },
        })
    }

    pub(crate) fn refusal(&self) -> String {
        format!(
            "the command could change files in the selected game's folder ({}), which is only read",
            self.folders.roots[0].dir.display()
        )
    }

    /// Whether a command could change the game's folder, as far as reading it shows.
    pub(crate) fn command_changes_game(&self, command: &str) -> bool {
        let command = state::without_file_contents(command);
        let mut variables = Variables::of(&command);
        variables
            .values
            .retain(|name, _| is_plainly_set(&command, name));
        let mut walk = self.walk(variables);
        walk.command(&command);
        walk.changes || (walk.touched && walk.doubt)
    }

    /// Whether the workbench helper, given these arguments by its own tool, could change
    /// the game's folder.
    pub(crate) fn helper_changes_game(&self, args: &[String]) -> bool {
        let args: Vec<Arg> = args
            .iter()
            .map(|text| Arg {
                raw: text.clone(),
                text: text.clone(),
                quoted: text.is_empty() || text.contains(char::is_whitespace),
                joined: false,
            })
            .collect();
        let mut walk = self.walk(Variables::of(""));
        walk.touched = args.iter().any(|arg| walk.names(arg));
        walk.helper(&args);
        walk.changes || (walk.touched && walk.doubt)
    }

    fn walk(&self, variables: Variables) -> Walk<'_> {
        Walk {
            folders: &self.folders,
            variables,
            base: Some(self.folders.workdir.clone()),
            left: Vec::new(),
            in_cmd: false,
            depth: 0,
            listed: false,
            touched: false,
            doubt: false,
            changes: false,
        }
    }
}

/// Whether a variable is set once, to a text and nothing more, so that its value is known.
fn is_plainly_set(command: &str, name: &str) -> bool {
    let set = regex(&format!(
        r#"(?i)\${}\s*[-+*/]?=\s*("[^"\r\n]*"|'[^'\r\n]*')?[ \t]*(.|$)"#,
        regex::escape(name)
    ));
    let mut found = set.captures_iter(command);
    let (Some(first), None) = (found.next(), found.next()) else {
        return false;
    };
    first.get(1).is_some()
        && first
            .get(2)
            .is_none_or(|next| matches!(next.as_str(), "" | "\r" | ";" | "&" | "|" | ")" | "}"))
}

/// One word of a part.
#[derive(Clone)]
struct Arg {
    /// As it was given.
    raw: String,
    /// With the variables that are known put in.
    text: String,
    quoted: bool,
    /// It follows a comma, and so belongs to the argument before it.
    joined: bool,
}

impl Arg {
    fn is_flag(&self) -> bool {
        !self.quoted && self.text.starts_with('-') && self.text.len() > 1
    }

    /// Whether it holds a variable whose value is not known.
    fn is_unknown(&self) -> bool {
        let text = self.text.to_lowercase();
        let text = ["$true", "$false", "$null"]
            .iter()
            .fold(text, |text, known| text.replace(known, ""));
        text.contains('$')
            || (!self.quoted && text.starts_with('@'))
            || (cfg!(windows) && CMD_VARIABLE.is_match(&text))
    }
}

/// A command with its arguments: what is between two of `;`, `|`, `&`, a new line, and the
/// brackets around it. A `( )` in it is a part of its own, and `$()` in its place.
#[derive(Default)]
struct Part {
    args: Vec<Arg>,
    /// What its redirects write to.
    into: Vec<Arg>,
    piped: bool,
    /// It comes after `&`, so its first word is a program even when quoted.
    called: bool,
}

/// Splits a command into parts, in the order they run.
struct Lexer {
    chars: Vec<char>,
    at: usize,
    parts: Vec<Part>,
    /// The .NET methods it calls.
    calls: Vec<Call>,
    /// It could not be read to the end.
    unclear: bool,
}

/// The part and the word being read.
#[derive(Default)]
struct Reading {
    part: Part,
    word: Option<(String, bool)>,
    into: bool,
    joined: bool,
}

impl Reading {
    fn text(&mut self) -> &mut String {
        &mut self.word.get_or_insert_with(Default::default).0
    }

    fn end_word(&mut self) {
        let Some((raw, quoted)) = self.word.take() else {
            return;
        };
        let arg = Arg {
            text: raw.clone(),
            raw,
            quoted,
            joined: std::mem::take(&mut self.joined),
        };
        if std::mem::take(&mut self.into) {
            self.part.into.push(arg);
        } else {
            self.part.args.push(arg);
        }
    }

    /// Ends the part. An empty one leaves what is known of the next as it is.
    fn end_part(&mut self, parts: &mut Vec<Part>) {
        self.end_word();
        self.into = false;
        self.joined = false;
        if !(self.part.args.is_empty() && self.part.into.is_empty()) {
            parts.push(std::mem::take(&mut self.part));
        }
    }
}

impl Lexer {
    fn read(command: &str) -> Self {
        let mut lexer = Self {
            chars: command.chars().collect(),
            at: 0,
            parts: Vec::new(),
            calls: Vec::new(),
            unclear: false,
        };
        lexer.run(None);
        lexer
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn take(&mut self, wanted: char) -> bool {
        let found = self.peek() == Some(wanted);
        self.at += usize::from(found);
        found
    }

    /// Reads up to `end`, the bracket that closes this one, or to the end of the command.
    fn run(&mut self, end: Option<char>) {
        let mut now = Reading::default();
        while let Some(c) = self.peek() {
            self.at += 1;
            match c {
                '\'' | '"' => self.quoted(c, &mut now),
                '`' if cfg!(windows) => {
                    // At the end of a line it joins the next one on.
                    self.take('\r');
                    match self.peek() {
                        Some('\n') => {
                            self.at += 1;
                            now.end_word();
                        }
                        Some(next) => {
                            self.at += 1;
                            now.text().push(next);
                        }
                        None => {}
                    }
                }
                '`' => self.unclear = true,
                '\\' if cfg!(not(windows)) => {
                    if let Some(next) = self.peek() {
                        self.at += 1;
                        if next != '\n' {
                            now.text().push(next);
                        }
                    }
                }
                '\n' | ';' => now.end_part(&mut self.parts),
                c if c.is_whitespace() => now.end_word(),
                '#' if now.word.is_none() => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                ',' => {
                    now.end_word();
                    now.joined = true;
                }
                '|' => {
                    now.end_part(&mut self.parts);
                    if !self.take('|') {
                        now.part.piped = true;
                    }
                }
                '&' if self.peek() == Some('>') => now.end_word(),
                '&' => {
                    now.end_part(&mut self.parts);
                    if !self.take('&') {
                        now.part.called = true;
                    }
                }
                '>' => {
                    // The number of the stream, as in `2>`.
                    let stream = |(word, quoted): &(String, bool)| {
                        !quoted && word.chars().all(|c| c.is_ascii_digit() || c == '*')
                    };
                    if now.word.as_ref().is_some_and(stream) {
                        now.word = None;
                    }
                    now.end_word();
                    self.take('>');
                    if self.take('&') {
                        self.at += 1;
                    } else {
                        now.into = true;
                    }
                }
                '<' => now.end_word(),
                '(' => {
                    let name = now
                        .word
                        .as_ref()
                        .map(|(word, _)| word)
                        .filter(|word| word.contains("::") || word.contains('.'))
                        .cloned();
                    let start = self.at;
                    self.run(Some(')'));
                    if let Some(name) = name {
                        // Without its `)` the command is unclear, and no call is safe then.
                        let end = self.at.saturating_sub(1).max(start);
                        let args = self.chars[start..end].iter().collect();
                        self.calls.push(Call { name, args });
                    }
                    now.text().push_str("$()");
                }
                '{' if now
                    .word
                    .as_ref()
                    .is_some_and(|(word, _)| word.ends_with('$')) =>
                {
                    let text = now.text();
                    text.push('{');
                    while let Some(c) = self.peek() {
                        self.at += 1;
                        text.push(c);
                        if c == '}' {
                            break;
                        }
                    }
                }
                '{' => {
                    now.end_word();
                    now.text().push_str("{}");
                    now.end_part(&mut self.parts);
                    self.run(Some('}'));
                }
                ')' | '}' => {
                    if end == Some(c) {
                        now.end_part(&mut self.parts);
                        return;
                    }
                    self.unclear = true;
                }
                c => now.text().push(c),
            }
        }
        now.end_part(&mut self.parts);
        self.unclear |= end.is_some();
    }

    /// Reads the rest of a quoted text into the word. A `$( )` in it runs, and is read as
    /// the code it is.
    fn quoted(&mut self, quote: char, now: &mut Reading) {
        // $x='a b': the text is the value, and no part of the name.
        let is_set = |(word, quoted): &(String, bool)| {
            !quoted && word.starts_with('$') && word.ends_with('=')
        };
        if now.word.as_ref().is_some_and(is_set) {
            now.end_word();
        }
        now.word.get_or_insert_with(|| (String::new(), true));
        let escape = if cfg!(windows) { '`' } else { '\\' };
        while let Some(c) = self.peek() {
            self.at += 1;
            if c == quote {
                return;
            }
            let text = now.text();
            if quote == '"' && c == escape {
                if let Some(next) = self.peek() {
                    self.at += 1;
                    text.push(next);
                }
            } else if quote == '"' && c == '$' && self.take('(') {
                self.run(Some(')'));
                now.text().push_str("$()");
            } else {
                self.unclear |= quote == '"' && c == '`';
                text.push(c);
            }
        }
        self.unclear = true;
    }
}

/// Goes through the parts of a command, from the folder each one runs in.
struct Walk<'a> {
    folders: &'a StateGuard,
    variables: Variables,
    /// None once the command changes to a folder that is not known.
    base: Option<PathBuf>,
    /// The folders `popd` goes back to.
    left: Vec<Option<PathBuf>>,
    in_cmd: bool,
    depth: usize,
    /// It lists everything below a folder that holds the game's.
    listed: bool,
    /// It names the game's folder, or runs something in it.
    touched: bool,
    /// Some of it is not known to leave alone what it is given.
    doubt: bool,
    /// It writes there, or deletes or moves a folder that holds it.
    changes: bool,
}

impl Walk<'_> {
    fn command(&mut self, command: &str) {
        let read = Lexer::read(command);
        self.doubt |= read.unclear || read.calls.iter().any(|call| !call.is_safe());
        for part in read.parts {
            self.part(part);
        }
    }

    fn at(&self) -> &Path {
        self.base.as_deref().unwrap_or(&self.folders.workdir)
    }

    fn is_here(&self) -> bool {
        self.base
            .as_ref()
            .is_some_and(|base| self.folders.protects(base))
    }

    /// The path a word stands for, or None when it is no path.
    fn path(&self, text: &str) -> Option<PathBuf> {
        let text = text.trim();
        // `Microsoft.PowerShell.Core\FileSystem::C:\x`
        let text = text.rsplit("::").next().unwrap_or(text);
        // The `?` of a verbatim path is no pattern.
        let text = text.strip_prefix(r"\\?\").unwrap_or(text);
        let no_path = text.is_empty()
            || text.len() > 1024
            || text.contains(['\n', '\0'])
            || text.contains("://");
        (!no_path).then(|| as_given(self.at(), &home(text)))
    }

    /// Whether the folder's full path is somewhere in `text`. One path and nothing else is
    /// judged as the path it is: `C:\My Game 2` is not in `C:\My Game`.
    fn spells_out(&self, text: &str) -> bool {
        let rest = text.get(3..).unwrap_or("");
        let alone = Path::new(text).is_absolute()
            && !rest.contains(['"', '\'', ';', '|', '<', '>', '(', ',', '=', ':', '\n'])
            && !rest.contains(" /");
        !alone && self.folders.spelled_out(text)
    }

    /// Whether a file written to `text` ends up in the game's folder.
    fn lands(&self, text: &str) -> bool {
        self.spells_out(text) || self.holds(text)
    }

    /// Whether `text`, which is a path and nothing else, is in the game's folder.
    fn holds(&self, text: &str) -> bool {
        self.path(text).is_some_and(|path| {
            if is_pattern(&path) {
                self.pattern(&path) == Some(true)
            } else {
                self.folders.protects(&path)
            }
        })
    }

    /// Whether `text` is the name of something in the game's folder. A plain word is one
    /// only when there is such a file.
    fn is_named(&self, text: &str) -> bool {
        let is_path = |path: PathBuf, split: bool| {
            if is_pattern(&path) {
                self.pattern(&path) == Some(true)
            } else {
                (split || path.symlink_metadata().is_ok()) && self.folders.protects(&path)
            }
        };
        spellings(text).into_iter().any(|text| {
            self.path(text)
                .is_some_and(|path| is_path(path, text.contains(['/', '\\'])))
        })
    }

    /// Whether an argument names something in the game's folder, code in quotes included.
    fn names(&self, arg: &Arg) -> bool {
        self.is_named(&arg.text)
            || self.spells_out(&arg.text)
            || arg.text.contains("MAKINGREST_GAME_DIR")
            || tokens(&arg.text).iter().any(|t| self.is_named(&t.text))
    }

    /// Whether `text` is a folder that holds the game's, or a pattern that takes it in.
    fn is_above(&self, text: &str) -> bool {
        self.path(text).is_some_and(|path| {
            if is_pattern(&path) {
                return self.pattern(&path) == Some(false);
            }
            let resolved = real(&path);
            self.folders
                .roots
                .iter()
                .any(|root| is_inside(&path, &root.dir) || is_inside(&resolved, &root.real))
        })
    }

    /// Whether a pattern matches files in the game's folder (true), or the folder itself or
    /// one that holds it (false).
    fn pattern(&self, path: &Path) -> Option<bool> {
        let fixed: PathBuf = path.components().take_while(|c| !is_wild(c)).collect();
        let rest: PathBuf = path.components().skip_while(|c| !is_wild(c)).collect();
        let resolved = real(&fixed).join(rest);
        for root in &self.folders.roots {
            if root
                .own
                .iter()
                .any(|(own, own_real)| is_inside(own, path) || (is_inside(own_real, &resolved)))
            {
                continue;
            }
            for (given, dir) in [(path, &root.dir), (&resolved, &root.real)] {
                let (given, dir) = (key(given), key(dir));
                if !given.iter().zip(&dir).all(|(p, d)| fits(p, d)) {
                    continue;
                }
                if given.len() <= dir.len() {
                    return Some(false);
                }
                // `**/*.rs` could match a file there and does not mean to.
                if given[dir.len() - 1] != "**" {
                    return Some(true);
                }
            }
        }
        None
    }

    fn writes_to(&mut self, arg: &Arg) {
        if self.lands(&arg.text) {
            self.changes = true;
        }
        // Where it goes from a folder that is not known is not known either.
        self.doubt |= arg.is_unknown() || self.base.is_none();
    }

    fn part(&mut self, part: Part) {
        let fill = |mut arg: Arg| {
            arg.text = self.folders.fill(&self.variables, &arg.raw);
            arg
        };
        let into: Vec<Arg> = part.into.into_iter().map(fill).collect();
        let mut args: Vec<Arg> = part.args.into_iter().map(fill).collect();
        for arg in &into {
            let to = arg.raw.to_lowercase();
            if !matches!(to.as_str(), "$null" | "/dev/null" | "nul") {
                self.writes_to(arg);
            }
        }
        self.touched |= self.is_here() || args.iter().any(|arg| self.names(arg));
        drop_lead(&mut args);
        let Some(first) = args.first() else {
            return;
        };
        let called = part.called || self.in_cmd;
        let raw = if first.quoted && first.raw.is_empty() {
            "''"
        } else {
            &first.raw
        };
        if raw == "{}" {
            return;
        }
        if raw == "." {
            self.doubt = true;
            return;
        }
        let value = if first.quoted {
            cfg!(windows)
        } else {
            is_value(raw) || raw.starts_with("!$()")
        };
        if value && !called {
            return;
        }
        let first = first.clone();
        let rest = &args[1..];
        self.program(&first, rest, part.piped);
    }

    fn program(&mut self, first: &Arg, rest: &[Arg], piped: bool) {
        let split = first.text.contains(['/', '\\']);
        let lower = first.text.to_lowercase();
        let file = lower.rsplit(['/', '\\']).next().unwrap_or("");
        let name = file.strip_suffix(".exe").unwrap_or(file);
        if name == "makingrest-wb" || first.raw.contains("MAKINGREST_WB") {
            self.helper(rest);
            return;
        }
        if first.is_unknown() {
            self.doubt = true;
            return;
        }
        // A program of the game's, by its path or, once there, by its name.
        let is_file = || self.path(&first.text).is_some_and(|path| path.is_file());
        if (split || (self.is_here() && is_file())) && self.lands(&first.text) {
            self.launch(&first.text, rest);
            return;
        }
        // Another program that only has the name of one that reads.
        let known = |names: &[&str]| {
            names.contains(&name) && (!split || file != name || lower.starts_with("microsoft."))
        };
        if known(CHANGE_FOLDER) {
            self.enter(name, rest);
        } else if known(&["popd", "pop-location"]) {
            self.base = self
                .left
                .pop()
                .unwrap_or_else(|| Some(self.folders.workdir.clone()));
        } else if known(READERS) || known(HARMLESS) {
            let folders: Vec<&Arg> = rest.iter().filter(|arg| !arg.is_flag()).collect();
            let above = folders.iter().any(|arg| self.is_above(&arg.text))
                || (folders.is_empty() && self.is_above("."));
            self.listed |= above && is_recursive(rest);
            self.doubt |= self.outputs(rest);
        } else if known(&["foreach-object", "%"]) {
            // Given a name in place of a block, it calls that method.
            self.doubt |= rest.iter().any(|arg| arg.raw != "{}" && !arg.is_flag());
        } else if known(STARTERS) {
            self.start(first, rest, piped);
        } else if known(&["cmd", "powershell", "pwsh"]) {
            self.nested(name, first, rest, piped);
        } else if known(COPIERS) {
            self.copy(name, rest, piped);
        } else if known(SINKS) {
            self.sink(name, rest);
        } else {
            self.other(name, rest, piped);
        }
    }

    /// Whether an option that says where output goes names the game's folder.
    fn outputs(&self, args: &[Arg]) -> bool {
        args.iter().enumerate().any(|(i, arg)| {
            let Some(found) = OUTPUT.captures(&arg.text) else {
                return false;
            };
            match found.get(1) {
                Some(value) => self.lands(value.as_str()),
                // `-log -windowed` gives it no value.
                None => args
                    .get(i + 1)
                    .is_some_and(|next| !next.is_flag() && self.lands(&next.text)),
            }
        })
    }

    /// Starting a program in the game's folder is what it is for, unless it takes the game
    /// away or is told to write there.
    fn launch(&mut self, program: &str, args: &[Arg]) {
        self.touched = true;
        let name = program.rsplit(['/', '\\']).next().unwrap_or("");
        self.doubt |= name.to_lowercase().starts_with("unins") || self.outputs(args);
    }

    /// The workbench helper. An argument that is not known to be only read may not name the
    /// game's folder, and neither may the spec of a build without `--out`, which writes
    /// beside it.
    fn helper(&mut self, args: &[Arg]) {
        let Some((family, args)) = args.split_first() else {
            return;
        };
        let family = family.text.to_lowercase();
        let mut args = args.iter();
        let mut option = "";
        let (mut spec, mut out, mut exe, mut folder) = (None, false, None, None);
        let mut passed: Vec<Arg> = Vec::new();
        while let Some(arg) = args.next() {
            let (name, value) = match arg.text.split_once('=') {
                Some((name, value)) if name.starts_with("--") => {
                    let value = Arg {
                        raw: value.to_string(),
                        text: value.to_string(),
                        ..arg.clone()
                    };
                    (name, value)
                }
                // The rest is for the program that is launched.
                _ if family == "launch" && arg.text == "--args" => {
                    passed.extend(args.cloned());
                    break;
                }
                None if arg.text.starts_with("--") => {
                    option = &arg.text;
                    continue;
                }
                _ => (option, arg.clone()),
            };
            option = "";
            match (family.as_str(), name) {
                ("launch", "--args") => passed.push(value),
                ("launch", "--exe") => exe = Some(value),
                ("launch", "--workdir") => folder = Some(value),
                ("build", "--spec") => spec = Some(value),
                // `dump <binary>`
                ("db", "--to") | ("dump", "") => {}
                (_, name) if HELPER_OUTPUTS.contains(&name) => {
                    out |= name == "--out";
                    self.changes |= self.holds(&value.text);
                    self.doubt |= value.is_unknown() || self.base.is_none();
                }
                (_, name) if INPUTS.contains(&name) || HELPER_INPUTS.contains(&name) => {}
                // A plain word is only sure to be a path where one is expected.
                _ => self.changes |= value.text.contains(['/', '\\']) && self.holds(&value.text),
            }
        }
        if let Some(spec) = spec.filter(|_| !out) {
            let dir = Path::new(&spec.text).parent().unwrap_or(Path::new(""));
            self.changes |= self.holds(&dir.join("build").to_string_lossy());
            self.doubt |= spec.is_unknown() || self.base.is_none();
        }
        if family == "launch" {
            self.child(exe.as_ref(), folder.as_ref(), &passed);
        }
    }

    /// A program the workbench helper launches, which runs in `folder` or else beside itself.
    /// One from the working directory, or the build when there is no `exe`, is the run's own
    /// and may be told where the game is, but not to write there. Any other is judged as if
    /// the command ran it.
    fn child(&mut self, exe: Option<&Arg>, folder: Option<&Arg>, args: &[Arg]) {
        let path = exe.and_then(|exe| self.path(&exe.text));
        if exe.is_some_and(Arg::is_unknown) {
            self.doubt = true;
            return;
        }
        if let Some(path) = path.as_ref().filter(|path| self.folders.protects(path)) {
            self.launch(&path.to_string_lossy(), args);
            return;
        }
        let into = match (folder, &path) {
            (Some(folder), _) if folder.is_unknown() => None,
            (Some(folder), _) => self.path(&folder.text),
            (None, Some(path)) => path.parent().map(Path::to_path_buf),
            (None, None) => self.base.clone(),
        };
        // A path meant from the folder the helper runs in counts too.
        let named = self.outputs(args);
        let before = std::mem::replace(&mut self.base, into);
        let shell = path
            .as_ref()
            .and_then(|path| path.file_stem())
            .is_some_and(|name| {
                ["cmd", "powershell", "pwsh"]
                    .iter()
                    .any(|shell| name.eq_ignore_ascii_case(shell))
            });
        match path {
            Some(path) if shell || !is_inside(&self.folders.workdir, &path) => {
                let text = path.to_string_lossy().into_owned();
                let program = Arg {
                    raw: text.clone(),
                    text,
                    quoted: true,
                    joined: false,
                };
                self.touched |= self.is_here() || args.iter().any(|arg| self.names(arg));
                self.program(&program, args, false);
            }
            _ => self.changes |= named || self.outputs(args),
        }
        self.base = before;
    }

    fn enter(&mut self, name: &str, args: &[Arg]) {
        let Some(to) = args
            .iter()
            .find(|arg| !arg.is_flag() && !arg.text.eq_ignore_ascii_case("/d"))
        else {
            return;
        };
        let lost = self.base.is_none() && !Path::new(&to.text).has_root();
        let next = if lost || to.is_unknown() {
            None
        } else {
            self.path(&to.text)
        };
        let before = std::mem::replace(&mut self.base, next);
        if name.starts_with("push") {
            self.left.push(before);
        }
        self.touched |= self.is_here();
    }

    fn start(&mut self, first: &Arg, args: &[Arg], piped: bool) {
        let given = Given::of(args, &["-filepath", "-path", "-literalpath"], &[]);
        let target = given
            .paths
            .iter()
            .chain(given.words.iter().flatten())
            // `start /wait x`
            .find(|arg| {
                !(arg.text.is_empty() || cfg!(windows) && !arg.quoted && arg.text.starts_with('/'))
            });
        let folder = args
            .iter()
            .position(|arg| arg.is_flag() && is_option(&arg.text, "-workingdirectory", 2))
            .and_then(|at| args.get(at + 1));
        if let Some(target) = target {
            let beside = folder.is_some_and(|folder| {
                self.path(&folder.text)
                    .map(|dir| as_given(&dir, &target.text))
                    .is_some_and(|path| path.is_file() && self.folders.protects(&path))
            });
            if beside || self.lands(&target.text) {
                let target = target.text.clone();
                self.launch(&target, args);
                return;
            }
        }
        self.other(&first.text.to_lowercase(), args, piped);
    }

    /// Reads the command another shell is given on its command line.
    fn nested(&mut self, name: &str, first: &Arg, args: &[Arg], piped: bool) {
        let is_cmd = name == "cmd";
        let code = args.iter().position(|arg| {
            let flag = arg.text.to_lowercase();
            if is_cmd {
                matches!(flag.as_str(), "/c" | "/k")
            } else {
                arg.is_flag() && is_option(&flag, "-command", 2)
            }
        });
        let Some(code) = code.filter(|_| self.depth < 4 && !piped) else {
            self.other(&first.text.to_lowercase(), args, piped);
            return;
        };
        let code = &args[code + 1..];
        if code.first().is_some_and(|arg| arg.raw == "{}") {
            return;
        }
        let text = match code {
            [only] => only.text.clone(),
            words => {
                let word = |arg: &Arg| {
                    // `C:\"My Game"\x` is not marked as quoted.
                    if arg.quoted || arg.text.contains(char::is_whitespace) {
                        format!("\"{}\"", arg.text)
                    } else {
                        arg.text.clone()
                    }
                };
                words.iter().map(word).collect::<Vec<_>>().join(" ")
            }
        };
        let base = self.base.clone();
        let in_cmd = std::mem::replace(&mut self.in_cmd, is_cmd);
        self.depth += 1;
        self.command(&text);
        self.depth -= 1;
        self.in_cmd = in_cmd;
        self.base = base;
    }

    /// Copying files out of the game's folder is fine when it is clear where they go.
    fn copy(&mut self, name: &str, args: &[Arg], piped: bool) {
        let slashes = matches!(name, "copy" | "xcopy" | "robocopy");
        let is_switch = |arg: &Arg| slashes && !arg.quoted && arg.text.starts_with('/');
        let has = |names: &[&str]| {
            args.iter()
                .any(|arg| names.contains(&arg.text.to_lowercase().as_str()))
        };
        let words: Vec<Arg> = args.iter().filter(|a| !is_switch(a)).cloned().collect();
        let given = Given::of(
            &words,
            &["-path", "-literalpath"],
            &["-destination", "--target-directory", "-t"],
        );
        let to: Option<&[Arg]> = if !given.to.is_empty() {
            Some(&given.to)
        } else if piped {
            None
        } else if name == "robocopy" || !given.paths.is_empty() {
            let at = usize::from(name == "robocopy");
            given.words.get(at).map(Vec::as_slice)
        } else if given.words.len() > 1 {
            given.words.last().map(Vec::as_slice)
        } else {
            None
        };
        match to {
            Some(to) => {
                for arg in to {
                    self.writes_to(arg);
                    self.changes |= has(&["/mir", "/purge"]) && self.is_above(&arg.text);
                }
            }
            // It goes to the folder the command runs in.
            None => self.doubt |= piped || self.is_here() || self.base.is_none(),
        }
        // Moving takes the files out, and a log may go anywhere.
        self.doubt |= has(&["/mov", "/move"])
            || args.iter().any(|arg| {
                is_switch(arg) && arg.text.split_once(':').is_some_and(|(_, v)| self.lands(v))
            });
    }

    /// Writing what was read to a file is fine when it is clear which file.
    fn sink(&mut self, name: &str, args: &[Arg]) {
        let given = Given::of(args, &["-path", "-literalpath", "-filepath"], &[]);
        let to: Vec<&Arg> = if !given.paths.is_empty() {
            given.paths.iter().collect()
        } else if matches!(name, "set-content" | "sc" | "add-content" | "ac") {
            given.words.first().into_iter().flatten().collect()
        } else {
            given.words.iter().flatten().collect()
        };
        // Without a path it writes to the files it is piped.
        self.doubt |= to.is_empty();
        for arg in to {
            self.writes_to(arg);
        }
    }

    /// Any other program: fine only when it has nothing to do with the game's folder.
    fn other(&mut self, name: &str, args: &[Arg], piped: bool) {
        let removes = REMOVERS.contains(&name);
        let moves = MOVERS.contains(&name);
        if removes && is_recursive(args) {
            self.changes |= args.iter().any(|arg| self.is_above(&arg.text));
        }
        if moves {
            let given = Given::of(args, &["-path", "-literalpath"], &["-destination"]);
            let from = given
                .paths
                .iter()
                .chain(given.words.first().into_iter().flatten());
            self.changes |= from.into_iter().any(|arg| self.is_above(&arg.text));
        }
        self.changes |= self.listed && piped && (removes || moves);
        if name == "git" {
            let words: Vec<String> = args.iter().map(|arg| arg.text.to_lowercase()).collect();
            self.changes |= self.folders.git_sweeps(self.at(), &words);
        }
        self.doubt |= piped
            || self.base.is_none()
            || self.is_here()
            || args.iter().any(|arg| arg.is_unknown() || self.names(arg));
    }
}

/// The arguments of a command that takes paths, told apart.
#[derive(Default)]
struct Given {
    /// Values of the options that name what it works on.
    paths: Vec<Arg>,
    /// Values of the options that name where it writes.
    to: Vec<Arg>,
    /// The arguments without an option, each with those joined to it by commas.
    words: Vec<Vec<Arg>>,
}

/// Options of the commands here that take a value which is not a path to judge.
const VALUED: &[&str] = &[
    "-filter",
    "-include",
    "-exclude",
    "-erroraction",
    "-ea",
    "-value",
    "-encoding",
    "-width",
    "-inputobject",
    "-variable",
    "-delimiter",
    "-argumentlist",
    "-args",
    "-workingdirectory",
    "-windowstyle",
    "-verb",
    "-redirectstandardoutput",
    "-redirectstandarderror",
    "-redirectstandardinput",
];

impl Given {
    fn of(args: &[Arg], paths: &[&str], to: &[&str]) -> Self {
        let mut given = Self::default();
        let mut args = args.iter().peekable();
        while let Some(arg) = args.next() {
            if !arg.is_flag() {
                match given.words.last_mut() {
                    Some(word) if arg.joined => word.push(arg.clone()),
                    _ => given.words.push(vec![arg.clone()]),
                }
                continue;
            }
            // `-Path:C:\x` and `--target-directory=x`
            let (flag, value) = match arg.text.split_once([':', '=']) {
                Some((flag, value)) => (flag, Some(value)),
                None => (arg.text.as_str(), None),
            };
            let is = |names: &[&str]| names.iter().any(|name| is_option(flag, name, 4));
            let into = if is(to) || (cfg!(windows) && !to.is_empty() && is_option(flag, to[0], 2)) {
                Some(&mut given.to)
            } else if is(paths) {
                Some(&mut given.paths)
            } else if is(VALUED) {
                None
            } else {
                continue;
            };
            let mut values: Vec<Arg> = Vec::new();
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                values.push(Arg {
                    text: value.to_string(),
                    ..arg.clone()
                });
            } else if let Some(next) = args.next() {
                values.push(next.clone());
            }
            while let Some(next) = args.next_if(|next| next.joined) {
                values.push(next.clone());
            }
            if let Some(into) = into {
                into.extend(values);
            }
        }
        given
    }
}

/// Whether `given` is the option `name`, cut short to no fewer than `least` characters, as
/// PowerShell allows.
fn is_option(given: &str, name: &str, least: usize) -> bool {
    let given = given.to_lowercase();
    given == name || (given.len() >= least && name.starts_with(&given))
}

fn is_recursive(args: &[Arg]) -> bool {
    args.iter().any(|arg| {
        let flag = arg.text.to_lowercase();
        flag == "/s"
            || (arg.is_flag()
                && (flag.starts_with("-r") || (flag.len() <= 4 && flag[1..].contains('r'))))
    })
}

fn is_wild(part: &std::path::Component) -> bool {
    part.as_os_str().to_string_lossy().contains(['*', '?'])
        && !matches!(part, std::path::Component::Prefix(_))
}

fn is_pattern(path: &Path) -> bool {
    path.components().any(|part| is_wild(&part))
}

/// The paths a word may hold: itself, and the value of the option it is.
fn spellings(text: &str) -> Vec<&str> {
    let mut out = vec![text];
    out.extend(text.match_indices('=').map(|(at, _)| &text[at + 1..]));
    if text.starts_with(['-', '/']) {
        out.extend(text.split_once(':').map(|(_, value)| value));
        if text.contains(['/', '\\']) {
            out.extend([2, 3].into_iter().filter_map(|at| text.get(at..)));
            out.extend(ATTACHED.find(text).map(|found| &text[found.start()..]));
        }
    }
    out
}

/// Takes off what comes before the command itself: keywords, and the variable its result is
/// put in.
fn drop_lead(args: &mut Vec<Arg>) {
    while let Some(first) = args.first_mut() {
        if first.quoted {
            return;
        }
        let raw = first.raw.to_lowercase();
        if KEYWORDS.contains(&raw.as_str()) {
            args.remove(0);
            continue;
        }
        let set = if cfg!(windows) || raw.starts_with('$') {
            ASSIGNED.find(&first.raw)
        } else {
            SH_ASSIGNED.find(&first.raw)
        };
        if let Some(set) = set {
            let value = first.raw[set.end()..].to_string();
            if value.is_empty() || cfg!(not(windows)) {
                args.remove(0);
                continue;
            }
            // `$x=Get-Content y`, whose value is the command.
            let at = first.text.find('=').map_or(0, |at| at + 1);
            first.text = first.text[at..].to_string();
            first.raw = value;
            continue;
        }
        if raw.starts_with(['$', '[']) {
            let is_sign = |arg: &Arg| {
                !arg.quoted && matches!(arg.raw.as_str(), "=" | "+=" | "-=" | "*=" | "/=")
            };
            if let Some(at) = args.iter().position(is_sign) {
                args.drain(..=at);
                continue;
            }
            // `$f in Get-ChildItem x`
            if args.get(1).is_some_and(|arg| arg.raw == "in") {
                args.drain(..2);
                continue;
            }
        }
        return;
    }
}

#[cfg(test)]
#[path = "game_tests.rs"]
mod tests;
