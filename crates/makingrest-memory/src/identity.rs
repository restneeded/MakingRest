//! What a binary's path says about where it belongs: the module it is, the role it plays,
//! and the folder its game is installed in. Nothing here reads the disk or the store.
//!
//! An install root is only ever a folder that belongs to one game. A binary lying in a
//! folder many games share, such as Downloads, has no known root rather than a wrong one.

/// Folders that hold installs or loose files, never one game's own files.
const SHARED_FOLDERS: &[&str] = &[
    "admin",
    "appdata",
    "common",
    "default",
    "desktop",
    "dev",
    "documents",
    "download",
    "downloads",
    "ea games",
    "epic games",
    "games",
    "gog games",
    "home",
    "local",
    "locallow",
    "origin games",
    "program files",
    "program files (x86)",
    "programs",
    "projects",
    "public",
    "repos",
    "riot games",
    "roaming",
    "steamapps",
    "steamlibrary",
    "temp",
    "tmp",
    "user",
    "users",
    "xboxgames",
];

/// Store folders whose direct children are each one install.
const STORE_FOLDERS: &[&str] = &[
    "ea games",
    "epic games",
    "gog games",
    "origin games",
    "riot games",
    "xboxgames",
];

/// Folders inside an install that say nothing about which game it is.
const TECHNICAL_FOLDERS: &[&str] = &[
    "amd64",
    "bin",
    "bin32",
    "bin64",
    "binaries",
    "client",
    "data",
    "debug",
    "dll",
    "embedruntime",
    "exe",
    "game",
    "game_data",
    "linux64",
    "linuxsteamrt64",
    "managed",
    "modules",
    "mono",
    "monobleedingedge",
    "plugins",
    "release",
    "releases",
    "server",
    "source",
    "sourceengine",
    "src",
    "steam",
    "win32",
    "win64",
    "wingdk",
    "x64",
    "x86",
    "x86_64",
];

/// Source engine content folders. They count as technical only right above a `bin`, since
/// an install folder can have the same name.
const SOURCE_MODS: &[&str] = &[
    "csgo", "cstrike", "dod", "ep2", "episodic", "hl1", "hl2", "hl2mp", "tf",
];

/// What Unity keeps under `<Game>_Data`.
const UNITY_DATA_FOLDERS: &[&str] = &[
    "il2cpp_data",
    "managed",
    "mono",
    "monobleedingedge",
    "native",
    "plugins",
    "resources",
    "streamingassets",
];

/// What Unreal keeps under `<Project>/Binaries`.
const UNREAL_BINARY_FOLDERS: &[&str] = &["linux", "thirdparty", "win32", "win64", "wingdk"];

/// File stems so many games share that they name no game.
const GENERIC_MODULES: &[&str] = &[
    "assembly-csharp",
    "assembly-csharp-firstpass",
    "client",
    "crashreportclient",
    "cs2",
    "engine",
    "engine2",
    "game",
    "gameassembly",
    "gmod",
    "gmod_win32",
    "gmod_win64",
    "hl2",
    "launcher",
    "mono",
    "mono-2.0-bdwgc",
    "mono-2.0-sgen",
    "server",
    "ue4",
    "ue5",
    "unitycrashhandler32",
    "unitycrashhandler64",
    "unityplayer",
];

/// Launcher stems that name a game well enough for display but not to identify it.
const COMMON_LAUNCHERS: &[&str] = &[
    "app",
    "default_app",
    "index",
    "main",
    "play",
    "run",
    "setup",
    "start",
    "ue4game",
    "unins000",
    "uninstall",
    "unrealgame",
    "update",
    "updater",
];

/// Splits a path into its leading separator and its parts. Windows verbatim prefixes and
/// `.` and `..` parts are resolved, so every spelling of one path splits the same.
fn split_path(path: &str) -> (&'static str, Vec<&str>) {
    let is_sep = |byte: Option<&u8>| matches!(byte, Some(b'\\' | b'/'));
    let mut rest = path.trim();
    let bytes = rest.as_bytes();
    let mut lead = match (is_sep(bytes.first()), is_sep(bytes.get(1))) {
        (true, true) => "//",
        (true, false) => "/",
        _ => "",
    };
    if lead == "//" && matches!(bytes.get(2), Some(b'?' | b'.')) && is_sep(bytes.get(3)) {
        rest = &rest[4..];
        lead = "";
        if rest
            .get(..4)
            .is_some_and(|unc| unc.ends_with(['\\', '/']) && unc[..3].eq_ignore_ascii_case("unc"))
        {
            rest = &rest[4..];
            lead = "//";
        }
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." if parts
                .last()
                .is_some_and(|last| *last != ".." && !is_drive(last)) =>
            {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    (lead, parts)
}

fn is_drive(part: &str) -> bool {
    part.ends_with(':')
}

/// The one spelling of a path that identity compares.
pub(crate) fn normalized_path(path: &str) -> String {
    let (lead, parts) = split_path(path);
    format!("{lead}{}", parts.join("/")).to_lowercase()
}

pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path).trim()
}

pub(crate) fn stem_of(file_name: &str) -> &str {
    match file_name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => file_name,
    }
}

/// The name a module's versions are tracked under, together with its architecture.
pub(crate) fn module_name(path: &str) -> String {
    file_name(path).to_lowercase()
}

pub(crate) fn normalized_arch(arch: Option<&str>) -> &'static str {
    match arch.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "x86" | "i686" | "ia32" | "win32" => "x86",
        "x86_64" | "amd64" | "x64" | "win64" => "x86_64",
        _ => "unknown",
    }
}

/// What a module is for. A label for display and for choosing the target a brief leads
/// with; versions are never compared by role.
pub(crate) fn target_role(path: &str) -> &'static str {
    let module = module_name(path);
    if !module.ends_with(".dll") {
        return "launcher";
    }
    match stem_of(&module) {
        "engine" | "engine2" | "gameassembly" | "unityplayer" => "engine",
        "client" => "client",
        "server" => "server",
        _ => "module",
    }
}

pub(crate) fn is_generic_module(stem: &str) -> bool {
    GENERIC_MODULES.contains(&stem.to_lowercase().as_str())
}

/// True for a launcher whose file name alone points at one game.
pub(crate) fn is_distinctive_launcher(module: &str) -> bool {
    let stem = stem_of(module).to_lowercase();
    !stem.is_empty()
        && target_role(module) == "launcher"
        && !is_generic_module(&stem)
        && !COMMON_LAUNCHERS.contains(&stem.as_str())
}

/// The folder a game is installed in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InstallRoot {
    /// Normalized path, empty when the path does not say.
    pub(crate) key: String,
    /// The folder's own name as written, when it says something about the game.
    pub(crate) folder: Option<String>,
}

/// The install root of the game a binary belongs to.
pub(crate) fn install_root(path: &str) -> InstallRoot {
    let (lead, mut parts) = split_path(path);
    let module = parts.pop().unwrap_or_default().to_lowercase();
    // A relative path says where a file is, but not in which install.
    if lead.is_empty() && !parts.first().is_some_and(|part| is_drive(part)) {
        return InstallRoot::default();
    }
    let dirs: Vec<String> = parts.iter().map(|part| part.to_lowercase()).collect();
    let len = root_len(&dirs, &module);
    if len == 0 {
        return InstallRoot::default();
    }
    InstallRoot {
        key: format!("{lead}{}", dirs[..len].join("/")),
        folder: (!is_technical(&dirs, len - 1)).then(|| parts[len - 1].to_string()),
    }
}

/// How many leading folders make up the install root. Zero when it is not known.
fn root_len(dirs: &[String], module: &str) -> usize {
    for i in 1..dirs.len() {
        let above = dirs[i - 1].as_str();
        let steam = above == "common" && i > 1 && dirs[i - 2] == "steamapps";
        let gog = above == "games" && i > 1 && dirs[i - 2] == "gog galaxy";
        if steam || gog || STORE_FOLDERS.contains(&above) {
            return i + 1;
        }
    }
    let end = layout_end(dirs, module);
    match own_folder(dirs, end) {
        // The engine's own folder sits right in a shared one, so it is all there is.
        0 if end < dirs.len() => own_folder(dirs, end + 1),
        len => len,
    }
}

/// Where a known engine layout starts, as a number of leading folders. All of them when
/// no layout is recognized.
fn layout_end(dirs: &[String], module: &str) -> usize {
    let at = |i: usize| dirs.get(i).map_or("", String::as_str);
    for i in 0..dirs.len() {
        // Unity: <root>/<Game>_Data/Managed
        if at(i).ends_with("_data") && UNITY_DATA_FOLDERS.contains(&at(i + 1)) {
            return i;
        }
        // Source 2: <root>/game/bin/win64 and <root>/game/<mod>/bin/win64
        if at(i) == "game" && (at(i + 1) == "bin" || at(i + 2) == "bin") {
            return i;
        }
        // Unreal: <root>/<Project>/Binaries/Win64 and <root>/Engine/Binaries
        if at(i) == "binaries" && UNREAL_BINARY_FOLDERS.contains(&at(i + 1)) {
            // A project being developed has its own folder and no install around it.
            let editor = module.starts_with("unrealeditor") || module.starts_with("ue4editor");
            return if i >= 2 && !is_shared(dirs, i - 2) && !editor {
                i - 1
            } else {
                i
            };
        }
    }
    dirs.len()
}

/// The deepest of the first `end` folders that is a game's own, above any technical ones.
/// When only technical folders lie under a shared one, the topmost of them.
fn own_folder(dirs: &[String], end: usize) -> usize {
    let mut topmost = 0;
    for i in (0..end).rev() {
        if is_shared(dirs, i) {
            break;
        }
        if !is_technical(dirs, i) {
            return i + 1;
        }
        topmost = i + 1;
    }
    topmost
}

fn is_shared(dirs: &[String], i: usize) -> bool {
    is_drive(&dirs[i])
        || SHARED_FOLDERS.contains(&dirs[i].as_str())
        || (i > 0 && matches!(dirs[i - 1].as_str(), "users" | "home"))
}

fn is_technical(dirs: &[String], i: usize) -> bool {
    let folder = dirs[i].as_str();
    if TECHNICAL_FOLDERS.contains(&folder) {
        return true;
    }
    if SOURCE_MODS.contains(&folder) && dirs.get(i + 1).is_some_and(|next| next == "bin") {
        return true;
    }
    // A content folder named after its install, such as GarrysMod/garrysmod.
    let letters = |text: &str| -> String { text.chars().filter(|c| c.is_alphanumeric()).collect() };
    i > 0 && !is_shared(dirs, i - 1) && {
        let own = letters(folder);
        !own.is_empty() && own == letters(&dirs[i - 1])
    }
}

/// True when two roots can be the same game: one is unknown, they are equal, or the
/// install folder has the same name in another library.
pub(crate) fn roots_agree(a: &str, b: &str) -> bool {
    let folder = |root: &str| root.rsplit('/').next().unwrap_or_default().to_string();
    a.is_empty()
        || b.is_empty()
        || a == b
        || (folder(a) == folder(b) && !TECHNICAL_FOLDERS.contains(&folder(a).as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(path: &str) -> String {
        install_root(path).key
    }

    #[test]
    fn every_spelling_of_a_path_is_one_path() {
        for path in [
            "D:\\Games\\Demo\\demo.exe",
            "d:/games/demo/demo.exe",
            "\\\\?\\D:\\Games\\Demo\\demo.exe",
            "D:\\Games\\Demo\\bin\\..\\.\\demo.exe",
        ] {
            assert_eq!(normalized_path(path), "d:/games/demo/demo.exe", "{path}");
        }
        assert_eq!(
            normalized_path("\\\\?\\UNC\\nas\\Games\\demo.exe"),
            normalized_path("\\\\nas\\Games\\demo.exe")
        );
        assert_eq!(normalized_path("/opt/Demo/demo"), "/opt/demo/demo");
    }

    #[test]
    fn roots_stop_at_the_folder_one_game_owns() {
        for (path, want) in [
            ("D:\\Games\\Demo\\bin\\x64\\demo.exe", "d:/games/demo"),
            ("D:\\Game\\bin\\engine.dll", "d:/game"),
            ("D:\\Game\\hl2.exe", "d:/game"),
            ("D:\\Games\\CSGO\\csgo\\bin\\client.dll", "d:/games/csgo"),
            ("D:\\Games\\CSGO\\csgo.exe", "d:/games/csgo"),
            (
                "D:\\Dev\\Mine\\Binaries\\Win64\\UnrealEditor-Mine.dll",
                "d:/dev/mine",
            ),
            (
                "C:\\XboxGames\\Forza\\Content\\forza.exe",
                "c:/xboxgames/forza",
            ),
            ("/home/sam/games/demo/bin/demo", "/home/sam/games/demo"),
            ("D:\\SteamLibrary\\steamapps\\common\\loose.exe", ""),
            ("C:\\Users\\sam\\Downloads\\demo.exe", ""),
            ("C:\\Users\\sam\\demo.exe", ""),
            ("build/demo.exe", ""),
            ("demo.exe", ""),
            ("", ""),
        ] {
            assert_eq!(root(path), want, "{path}");
        }
    }

    #[test]
    fn roots_agree_only_for_the_same_install_folder_or_an_unknown_one() {
        assert!(roots_agree("d:/games/demo", "e:/library/demo"));
        assert!(roots_agree("", "e:/library/demo"));
        assert!(!roots_agree("d:/games/demo", "d:/games/other"));
        assert!(!roots_agree("d:/one/bin", "d:/two/bin"));
    }

    #[test]
    fn shared_file_names_identify_no_game() {
        assert!(is_distinctive_launcher("hollow.exe"));
        for module in ["game.exe", "Launcher.exe", "setup.exe", "hollow.dll", ""] {
            assert!(!is_distinctive_launcher(module), "{module}");
        }
    }
}
