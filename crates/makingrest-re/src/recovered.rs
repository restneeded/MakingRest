//! Finds the IL that Cpp2IL recovered for a method of an IL2CPP game, in what
//! `makingrest-wb dump game` left in the workbench. IL is used only when its method is
//! certain and its body was recovered. For all else the native code is read, with the reason.

use crate::dotnet::{DotnetAnalysis, FileStamp, file_stamp};
use crate::managed;
use crate::managed_log::{self, LogFrame, LogSymbols};
use crate::symbols::{ManagedSymbols, Native};
use makingrest_dump::il2cpp::recovered::{
    AddressCheck, BodyState, CACHE_DIR, Link, MAP_FILE, MappedMethod, Origin, RecoveredMap, SCHEMA,
    Unmatched,
};
use makingrest_static::PeFile;
use makingrest_wbcore::BinaryId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

pub(crate) const LIBRARY: &str = "GameAssembly.dll";
const DUMP_AGAIN: &str = "run `makingrest-wb dump game --engine unity_il2cpp` for this game";
/// Most methods named when several fit.
const SHOWN: usize = 6;
/// Most maps read to find the one a log fits, since each can be large.
const LOG_MAPS: usize = 3;

/// What to look for. An address wins over a name, which then only chooses between methods
/// that share the address.
pub(crate) struct Wanted<'a> {
    pub rva: Option<u64>,
    pub name: Option<&'a str>,
}

/// Why recovered IL is not used.
#[derive(Debug)]
pub(crate) struct Fallback {
    /// Stable and machine readable, such as `stub`.
    pub status: &'static str,
    pub reason: String,
    pub method: Option<String>,
    /// Where the method's native code is, when the dump and Cpp2IL agree on it.
    pub rva: Option<u64>,
}

impl Fallback {
    fn new(status: &'static str, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
            method: None,
            rva: None,
        }
    }

    fn of(method: &MappedMethod, status: &'static str, reason: impl Into<String>) -> Self {
        Self {
            method: Some(describe(method)),
            rva: confirmed_rva(method),
            ..Self::new(status, reason)
        }
    }

    pub fn to_json(&self) -> Value {
        let mut out = json!({"used": false, "status": self.status, "reason": self.reason});
        if let Some(method) = &self.method {
            out["method"] = json!(method);
        }
        out
    }
}

/// The start of a map, which is all that is needed to tell whose it is.
#[derive(Debug, Clone, Deserialize)]
struct Header {
    schema: u32,
    #[serde(default)]
    binary_id: Option<String>,
    #[serde(default)]
    origin: Option<Origin>,
}

/// The recovered IL in one folder of dumps.
#[derive(Debug, Default)]
pub(crate) struct RecoveredIl {
    dumps: Option<PathBuf>,
    /// A game library and its map are large, and usually asked about many times.
    hash: Mutex<Option<(FileStamp, String)>>,
    headers: Mutex<HashMap<FileStamp, Result<Header, String>>>,
    map: Mutex<Option<(FileStamp, Arc<RecoveredMap>)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl RecoveredIl {
    pub fn new(dumps: Option<PathBuf>) -> Self {
        Self {
            dumps,
            ..Self::default()
        }
    }

    /// The IL2CPP library that `path` stands for: itself, or the one of a Unity player. None
    /// for any other program, or without a folder of dumps.
    pub fn library(&self, path: &Path, pe: &PeFile) -> Option<PathBuf> {
        self.dumps.as_ref()?;
        let named = path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(LIBRARY));
        if named || pe.exports().iter().any(|(name, _)| name == "il2cpp_init") {
            return Some(path.to_path_buf());
        }
        let data = format!("{}_Data", path.file_stem()?.to_str()?);
        let library = path.with_file_name(LIBRARY);
        (path.with_file_name(data).is_dir() && library.is_file()).then_some(library)
    }

    /// The recovered method for `wanted` in `library`. `program` is the file that was asked
    /// about, which can be the game's exe.
    pub fn find(
        &self,
        library: &Path,
        program: &Path,
        wanted: &Wanted,
    ) -> Result<(Source, MappedMethod), Fallback> {
        let source = self.locate(library, program)?;
        let method = select(&source.map, wanted)?.clone();
        Ok((source, method))
    }

    /// The C# of a method that `find` gave.
    pub fn decompile(
        &self,
        dotnet: &DotnetAnalysis,
        (source, method): &(Source, MappedMethod),
        image_base: u64,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, Fallback> {
        let unavailable = |reason: String| Fallback::of(method, "unavailable", reason);
        let rva = confirmed_rva(method)
            .ok_or_else(|| unavailable("its address is not known".to_string()))?;
        let assembly = source.assembly(&method.assembly).map_err(unavailable)?;
        let code = dotnet
            .method_by_token(
                &assembly,
                method.output_token,
                (&method.class, &method.name),
                cancel,
            )
            .map_err(unavailable)?;
        let mut note = "C# from IL that Cpp2IL recovered from the native code. It is not the original source and can be wrong; check what matters with view=assembly at this rva".to_string();
        if method.issues > 0 {
            note.push_str(&format!(
                ". Cpp2IL could not translate {} place(s), marked by NoteDecompilerIssue",
                method.issues
            ));
        }
        Ok(json!({
            "function": format!("{}.{}", method.class, method.name),
            "type": method.class,
            "signature": method.signature,
            "source": "cpp2il-recovered-il",
            "address": format!("{:#x}", image_base.wrapping_add(rva)),
            "rva": format!("{rva:#x}"),
            "pseudocode": code,
            "issues": method.issues,
            "note": note,
            "recovered_il": {
                "used": true,
                "status": "recovered",
                "assembly": assembly,
                "output_token": format!("{:#010x}", method.output_token),
                "original_token": method.original_token.map(|t| format!("{t:#010x}")),
                "native_length": method.native_length,
                "map": source.path,
            },
        }))
    }

    /// The methods of `library` by address, for naming native frames. The caller has checked
    /// that it is the build the frames are from.
    pub fn symbols(&self, library: &Path) -> Result<ManagedSymbols, Native> {
        self.locate(library, library)
            .map(|source| ManagedSymbols::new(source.map, source.path))
            .map_err(|why| Native::new(why.status, why.reason))
    }

    /// The methods that the frames of a log name. Without a library, a map is used only if
    /// it is the only one with most of the methods that are the game's own.
    pub fn log_symbols(
        &self,
        library: Option<&Path>,
        frames: &[&LogFrame],
    ) -> Result<LogSymbols, Native> {
        if let Some(library) = library {
            let source = self
                .locate(library, library)
                .map_err(|why| Native::new(why.status, why.reason))?;
            let basis = "local_library";
            return Ok(managed_log::match_frames(
                &source.map,
                source.path,
                basis,
                frames,
            ));
        }
        // The newest map of each library.
        let mut maps: BTreeMap<String, FileStamp> = BTreeMap::new();
        for stamp in self.maps() {
            let Some(origin) = self.header(&stamp).ok().and_then(|header| header.origin) else {
                continue;
            };
            let hash = origin.library_sha256.to_ascii_lowercase();
            if maps.get(&hash).is_none_or(|other| stamp.2 > other.2) {
                maps.insert(hash, stamp);
            }
        }
        if maps.is_empty() {
            return Err(Native::new(
                "missing_map",
                format!(
                    "the log leads to no local {LIBRARY}, and there is no usable {MAP_FILE}; {DUMP_AGAIN}"
                ),
            ));
        }
        if maps.len() > LOG_MAPS {
            return Err(Native::new(
                "ambiguous_map",
                format!(
                    "the log leads to no local {LIBRARY}, and there are maps of {} libraries it could be from",
                    maps.len()
                ),
            ));
        }
        let mut fitting = Vec::new();
        for stamp in maps.into_values() {
            if let Ok(map) = self.read(&stamp) {
                let basis = "only_fitting_map";
                let symbols = managed_log::match_frames(&map, stamp.0, basis, frames);
                if managed_log::fits(&symbols, frames) {
                    fitting.push(symbols);
                }
            }
        }
        match fitting.len() {
            1 => Ok(fitting.remove(0)),
            0 => Err(Native::new(
                "unrelated_map",
                format!(
                    "the log leads to no local {LIBRARY}, and no map has most of the game methods in its stacks"
                ),
            )),
            several => Err(Native::new(
                "ambiguous_map",
                format!(
                    "the log leads to no local {LIBRARY}, and {several} maps have the methods in its stacks"
                ),
            )),
        }
    }

    fn locate(&self, library: &Path, program: &Path) -> Result<Source, Fallback> {
        let missing = |reason: String| Fallback::new("missing_map", reason);
        let hash = self.hash_of(library).map_err(missing)?;
        // A player's exe can be the same in every version of a game, so it only helps to
        // explain why there is no map. The library decides.
        let mut ids = vec![hash.clone()];
        let mut other = None;
        let mut found: Option<(SystemTime, FileStamp, Origin)> = None;
        for stamp in self.maps() {
            let path = &stamp.0;
            let header = match self.header(&stamp) {
                Ok(header) => header,
                Err(why) => {
                    other.get_or_insert(format!("{} cannot be used: {why}", path.display()));
                    continue;
                }
            };
            match header.origin {
                Some(origin) if origin.library_sha256.eq_ignore_ascii_case(&hash) => {
                    let time = stamp.2.unwrap_or(SystemTime::UNIX_EPOCH);
                    if found.as_ref().is_none_or(|(newest, ..)| time > *newest) {
                        found = Some((time, stamp, origin));
                    }
                }
                origin => {
                    if ids.len() == 1 {
                        ids.extend(self.program_ids(library, program));
                    }
                    let same = |id: String| ids.iter().any(|own| own.eq_ignore_ascii_case(&id));
                    if header.binary_id.is_some_and(same) {
                        other = Some(match origin {
                            Some(_) => {
                                format!("{} is for another version of {LIBRARY}", path.display())
                            }
                            None => format!(
                                "{} is from an older MakingRest and does not say which {LIBRARY} it is for",
                                path.display()
                            ),
                        });
                    }
                }
            }
        }
        let Some((_, stamp, origin)) = found else {
            let why = other.unwrap_or_else(|| format!("no {MAP_FILE} is for this {LIBRARY}"));
            return Err(missing(format!("{why}; {DUMP_AGAIN}")));
        };
        let map = self.read(&stamp).map_err(|e| {
            missing(format!(
                "{} cannot be used: {e}; {DUMP_AGAIN}",
                stamp.0.display()
            ))
        })?;
        let cache = self.dumps.clone().unwrap_or_default().join(CACHE_DIR);
        Ok(Source {
            path: stamp.0,
            map,
            cache,
            key: origin.cache_key,
        })
    }

    /// The maps of all dumps.
    fn maps(&self) -> Vec<FileStamp> {
        let dumps = self.dumps.iter().filter_map(|dir| dir.read_dir().ok());
        let mut maps: Vec<FileStamp> = dumps
            .flatten()
            .flatten()
            .filter_map(|entry| file_stamp(&entry.path().join(MAP_FILE)))
            .collect();
        maps.sort_unstable();
        maps
    }

    fn header(&self, stamp: &FileStamp) -> Result<Header, String> {
        let mut headers = lock(&self.headers);
        if let Some(header) = headers.get(stamp) {
            return header.clone();
        }
        let header = parse::<Header>(&stamp.0).and_then(|header| match header.schema {
            SCHEMA => Ok(header),
            other => Err(format!("its schema is {other}, not {SCHEMA}")),
        });
        headers.retain(|old, _| old.0 != stamp.0);
        headers.insert(stamp.clone(), header.clone());
        header
    }

    fn read(&self, stamp: &FileStamp) -> Result<Arc<RecoveredMap>, String> {
        let mut last = lock(&self.map);
        if let Some((read, map)) = last.as_ref()
            && read == stamp
        {
            return Ok(map.clone());
        }
        let map = Arc::new(parse::<RecoveredMap>(&stamp.0)?);
        *last = Some((stamp.clone(), map.clone()));
        Ok(map)
    }

    fn hash_of(&self, file: &Path) -> Result<String, String> {
        let stamp =
            file_stamp(file).ok_or_else(|| format!("{} could not be read", file.display()))?;
        let mut last = lock(&self.hash);
        if let Some((read, hash)) = last.as_ref()
            && *read == stamp
        {
            return Ok(hash.clone());
        }
        let hash = BinaryId::of_file(file)
            .map_err(|e| format!("could not hash {}: {e}", file.display()))?
            .0;
        *last = Some((stamp, hash.clone()));
        Ok(hash)
    }

    /// The hashes a dump of this game can be filed under, other than the library's.
    fn program_ids(&self, library: &Path, program: &Path) -> Vec<String> {
        let mut programs: Vec<PathBuf> = vec![program.to_path_buf()];
        let beside = library.parent().and_then(|dir| dir.read_dir().ok());
        programs.extend(beside.into_iter().flatten().flatten().filter_map(|entry| {
            let path = entry.path();
            let data = format!("{}_Data", path.file_stem()?.to_str()?);
            let is_exe = path.extension()?.eq_ignore_ascii_case("exe");
            (is_exe && path.with_file_name(data).is_dir()).then_some(path)
        }));
        programs.retain(|path| path != library);
        programs.sort_unstable();
        programs.dedup();
        programs
            .iter()
            .filter_map(|path| BinaryId::of_file(path).ok())
            .map(|id| id.0)
            .collect()
    }
}

fn parse<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// A map and the assemblies it was made from.
#[derive(Debug)]
pub(crate) struct Source {
    path: PathBuf,
    map: Arc<RecoveredMap>,
    cache: PathBuf,
    key: String,
}

impl Source {
    /// A recovered assembly, if it is still the file Cpp2IL wrote.
    fn assembly(&self, name: &str) -> Result<PathBuf, String> {
        // The key becomes part of a path.
        if self.key.is_empty() || !self.key.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "{} names no folder of assemblies",
                self.path.display()
            ));
        }
        let entry = self.cache.join(&self.key);
        let gone = || {
            format!(
                "the recovered {name} is no longer in {}; {DUMP_AGAIN}",
                entry.display()
            )
        };
        // It lists plain file names, so no other name gets past it.
        let files: BTreeMap<String, u64> =
            parse(&entry.join("complete.json")).map_err(|_| gone())?;
        let path = entry.join("assemblies").join(name);
        let size = std::fs::metadata(&path).ok().map(|about| about.len());
        match files.get(name) {
            Some(stored) if Some(*stored) == size => Ok(path),
            _ => Err(gone()),
        }
    }
}

fn is_confirmed(method: &MappedMethod) -> bool {
    matches!(
        method.link,
        Link::Joined {
            address: AddressCheck::Confirmed,
            ..
        }
    )
}

fn confirmed_rva(method: &MappedMethod) -> Option<u64> {
    method.native_rva.filter(|_| is_confirmed(method))
}

fn describe(method: &MappedMethod) -> String {
    format!("{}.{}: {}", method.class, method.name, method.signature)
}

fn select<'a>(map: &'a RecoveredMap, wanted: &Wanted) -> Result<&'a MappedMethod, Fallback> {
    let method = match (wanted.rva, wanted.name) {
        (Some(rva), name) => at_address(map, rva, name)?,
        (None, Some(name)) => match named(map.methods.iter(), name)[..] {
            [one] => one,
            [] => {
                return Err(Fallback::new(
                    "unmatched",
                    format!("the recovered assemblies have no method `{name}`"),
                ));
            }
            ref several => {
                return Err(ambiguous(
                    &format!("`{name}` matches more than one recovered method"),
                    several,
                    "give the address of one",
                ));
            }
        },
        (None, None) => return Err(Fallback::new("unmatched", "no method was named")),
    };
    check(method).map(|()| method)
}

fn at_address<'a>(
    map: &'a RecoveredMap,
    rva: u64,
    name: Option<&str>,
) -> Result<&'a MappedMethod, Fallback> {
    let here: Vec<&MappedMethod> = map.at_rva(rva).collect();
    match here[..] {
        [one] => return Ok(one),
        [] => {}
        _ => {
            let chosen = name.map(|name| named(here.iter().copied(), name));
            if let Some([one]) = chosen.as_deref() {
                return Ok(one);
            }
            return Err(ambiguous(
                &format!("more than one recovered method has its code at {rva:#x}"),
                &here,
                "give `function` as Type.Method too",
            ));
        }
    }
    // None is certain, so this only finds the reason.
    let claims = map.methods.iter().find(|m| m.native_rva == Some(rva));
    claims.ok_or_else(|| {
        Fallback::new(
            "unmatched",
            format!("no recovered method starts at {rva:#x}"),
        )
    })
}

fn ambiguous(what: &str, methods: &[&MappedMethod], fix: &str) -> Fallback {
    let shown: Vec<String> = methods
        .iter()
        .take(SHOWN)
        .map(|m| match confirmed_rva(m) {
            Some(rva) => format!("{} at {rva:#x}", describe(m)),
            None => describe(m),
        })
        .collect();
    let more = match methods.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!("; and {more} more"),
    };
    Fallback::new(
        "ambiguous",
        format!("{what} ({}{more}); {fix}", shown.join("; ")),
    )
}

/// The methods that `Type.Method`, `Namespace.Type::Method` or a bare method name stands
/// for. A full type name wins over the end of a longer one, and exact case over any case.
fn named<'a>(methods: impl Iterator<Item = &'a MappedMethod>, name: &str) -> Vec<&'a MappedMethod> {
    let (class, member) = managed::split_member(name);
    let plain = managed::plain(member);
    let mut found: Vec<&MappedMethod> = methods
        .filter(|m| m.name == member || managed::plain(&m.name) == plain)
        .filter(|m| class.is_none_or(|class| managed::same_type(&m.class, class)))
        .collect();
    let mut prefer = |test: &dyn Fn(&MappedMethod) -> bool| {
        if found.iter().any(|m| test(m)) {
            found.retain(|m| test(m));
        }
    };
    if let Some(class) = class.map(managed::plain) {
        prefer(&|m| managed::plain(&m.class) == class);
    }
    prefer(&|m| m.name == member);
    found
}

/// Whether the IL of a method may stand for its native code, and if not, why.
fn check(method: &MappedMethod) -> Result<(), Fallback> {
    if method.is_usable() {
        return Ok(());
    }
    // The dump leaves out abstract methods, so this says more than that it has no match.
    if method.body_state == Some(BodyState::NoBody) {
        return Err(Fallback::of(
            method,
            "no_body",
            "it has no body in the recovered assembly, as for an abstract or extern method",
        ));
    }
    let (status, reason) = match &method.link {
        Link::Unmatched { reason } => match reason {
            Unmatched::TypeMissing => ("unmatched", "the dump has no such type"),
            Unmatched::TypeWithoutMethods => {
                ("unmatched", "the dump keeps no methods of this type")
            }
            Unmatched::MethodMissing => ("unmatched", "the dump's type has no such method"),
            Unmatched::SignatureMismatch => (
                "unmatched",
                "the dump has the method only with another signature",
            ),
            Unmatched::TypeAmbiguous => ("ambiguous", "the dump has several types it could be in"),
            Unmatched::MethodAmbiguous => ("ambiguous", "the dump has several methods it could be"),
        },
        Link::Joined { address, .. } => match address {
            AddressCheck::Mismatch => (
                "mismatch",
                "the dump and Cpp2IL give it different addresses, so its IL can be another method's",
            ),
            AddressCheck::OnlyRecovered | AddressCheck::OnlyDump | AddressCheck::None => (
                "unconfirmed",
                "the dump and Cpp2IL do not both give its address",
            ),
            AddressCheck::Confirmed => match method.body_state {
                Some(BodyState::Stub) => ("stub", "Cpp2IL wrote only a placeholder for its body"),
                Some(BodyState::Failed) => ("failed", "Cpp2IL could not recover its body"),
                // A recovered one is usable, and one without a body was handled above.
                Some(BodyState::Recovered | BodyState::NoBody) | None => (
                    "undetermined",
                    "its body can be either recovered or a placeholder",
                ),
            },
        },
    };
    Err(Fallback::of(method, status, reason))
}

/// Says that a view reads native code although there is IL for the method.
pub(crate) fn native_view(method: &MappedMethod, view: &str) -> Fallback {
    Fallback::of(
        method,
        "native_view",
        format!("view={view} reads the native code; view=pseudocode gives the recovered C#"),
    )
}

#[cfg(test)]
#[path = "../../makingrest-static/tests/cpp2il_dll/mod.rs"]
mod cpp2il_dll;

#[cfg(test)]
pub(crate) mod tests {
    use super::cpp2il_dll::*;
    use super::*;
    use crate::analysis::{Analysis, DecompileRequest, DirectAnalysis};
    use crate::backends::AnalysisTools;
    use crate::probe::tests::tiny_pe;
    use makingrest_dump::adapters;
    use makingrest_dump::il2cpp::recovered::map_recovered;
    use std::time::Duration;

    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const DLL: &str = "Assembly-CSharp.dll";
    const CODE: &str = "public void Hit(float amount) { /* recovered */ }";

    /// A game, its dump, and the assembly recovered from it.
    pub(crate) struct Game {
        dir: tempfile::TempDir,
    }

    impl Game {
        pub(crate) fn new() -> Self {
            let game = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            std::fs::create_dir_all(game.path("game/Game_Data")).unwrap();
            std::fs::create_dir_all(game.path("dumps/il2cpp-1")).unwrap();
            std::fs::create_dir_all(game.recovered().parent().unwrap()).unwrap();
            let mut exe = tiny_pe(false);
            exe.push(1);
            std::fs::write(game.exe(), exe).unwrap();
            std::fs::write(game.library(), tiny_pe(false)).unwrap();
            let bytes = recovered_assembly();
            std::fs::write(game.recovered(), &bytes).unwrap();
            let complete = json!({ DLL: bytes.len() }).to_string();
            let entry = game.path("dumps/cpp2il").join(KEY);
            std::fs::write(entry.join("complete.json"), complete).unwrap();
            let model =
                adapters::il2cpp::parse(include_str!("../../../fixtures/dumps/il2cpp/dump.cs"));
            let mut map = map_recovered(&entry.join("assemblies"), &model.unwrap()).unwrap();
            map.origin = Some(Origin {
                library_sha256: BinaryId::of_file(&game.library()).unwrap().0,
                cache_key: KEY.to_string(),
            });
            game.save(&map);
            // `Game.Entity.Hit` and `Game.Player.OnDisable`, as dnSpyEx would write them.
            game.cache_code(0x0600_0004, CODE);
            game.cache_code(0x0600_0008, "private void OnDisable() { }");
            game
        }

        pub(crate) fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn exe(&self) -> PathBuf {
            self.path("game/Game.exe")
        }

        pub(crate) fn library(&self) -> PathBuf {
            self.path("game/GameAssembly.dll")
        }

        fn recovered(&self) -> PathBuf {
            let entry = self.path("dumps/cpp2il").join(KEY);
            entry.join("assemblies").join(DLL)
        }

        pub(crate) fn map_file(&self) -> PathBuf {
            self.path("dumps/il2cpp-1").join(MAP_FILE)
        }

        fn save(&self, map: &RecoveredMap) {
            std::fs::write(self.map_file(), serde_json::to_vec(map).unwrap()).unwrap();
        }

        pub(crate) fn change(&self, change: impl FnOnce(&mut RecoveredMap)) {
            let mut map = parse(&self.map_file()).unwrap();
            change(&mut map);
            self.save(&map);
        }

        /// Gives the library a timestamp and size, and makes the map one of that build.
        pub(crate) fn set_build(&self, timestamp: u32, size: u32) {
            let mut bytes = tiny_pe(false);
            bytes[0x88..0x8c].copy_from_slice(&timestamp.to_le_bytes());
            bytes[0x98 + 56..0x98 + 60].copy_from_slice(&size.to_le_bytes());
            std::fs::write(self.library(), bytes).unwrap();
            let hash = BinaryId::of_file(&self.library()).unwrap().0;
            self.change(|map| map.origin.as_mut().unwrap().library_sha256 = hash);
        }

        /// The direct engine with this game's dumps and no external tools.
        pub(crate) fn engine(&self) -> DirectAnalysis {
            let dotnet = DotnetAnalysis::new(None, self.path("cache"), Duration::from_secs(1));
            DirectAnalysis::with_parts(AnalysisTools::default(), dotnet)
                .with_dumps(self.path("dumps"))
        }

        fn cache_code(&self, token: u32, code: &str) {
            let sha = BinaryId::of_file(&self.recovered()).unwrap().0;
            let tokens = self.path("cache/dotnet-v1").join(sha).join("tokens");
            std::fs::create_dir_all(&tokens).unwrap();
            std::fs::write(tokens.join(format!("{token:08x}-cs.txt")), code).unwrap();
        }

        fn read(
            &self,
            path: PathBuf,
            function: Option<&str>,
            address: Option<u64>,
            view: &str,
        ) -> Result<Value, String> {
            let request = DecompileRequest {
                path,
                function: function.map(str::to_string),
                address,
                view: view.to_string(),
                limit: None,
            };
            self.engine().decompile(&request, &|| false)
        }

        fn named(&self, function: &str) -> Result<Value, String> {
            self.read(self.library(), Some(function), None, "pseudocode")
        }

        fn at(&self, address: u64) -> Result<Value, String> {
            self.read(self.library(), None, Some(address), "pseudocode")
        }

        fn assembly_of(&self, function: &str) -> Value {
            self.read(self.library(), Some(function), None, "assembly")
                .unwrap()
        }
    }

    /// The tokens in it start at 0x06000004, unlike those of the game.
    fn recovered_assembly() -> Vec<u8> {
        let void: &[u8] = &[VOID];
        let float: &[u8] = &[FLOAT];
        let out_player = [vec![0x10], class(1)].concat();
        let entity = vec![
            method("Hit", &[void, float])
                .token(0x0600_0A01)
                .at(0x1000, 0x40)
                .body(recovered()),
            method("Dispose", &[void])
                .token(0x0600_0A02)
                .at(0x1100, 3)
                .body(stub()),
        ];
        let player = vec![
            // The dump has it at 0x1200.
            method("Hit", &[void, float])
                .token(0x0600_0B01)
                .at(0x1250, 0x50)
                .body(recovered()),
            method("Hit", &[void, float, &class(2)])
                .token(0x0600_0B02)
                .at(0x1300, 0x60)
                .body(failed()),
            method("OnDisable", &[void])
                .token(0x0600_0B03)
                .at(0x1100, 3)
                .body(with_issue()),
            method("TryFind", &[&[BOOL], &out_player, &[STRING]])
                .fixed()
                .token(0x0600_0B04)
                .at(0x1400, 0x70)
                .body(getter()),
            method("Added", &[void]).at(0x1A00, 1).body(recovered()),
            method("Think", &[void]),
        ];
        let mut stats = ty("", "Stats", Vec::new());
        stats.outer = Some(1);
        let other = vec![method("Hit", &[void]).at(0x1B00, 1).body(recovered())];
        let types = vec![
            ty("Game", "Entity", entity),
            ty("Game", "Player", player),
            stats,
            ty("Elsewhere", "Entity", other),
        ];
        assembly("Assembly-CSharp", true, types)
    }

    fn assert_falls_back(result: Result<Value, String>, status: &str, why: &str) {
        let error = result.unwrap_err();
        assert!(error.contains("Zword"), "{error}");
        assert!(
            error.contains(&format!("recovered IL was not used ({status})")),
            "{error}"
        );
        assert!(error.contains(why), "{error}");
    }

    #[test]
    fn a_recovered_method_is_read_by_its_renumbered_token() {
        let game = Game::new();
        for result in [
            game.named("Game.Entity.Hit"),
            game.named("Game.Entity::Hit"),
            game.at(0x1000),
            game.at(0x1_4000_1000),
            game.named("0x1000"),
            game.named("GameAssembly.dll+0x1000"),
            game.read(game.exe(), Some("Game.Entity.Hit"), None, "pseudocode"),
        ] {
            let value = result.unwrap();
            assert_eq!(value["pseudocode"], CODE);
            assert_eq!(value["source"], "cpp2il-recovered-il");
            assert_eq!(value["function"], "Game.Entity.Hit");
            assert_eq!(value["rva"], "0x1000");
            assert_eq!(value["address"], "0x140001000");
            assert_eq!(value["issues"], 0);
            let il = &value["recovered_il"];
            assert_eq!(il["used"], true);
            assert_eq!(il["output_token"], "0x06000004");
            assert_eq!(il["original_token"], "0x06000a01");
            assert_eq!(
                Path::new(il["assembly"].as_str().unwrap()),
                game.recovered()
            );
        }
    }

    #[test]
    fn issues_are_reported() {
        let value = Game::new().named("Player.OnDisable").unwrap();
        assert_eq!(value["issues"], 1);
        assert_eq!(value["rva"], "0x1100");
        let note = value["note"].as_str().unwrap();
        assert!(note.contains("NoteDecompilerIssue"), "{note}");
    }

    #[test]
    fn what_was_not_recovered_falls_back_with_the_reason() {
        let game = Game::new();
        for (result, status, why) in [
            (game.named("Entity.Dispose"), "stub", "placeholder"),
            (game.at(0x1300), "failed", "could not recover"),
            (game.named("Player.Think"), "no_body", "abstract"),
            (game.named("Player.TryFind"), "undetermined", "either"),
            (game.at(0x1250), "mismatch", "different addresses"),
            (game.named("Player.Added"), "unmatched", "no such method"),
            (game.named("Player.Gone"), "unmatched", "no method"),
            (game.at(0x1010), "unmatched", "no recovered method starts"),
        ] {
            assert_falls_back(result, status, why);
        }
        game.change(|map| {
            for method in &mut map.methods {
                if let Link::Joined { address, .. } = &mut method.link {
                    *address = AddressCheck::OnlyRecovered;
                }
            }
        });
        let result = game.named("Game.Entity.Hit");
        assert_falls_back(result, "unconfirmed", "do not both");
    }

    #[test]
    fn a_fallback_reads_the_native_code_at_the_mapped_address() {
        let game = Game::new();
        let value = game.assembly_of("Entity.Dispose");
        assert_eq!(value["rva"], "0x1100");
        assert_eq!(value["recovered_il"]["used"], false);
        assert_eq!(value["recovered_il"]["status"], "stub");
        // Native views stay native, and the name still finds the address.
        let value = game.assembly_of("Game.Entity.Hit");
        assert_eq!(value["rva"], "0x1000");
        assert_eq!(value["recovered_il"]["status"], "native_view");
        // An address the dump contradicts is not used.
        game.change(|map| {
            map.methods
                .retain(|m| m.name != "Hit" || m.native_rva == Some(0x1250));
        });
        let mismatch = game.read(game.library(), Some("Player.Hit"), None, "assembly");
        let error = mismatch.unwrap_err();
        assert!(error.contains("(mismatch)"), "{error}");
    }

    #[test]
    fn ambiguous_names_and_addresses_are_not_guessed() {
        let game = Game::new();
        assert_falls_back(game.named("Entity.Hit"), "ambiguous", "Elsewhere.Entity");
        assert_falls_back(game.named("Player.Hit"), "ambiguous", "at 0x1300");
        assert_falls_back(game.at(0x1100), "ambiguous", "Game.Player.OnDisable");
        // A name chooses between methods that share an address.
        let both = |name| game.read(game.library(), Some(name), Some(0x1100), "pseudocode");
        assert_eq!(both("Player.OnDisable").unwrap()["issues"], 1);
        assert_falls_back(both("Entity.Dispose"), "stub", "placeholder");
    }

    #[test]
    fn a_map_is_used_only_for_its_own_library() {
        let game = Game::new();
        let hit = || game.named("Game.Entity.Hit");
        let exe = BinaryId::of_file(&game.exe()).unwrap().0;
        let origin = parse::<RecoveredMap>(&game.map_file()).unwrap().origin;
        game.change(|map| {
            map.binary_id = Some(exe);
            map.origin = None;
        });
        assert_falls_back(hit(), "missing_map", "older MakingRest");
        // The game was updated, but its exe is the same.
        game.change(|map| {
            map.origin = origin.clone().map(|origin| Origin {
                library_sha256: "0".repeat(64),
                ..origin
            });
        });
        assert_falls_back(hit(), "missing_map", "another version");
        game.change(|map| {
            map.origin = origin;
            map.schema = SCHEMA + 1;
        });
        assert_falls_back(hit(), "missing_map", "its schema");
        std::fs::write(game.map_file(), "{").unwrap();
        assert_falls_back(hit(), "missing_map", "cannot be used");
        std::fs::remove_file(game.map_file()).unwrap();
        assert_falls_back(hit(), "missing_map", "dump game");
    }

    #[test]
    fn missing_or_changed_assemblies_fall_back() {
        let game = Game::new();
        let hit = || game.named("Game.Entity.Hit");
        game.change(|map| {
            let wanted = map.methods.iter_mut().find(|m| m.class == "Game.Entity");
            wanted.unwrap().output_token = 0x0600_0005;
        });
        assert_falls_back(hit(), "unavailable", "is not Game.Entity.Hit");
        std::fs::write(game.recovered(), "cut short").unwrap();
        assert_falls_back(hit(), "unavailable", "no longer in");
        std::fs::remove_file(game.recovered()).unwrap();
        assert_falls_back(hit(), "unavailable", "no longer in");
        game.change(|map| map.origin.as_mut().unwrap().cache_key = "../x".to_string());
        assert_falls_back(hit(), "unavailable", "names no folder");
    }

    #[test]
    fn other_programs_are_not_affected() {
        let game = Game::new();
        // A managed assembly is read directly.
        let managed = game
            .read(
                game.recovered(),
                Some("Game.Entity.Hit"),
                None,
                "pseudocode",
            )
            .unwrap();
        assert!(managed.to_string().contains("recovered */"), "{managed}");
        assert!(managed.get("recovered_il").is_none(), "{managed}");
        assert_ne!(managed["source"], "cpp2il-recovered-il");
        // A native program that is no Unity player.
        let other = game.path("other.exe");
        std::fs::write(&other, tiny_pe(false)).unwrap();
        let error = game
            .read(other, Some("Game.Entity.Hit"), None, "pseudocode")
            .unwrap_err();
        assert!(!error.contains("recovered IL"), "{error}");
    }
}
