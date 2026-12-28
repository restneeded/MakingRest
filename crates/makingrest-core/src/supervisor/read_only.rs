//! Deciding whether a shell command only reads.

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
