//! RestDecomp, the native x64 and x86 analyzer in `native/restdecomp`. Each call starts the program
//! for one question about one file. Nothing is indexed or cached: an answer takes milliseconds.

use crate::process::{ProcessErrorKind, run_captured};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// How the program starts its message when an address is not code.
const NO_CODE: &str = "restdecomp: no code at rva";
/// How it starts when the methods of the metadata are not where this file has functions.
const OTHER_METADATA: [&str; 2] = [
    "restdecomp: the IL2CPP metadata is not of this file",
    "restdecomp: the Unreal metadata is not of this file",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestDecompError {
    Cancelled,
    /// The address is not in a section that holds code.
    NoCode,
    Failed(String),
}

impl std::fmt::Display for RestDecompError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("analysis was cancelled"),
            Self::NoCode => f.write_str("there is no code at that address"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl RestDecompError {
    /// Whether the metadata was refused as that of another file.
    pub fn is_other_metadata(&self) -> bool {
        let Self::Failed(message) = self else {
            return false;
        };
        OTHER_METADATA
            .iter()
            .any(|start| message.starts_with(start))
    }
}

pub type RestDecompResult<T> = Result<T, RestDecompError>;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeExport {
    pub name: String,
    pub ordinal: u64,
    pub rva: u64,
    pub forwarder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeImport {
    pub name: String,
    /// The slot the loader writes the function's address to.
    pub slot_rva: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeImportDll {
    pub dll: String,
    pub delayed: bool,
    pub functions: Vec<NativeImport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeMethod {
    pub rva: u64,
    /// Such as `IDataCache::SetSize`, when it is known.
    pub name: Option<String>,
}

/// An interface that a Source module offers through `CreateInterface`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeInterface {
    pub name: String,
    /// In the order of its vtable. Empty when that is not known.
    pub methods: Vec<NativeMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeString {
    pub rva: u64,
    pub text: String,
    pub utf16: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeStrings {
    pub strings: Vec<NativeString>,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeLine {
    pub rva: u64,
    /// The instruction's bytes in hexadecimal.
    pub bytes: String,
    pub text: String,
    /// What it refers to: a function, an import, or quoted text.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeCall {
    pub from_rva: u64,
    /// The function, or the slot of an import.
    pub to_rva: u64,
    pub name: String,
    pub is_import: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeFunction {
    pub name: String,
    pub entry_rva: u64,
    pub end_rva: u64,
    /// Calls and tail calls to a known place, in address order.
    pub calls: Vec<NativeCall>,
    pub pseudo_c: String,
    pub disassembly: Vec<NativeLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeRef {
    pub from_rva: u64,
    pub to_rva: u64,
    /// `call`, `jump`, `branch`, `switch`, `address`, `read`, `write`, or `pointer` in data.
    pub kind: String,
    /// The start and name of the function that holds the reference.
    pub function_rva: Option<u64>,
    pub function: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeRefs {
    pub refs: Vec<NativeRef>,
    /// There are more than were asked for.
    pub more: bool,
}

/// Where an address is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativePlace {
    pub rva: u64,
    pub section: Option<String>,
    pub function: Option<String>,
    pub function_rva: Option<u64>,
    pub function_end_rva: Option<u64>,
    /// `dll!name`, when the address is an import's slot.
    pub import: Option<String>,
    /// `Class::vftable`, when RTTI names the vtable that starts at the address.
    pub vtable: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeNode {
    pub rva: u64,
    pub name: String,
    pub depth: u64,
    pub parent: Option<u64>,
    pub is_import: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeEdge {
    pub from_rva: u64,
    pub to_rva: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeGraph {
    pub nodes: Vec<NativeNode>,
    pub edges: Vec<NativeEdge>,
    /// The goal was reached. Following `parent` from it gives the path.
    pub found: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeMatch {
    /// `export`, `import`, `vtable` or `string`. With IL2CPP metadata also `method` or `variable`.
    pub kind: String,
    pub rva: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NativeFindings {
    pub matches: Vec<NativeMatch>,
    pub refs: Vec<NativeRef>,
    pub more: bool,
}

/// A call graph to walk.
#[derive(Debug, Clone, Copy)]
pub struct GraphQuery {
    pub start: u64,
    /// Walk to the callers, not the callees.
    pub callers: bool,
    pub depth: usize,
    pub limit: usize,
    /// Stop when this function is reached.
    pub goal: Option<u64>,
}

/// The analyzer. It reads x64 PE images. Of 32-bit x86 ones, `function`, `interfaces` and a `graph`
/// of callers fail.
#[derive(Debug, Clone)]
pub struct RestDecomp {
    exe: PathBuf,
    timeout: Duration,
    /// The option for the names of the file asked about, and where `makingrest-dump` wrote them.
    metadata: Option<(&'static str, PathBuf)>,
}

impl RestDecomp {
    pub fn new(exe: PathBuf, timeout: Duration) -> Self {
        Self {
            exe,
            timeout,
            metadata: None,
        }
    }

    /// The same program, which also gets the IL2CPP metadata at `metadata` with each question. It
    /// fails when that is not of the file asked about, or when the file is not x64.
    pub fn with_il2cpp(&self, metadata: PathBuf) -> Self {
        Self {
            metadata: Some(("--il2cpp", metadata)),
            ..self.clone()
        }
    }

    /// The same for the metadata of an Unreal game.
    pub fn with_unreal(&self, metadata: PathBuf) -> Self {
        Self {
            metadata: Some(("--unreal", metadata)),
            ..self.clone()
        }
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Runs `command [--il2cpp|--unreal file] [options] -- binary [words]` and reads the JSON it prints.
    fn run<T: DeserializeOwned>(
        &self,
        command: &str,
        options: &[&str],
        binary: &Path,
        words: &[String],
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<T> {
        let mut run = Command::new(&self.exe);
        run.arg(command);
        if let Some((option, metadata)) = &self.metadata {
            run.arg(option).arg(plain_path(metadata));
        }
        run.args(options);
        // Text to search for can start with a dash.
        run.arg("--").arg(plain_path(binary)).args(words);
        let output = run_captured(&mut run, self.timeout, cancel, "RestDecomp").map_err(|e| {
            if e.kind == ProcessErrorKind::Cancelled {
                RestDecompError::Cancelled
            } else {
                RestDecompError::Failed(e.message)
            }
        })?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = message.trim();
            return Err(if message.starts_with(NO_CODE) {
                RestDecompError::NoCode
            } else if message.is_empty() {
                RestDecompError::Failed(format!("RestDecomp stopped with {}", output.status))
            } else {
                RestDecompError::Failed(message.to_string())
            });
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|e| RestDecompError::Failed(format!("RestDecomp printed bad JSON: {e}")))
    }

    pub fn exports(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<Vec<NativeExport>> {
        #[derive(Deserialize)]
        struct List {
            exports: Vec<NativeExport>,
        }
        let list: List = self.run("exports", &[], binary, &[], cancel)?;
        Ok(list.exports)
    }

    pub fn imports(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<Vec<NativeImportDll>> {
        #[derive(Deserialize)]
        struct List {
            imports: Vec<NativeImportDll>,
        }
        let list: List = self.run("imports", &[], binary, &[], cancel)?;
        Ok(list.imports)
    }

    pub fn interfaces(
        &self,
        binary: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<Vec<NativeInterface>> {
        #[derive(Deserialize)]
        struct List {
            interfaces: Vec<NativeInterface>,
        }
        let list: List = self.run("interfaces", &[], binary, &[], cancel)?;
        Ok(list.interfaces)
    }

    /// Strings of at least `min` characters in the data sections, those that contain `text` if
    /// it is given.
    pub fn strings(
        &self,
        binary: &Path,
        text: Option<&str>,
        min: usize,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativeStrings> {
        let words: Vec<String> = text.map(str::to_string).into_iter().collect();
        let (min, limit) = (min.to_string(), limit.to_string());
        let options = ["--min", &min, "--limit", &limit];
        self.run("strings", &options, binary, &words, cancel)
    }

    /// The function that holds `rva`. Its listing has addresses, not RVAs, in branches.
    pub fn function(
        &self,
        binary: &Path,
        rva: u64,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativeFunction> {
        #[derive(Deserialize)]
        struct List {
            functions: Vec<NativeFunction>,
        }
        let mut list: List = self.run("function", &["--va"], binary, &[hex(rva)], cancel)?;
        list.functions.pop().ok_or(RestDecompError::NoCode)
    }

    /// The instructions in the `len` bytes from `rva`, with addresses, not RVAs, in branches.
    pub fn disasm(
        &self,
        binary: &Path,
        rva: u64,
        len: u64,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<Vec<NativeLine>> {
        #[derive(Deserialize)]
        struct List {
            instructions: Vec<NativeLine>,
        }
        let words = [hex(rva), hex(len)];
        let list: List = self.run("disasm", &["--va"], binary, &words, cancel)?;
        Ok(list.instructions)
    }

    /// What refers to any of `targets`, in address order.
    pub fn xrefs(
        &self,
        binary: &Path,
        targets: &[u64],
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativeRefs> {
        let words: Vec<String> = targets.iter().map(|rva| hex(*rva)).collect();
        let options = ["--limit", &limit.to_string()];
        self.run("xrefs", &options, binary, &words, cancel)
    }

    /// The function or data at `at`: an RVA in hexadecimal, or the name of an export or import.
    pub fn locate(
        &self,
        binary: &Path,
        at: &str,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativePlace> {
        #[derive(Deserialize)]
        struct List {
            places: Vec<NativePlace>,
        }
        let mut list: List = self.run("locate", &[], binary, &[at.to_string()], cancel)?;
        list.places.pop().ok_or(RestDecompError::NoCode)
    }

    pub fn graph(
        &self,
        binary: &Path,
        query: &GraphQuery,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativeGraph> {
        let direction = if query.callers { "callers" } else { "callees" };
        let mut words = vec![hex(query.start), direction.to_string()];
        words.extend(query.goal.map(hex));
        let (depth, limit) = (query.depth.to_string(), query.limit.to_string());
        let options = ["--depth", &depth, "--limit", &limit];
        self.run("graph", &options, binary, &words, cancel)
    }

    /// Exports, imports and strings that contain `text`, and what refers to the first of them.
    pub fn find(
        &self,
        binary: &Path,
        text: &str,
        limit: usize,
        cancel: &dyn Fn() -> bool,
    ) -> RestDecompResult<NativeFindings> {
        let options = ["--limit", &limit.to_string()];
        self.run("find", &options, binary, &[text.to_string()], cancel)
    }
}

fn hex(rva: u64) -> String {
    format!("{rva:#x}")
}

/// `path` without the `\\?\` that `canonicalize` puts before a drive.
fn plain_path(path: &Path) -> &OsStr {
    let text = path.as_os_str();
    let Some(rest) = text.to_str().and_then(|t| t.strip_prefix(r"\\?\")) else {
        return text;
    };
    if rest.as_bytes().get(1) == Some(&b':') && rest.len() < 250 {
        OsStr::new(rest)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> bool {
        false
    }

    #[test]
    fn a_missing_program_is_a_failure_and_a_stopped_run_is_not_one() {
        let dir = tempfile::tempdir().unwrap();
        let tool = RestDecomp::new(dir.path().join("none.exe"), Duration::from_secs(5));
        let binary = dir.path().join("game.exe");
        match tool.exports(&binary, &never) {
            Err(RestDecompError::Failed(message)) => {
                assert!(message.contains("RestDecomp"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            tool.xrefs(&binary, &[0x1000], 10, &|| true),
            Err(RestDecompError::Cancelled)
        );
    }

    #[test]
    fn only_a_short_drive_path_loses_its_prefix() {
        for (from, to) in [
            (r"\\?\C:\games\a.dll", r"C:\games\a.dll"),
            (r"C:\games\a.dll", r"C:\games\a.dll"),
            (r"\\?\UNC\server\a.dll", r"\\?\UNC\server\a.dll"),
        ] {
            assert_eq!(plain_path(Path::new(from)), OsStr::new(to));
        }
        let long = format!(r"\\?\C:\{}\a.dll", "x".repeat(260));
        assert_eq!(plain_path(Path::new(&long)), OsStr::new(&long));
    }
}
