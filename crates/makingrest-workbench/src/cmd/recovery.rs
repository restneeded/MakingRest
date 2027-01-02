//! Recovers the method bodies of an IL2CPP game with Cpp2IL after its dump was imported, and
//! maps them to the dump's methods. Nothing here can fail the dump: a problem is reported
//! beside it.

use crate::common;
use makingrest_dump::EngineModel;
use makingrest_dump::il2cpp::recovered::{MAP_FILE, Origin, map_recovered};
use makingrest_payload::Payload;
use makingrest_static::PeFile;
use makingrest_wbcore::menu::sha256_hex;
use makingrest_wbcore::{BinaryId, TypedFailure, WbResult};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const LOG: &str = "cpp2il.log";
const OPTIONS: [&str; 4] = [
    "--output-as",
    "dll_il_recovery",
    "--use-processor",
    "attributeinjector",
];
/// Changes when a stored result of an earlier version of this code is no use.
const CACHE_SCHEMA: u32 = 1;

/// How Cpp2IL learns the game's version of Unity, which it cannot work without.
pub enum UnitySource {
    /// It finds the version in the game's own folder. `exe` has no extension.
    Game { dir: PathBuf, exe: String },
    /// Only some of the game's files are here, and this is the version they name.
    Version(String),
    /// They name none, and why.
    Unknown(String),
}

/// A failure and the stage it happened in.
struct Failed {
    stage: &'static str,
    failure: Box<TypedFailure>,
    log: Option<PathBuf>,
}

impl Failed {
    fn at(stage: &'static str) -> impl Fn(TypedFailure) -> Self {
        move |failure| Self {
            stage,
            failure: Box::new(failure),
            log: None,
        }
    }
}

/// Removes what an earlier dump into `out_dir` recovered.
pub fn clear(out_dir: &Path) {
    for name in [MAP_FILE, LOG] {
        let _ = std::fs::remove_file(out_dir.join(name));
    }
}

/// Recovers the methods of the game that `model` is a dump of, and adds `recovery`,
/// `recovery_skipped` or `recovery_error` to `report`. The map goes into `out_dir`, and what
/// Cpp2IL wrote into `cache`.
pub fn add_to_report(
    report: &mut Value,
    payload: &Payload,
    (assembly, metadata): (&Path, &Path),
    unity: &UnitySource,
    model: &EngineModel,
    out_dir: &Path,
    cache: &Path,
) {
    if let UnitySource::Unknown(why) = unity {
        report["recovery_skipped"] = json!({
            "stage": "unity_version",
            "message": why,
            "fix": "the dump is complete without it; to recover method bodies too, dump where UnityPlayer.dll can be read",
        });
        return;
    }
    match recover(payload, assembly, metadata, unity, model, out_dir, cache) {
        Ok(recovery) => report["recovery"] = recovery,
        Err(failed) => {
            let mut error = json!({
                "stage": failed.stage,
                "code": failed.failure.code,
                "message": failed.failure.message,
                "fix": failed.failure.fix,
            });
            if let Some(log) = failed.log {
                error["log"] = json!(log);
            }
            report["recovery_error"] = error;
        }
    }
}

fn recover(
    payload: &Payload,
    assembly: &Path,
    metadata: &Path,
    unity: &UnitySource,
    model: &EngineModel,
    out_dir: &Path,
    cache: &Path,
) -> Result<Value, Failed> {
    let tool = payload
        .resolve("cpp2il")
        .map_err(common::payload_error)
        .map_err(Failed::at("payload"))?;
    let cached = |e| Failed::at("cache")(e);
    let key = cache_key(&tool.version, &tool.path, assembly, metadata, unity).map_err(cached)?;
    // Cpp2IL runs in a folder of its own, so no path may depend on this one.
    let entry = absolute(&cache.join(&key)).map_err(cached)?;
    let reused = is_complete(&entry);
    if !reused {
        let partial = entry.with_file_name(format!("{key}.partial-{}", std::process::id()));
        let result = run(
            &tool.path, assembly, metadata, unity, &partial, &entry, out_dir,
        );
        let _ = std::fs::remove_dir_all(&partial);
        result?;
    }
    let assemblies = entry.join("assemblies");
    let mut map = map_recovered(&assemblies, model).map_err(Failed::at("map"))?;
    map.origin = Some(Origin {
        library_sha256: hash(assembly).map_err(Failed::at("map"))?,
        cache_key: key,
    });
    let path = out_dir.join(MAP_FILE);
    serde_json::to_vec(&map)
        .map_err(std::io::Error::from)
        .and_then(|bytes| std::fs::write(&path, bytes))
        .map_err(|e| {
            let _ = std::fs::remove_file(&path);
            Failed::at("map")(write_failed(&path, &e))
        })?;
    Ok(json!({
        "map": path,
        "assemblies": assemblies,
        "assembly_count": map.assemblies.len(),
        "ignored": map.ignored,
        "summary": map.summary,
        "cached": reused,
        "cpp2il": tool.path,
        "cpp2il_version": tool.version,
    }))
}

/// Runs Cpp2IL in `partial`, and moves what it wrote to `entry` only when it succeeded.
fn run(
    tool: &Path,
    assembly: &Path,
    metadata: &Path,
    unity: &UnitySource,
    partial: &Path,
    entry: &Path,
    out_dir: &Path,
) -> Result<(), Failed> {
    let cache = Failed::at("cache");
    // Cpp2IL loads plugins from the folder it runs in, so that one is new and empty.
    let work = partial.join("work");
    let assemblies = partial.join("assemblies");
    let _ = std::fs::remove_dir_all(partial);
    for dir in [&work, &assemblies] {
        std::fs::create_dir_all(dir).map_err(|e| cache(write_failed(dir, &e)))?;
    }
    let args = arguments(
        &assemblies,
        &absolute(assembly).map_err(&cache)?,
        &absolute(metadata).map_err(&cache)?,
        unity,
    )
    .map_err(&cache)?;
    let log = out_dir.join(LOG);
    let (stdout, stderr) = File::create(&log)
        .and_then(|file| Ok((file.try_clone()?, file)))
        .map_err(|e| cache(write_failed(&log, &e)))?;
    // It asks for what it cannot find out, and nobody is there to answer.
    let status = Command::new(tool)
        .args(args)
        .current_dir(&work)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .status();
    let problem = match status {
        Err(e) => Some(format!("could not run {}: {e}", tool.display())),
        Ok(status) if !status.success() => Some(format!("Cpp2IL exited with {:?}", status.code())),
        Ok(_) => match listing(&assemblies) {
            Ok(files) if files.keys().any(|name| is_dll(name)) => None,
            _ => Some("Cpp2IL wrote no assemblies".to_string()),
        },
    };
    if let Some(problem) = problem {
        return Err(Failed {
            stage: "run",
            failure: Box::new(TypedFailure::new(
                "RecoveryToolFailed",
                format!("{problem}; log: {}", log.display()),
                "the imported dump is complete without the recovered method bodies; read the log for why Cpp2IL failed",
            )),
            log: Some(log),
        });
    }
    let _ = std::fs::remove_dir_all(&work);
    let marker = partial.join("complete.json");
    listing(&assemblies)
        .and_then(|files| Ok(serde_json::to_vec(&files)?))
        .and_then(|bytes| std::fs::write(&marker, bytes))
        .map_err(|e| cache(write_failed(&marker, &e)))?;
    // What is there is incomplete, unless another dump of the same game finished just now.
    if !is_complete(entry) {
        let _ = std::fs::remove_dir_all(entry);
        if let Err(e) = std::fs::rename(partial, entry)
            && !is_complete(entry)
        {
            return Err(cache(write_failed(entry, &e)));
        }
    }
    Ok(())
}

fn arguments(
    output: &Path,
    assembly: &Path,
    metadata: &Path,
    unity: &UnitySource,
) -> WbResult<Vec<OsString>> {
    let mut args: Vec<OsString> = vec!["--output-to".into(), output.into()];
    args.extend(OPTIONS.map(OsString::from));
    match unity {
        UnitySource::Game { dir, exe } => {
            args.extend(["--game-path".into(), absolute(dir)?.into()]);
            args.extend(["--exe-name".into(), exe.into()]);
        }
        UnitySource::Version(version) => {
            args.extend(["--force-binary-path".into(), assembly.into()]);
            args.extend(["--force-metadata-path".into(), metadata.into()]);
            args.extend(["--force-unity-version".into(), version.into()]);
        }
        UnitySource::Unknown(why) => {
            return Err(TypedFailure::invalid_argument(
                why,
                "pass the version of Unity",
            ));
        }
    }
    Ok(args)
}

/// Names a result by everything it depends on. The game's folder is not part of it, because
/// its files are.
fn cache_key(
    version: &str,
    tool: &Path,
    assembly: &Path,
    metadata: &Path,
    unity: &UnitySource,
) -> WbResult<String> {
    let unity = match unity {
        UnitySource::Version(version) => version,
        _ => "game-path",
    };
    let inputs = json!([
        CACHE_SCHEMA,
        version,
        hash(tool)?,
        hash(assembly)?,
        hash(metadata)?,
        OPTIONS,
        unity
    ]);
    Ok(sha256_hex(inputs.to_string().as_bytes())[..32].to_string())
}

fn hash(path: &Path) -> WbResult<String> {
    BinaryId::of_file(path).map(|id| id.0).map_err(|e| {
        TypedFailure::new(
            "HashFailed",
            format!("could not hash {}: {e}", path.display()),
            "check file permissions",
        )
    })
}

/// Whether `entry` still has every file that Cpp2IL wrote.
fn is_complete(entry: &Path) -> bool {
    let stored = std::fs::read(entry.join("complete.json")).ok();
    let stored = stored.and_then(|b| serde_json::from_slice::<BTreeMap<String, u64>>(&b).ok());
    stored.is_some_and(|files| listing(&entry.join("assemblies")).is_ok_and(|now| now == files))
}

/// The files directly in `dir`, with their sizes.
fn listing(dir: &Path) -> std::io::Result<BTreeMap<String, u64>> {
    let mut files = BTreeMap::new();
    for file in std::fs::read_dir(dir)? {
        let file = file?;
        let about = file.metadata()?;
        if about.is_file() {
            let name = file.file_name().to_string_lossy().into_owned();
            files.insert(name, about.len());
        }
    }
    Ok(files)
}

fn is_dll(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".dll")
}

fn absolute(path: &Path) -> WbResult<PathBuf> {
    std::path::absolute(path).map_err(|e| write_failed(path, &e))
}

fn write_failed(path: &Path, e: &std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "DumpWriteFailed",
        format!("could not write to {}: {e}", path.display()),
        "check the workbench folder is writable and has free space",
    )
}

/// The version of Unity that a Unity player, as UnityPlayer.dll is, names in its version
/// resource.
pub fn unity_version(player: &Path) -> Option<String> {
    let pe = PeFile::open(player).ok()?;
    pe.resources()
        .iter()
        .filter(|resource| resource.type_name == "version")
        .find_map(|resource| {
            let bytes = pe.read_at_rva(resource.rva?, resource.size.min(64 * 1024) as usize)?;
            let units = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair));
            version_in(&String::from_utf16_lossy(&units.collect::<Vec<_>>()))
        })
}

/// Finds `2021.3.16f1`, or else the start of `2021.3.16.5001234`. Only Unity's numbers start
/// with a year or with 6000, so another program's version is not taken for one.
fn version_in(text: &str) -> Option<String> {
    let words = || text.split(|c: char| !c.is_ascii_alphanumeric() && c != '.');
    let parse = |word: &str, full: bool| {
        let mut parts = word.splitn(3, '.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next()?.parse().ok()?;
        let rest = parts.next()?;
        let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
        let (patch, rest) = rest.split_at(digits(rest));
        let patch: u32 = patch.parse().ok()?;
        if !full {
            let known = (2017..2100).contains(&major) || (6000..7000).contains(&major);
            return (known && rest.starts_with('.')).then(|| format!("{major}.{minor}.{patch}"));
        }
        let kind = rest.chars().next().filter(|c| "abfpx".contains(*c))?;
        let build = &rest[1..];
        let build: u32 = build[..digits(build)].parse().ok()?;
        (major >= 5).then(|| format!("{major}.{minor}.{patch}{kind}{build}"))
    };
    words()
        .find_map(|word| parse(word, true))
        .or_else(|| words().find_map(|word| parse(word, false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_version_of_unity() {
        for (text, version) in [
            (
                "FileVersion\0\u{0}2021.3.16.5001234\0ProductVersion\u{0}2021.3.16f1 (4016570cf34f)\0",
                Some("2021.3.16f1"),
            ),
            (
                "Unity Version\u{0}6000.0.23f1_1c4764c07fb4",
                Some("6000.0.23f1"),
            ),
            ("2022.3.5f1c1", Some("2022.3.5f1")),
            ("FileVersion\u{0}2019.4.1.15294\0", Some("2019.4.1")),
            ("5.6.7f1", Some("5.6.7f1")),
            ("10.0.28000.1 (WinBuild.160101.0800)", None),
            ("1.2.3.4", None),
            ("2021.3", None),
            ("2021.3.f1", None),
            ("", None),
        ] {
            assert_eq!(version_in(text).as_deref(), version, "{text:?}");
        }
    }

    #[test]
    fn another_program_has_no_version_of_unity() {
        assert_eq!(unity_version(&std::env::current_exe().unwrap()), None);
        assert_eq!(unity_version(Path::new("no such file")), None);
    }

    #[test]
    fn a_local_game_is_read_from_its_own_folder() {
        let unity = UnitySource::Game {
            dir: r"C:\Games\My Game".into(),
            exe: "My Game".into(),
        };
        let args = arguments(
            Path::new(r"C:\out"),
            Path::new(r"C:\Games\My Game\GameAssembly.dll"),
            Path::new(r"C:\global-metadata.dat"),
            &unity,
        )
        .unwrap();
        let expected = [
            "--output-to",
            r"C:\out",
            "--output-as",
            "dll_il_recovery",
            "--use-processor",
            "attributeinjector",
            "--game-path",
            r"C:\Games\My Game",
            "--exe-name",
            "My Game",
        ];
        assert_eq!(args, expected);
    }

    #[test]
    fn a_result_depends_on_each_input() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let (a, b, c, d) = (file("a"), file("b"), file("c"), file("d"));
        let forced = |version: &str| UnitySource::Version(version.into());
        let unity = forced("2021.3.16f1");
        let keys = [
            cache_key("1", &a, &b, &c, &unity),
            cache_key("2", &a, &b, &c, &unity),
            cache_key("1", &d, &b, &c, &unity),
            cache_key("1", &a, &d, &c, &unity),
            cache_key("1", &a, &b, &d, &unity),
            cache_key("1", &a, &b, &c, &forced("2021.3.17f1")),
        ]
        .map(Result::unwrap);
        let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), keys.len());
        assert_eq!(keys[0], cache_key("1", &a, &b, &c, &unity).unwrap());
    }
}
