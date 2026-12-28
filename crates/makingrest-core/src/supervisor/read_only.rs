//! Deciding whether a shell command only reads.

use std::fs;
use std::io::Read;
use std::path::{Component, Path};

/// Programs and cmdlets that only read, list, or print.
const READ_ONLY_PROGRAMS: &[&str] = &[
    "get-content",
    "gc",
    "cat",
    "type",
    "more",
    "head",
    "tail",
    "less",
    "get-childitem",
    "gci",
    "ls",
    "dir",
    "tree",
    "select-string",
    "sls",
    "grep",
    "rg",
    "findstr",
    "ag",
    "test-path",
    "get-item",
    "gi",
    "get-itemproperty",
    "resolve-path",
    "split-path",
    "join-path",
    "get-filehash",
    "get-acl",
    "get-location",
    "pwd",
    "gl",
    "measure-object",
    "measure",
    "select-object",
    "select",
    "where-object",
    "where",
    "?",
    "sort-object",
    "sort",
    "group-object",
    "format-table",
    "ft",
    "format-list",
    "fl",
    "format-wide",
    "out-string",
    "convertto-json",
    "convertfrom-json",
    "get-unique",
    "uniq",
    "wc",
    "cut",
    "jq",
    "file",
    "stat",
    "du",
    "df",
    "echo",
    "write-output",
    "write-host",
    "printf",
    "set-location",
    "cd",
    "sl",
    "push-location",
    "pop-location",
    "get-process",
    "ps",
    "tasklist",
    "get-service",
    "get-command",
    "gcm",
    "where.exe",
    "which",
    "whoami",
    "hostname",
    "get-date",
    "date",
    "get-volume",
    "get-psdrive",
    "env",
    "printenv",
    "true",
    "nl",
    "od",
    "xxd",
    "hexdump",
    "strings",
    "sha256sum",
    "md5sum",
    "find",
    "out-null",
    "get-member",
    "gm",
    "compare-object",
    "diff",
    "cmp",
    "get-help",
    "get-alias",
    "get-variable",
    "get-module",
    "get-ciminstance",
    "get-computerinfo",
    "systeminfo",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "tr",
    "get-itemproperty",
    "get-childitem",
    "test-json",
    "select-xml",
    "rev",
    "column",
];

/// Git subcommands that only read.
const READ_ONLY_GIT: &[&str] = &[
    "status",
    "log",
    "diff",
    "show",
    "blame",
    "branch",
    "rev-parse",
    "ls-files",
    "grep",
    "describe",
    "remote",
    "shortlog",
    "cat-file",
    "ls-tree",
    "reflog",
];

/// Whether a shell command only reads: every statement and every stage of every pipeline,
/// and of every script block and subexpression inside them, starts with a reading
/// program, nothing is redirected into a file, and no .NET method is called. Quoted text is
/// data, except a `$( )` inside double quotes, which runs. Anything the check does not
/// know counts as a change, so a command that writes is never let through as a reader.
pub(crate) fn is_read_only_command(command: &str) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    let bare = outside_quotes(command);
    // A redirect into a file writes; into `$null`, `/dev/null`, `nul`, or another stream
    // it does not.
    let mut redirects = bare.to_ascii_lowercase();
    while redirects.contains("> ") {
        redirects = redirects.replace("> ", ">");
    }
    for harmless in [">&1", ">&2", ">$null", ">/dev/null", ">nul"] {
        redirects = redirects.replace(harmless, " ");
    }
    if redirects.contains('>') {
        return false;
    }
    // In sh a backtick runs a command; in PowerShell it only escapes the next character.
    if !cfg!(windows) && bare.contains('`') {
        return false;
    }
    // A method call can do anything: `$f.Delete()`, `[IO.File]::WriteAllText(...)`.
    if calls_a_method(&bare) {
        return false;
    }
    block_reads(&bare, 0)
}

/// The command with what is inside its quotes blanked out, since quoted text is data. A
/// `$( )` inside double quotes runs, so it is kept, whole.
fn outside_quotes(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        match quote {
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
            Some(q) if c == q => {
                quote = None;
                out.push(c);
            }
            Some('"') if c == '$' && chars.get(i + 1) == Some(&'(') => {
                // Close the string, copy the subexpression through its closing
                // parenthesis as code, and open the string again after it.
                out.push_str("\" ");
                let mut depth = 0;
                while i < chars.len() {
                    let d = chars[i];
                    out.push(d);
                    if d == '(' {
                        depth += 1;
                    } else if d == ')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                out.push_str(" \"");
            }
            Some(_) => out.push(' '),
        }
        i += 1;
    }
    out
}

/// Whether text calls a .NET method: `.Name(` or `::Name(`.
fn calls_a_method(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let start = if chars[i] == '.' {
            i + 1
        } else if chars[i] == ':' && chars.get(i + 1) == Some(&':') {
            i + 2
        } else {
            i += 1;
            continue;
        };
        let mut end = start;
        while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
            end += 1;
        }
        let named = end > start && !chars[start].is_ascii_digit();
        if named && chars.get(end) == Some(&'(') {
            return true;
        }
        i = end.max(i + 1);
    }
    false
}

/// The statements and pipeline stages of a piece of shell text, split only where the
/// split is its own: not inside quotes, brackets, braces, or parentheses.
fn split_stages(text: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        let ends = depth == 0
            && (c == ';' || c == '\n' || c == '|' || (c == '&' && chars.peek() == Some(&'&')));
        if ends {
            if matches!(c, '|' | '&') && chars.peek() == Some(&c) {
                chars.next();
            }
            stages.push(std::mem::take(&mut current));
        } else {
            current.push(c);
        }
    }
    stages.push(current);
    stages
}

/// The insides of the parentheses and braces at the top of a stage, which run as code of
/// their own. Square brackets are type names and indexes; groups inside them count.
fn code_groups(stage: &str) -> Vec<String> {
    let mut groups = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for c in stage.chars() {
        let inside = stack.iter().any(|b| *b != '[');
        if let Some(q) = quote {
            if inside {
                current.push(c);
            }
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | '{' | '[' => {
                if inside {
                    current.push(c);
                }
                stack.push(c);
                continue;
            }
            ')' | '}' | ']' => {
                let open = stack.pop();
                if stack.iter().any(|b| *b != '[') {
                    current.push(c);
                } else if matches!(open, Some('(' | '{')) {
                    groups.push(std::mem::take(&mut current));
                }
                continue;
            }
            _ => {}
        }
        if inside {
            current.push(c);
        }
    }
    groups
}

/// A stage with its parentheses, braces, and brackets, and what is inside them, removed.
fn without_groups(stage: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in stage.chars() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Strips `$name =` or `name =` from the front of a stage: an assignment, or a key in an
/// `@{key = value}` table. What is assigned is what runs.
fn after_assignment(stage: &str) -> &str {
    let text = stage.trim_start();
    let body = text.strip_prefix('$').unwrap_or(text);
    let name_len = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(body.len());
    if name_len == 0 {
        return text;
    }
    let rest = body[name_len..].trim_start();
    let rest = rest.strip_prefix(['+', '-', '*', '/']).unwrap_or(rest);
    match rest.strip_prefix('=') {
        Some(value) if !value.starts_with('=') => value,
        _ => text,
    }
}

/// Whether every stage of a piece of shell text only reads, looking inside the script
/// blocks and subexpressions it runs.
fn block_reads(text: &str, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let mut any = false;
    for stage in split_stages(text) {
        let stage = after_assignment(&stage).trim();
        if stage.is_empty() {
            continue;
        }
        any = true;
        // Every script block and subexpression in the stage runs, so each must read too.
        if !code_groups(stage)
            .iter()
            .all(|g| g.trim().is_empty() || block_reads(g, depth + 1))
        {
            return false;
        }
        // A value: a variable, a literal, a type, a table, or a subexpression.
        let first = stage.chars().next().unwrap_or(' ');
        if matches!(first, '$' | '[' | '@' | '"' | '\'' | '(' | '{') || first.is_ascii_digit() {
            continue;
        }
        let words: Vec<&str> = stage.split_whitespace().collect();
        let Some(first) = words.first() else {
            continue;
        };
        let program = first
            .trim_start_matches(['&', '.'])
            .trim_matches(['"', '\''])
            .to_ascii_lowercase();
        let program = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim_end_matches(".exe")
            .to_string();
        let reads = if program == "git" {
            words
                .iter()
                .skip(1)
                .find(|w| !w.starts_with('-'))
                .is_some_and(|sub| READ_ONLY_GIT.contains(&sub.to_ascii_lowercase().as_str()))
                // `git branch -d` and `git remote add` change things.
                && !words.iter().any(|w| {
                    matches!(*w, "-d" | "-D" | "-m" | "-M" | "add" | "remove" | "rm" | "set-url" | "--delete")
                })
        } else {
            READ_ONLY_PROGRAMS.contains(&program.as_str())
                // These run the block they are given, which was looked at above.
                || matches!(program.as_str(), "foreach-object" | "%" | "foreach")
        };
        if !reads || first.starts_with('&') {
            return false;
        }
        let flags: Vec<String> = words.iter().map(|w| w.to_ascii_lowercase()).collect();
        // `-exec`, `-ok`, `-delete`, and `-fprint` turn `find` into a writer.
        if program == "find"
            && flags.iter().any(|w| {
                matches!(
                    w.as_str(),
                    "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
                ) || w.starts_with("-fprint")
                    || w.starts_with("-fls")
            })
        {
            return false;
        }
        // `ForEach-Object Delete` calls a method on each object; only a script block,
        // which was looked at above, may follow.
        if matches!(program.as_str(), "foreach-object" | "%" | "foreach")
            && without_groups(stage)
                .split_whitespace()
                .skip(1)
                .any(|w| !w.starts_with('-'))
        {
            return false;
        }
    }
    any
}

/// Programs that run whatever they are given: shells, interpreters, launchers, and build
/// tools. A copy of one inside the project is still not a probe.
const WRAPPERS: &[&str] = &[
    "ash",
    "bash",
    "bun",
    "busybox",
    "bundle",
    "cargo",
    "cc",
    "cl",
    "clang",
    "clang++",
    "cmake",
    "cmd",
    "conda",
    "cscript",
    "csi",
    "dash",
    "deno",
    "dotnet",
    "env",
    "fish",
    "g++",
    "gcc",
    "git",
    "go",
    "gradle",
    "gsudo",
    "java",
    "javaw",
    "ksh",
    "link",
    "lua",
    "luajit",
    "make",
    "meson",
    "msbuild",
    "mshta",
    "nice",
    "ninja",
    "nmake",
    "node",
    "nohup",
    "npm",
    "npx",
    "perl",
    "php",
    "pip",
    "pnpm",
    "poetry",
    "powershell",
    "psexec",
    "pwsh",
    "py",
    "pypy",
    "pytest",
    "python",
    "pythonw",
    "regsvr",
    "ruby",
    "rundll",
    "rustc",
    "rustup",
    "setsid",
    "sh",
    "sudo",
    "tclsh",
    "time",
    "timeout",
    "ts-node",
    "tsx",
    "uv",
    "uvx",
    "wscript",
    "wsl",
    "xargs",
    "yarn",
    "zsh",
];

/// Words in an option's name that say its value is a file or folder to write.
const OUTPUT_WORDS: &[&str] = &[
    "append",
    "dest",
    "destination",
    "export",
    "exportto",
    "out",
    "outdir",
    "outfile",
    "outpath",
    "save",
    "saveas",
    "saveto",
    "tee",
    "write",
    "writefile",
    "writeto",
];

/// Whether a command is a declared read-only probe: `read_only` is true, and the command
/// is one executable that exists inside `workdir`, reached without links or `..`, followed
/// by literal arguments that name no recognizable output file. Otherwise the error says
/// which restriction failed.
///
/// `read_only` is the caller's declaration of intent, not proof. Only the shape of the
/// command is checked here. Nothing looks at what the executable does once it runs, so one
/// that writes files or changes a process on its own still passes.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the planner's shell does not offer the flag yet")
)]
pub(crate) fn check_declared_read_only(
    command: &str,
    workdir: &Path,
    read_only: Option<bool>,
) -> Result<(), &'static str> {
    if read_only != Some(true) {
        return Err("read_only was not set to true");
    }
    let mut command = command.trim_matches([' ', '\t']);
    // PowerShell runs a quoted path only after its call operator. In sh a leading `&` is
    // an error.
    let mut called = false;
    if cfg!(windows)
        && let Some(rest) = command.strip_prefix('&')
    {
        command = rest.trim_start_matches([' ', '\t']);
        called = true;
    }
    let words = literal_words(command)?;
    let Some((program, args)) = words.split_first() else {
        return Err("the command is empty");
    };
    if cfg!(windows) && program.quoted && !called {
        return Err("PowerShell runs a quoted program path only after the call operator `&`");
    }
    check_project_executable(&program.text, workdir)?;
    if args.iter().any(|arg| arg.text.starts_with('@')) {
        return Err("a response file hides the program's real arguments");
    }
    if args.iter().any(|arg| names_output_file(&arg.text)) {
        return Err("an argument names an output file");
    }
    Ok(())
}

/// One word of a command, with its quotes removed.
struct Word {
    text: String,
    /// The word began with a quote.
    quoted: bool,
}

/// The words of a single command in which the shell changes nothing. Anything it would
/// expand, escape, redirect, or chain is an error, and so is quoting that a program could
/// split differently from the shell.
fn literal_words(command: &str) -> Result<Vec<Word>, &'static str> {
    let mut words = Vec::new();
    let mut chars = command.chars().peekable();
    while let Some(&first) = chars.peek() {
        if matches!(first, ' ' | '\t') {
            chars.next();
            continue;
        }
        let mut word = Word {
            text: String::new(),
            quoted: matches!(first, '\'' | '"'),
        };
        let mut quote: Option<char> = None;
        while let Some(&c) = chars.peek() {
            if quote.is_none() && matches!(c, ' ' | '\t') {
                break;
            }
            chars.next();
            match c {
                '\n' | '\r' => return Err("a line break chains commands"),
                // PowerShell reads curly quotes as quotes.
                '\u{2018}'..='\u{201f}' => return Err("curly quotes are not literal text"),
                _ if c.is_control() && c != '\t' => {
                    return Err("a control character is not literal text");
                }
                _ => {}
            }
            match quote {
                Some(q) if c == q => {
                    if chars.peek().is_some_and(|n| !matches!(n, ' ' | '\t')) {
                        return Err("a closing quote must end its argument");
                    }
                    quote = None;
                }
                Some('"') if matches!(c, '$' | '`') => {
                    return Err("substitution is not allowed, even inside double quotes");
                }
                Some('"') if c == '\\' && !cfg!(windows) => {
                    return Err("a backslash inside double quotes is an escape, not literal text");
                }
                // Windows PowerShell passes these on unescaped, and the program then
                // splits its arguments there.
                Some(_) if c == '"' => return Err("a quoted argument holds a double quote"),
                Some(_) => word.text.push(c),
                None => match c {
                    '\'' | '"' => quote = Some(c),
                    '|' => return Err("a pipeline is not one executable"),
                    '<' | '>' => return Err("redirection is not allowed"),
                    ';' | '&' => return Err("chaining and background commands are not allowed"),
                    '$' | '`' | '(' | ')' | '{' | '}' | '@' => {
                        return Err("substitution is not allowed");
                    }
                    '*' | '?' | '[' | ']' | '~' | '#' | ',' => {
                        return Err("an unquoted special character is not literal text; quote it");
                    }
                    '\\' if !cfg!(windows) => {
                        return Err("an unquoted backslash is an escape, not literal text");
                    }
                    _ if c.is_whitespace() => {
                        return Err("unusual whitespace is not literal text");
                    }
                    _ => word.text.push(c),
                },
            }
        }
        if quote.is_some() {
            return Err("a quote is not closed");
        }
        // Windows PowerShell puts quotes around an argument with spaces, and a backslash
        // at its end escapes the closing one, which joins it to the next argument.
        if cfg!(windows) && word.text.contains([' ', '\t']) && word.text.ends_with('\\') {
            return Err("a quoted argument ends in a backslash");
        }
        if word.text == "--%" {
            return Err("`--%` stops PowerShell from parsing the arguments");
        }
        words.push(word);
    }
    Ok(words)
}

/// Whether `program` names an existing executable inside `workdir`, with no link on the way.
fn check_project_executable(program: &str, workdir: &Path) -> Result<(), &'static str> {
    let typed = Path::new(program);
    // A bare name is looked up on the PATH, not in the project.
    if !program.contains('/') && !(cfg!(windows) && program.contains('\\')) {
        return Err("the program must be a path inside the project, not a bare name");
    }
    if typed.components().any(|c| c == Component::ParentDir) {
        return Err("the program's path must not contain `..`");
    }
    // `C:tool.exe` and `\tool.exe` depend on the current drive.
    if typed.has_root() != typed.is_absolute()
        || (!typed.is_absolute() && matches!(typed.components().next(), Some(Component::Prefix(_))))
    {
        return Err("the program's path must be relative or fully absolute");
    }
    // `file:stream` names an alternate data stream.
    if cfg!(windows)
        && typed
            .components()
            .any(|c| matches!(c, Component::Normal(name) if name.to_string_lossy().contains(':')))
    {
        return Err("the program's path names a data stream");
    }
    let root = fs::canonicalize(workdir).map_err(|_| "the project folder was not found")?;
    let path = workdir.join(typed);
    let real = fs::canonicalize(&path).map_err(|_| "the program does not exist")?;
    let mut inside = false;
    for part in path.ancestors() {
        if part == workdir {
            inside = true;
            break;
        }
        if fs::symlink_metadata(part).map_or(true, |m| m.is_symlink()) {
            return Err("the program's path goes through a link");
        }
        if fs::canonicalize(part).is_ok_and(|p| p == root) {
            inside = true;
            break;
        }
    }
    if !inside || !real.starts_with(&root) {
        return Err("the program is outside the project");
    }
    if !real.is_file() {
        return Err("the program is not a file");
    }
    // The real name, since a short 8.3 name can hide what a file is.
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    // `python3.12` and `clang-18` are `python` and `clang`.
    let family = stem.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
    if WRAPPERS.contains(&family) {
        return Err("the program is a shell, interpreter, launcher, or build tool");
    }
    // The typed name too: without its extension PowerShell may pick a script beside it.
    if cfg!(windows) && !(name.ends_with(".exe") && program.to_ascii_lowercase().ends_with(".exe"))
    {
        return Err("the program must be an .exe file, not a script");
    }
    if !is_native_executable(&real) {
        return Err("the program is a script or not an executable");
    }
    Ok(())
}

/// Whether a file starts like a program of this system rather than a script: PE on
/// Windows, ELF or Mach-O elsewhere.
fn is_native_executable(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    if fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_err()
    {
        return false;
    }
    if cfg!(windows) {
        magic.starts_with(b"MZ")
    } else {
        matches!(
            magic,
            [0x7f, b'E', b'L', b'F'] | [0xcf, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe]
        )
    }
}

/// Whether an argument is an option that recognizably names a file to write: `-o`,
/// `-oresult.txt`, `--output`, `--save-to=x`, `/out:x`, `of=x`. A program can have others
/// this cannot know.
fn names_output_file(arg: &str) -> bool {
    let body = if arg.starts_with('-') {
        arg.trim_start_matches('-')
    } else if cfg!(windows) && arg.starts_with('/') {
        &arg[1..]
    } else if arg.contains('=') {
        arg
    } else {
        return false;
    };
    let name = body
        .split(['=', ':'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(
        name.as_str(),
        "o" | "of" | "log" | "logfile" | "log-file" | "log_file"
    ) {
        return true;
    }
    // A path joined to `-o`. `-offset` is another option.
    let joined = arg.starts_with('-')
        && !arg.starts_with("--")
        && body.starts_with(['o', 'O'])
        && !body.contains('=')
        && body.contains(['.', '/', '\\']);
    joined
        || name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word.starts_with("output") || OUTPUT_WORDS.contains(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGIC: &[u8] = if cfg!(windows) {
        b"MZ\x90\x00"
    } else {
        b"\x7fELF"
    };

    /// A project with probes in `tools`, and a program beside the project.
    fn project() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        fs::create_dir_all(root.join("tools/with space")).unwrap();
        for name in [
            "project/tools/matchscan.exe",
            "project/tools/with space/match scan.exe",
            "project/tools/python3.12.exe",
            "project/tools/cmd.exe",
            "project/tools/cargo.exe",
            "outside.exe",
        ] {
            fs::write(dir.path().join(name), MAGIC).unwrap();
        }
        for name in ["scan.ps1", "scan.cmd", "scan.py", "scan.sh", "fake.exe"] {
            fs::write(root.join("tools").join(name), "#!/bin/sh\necho hi\n").unwrap();
        }
        (dir, root)
    }

    fn check(command: &str, root: &Path) -> Result<(), &'static str> {
        check_declared_read_only(command, root, Some(true))
    }

    #[track_caller]
    fn refused(command: &str, root: &Path, why: &str) {
        let error = check(command, root).expect_err(command);
        assert!(error.contains(why), "{command}: {error}");
    }

    /// How this system's shell runs a quoted program path.
    fn quoted(path: &str) -> String {
        if cfg!(windows) {
            format!("& \"{path}\"")
        } else {
            format!("\"{path}\"")
        }
    }

    #[test]
    fn a_declared_project_executable_with_literal_arguments_passes() {
        let (_dir, root) = project();
        for command in [
            "tools/matchscan.exe",
            "./tools/matchscan.exe game.bin --limit 20",
            "tools/matchscan.exe 'dumps/a b.bin' \"48 8B ?? ?? | > ; &\"",
            "tools/matchscan.exe --name=\"a b\" -offset 0x10 --outline --log-level debug",
        ] {
            assert_eq!(check(command, &root), Ok(()), "{command}");
        }
        for path in [
            "tools/with space/match scan.exe".to_string(),
            root.join("tools/matchscan.exe")
                .display()
                .to_string()
                .replace('\\', "/"),
        ] {
            let command = format!("{} 'a b.bin'", quoted(&path));
            assert_eq!(check(&command, &root), Ok(()), "{command}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_and_the_call_operator_pass() {
        let (_dir, root) = project();
        for command in [
            r"tools\matchscan.exe",
            r"tools\matchscan.exe C:\dumps\game.bin 0x1000",
            r".\tools\matchscan.exe",
            r"& tools\matchscan.exe",
            r"& '.\tools\with space\match scan.exe' 'C:\my dumps\a.bin'",
        ] {
            assert_eq!(check(command, &root), Ok(()), "{command}");
        }
        refused(r#""tools\matchscan.exe""#, &root, "call operator");
        refused(r"tools\matchscan", &root, "does not exist");
        refused(r"tools\matchscan.exe 'a b\' 'c -o d'", &root, "backslash");
        refused(r"tools\matchscan.exe --% -x", &root, "--%");
        refused(r"tools\matchscan.exe:s.exe", &root, "data stream");
        refused(r"\tools\matchscan.exe", &root, "fully absolute");
        refused(r"C:tools\matchscan.exe", &root, "fully absolute");
        refused(r"tools\matchscan.exe /out:a.txt", &root, "output file");
    }

    #[test]
    fn the_flag_must_be_present_and_true() {
        let (_dir, root) = project();
        for flag in [None, Some(false)] {
            let error = check_declared_read_only("tools/matchscan.exe", &root, flag).unwrap_err();
            assert!(error.contains("read_only"), "{error}");
        }
        // The ordinary check is unchanged: it does not know the program.
        assert!(!is_read_only_command("tools/matchscan.exe"));
    }

    #[test]
    fn wrappers_and_scripts_are_refused() {
        let (_dir, root) = project();
        for command in [
            "tools/python3.12.exe scan",
            "tools/cmd.exe /c dir",
            "tools/cargo.exe build",
        ] {
            refused(command, &root, "interpreter");
        }
        for command in ["python tools/scan.py", "cargo build", "matchscan.exe"] {
            refused(command, &root, "bare name");
        }
        for script in ["scan.ps1", "scan.cmd", "scan.py", "scan.sh", "fake.exe"] {
            refused(&format!("tools/{script}"), &root, "script");
        }
    }

    #[test]
    fn shell_syntax_is_refused() {
        let (_dir, root) = project();
        for (rest, why) in [
            ("| sort", "pipeline"),
            ("|| echo", "pipeline"),
            ("> a.txt", "redirection"),
            ("2>&1", "redirection"),
            ("< a.txt", "redirection"),
            ("; echo", "chaining"),
            ("&& echo", "chaining"),
            ("&", "chaining"),
            ("\necho", "line break"),
            ("'a\nb'", "line break"),
            ("$x", "substitution"),
            ("$(echo)", "substitution"),
            ("(echo)", "substitution"),
            ("{ echo }", "substitution"),
            ("`echo`", "substitution"),
            ("@args", "substitution"),
            ("\"$(echo)\"", "substitution"),
            ("\"$x\"", "substitution"),
            ("*.bin", "special character"),
            ("a,b", "special character"),
            ("\u{201c}a\u{201d}", "curly quotes"),
            ("a\u{a0}b", "whitespace"),
            ("'a", "not closed"),
            ("'a''b'", "closing quote"),
            ("'a\" -o \"b'", "double quote"),
        ] {
            refused(&format!("tools/matchscan.exe {rest}"), &root, why);
        }
        refused("", &root, "empty");
    }

    #[test]
    fn output_file_arguments_are_refused() {
        let (_dir, root) = project();
        for arg in [
            "-o a.txt",
            "-oa.txt",
            "-out a.txt",
            "--output a.txt",
            "--output=a.txt",
            "\"--output=a b.txt\"",
            "'--output' a.txt",
            "--outputFile a.txt",
            "--out-dir a",
            "--save-to a.txt",
            "--write a.txt",
            "--export a.txt",
            "--log-file a.txt",
            "of=a.txt",
        ] {
            refused(&format!("tools/matchscan.exe {arg}"), &root, "output file");
        }
        refused("tools/matchscan.exe '@args.txt'", &root, "response file");
    }

    #[test]
    fn paths_that_are_missing_or_leave_the_project_are_refused() {
        let (dir, root) = project();
        refused("tools/missing.exe", &root, "does not exist");
        refused("../outside.exe", &root, "`..`");
        refused("tools/../tools/matchscan.exe", &root, "`..`");
        let outside = fs::canonicalize(dir.path()).unwrap().join("outside.exe");
        let outside = outside.display().to_string();
        let outside = outside.trim_start_matches(r"\\?\").replace('\\', "/");
        refused(&quoted(&outside), &root, "outside the project");
        fs::create_dir(root.join("tools/folder.exe")).unwrap();
        refused("tools/folder.exe", &root, "not a file");
    }

    #[test]
    fn paths_through_links_are_refused() {
        let (dir, root) = project();
        // One link leaves the project, one stays in it, and one leads back to its top.
        for (name, target) in [
            ("out", dir.path().to_path_buf()),
            ("in", root.join("tools")),
            ("top", root.clone()),
        ] {
            link_folder(&target, &root.join(name));
        }
        refused("out/outside.exe", &root, "link");
        refused("in/matchscan.exe", &root, "link");
        refused("top/tools/matchscan.exe", &root, "link");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                root.join("tools/matchscan.exe"),
                root.join("tools/linked.exe"),
            )
            .unwrap();
            refused("tools/linked.exe", &root, "link");
        }
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A junction, which needs no special right, unlike a symbolic link.
    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}
