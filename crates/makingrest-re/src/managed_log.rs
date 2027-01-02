//! Managed exceptions and error stacks in the logs of Unity and .NET programs: whole groups
//! of type, message, inner exceptions and frames, with exact repeats counted, and the methods
//! of a recovered IL2CPP map that the frames name.
//!
//! A log never says which build wrote it, so a match is always `unverified_build`, even when
//! the game it names is on this machine: the game can have been updated since.

use crate::clip;
use crate::managed::plain;
use makingrest_dump::il2cpp::recovered::{AddressCheck, Link, MappedMethod, RecoveredMap};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Different groups kept of one log, the newest ones.
pub const MAX_GROUPS: usize = 8;
/// Frames kept of one group, over all its exceptions.
pub const MAX_FRAMES: usize = 64;
/// Exceptions kept of one chain.
const MAX_PARTS: usize = 8;
/// Text kept of the groups of one log.
const MAX_BYTES: usize = 48 * 1024;
const MESSAGE_CHARS: usize = 600;
const NAME_CHARS: usize = 300;
/// Lines a message can go on for before its first frame.
const MESSAGE_LINES: usize = 6;
/// Groups, and frames of each exception, in the short answer.
const SHOWN_GROUPS: usize = 3;
const SHOWN_FRAMES: usize = 8;
/// Methods named when several fit.
const SHOWN_METHODS: usize = 4;

/// The build status of everything that is matched by the names in a log.
pub const UNVERIFIED: &str = "unverified_build";

/// Namespaces of engines and libraries that many games have, which tell no game from another.
const COMMON: [&str; 10] = [
    "system.",
    "unityengine.",
    "unityeditor.",
    "unity.",
    "mono.",
    "microsoft.",
    "tmpro.",
    "newtonsoft.",
    "cysharp.",
    "dg.tweening.",
];

/// A frame as the log has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFrame {
    /// `Namespace.Type.Method`, with the log's spelling of nested and generic types.
    pub method: String,
    pub parameters: String,
    parameter_count: usize,
    /// The IL offset, such as `0x00012`. IL2CPP writes zero.
    pub il_offset: Option<String>,
    /// The source file and line, when the log has a real one.
    pub location: Option<String>,
}

impl LogFrame {
    /// `Game.Player.Hit(System.Single amount)`.
    pub fn label(&self) -> String {
        format!("{}({})", self.method, self.parameters)
    }

    fn size(&self) -> usize {
        self.method.len() + self.parameters.len() + self.location.as_ref().map_or(0, String::len)
    }
}

/// How an exception belongs to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// The first one of the log.
    First,
    /// The cause of an earlier one.
    Inner,
    /// Unity's `Rethrow as`: thrown because of the one before it.
    Rethrown,
}

/// One exception of a chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogException {
    /// None for an error stack without an exception, as of `Debug.LogError`.
    pub kind: Option<String>,
    pub message: String,
    pub relation: Relation,
    pub frames: Vec<LogFrame>,
    /// Frames the log has, of which `frames` can be only the first.
    pub frames_total: usize,
}

/// An exception with its inner ones, or an error stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionGroup {
    pub chain: Vec<LogException>,
    /// How often exactly this is in the part of the log that was read.
    pub count: usize,
    /// What was left out: `start`, `message`, `frames` or `exceptions`.
    pub truncated: Vec<&'static str>,
}

impl ExceptionGroup {
    pub fn frames(&self) -> impl Iterator<Item = &LogFrame> {
        self.chain.iter().flat_map(|part| &part.frames)
    }

    fn size(&self) -> usize {
        let text = |part: &LogException| {
            part.message.len()
                + part.kind.as_ref().map_or(0, String::len)
                + part.frames.iter().map(LogFrame::size).sum::<usize>()
        };
        self.chain.iter().map(text).sum()
    }
}

/// The managed stacks of one log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedLog {
    /// By last appearance, newest first.
    pub groups: Vec<ExceptionGroup>,
    /// Different groups that were found but not kept.
    pub omitted: usize,
    pub runtime: LogRuntime,
}

/// What a log says of the game that wrote it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogRuntime {
    /// The game's IL2CPP library, if the log names one place and it is there.
    pub library: Option<PathBuf>,
    /// The game runs on Mono, so no IL2CPP map is of it.
    pub mono: bool,
}

// ---- reading frames ------------------------------------------------------------------

/// The index after the bracket that closes the one `text` starts with.
fn closed(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// How many parameters a list such as `System.Int32 a, Pool<int, string> b` has.
fn count_parameters(list: &str) -> usize {
    if list.trim().is_empty() {
        return 0;
    }
    let mut depth = 0i32;
    let commas = list.chars().filter(|c| {
        match c {
            '<' | '[' | '(' => depth += 1,
            '>' | ']' | ')' => depth -= 1,
            _ => {}
        }
        depth == 0 && *c == ','
    });
    commas.count() + 1
}

/// Whether a text can be the full name of a method: with no spaces outside of type arguments.
fn is_method_name(name: &str) -> bool {
    let mut depth = 0i32;
    let fits = name.chars().all(|c| {
        match c {
            '<' | '[' => depth += 1,
            '>' | ']' => depth -= 1,
            _ => {}
        }
        c.is_alphanumeric() || "_.`+/<>[]|:-=$@".contains(c) || (depth > 0 && ", &*".contains(c))
    });
    fits && name.starts_with(|c: char| c.is_alphabetic() || "_<$@".contains(c))
}

/// Reads a frame in the form of .NET and Mono (`at A.B.C (int x) [0x0] in <..>:0`) or of
/// Unity (`A.B:C(int) (at Assets/B.cs:3)`). Java and JavaScript frames are none.
pub fn parse_frame(line: &str) -> Option<LogFrame> {
    let line = line.trim();
    let (text, marked) = match line.strip_prefix("at ") {
        Some(rest) => (rest.trim_start(), true),
        None => (line, false),
    };
    let text = match text.strip_prefix("(wrapper ") {
        Some(rest) => rest.split_once(')')?.1.trim_start(),
        None => text,
    };
    let open = text.find('(')?;
    let name = text[..open].trim_end();
    if !is_method_name(name) {
        return None;
    }
    let end = open + closed(&text[open..])?;
    let parameters = text[open + 1..end - 1].trim();
    // `Player.java:12`, `app.js:3:9`, and what stands there when that is not known.
    if parameters.contains(':')
        || ["Native Method", "Unknown Source", "native", "<anonymous>"].contains(&parameters)
    {
        return None;
    }
    let mut rest = text[end..].trim();
    let unity_place = rest
        .strip_prefix("(at ")
        .and_then(|place| place.strip_suffix(')'));
    let method = match name.rsplit_once(':') {
        // `::` is in the names that some patching tools make.
        Some((ty, member)) if !marked && !ty.ends_with(':') => {
            if !(rest.is_empty() || unity_place.is_some()) {
                return None;
            }
            format!("{ty}.{member}")
        }
        _ if marked || unity_place.is_some() => name.to_string(),
        _ => return None,
    };
    if !method.trim_start_matches('.').contains('.') {
        return None;
    }
    let mut il_offset = None;
    if let Some((offset, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        il_offset = Some(clip(offset, 20));
        rest = after.trim();
    }
    let place = unity_place.or_else(|| rest.strip_prefix("in "));
    let location = place
        .map(str::trim)
        .filter(|place| !place.starts_with('<'))
        .map(|place| clip(place, NAME_CHARS));
    Some(LogFrame {
        method: clip(&method, NAME_CHARS),
        parameters: clip(parameters, NAME_CHARS),
        parameter_count: count_parameters(parameters),
        il_offset,
        location,
    })
}

// ---- reading groups ------------------------------------------------------------------

/// The exception type and message in a line such as `[Error] System.X.YException: text`.
fn header(line: &str) -> Option<(String, String)> {
    let mut from = 0;
    let mut before = "";
    while let Some(skip) = line[from..].find(|c: char| !c.is_whitespace()) {
        let start = from + skip;
        let end = line[start..]
            .find(char::is_whitespace)
            .map_or(line.len(), |len| start + len);
        let word = &line[start..end];
        let name = word.trim_end_matches(':');
        let bare = name.split(['`', '[', '<']).next().unwrap_or(name);
        let typed = bare.ends_with("Exception")
            && bare.starts_with(|c: char| c.is_alphabetic() || c == '_')
            && is_method_name(name)
            && !name.contains(':');
        let lead = name == "Exception" && before.eq_ignore_ascii_case("unhandled");
        // .NET can write `System.X.YException (0x80004005): text`.
        let after = line[end..].trim_start();
        if typed && !lead && (word.ends_with(':') || after.is_empty() || after.starts_with("(0x")) {
            return Some((name.to_string(), after.to_string()));
        }
        before = word;
        from = end;
    }
    None
}

/// A group while it is read, whole.
struct Open {
    parts: Vec<Part>,
    /// The part that the next frame is of.
    current: usize,
    cut_start: bool,
    message_lines: usize,
}

struct Part {
    kind: Option<String>,
    message: String,
    relation: Relation,
    /// The part it is the cause of.
    parent: usize,
    frames: Vec<LogFrame>,
}

impl Open {
    fn new(kind: Option<String>, text: &str) -> Self {
        let mut open = Self {
            parts: Vec::new(),
            current: 0,
            cut_start: false,
            message_lines: 1,
        };
        open.add(kind, Relation::First);
        open.say(text);
        open
    }

    fn add(&mut self, kind: Option<String>, relation: Relation) {
        self.parts.push(Part {
            kind,
            message: String::new(),
            relation,
            parent: self.current,
            frames: Vec::new(),
        });
        self.current = self.parts.len() - 1;
        self.message_lines = 1;
    }

    /// Adds to the message of the current part, starting a new one at each `--->`.
    fn say(&mut self, text: &str) {
        let mut rest = text;
        let mut searched = 0;
        while let Some(at) = rest[searched..].find("---> ").map(|at| at + searched) {
            let inner = rest[at + 5..].trim_start();
            // `(Inner Exception #0) ` is before each one of an AggregateException.
            let inner = match inner.strip_prefix("(Inner Exception #") {
                Some(numbered) => numbered.split_once(')').map_or(inner, |(_, text)| text),
                None => inner,
            };
            match header(inner) {
                Some((kind, _)) => {
                    self.append(&rest[..at]);
                    self.add(Some(kind.clone()), Relation::Inner);
                    let named = inner.find(&kind).map_or(0, |at| at + kind.len());
                    rest = inner[named..].trim_start_matches(':');
                    searched = 0;
                }
                None => searched = at + 5,
            }
        }
        self.append(rest);
    }

    fn append(&mut self, text: &str) {
        let text = text.trim();
        let message = &mut self.parts[self.current].message;
        if !text.is_empty() {
            if !message.is_empty() {
                message.push('\n');
            }
            message.push_str(text);
        }
    }

    fn has_frames(&self) -> bool {
        self.parts.iter().any(|part| !part.frames.is_empty())
    }

    /// Whether this is a managed stack for certain.
    fn is_managed(&self) -> bool {
        if self.parts.iter().any(|part| part.kind.is_some()) {
            return self.has_frames();
        }
        let mut frames = self.parts.iter().flat_map(|part| &part.frames);
        frames.any(|frame| {
            frame.il_offset.is_some()
                || (frame.method.starts_with("UnityEngine.Debug.Log")
                    && ["Error", "Exception", "Assertion"]
                        .iter()
                        .any(|what| frame.method.contains(what)))
        })
    }

    /// Takes a line that is no frame. False when the group ended before it.
    fn take(&mut self, line: &str) -> bool {
        if line.starts_with("--- End of inner exception") {
            self.current = self.parts[self.current].parent;
            return true;
        }
        if line.starts_with("--- End of stack trace") || line == "<---" {
            return true;
        }
        if line.starts_with("---> ") {
            self.say(line);
            return true;
        }
        if let Some((kind, text)) = line.strip_prefix("Rethrow as ").and_then(header) {
            self.add(Some(kind), Relation::Rethrown);
            self.say(&text);
            return true;
        }
        // A message can have several lines.
        let more = self.parts[self.current].frames.is_empty()
            && self.parts.last().is_some_and(|last| last.frames.is_empty())
            && self.message_lines < MESSAGE_LINES
            && header(line).is_none();
        if more {
            self.message_lines += 1;
            self.say(line);
        }
        more
    }

    fn same(&self, other: &Self) -> bool {
        self.parts.len() == other.parts.len()
            && self.parts.iter().zip(&other.parts).all(|(a, b)| {
                (&a.kind, &a.message, a.relation, a.parent, &a.frames)
                    == (&b.kind, &b.message, b.relation, b.parent, &b.frames)
            })
    }

    fn bounded(self, count: usize) -> ExceptionGroup {
        let mut truncated = Vec::new();
        let mut note = |what: &'static str| {
            if !truncated.contains(&what) {
                truncated.push(what);
            }
        };
        if self.cut_start {
            note("start");
        }
        if self.parts.len() > MAX_PARTS {
            note("exceptions");
        }
        let mut room = MAX_FRAMES;
        let mut chain = Vec::new();
        for mut part in self.parts.into_iter().take(MAX_PARTS) {
            let frames_total = part.frames.len();
            if frames_total > room {
                note("frames");
                part.frames.truncate(room);
            }
            room -= part.frames.len();
            let message = clip(&part.message, MESSAGE_CHARS);
            if message != part.message {
                note("message");
            }
            chain.push(LogException {
                kind: part.kind.map(|kind| clip(&kind, NAME_CHARS)),
                message,
                relation: part.relation,
                frames: part.frames,
                frames_total,
            });
        }
        ExceptionGroup {
            chain,
            count,
            truncated,
        }
    }
}

/// The exception groups of a log, newest first, and how many more there are. With `cut` the
/// text starts somewhere inside the log.
pub fn groups(text: &str, cut: bool) -> (Vec<ExceptionGroup>, usize) {
    let mut found: Vec<(Open, usize)> = Vec::new();
    let mut close = |open: &mut Option<Open>| {
        let Some(group) = open.take().filter(Open::is_managed) else {
            return;
        };
        match found.iter().position(|(other, _)| other.same(&group)) {
            // Moved to the end, which is the newest.
            Some(at) => {
                let (group, count) = found.remove(at);
                found.push((group, count + 1));
            }
            None => found.push((group, 1)),
        }
    };
    let mut open: Option<Open> = None;
    let mut before = "";
    let mut at_start = cut;
    // The first line of a cut text is usually only the end of one.
    for line in text.lines().skip(usize::from(cut)) {
        let line = line.trim();
        if line.is_empty() {
            close(&mut open);
            before = "";
            continue;
        }
        if let Some(frame) = parse_frame(line) {
            let group = open.get_or_insert_with(|| {
                let mut group = Open::new(None, before);
                group.cut_start = at_start;
                group
            });
            let current = group.current;
            group.parts[current].frames.push(frame);
            continue;
        }
        if open.as_mut().is_some_and(|group| group.take(line)) {
            continue;
        }
        close(&mut open);
        at_start = false;
        open = header(line).map(|(kind, text)| Open::new(Some(kind), &text));
        before = line;
    }
    close(&mut open);

    let total = found.len();
    let mut room = MAX_BYTES;
    let mut kept = Vec::new();
    for (group, count) in found.into_iter().rev().take(MAX_GROUPS) {
        let group = group.bounded(count);
        // The newest one is kept whatever its size, which its own limits bound.
        if group.size() > room && !kept.is_empty() {
            break;
        }
        room = room.saturating_sub(group.size());
        kept.push(group);
    }
    let omitted = total - kept.len();
    (kept, omitted)
}

/// What the start and end of a log say of the game. Only local drives are looked at.
pub fn runtime(texts: &[&str]) -> LogRuntime {
    let mut mono = false;
    let mut libraries: Vec<PathBuf> = Vec::new();
    for line in texts.iter().flat_map(|text| text.lines()) {
        mono |= line.starts_with("Mono path[");
        let lower = line.to_ascii_lowercase();
        let end = if line.contains("Loading player data from ") {
            lower.find("_data/").or_else(|| lower.find("_data\\"))
        } else {
            lower
                .find("\\gameassembly.dll")
                .or_else(|| lower.find("/gameassembly.dll"))
                .map(|at| at + 1)
        };
        let Some(path) = end.and_then(|end| line.get(..end)) else {
            continue;
        };
        let drive = path.as_bytes().windows(3).position(|w| {
            w[0].is_ascii_alphabetic() && w[1] == b':' && (w[2] == b'\\' || w[2] == b'/')
        });
        let Some(folder) = drive
            .map(|at| &path[at..])
            .and_then(|path| Some(&path[..path.rfind(['\\', '/'])?]))
        else {
            continue;
        };
        let library = Path::new(&folder.replace('/', "\\")).join(crate::recovered::LIBRARY);
        let known = libraries
            .iter()
            .any(|other| other.as_os_str().eq_ignore_ascii_case(library.as_os_str()));
        if !known && libraries.len() < 4 && library.is_file() {
            libraries.push(library);
        }
    }
    LogRuntime {
        library: (libraries.len() == 1).then(|| libraries.remove(0)),
        mono,
    }
}

// ---- naming frames -------------------------------------------------------------------

/// A name without the `[T]` that Mono writes for type arguments.
fn without_arguments(name: &str) -> String {
    let mut depth = 0usize;
    name.chars()
        .filter(|c| match c {
            '[' => {
                depth += 1;
                false
            }
            ']' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

/// The method of the source that a compiler-made one is from: `Game.Player.Respawn` and
/// `coroutine or async` for `Game.Player+<Respawn>d__5.MoveNext`.
pub fn source_method(method: &str) -> Option<(String, &'static str)> {
    let name = without_arguments(method).replace(['+', '/'], ".");
    // The innermost one: a lambda can be in a class made for its variables.
    for (at, _) in name.rmatch_indices('<') {
        let Some((inside, after)) = name[at + 1..].split_once('>') else {
            continue;
        };
        if inside.is_empty() || !(at == 0 || name[..at].ends_with('.')) {
            continue;
        }
        let what = match after {
            a if a.starts_with("d__") => "coroutine or async",
            a if a.starts_with("b__") => "lambda",
            a if a.starts_with("g__") => "local function",
            _ => continue,
        };
        // The classes in between are compiler-made too.
        let outer = name[..at].split(".<").next().unwrap_or_default();
        let outer = outer.trim_end_matches('.');
        let separator = if outer.is_empty() { "" } else { "." };
        return Some((format!("{outer}{separator}{inside}"), what));
    }
    None
}

/// What a map has for the name of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    One(Box<MappedMethod>),
    /// Several can be meant, and nothing here says which.
    Ambiguous {
        reason: &'static str,
        methods: Vec<MappedMethod>,
        total: usize,
    },
    Unmatched {
        status: &'static str,
        reason: &'static str,
    },
}

fn confirmed_rva(method: &MappedMethod) -> Option<u64> {
    let confirmed = matches!(
        method.link,
        Link::Joined {
            address: AddressCheck::Confirmed,
            ..
        }
    );
    method.native_rva.filter(|_| confirmed)
}

fn method_json(method: &MappedMethod) -> Value {
    let mut out = json!({
        "method": format!("{}.{}", method.class, method.name),
        "signature": method.signature,
        "assembly": method.assembly,
    });
    if let Some(token) = method.original_token {
        out["token"] = json!(format!("{token:#010x}"));
    }
    if let Some(rva) = confirmed_rva(method) {
        out["rva"] = json!(format!("{rva:#x}"));
    }
    out
}

impl Match {
    fn to_json(&self) -> Value {
        match self {
            Self::One(method) => {
                let mut out = method_json(method);
                out["status"] = json!(UNVERIFIED);
                out["ambiguous"] = json!(false);
                out
            }
            Self::Ambiguous {
                reason,
                methods,
                total,
            } => json!({
                "status": UNVERIFIED,
                "ambiguous": true,
                "reason": reason,
                "candidates_total": total,
                "candidates": methods.iter().map(method_json).collect::<Vec<_>>(),
            }),
            Self::Unmatched { status, reason } => json!({"status": status, "reason": reason}),
        }
    }

    /// What follows a frame in the short answer.
    fn note(&self) -> String {
        match self {
            Self::One(method) => match confirmed_rva(method) {
                Some(rva) => format!(" => rva {rva:#x} ({UNVERIFIED})"),
                None => format!(" => in the map, no certain address ({UNVERIFIED})"),
            },
            Self::Ambiguous { total, .. } => format!(" => ambiguous({total}) ({UNVERIFIED})"),
            Self::Unmatched { .. } => String::new(),
        }
    }
}

/// The methods of one map that the frames of a log name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSymbols {
    pub map: PathBuf,
    /// `local_library` when the map is of the library where the log says the game is, or
    /// `only_fitting_map` when only the names speak for it.
    pub basis: &'static str,
    /// By `LogFrame::method` and the number of parameters.
    matches: HashMap<(String, usize), Match>,
}

impl LogSymbols {
    pub fn of(&self, frame: &LogFrame) -> Option<&Match> {
        self.matches
            .get(&(frame.method.clone(), frame.parameter_count))
    }

    fn to_json(&self) -> Value {
        let reason = match self.basis {
            "local_library" => {
                "the map is for the GameAssembly.dll where this log says the game is, but a log does not record the build, and the game can have changed since"
            }
            _ => "matched by name only: this is the only map that has the log's methods",
        };
        json!({
            "used": true,
            "status": UNVERIFIED,
            "basis": self.basis,
            "map": self.map,
            "reason": reason,
        })
    }
}

/// Looks up the full names of frames in a map. Every name in a log is full, so the end of a
/// longer one never counts.
pub(crate) fn match_frames(
    map: &RecoveredMap,
    path: PathBuf,
    basis: &'static str,
    frames: &[&LogFrame],
) -> LogSymbols {
    let mut wanted: HashMap<String, Vec<&MappedMethod>> = frames
        .iter()
        .map(|frame| (plain(&without_arguments(&frame.method)), Vec::new()))
        .collect();
    for method in &map.methods {
        // An explicit implementation has dots in its own name, so only the whole is compared.
        let name = plain(&format!("{}.{}", method.class, method.name));
        if let Some(found) = wanted.get_mut(&name) {
            found.push(method);
        }
    }
    let starts: HashSet<u64> = wanted
        .values()
        .flatten()
        .filter_map(|method| confirmed_rva(method))
        .collect();
    let mut sharing: HashMap<u64, Vec<&MappedMethod>> = HashMap::new();
    for method in &map.methods {
        if let Some(rva) = confirmed_rva(method).filter(|rva| starts.contains(rva)) {
            sharing.entry(rva).or_default().push(method);
        }
    }
    let several = |reason: &'static str, methods: &[&MappedMethod]| Match::Ambiguous {
        reason,
        total: methods.len(),
        methods: methods
            .iter()
            .take(SHOWN_METHODS)
            .map(|method| (*method).clone())
            .collect(),
    };
    let mut matches = HashMap::new();
    for frame in frames {
        let name = without_arguments(&frame.method);
        let mut found = wanted.get(&plain(&name)).cloned().unwrap_or_default();
        // Names that differ only in case are different methods.
        if found.iter().any(|method| name.ends_with(&method.name)) {
            found.retain(|method| name.ends_with(&method.name));
        }
        let result = match found[..] {
            [] => Match::Unmatched {
                status: "unmatched",
                reason: "the map has no method with this full name",
            },
            [one] => {
                let count = one
                    .signature
                    .find('(')
                    .and_then(|at| one.signature[at + 1..].strip_suffix(')'))
                    .map(count_parameters);
                let shared = confirmed_rva(one).and_then(|rva| sharing.get(&rva));
                if count.is_some_and(|count| count != frame.parameter_count) {
                    Match::Unmatched {
                        status: "signature_mismatch",
                        reason: "the map has this method only with another number of parameters",
                    }
                } else if let Some(shared) = shared.filter(|methods| methods.len() > 1) {
                    // IL2CPP finds the name from the address, so it can be any of them.
                    several("shared_code", shared)
                } else {
                    Match::One(Box::new(one.clone()))
                }
            }
            _ => several("overloads", &found),
        };
        matches.insert((frame.method.clone(), frame.parameter_count), result);
    }
    LogSymbols {
        map: path,
        basis,
        matches,
    }
}

/// Whether a map has most of the methods in a log that are of the game itself.
pub(crate) fn fits(symbols: &LogSymbols, frames: &[&LogFrame]) -> bool {
    let own: HashSet<(&str, usize)> = frames
        .iter()
        .filter(|frame| {
            let name = frame.method.to_ascii_lowercase();
            !COMMON.iter().any(|common| name.starts_with(common))
        })
        .map(|frame| (frame.method.as_str(), frame.parameter_count))
        .collect();
    let has = own
        .iter()
        .filter(|(method, count)| {
            let found = symbols.matches.get(&(method.to_string(), *count));
            matches!(found, Some(Match::One(_) | Match::Ambiguous { .. }))
        })
        .count();
    has > 0 && has * 2 >= own.len()
}

// ---- answers -------------------------------------------------------------------------

/// The result of looking for a map, as the router has it.
pub(crate) type Resolution = Result<LogSymbols, crate::symbols::Native>;

pub(crate) fn status_json(resolution: &Resolution) -> Value {
    match resolution {
        Ok(symbols) => symbols.to_json(),
        Err(why) => json!({"used": false, "status": why.status, "reason": why.reason}),
    }
}

fn group_json(group: &ExceptionGroup, part: impl Fn(&LogException) -> Value) -> Value {
    let mut out = json!({
        "count": group.count,
        "chain": group.chain.iter().map(part).collect::<Vec<_>>(),
    });
    if !group.truncated.is_empty() {
        out["truncated"] = json!(group.truncated);
    }
    out
}

fn part_json(part: &LogException) -> Value {
    let mut out = json!({"message": part.message});
    match &part.kind {
        Some(kind) => out["type"] = json!(kind),
        None => out["error_log"] = json!(true),
    }
    match part.relation {
        Relation::First => {}
        Relation::Inner => out["relation"] = json!("inner"),
        Relation::Rethrown => out["relation"] = json!("rethrown_as"),
    }
    out
}

/// The newest groups with the first frames of each, for the answer itself.
pub(crate) fn short_json(log: &ManagedLog, resolution: &Resolution) -> Value {
    let symbols = resolution.as_ref().ok();
    let part = |part: &LogException| {
        let mut out = part_json(part);
        out["message"] = json!(clip(&part.message, 200));
        let shown = part.frames.iter().take(SHOWN_FRAMES).map(|frame| {
            let note = symbols
                .and_then(|symbols| symbols.of(frame))
                .map(Match::note);
            let label = clip(&frame.label(), 160);
            format!("{label}{}", note.unwrap_or_default())
        });
        out["frames"] = json!(shown.collect::<Vec<_>>());
        if part.frames_total > SHOWN_FRAMES {
            out["more_frames"] = json!(part.frames_total - part.frames.len().min(SHOWN_FRAMES));
        }
        out
    };
    let shown = log.groups.iter().take(SHOWN_GROUPS);
    json!(
        shown
            .map(|group| group_json(group, part))
            .collect::<Vec<_>>()
    )
}

/// Every group that was kept, with parsed frames.
pub(crate) fn full_json(log: &ManagedLog, resolution: &Resolution) -> Value {
    let part = |part: &LogException| {
        let mut out = part_json(part);
        out["frames_total"] = json!(part.frames_total);
        let frames = part.frames.iter().map(|frame| {
            let mut row = json!({"method": frame.method, "parameters": frame.parameters});
            if let Some(offset) = &frame.il_offset {
                row["il_offset"] = json!(offset);
            }
            if let Some(location) = &frame.location {
                row["location"] = json!(location);
            }
            if let Some((method, what)) = source_method(&frame.method) {
                row["source_method"] = json!(method);
                row["generated"] = json!(what);
            }
            row["resolution"] = match resolution {
                Ok(symbols) => symbols.of(frame).map(Match::to_json).unwrap_or_default(),
                Err(why) => json!({"status": why.status}),
            };
            row
        });
        out["frames"] = json!(frames.collect::<Vec<_>>());
        out
    };
    let groups = log.groups.iter().map(|group| group_json(group, part));
    json!(groups.collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovered::tests::Game;
    use crate::{ReConfig, ReToolkit};
    use std::sync::Arc;

    const NULL: &str = "NullReferenceException: Object reference not set to an instance of an object.\n  at Game.Entity.Hit (System.Single amount) [0x00000] in <00000000000000000000000000000000>:0 \n  at UnityEngine.Events.UnityAction.Invoke () [0x00000] in <00000000000000000000000000000000>:0 \n";

    fn one(text: &str) -> ExceptionGroup {
        let (mut groups, omitted) = groups(text, false);
        assert_eq!((groups.len(), omitted), (1, 0), "{groups:#?}");
        groups.remove(0)
    }

    fn methods(part: &LogException) -> Vec<&str> {
        part.frames.iter().map(|f| f.method.as_str()).collect()
    }

    #[test]
    fn frames_of_every_runtime_are_read() {
        for (line, label, location) in [
            (
                "  at Game.Player.Hit (System.Single amount, Game.Player+Stats by) [0x00012] in <0a1b>:0 ",
                "Game.Player.Hit(System.Single amount, Game.Player+Stats by)",
                None,
            ),
            (
                "   at Tool.Program.Run(String name) in C:\\src\\Program.cs:line 12",
                "Tool.Program.Run(String name)",
                Some("C:\\src\\Program.cs:line 12"),
            ),
            ("at Game.Player..ctor ()", "Game.Player..ctor()", None),
            (
                "at (wrapper managed-to-native) UnityEngine.Object.Destroy(UnityEngine.Object,single)",
                "UnityEngine.Object.Destroy(UnityEngine.Object,single)",
                None,
            ),
            (
                "Game.Player:Update() (at Assets/Scripts/Player.cs:12)",
                "Game.Player.Update()",
                Some("Assets/Scripts/Player.cs:12"),
            ),
            (
                "Game.Player.Update () (at Assets/Scripts/Player.cs:12)",
                "Game.Player.Update()",
                Some("Assets/Scripts/Player.cs:12"),
            ),
            (
                "at Game.Pool`2[TKey,TValue].Get[T] (System.Collections.Generic.Dictionary`2[TKey,TValue] all) [0x0] in <0>:0",
                "Game.Pool`2[TKey,TValue].Get[T](System.Collections.Generic.Dictionary`2[TKey,TValue] all)",
                None,
            ),
        ] {
            let frame = parse_frame(line).unwrap_or_else(|| panic!("{line}"));
            assert_eq!(frame.label(), label);
            assert_eq!(frame.location.as_deref(), location);
        }
        for line in [
            "at com.game.Player.hit(Player.java:12)",
            "at java.lang.Thread.run(Unknown Source)",
            "at Object.hit (C:\\app\\main.js:3:9)",
            "at JSON.parse (<anonymous>)",
            "Loaded texture (at 12:03)",
            "Shader compiled: ok (3)",
            "at last it works (really)",
            "Game.Player.Update ()",
        ] {
            assert_eq!(parse_frame(line), None, "{line}");
        }
    }

    #[test]
    fn an_exception_keeps_all_its_frames() {
        let group = one(&format!("Loading level 3\n{NULL}\n(Filename: x Line: 0)\n"));
        assert_eq!(group.count, 1);
        assert!(group.truncated.is_empty());
        let part = &group.chain[0];
        assert_eq!(part.kind.as_deref(), Some("NullReferenceException"));
        assert!(part.message.starts_with("Object reference"));
        assert_eq!(
            methods(part),
            ["Game.Entity.Hit", "UnityEngine.Events.UnityAction.Invoke"]
        );
        // A prefix is no part of it, and a message can have several lines.
        let group = one(
            "12:01 [Error] Unhandled Exception: My.Json.ParseException: bad token\nline 3\n   at My.Json.Read(String s)\n",
        );
        assert_eq!(
            group.chain[0].kind.as_deref(),
            Some("My.Json.ParseException")
        );
        assert_eq!(group.chain[0].message, "bad token\nline 3");
    }

    #[test]
    fn inner_exceptions_own_their_frames() {
        let inline = "TargetInvocationException: Outer. ---> System.ArgumentException: Inner.\n  at Game.A.Inner () [0x0] in <0>:0 \n  --- End of inner exception stack trace ---\n  at Game.B.Outer () [0x0] in <0>:0 \n";
        let below = "TargetInvocationException: Outer.\n ---> System.ArgumentException: Inner.\n   at Game.A.Inner()\n   --- End of inner exception stack trace ---\n   at Game.B.Outer()\n";
        for text in [inline, below] {
            let group = one(text);
            let [outer, inner] = &group.chain[..] else {
                panic!("{group:#?}")
            };
            assert_eq!(outer.message, "Outer.");
            assert_eq!(methods(outer), ["Game.B.Outer"]);
            assert_eq!(inner.relation, Relation::Inner);
            assert_eq!(inner.kind.as_deref(), Some("System.ArgumentException"));
            assert_eq!(inner.message, "Inner.");
            assert_eq!(methods(inner), ["Game.A.Inner"]);
        }
        let group = one(
            "IOException: a\n  at Game.A.Read () [0x0] in <0>:0\n--- End of stack trace from previous location where exception was thrown ---\n  at Game.A.Load () [0x0] in <0>:0\nRethrow as LoadException: b\n  at Game.B.Start () [0x0] in <0>:0\n",
        );
        assert_eq!(methods(&group.chain[0]), ["Game.A.Read", "Game.A.Load"]);
        assert_eq!(group.chain[1].relation, Relation::Rethrown);
        assert_eq!(methods(&group.chain[1]), ["Game.B.Start"]);
    }

    #[test]
    fn exact_repeats_are_counted_and_the_newest_is_first() {
        let other = NULL.replace("Entity", "Player");
        let (groups, omitted) = groups(&format!("{NULL}\n{other}\n{NULL}{NULL}"), false);
        assert_eq!(omitted, 0);
        let counts: Vec<_> = groups
            .iter()
            .map(|g| (g.count, g.chain[0].frames[0].method.as_str()))
            .collect();
        assert_eq!(counts, [(3, "Game.Entity.Hit"), (1, "Game.Player.Hit")]);
    }

    #[test]
    fn error_logs_have_a_group_and_plain_logs_have_none() {
        let stack = |call: &str| {
            format!(
                "No spawn point\nUnityEngine.StackTraceUtility:ExtractStackTrace ()\nUnityEngine.Debug:{call}(Object)\nGame.Player:Update()\n\n"
            )
        };
        let group = one(&stack("LogError"));
        assert_eq!(group.chain[0].kind, None);
        assert_eq!(group.chain[0].message, "No spawn point");
        assert_eq!(group.chain[0].frames_total, 3);
        for text in [
            stack("Log").as_str(),
            "ERROR: texture missing\nfatal: exit code 3\n",
            "SomeException: no stack follows\n\n",
            "java.lang.RuntimeException: x\n\tat com.game.Player.hit(Player.java:12)\n",
            "TypeError: x\n    at hit (main.js:1:2)\n    at JSON.parse (<anonymous>)\n",
            "thread 'main' panicked at src/main.rs:4:5:\nboom\n",
        ] {
            assert_eq!(groups(text, false), (Vec::new(), 0), "{text}");
        }
    }

    #[test]
    fn limits_are_kept_and_said() {
        let mut text = format!("FooException: {}\n", "m".repeat(2000));
        for i in 0..200 {
            text.push_str(&format!("  at Game.Deep.F{i} () [0x0] in <0>:0\n"));
        }
        let group = one(&text);
        assert_eq!(group.chain[0].frames.len(), MAX_FRAMES);
        assert_eq!(group.chain[0].frames_total, 200);
        assert_eq!(group.truncated, ["frames", "message"]);

        let many: String = (0..30)
            .map(|i| format!("FooException: {i}\n  at Game.A.B () [0x0] in <0>:0\n\n"))
            .collect();
        let (kept, omitted) = groups(&many, false);
        assert_eq!((kept.len(), omitted), (MAX_GROUPS, 30 - MAX_GROUPS));
        assert_eq!(kept[0].chain[0].message, "29");

        let wide = "x".repeat(290);
        let big: String = (0..6)
            .map(|i| {
                let frames: String = (0..64)
                    .map(|f| format!("  at Game.{wide}.F{f} () [0x0] in <0>:0\n"))
                    .collect();
                format!("FooException: {i}\n{frames}\n")
            })
            .collect();
        let (kept, omitted) = groups(&big, false);
        assert!(kept.iter().map(ExceptionGroup::size).sum::<usize>() <= MAX_BYTES);
        assert_eq!(kept.len() + omitted, 6);
        assert!(omitted > 0);

        // The tail starts inside a stack, whose exception is not known.
        let (kept, _) = groups(
            "ame.A.B () [0x0] in <0>:0\n  at Game.A.C () [0x0] in <0>:0\n\n",
            true,
        );
        assert_eq!(kept[0].truncated, ["start"]);
        assert_eq!(kept[0].chain[0].kind, None);
    }

    #[test]
    fn compiler_made_names_lead_to_their_source() {
        for (name, source, what) in [
            (
                "Game.Player+<Respawn>d__5.MoveNext",
                "Game.Player.Respawn",
                "coroutine or async",
            ),
            (
                "Game.Player+<>c__DisplayClass3_0.<Start>b__1",
                "Game.Player.Start",
                "lambda",
            ),
            (
                "Game.Pool`1+<>c[T].<Get>b__0_0",
                "Game.Pool`1.Get",
                "lambda",
            ),
            (
                "Game.Player.<Move>g__Step|4_0",
                "Game.Player.Move",
                "local function",
            ),
        ] {
            assert_eq!(source_method(name), Some((source.to_string(), what)));
        }
        assert_eq!(source_method("Game.Player.Update"), None);
        assert_eq!(source_method("Game.Pool<int>.Get"), None);
    }

    /// The matches for the frames of `text` in the map of `game`.
    fn resolve(game: &Game, library: Option<&Path>, text: &str) -> (ExceptionGroup, Resolution) {
        use crate::Analysis;
        let group = one(text);
        let frames: Vec<&LogFrame> = group.frames().collect();
        let found = game.engine().log_symbols(library, &frames);
        (group, found)
    }

    fn stack(frames: &[&str]) -> String {
        let frames: String = frames
            .iter()
            .map(|frame| format!("  at {frame} [0x00000] in <0>:0 \n"))
            .collect();
        format!("FooException: x\n{frames}")
    }

    fn matched(game: &Game, frame: &str) -> Match {
        let text = stack(&[frame]);
        let (group, found) = resolve(game, Some(&game.library()), &text);
        let found = found.unwrap();
        found.of(&group.chain[0].frames[0]).unwrap().clone()
    }

    #[test]
    fn names_are_matched_without_guessing() {
        let game = Game::new();
        let Match::One(hit) = matched(&game, "Game.Entity.Hit (System.Single amount)") else {
            panic!("not matched")
        };
        assert_eq!(confirmed_rva(&hit), Some(0x1000));
        let json = Match::One(hit).to_json();
        assert_eq!(json["status"], UNVERIFIED);
        assert_eq!(json["token"], "0x06000a01");

        let ambiguous = |frame: &str, why: &str| match matched(&game, frame) {
            Match::Ambiguous { reason, total, .. } => assert_eq!((reason, total), (why, 2)),
            other => panic!("{frame}: {other:?}"),
        };
        // The parameters would fit one, but are not used to choose.
        ambiguous("Game.Player.Hit (System.Single amount)", "overloads");
        ambiguous("Game.Entity.Dispose ()", "shared_code");

        for (frame, wanted) in [
            ("Game.Entity.Hit ()", "signature_mismatch"),
            ("Game.Entity.Gone ()", "unmatched"),
            // Only the whole name counts.
            ("Entity.Hit (System.Single amount)", "unmatched"),
        ] {
            match matched(&game, frame) {
                Match::Unmatched { status, .. } => assert_eq!(status, wanted),
                other => panic!("{frame}: {other:?}"),
            }
        }
    }

    #[test]
    fn generated_generic_and_explicit_names_are_matched() {
        let game = Game::new();
        let names = [
            ("Game.Player.<Respawn>d__5", "MoveNext"),
            ("Game.Pool<T>.<>c", "<Get>b__0_0"),
            ("Game.Player", "System.IDisposable.Dispose"),
        ];
        game.change(|map| {
            let hit = |m: &&MappedMethod| m.class == "Game.Entity" && m.name == "Hit";
            let model = map.methods.iter().find(hit).unwrap().clone();
            for (at, (class, name)) in names.iter().enumerate() {
                map.methods.push(MappedMethod {
                    class: class.to_string(),
                    name: name.to_string(),
                    signature: "void ()".into(),
                    native_rva: Some(0x5000 + at as u64 * 0x100),
                    ..model.clone()
                });
            }
        });
        for (at, frame) in [
            "Game.Player+<Respawn>d__5.MoveNext ()",
            "Game.Pool`1+<>c[T].<Get>b__0_0 ()",
            "Game.Player.System.IDisposable.Dispose ()",
        ]
        .iter()
        .enumerate()
        {
            match matched(&game, frame) {
                Match::One(method) => assert_eq!(method.name, names[at].1),
                other => panic!("{frame}: {other:?}"),
            }
        }
    }

    #[test]
    fn without_a_library_only_one_fitting_map_is_used() {
        let game = Game::new();
        let (_, found) = resolve(&game, None, NULL);
        assert_eq!(found.unwrap().basis, "only_fitting_map");
        let status = |text: &str| resolve(&game, None, text).1.unwrap_err().status;
        assert_eq!(status(&stack(&["Other.Thing.Run ()"])), "unrelated_map");
        // Names that every game has say nothing.
        assert_eq!(
            status(&stack(&["UnityEngine.Object.Foo ()"])),
            "unrelated_map"
        );

        // The same names in the map of another build.
        let second = game.path("dumps/il2cpp-2");
        std::fs::create_dir_all(&second).unwrap();
        let text = std::fs::read_to_string(game.map_file()).unwrap();
        let mut map: RecoveredMap = serde_json::from_str(&text).unwrap();
        map.origin.as_mut().unwrap().library_sha256 = "0".repeat(64);
        let file = second.join("recovered-map.json");
        std::fs::write(&file, serde_json::to_vec(&map).unwrap()).unwrap();
        assert_eq!(status(NULL), "ambiguous_map");
        // The library decides between them.
        let (_, found) = resolve(&game, Some(&game.library()), NULL);
        assert_eq!(found.unwrap().basis, "local_library");

        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(game.map_file()).unwrap();
        assert_eq!(status(NULL), "missing_map");
    }

    #[test]
    fn the_crash_log_tool_gives_stacks_and_their_methods() {
        let game = Game::new();
        let logs = game.path("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let data = game.path("game/Game_Data/data.unity3d");
        let data = data.display().to_string().replace('\\', "/");
        let text = format!(
            "Loading player data from {data}\n{NULL}\n{NULL}\nProcess exit code: 0xC0000005\n"
        );
        std::fs::write(logs.join("Player.log"), &text).unwrap();
        let mut cfg = ReConfig::new(game.path("scratch"));
        cfg.cache_dir = game.path("cache");
        cfg.dumps_dir = game.path("dumps");
        let kit = ReToolkit::with_analysis(cfg, Arc::new(game.engine()));
        let call = |name: &str, args: Value| -> Value {
            let out = kit.call(name, &args, &game.path(""), &|| false);
            assert!(out.ok, "{}", out.content);
            serde_json::from_str(&out.content).unwrap()
        };
        let args = json!({"sources": ["logs"], "dirs": [logs]});
        let out = call("re_crash_logs", args.clone());
        let log = &out["logs"][0];
        assert_eq!(log["exit_codes"], json!(["0xc0000005"]));
        assert_eq!(log["lines"].as_array().unwrap().len(), 3);
        assert_eq!(log["managed_symbols"]["status"], UNVERIFIED, "{out}");
        assert_eq!(log["managed_symbols"]["basis"], "local_library");
        let group = &log["exceptions"][0];
        assert_eq!(group["count"], 2);
        assert_eq!(
            group["chain"][0]["frames"][0],
            "Game.Entity.Hit(System.Single amount) => rva 0x1000 (unverified_build)"
        );
        let handle = out["full_exceptions"]["handle"].as_str().unwrap();
        let full = call(
            "re_evidence",
            json!({"handle": handle, "grep": "0x06000a01"}),
        );
        assert!(full.to_string().contains("0x06000a01"), "{full}");

        // A Mono game is not looked up, and its stack is still given.
        std::fs::write(
            logs.join("Player.log"),
            format!("Mono path[0] = 'C:/Gone/Game_Data/Managed'\n{NULL}"),
        )
        .unwrap();
        let out = call("re_crash_logs", args);
        let log = &out["logs"][0];
        assert_eq!(log["managed_symbols"]["used"], false);
        assert_eq!(log["managed_symbols"]["status"], "mono_runtime");
        assert_eq!(
            log["exceptions"][0]["chain"][0]["frames"][0],
            "Game.Entity.Hit(System.Single amount)"
        );
    }
}
