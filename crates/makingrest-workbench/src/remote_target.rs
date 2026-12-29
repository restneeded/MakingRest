//! The game a DMA run declared on the paired machine, and local copies of its files.

use crate::common;
use makingrest_control::StopSignal;
use makingrest_remote::RemoteDesktop;
use makingrest_remote::protocol::MAX_TARGET_FILE_BYTES;
use makingrest_wbcore::menu::sha256_hex;
use makingrest_wbcore::workbench::{
    REMOTE_ENDPOINT_ENV, REMOTE_GAME_DIR_ENV, REMOTE_TARGET_EXE_ENV,
};
use makingrest_wbcore::{Mode, TypedFailure, WbResult};
use std::path::{Path, PathBuf};

/// The game a DMA run declared on the paired machine. Its paths are that machine's.
pub struct RemoteGame {
    exe: String,
    /// The folder the agent may read in.
    dir: String,
    /// The folder the program itself is in.
    exe_dir: String,
    exe_name: String,
    endpoint: Option<String>,
}

impl RemoteGame {
    /// The declared game, unless `target` names a file on this machine. A pid is no reason
    /// to stay local: in a DMA run the game's pid belongs to the paired machine.
    pub fn declared(target: &str) -> Option<Self> {
        Self::declared_unless_local(Path::new(target))
    }

    fn declared_unless_local(target: &Path) -> Option<Self> {
        let var = |name: &str| {
            let value = std::env::var(name).ok()?;
            Some(value.trim().to_string()).filter(|v| !v.is_empty())
        };
        let mode = var("MAKINGREST_MODE")?.parse::<Mode>().ok()?;
        if mode != Mode::Dma || target.is_file() {
            return None;
        }
        let exe = var(REMOTE_TARGET_EXE_ENV)?;
        let (exe_dir, exe_name) = exe.rsplit_once(['\\', '/'])?;
        let (exe_dir, exe_name) = (exe_dir.to_string(), exe_name.to_string());
        Some(Self {
            dir: var(REMOTE_GAME_DIR_ENV).unwrap_or_else(|| exe_dir.clone()),
            endpoint: var(REMOTE_ENDPOINT_ENV),
            exe,
            exe_dir,
            exe_name,
        })
    }

    /// The program's path on the paired machine.
    pub fn exe(&self) -> &str {
        &self.exe
    }

    pub fn exe_name(&self) -> &str {
        &self.exe_name
    }

    /// Names this game's folders here. It is not the program's hash, because a Unity
    /// launcher can stay the same while GameAssembly.dll changes.
    pub fn key(&self) -> String {
        sha256_hex(self.exe.to_lowercase().as_bytes())[..16].to_string()
    }

    /// Connects to the paired agent and declares this game to it.
    pub fn connect(&self) -> WbResult<RemoteFiles<'_>> {
        let agent = RemoteDesktop::connect_stored(self.endpoint.as_deref())?
            .with_target(Some(&self.exe), Some(&self.dir))?;
        Ok(RemoteFiles {
            game: self,
            agent,
            files: common::workbench_dir()
                .join("target-files")
                .join(self.key()),
        })
    }

    /// The full path on the paired machine of a file below the program's folder.
    fn path_of(&self, parts: &[&str]) -> String {
        // One spelling, because stored paths are compared as text.
        let dir = self.exe_dir.replace('/', "\\");
        let dir = dir.trim_end_matches('\\');
        format!("{dir}\\{}", parts.join("\\"))
    }

    /// The parts of `path` below the program's folder. `path` is relative to that folder, as
    /// the program's name is, or absolute and inside it. Case and the kind of separator do
    /// not matter.
    fn parts<'a>(&self, path: &'a str) -> WbResult<Vec<&'a str>> {
        let outside = || {
            TypedFailure::new(
                "OutsideTarget",
                format!("`{path}` is not inside the game program's folder"),
                format!(
                    "pass a path relative to `{}`, or an absolute path inside it, without `..`",
                    self.exe_dir
                ),
            )
        };
        let text = path.trim();
        let mut parts = split(text);
        if is_absolute(text) {
            let dir = split(&self.exe_dir);
            let inside = parts.len() >= dir.len()
                && parts
                    .iter()
                    .zip(&dir)
                    .all(|(a, b)| a.to_lowercase() == b.to_lowercase());
            if !inside {
                return Err(outside());
            }
            parts.drain(..dir.len());
        }
        // Windows drops dots and spaces at the end of a name, so `.. ` is `..` too. A colon
        // would name a drive or a stream.
        let unsafe_part = |part: &&str| part.trim_end_matches(['.', ' ']).is_empty();
        if parts.iter().any(|p| unsafe_part(p) || p.contains(':')) {
            return Err(outside());
        }
        if parts.is_empty() {
            return Err(TypedFailure::invalid_argument(
                format!("`{path}` does not name a file"),
                format!("pass a file such as `{}`", self.exe_name),
            ));
        }
        Ok(parts)
    }
}

/// A path without the prefix that turns off Windows path parsing.
fn plain(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

fn is_absolute(path: &str) -> bool {
    let path = plain(path);
    let bytes = path.as_bytes();
    path.starts_with(['\\', '/'])
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// The names in a path, whichever separators it uses.
fn split(path: &str) -> Vec<&str> {
    plain(path)
        .split(['\\', '/'])
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}

/// A connection that copies the declared game's files.
pub struct RemoteFiles<'a> {
    game: &'a RemoteGame,
    agent: RemoteDesktop,
    /// Where the copies go.
    files: PathBuf,
}

impl RemoteFiles<'_> {
    /// Copies a file in the program's folder to the same place under `files`.
    pub fn fetch(&self, parts: &[&str]) -> WbResult<PathBuf> {
        let dest = parts
            .iter()
            .fold(self.files.clone(), |path, part| path.join(part));
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                TypedFailure::new(
                    "DumpWriteFailed",
                    format!("could not create {}: {e}", parent.display()),
                    "check the workbench folder is writable",
                )
            })?;
        }
        let remote = self.game.path_of(parts);
        self.agent
            .fetch_target_file(&remote, &dest, MAX_TARGET_FILE_BYTES, &StopSignal::new())?;
        Ok(dest)
    }

    /// `fetch` for a file the game may not have. Without it there is no copy either: one from
    /// an earlier version of the game is removed.
    pub fn fetch_optional(&self, parts: &[&str]) -> WbResult<Option<PathBuf>> {
        match self.fetch(parts) {
            Ok(copy) => Ok(Some(copy)),
            Err(e) if e.code == "BadTargetPath" => {
                let stale = parts
                    .iter()
                    .fold(self.files.clone(), |path, part| path.join(part));
                match std::fs::remove_file(&stale) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(TypedFailure::new(
                        "DumpWriteFailed",
                        format!("could not remove the old copy {}: {e}", stale.display()),
                        "close whatever has the file open, then try again",
                    )),
                    _ => Ok(None),
                }
            }
            Err(e) => Err(e),
        }
    }
}

/// A binary to analyze, which may be on the paired machine.
#[derive(Debug)]
pub struct LocalCopy {
    /// The file to read on this machine.
    pub file: PathBuf,
    /// What to call the binary in anything stored: the path as it was given, or the full path
    /// on the paired machine when `file` is a copy.
    pub origin: PathBuf,
}

impl LocalCopy {
    /// A file on this machine, which is its own origin.
    pub fn local(path: &Path) -> Self {
        Self {
            file: path.to_path_buf(),
            origin: path.to_path_buf(),
        }
    }

    /// Whether the binary is on the paired machine, so that `origin` names no file here.
    pub fn is_copy(&self) -> bool {
        self.file != self.origin
    }
}

/// Finds `binary` on this machine. A local file is used as it is. In a DMA run that declared
/// a game, any other path names a file in the program's folder on the paired machine, which is
/// checked each time and copied again when it changed. Without such a game the path is used as
/// it is.
pub fn local_copy(binary: &Path) -> WbResult<LocalCopy> {
    let Some(game) = RemoteGame::declared_unless_local(binary) else {
        return Ok(LocalCopy::local(binary));
    };
    // A refused path never reaches the agent.
    let parts = game.parts(sendable(binary)?)?;
    Ok(LocalCopy {
        file: game.connect()?.fetch(&parts)?,
        origin: game.path_of(&parts).into(),
    })
}

fn sendable(path: &Path) -> WbResult<&str> {
    path.to_str().ok_or_else(|| {
        TypedFailure::invalid_argument(
            format!("`{}` is not valid Unicode", path.display()),
            "pass a path the paired machine can be sent as text",
        )
    })
}

/// The `origin` that `local_copy` would give `path` if it would copy it, without connecting.
/// `None` when the path is used as it is.
pub fn remote_path(path: &Path) -> Option<WbResult<PathBuf>> {
    let game = RemoteGame::declared_unless_local(path)?;
    let origin = sendable(path)
        .and_then(|text| game.parts(text))
        .map(|parts| game.path_of(&parts).into());
    Some(origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(exe_dir: &str) -> RemoteGame {
        RemoteGame {
            exe: format!("{exe_dir}\\Game.exe"),
            dir: r"D:\Games\My Game".into(),
            exe_dir: exe_dir.into(),
            exe_name: "Game.exe".into(),
            endpoint: None,
        }
    }

    #[test]
    fn paths_in_the_program_folder_map_to_their_parts() {
        let game = game(r"D:\Games\My Game\Bin");
        for (path, parts) in [
            ("Game.exe", &["Game.exe"][..]),
            (r"Plugins\x64\a.dll", &["Plugins", "x64", "a.dll"]),
            ("Plugins/x64/a.dll", &["Plugins", "x64", "a.dll"]),
            (r".\Plugins\\a.dll", &["Plugins", "a.dll"]),
            ("a..b.dll", &["a..b.dll"]),
            (r"D:\Games\My Game\Bin\Game.exe", &["Game.exe"]),
            ("d:/games/MY GAME/bin/Plugins/a.dll", &["Plugins", "a.dll"]),
            (r"\\?\D:\Games\My Game\Bin\Game.exe", &["Game.exe"]),
        ] {
            assert_eq!(game.parts(path).unwrap(), parts, "{path}");
        }
    }

    #[test]
    fn the_declared_folder_may_use_other_separators_and_case() {
        let game = game("d:/GAMES/my game/bin/");
        let path = r"D:\Games\My Game\Bin\Game.exe";
        assert_eq!(game.parts(path).unwrap(), ["Game.exe"]);
        assert_eq!(
            game.path_of(&["Plugins", "a.dll"]),
            r"d:\GAMES\my game\bin\Plugins\a.dll"
        );
    }

    #[test]
    fn paths_that_leave_the_program_folder_are_refused() {
        let game = game(r"D:\Games\My Game\Bin");
        for path in [
            r"..\other.dll",
            "Plugins/../../other.dll",
            r"Plugins\..\a.dll",
            r".. \other.dll",
            r"D:\Games\My Game\Bin\..\other.dll",
            r"D:\Games\My Game\other.dll",
            r"D:\Games\My Game\Bin2\a.dll",
            r"E:\Games\My Game\Bin\a.dll",
            r"\Games\My Game\Bin\a.dll",
            r"\\server\share\a.dll",
            r"D:a.dll",
            "Game.exe:stream",
        ] {
            assert_eq!(
                game.parts(path).unwrap_err().code,
                "OutsideTarget",
                "{path}"
            );
        }
    }

    #[test]
    fn a_path_must_name_a_file() {
        let game = game(r"D:\Games\My Game\Bin");
        for path in ["", ".", r"D:\Games\My Game\Bin", r"D:\Games\My Game\Bin\"] {
            assert_eq!(
                game.parts(path).unwrap_err().code,
                TypedFailure::invalid_argument("", "").code,
                "{path}"
            );
        }
    }

    #[test]
    fn a_local_file_is_not_copied() {
        let exe = std::env::current_exe().unwrap();
        let copy = local_copy(&exe).unwrap();
        assert_eq!((&copy.file, &copy.origin), (&exe, &exe));
    }
}
