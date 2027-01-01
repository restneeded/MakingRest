//! What shell commands and the workbench helper may do with the selected game's folder.

use super::*;
use crate::failure::check;
use crate::{ToolResult, Toolbox};
use serde_json::json;
use std::fs;
#[cfg(windows)]
use std::process::Command;

/// A working folder with a build in it, and a game beside it. The game's folder has a space
/// in its name, as most do.
struct Place {
    _dir: tempfile::TempDir,
    outer: PathBuf,
    game: PathBuf,
    work: PathBuf,
}

const FILES: &[&str] = &["game.cmd", "settings.ini", "bin/x64/client.dll"];

impl Place {
    fn new() -> Self {
        Self::with_game("My Game")
    }

    /// The game's folder is `game`, from the folder that holds the working folder.
    fn with_game(game: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let outer = fs::canonicalize(dir.path()).unwrap();
        let text = outer.to_str().unwrap();
        let outer = PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text));
        let work = outer.join("work");
        let game = crate::normalize(&outer.join(game));
        for dir in [game.join("bin/x64"), work.join("build")] {
            fs::create_dir_all(dir).unwrap();
        }
        for file in FILES {
            fs::write(game.join(file), "@echo started\n").unwrap();
        }
        fs::write(work.join("build/a.dll"), "built\n").unwrap();
        fs::write(work.join("main.c"), "int main() {}\n").unwrap();
        Self {
            _dir: dir,
            outer,
            game,
            work,
        }
    }

    fn ctx(&self) -> ToolContext {
        let mut ctx = ToolContext::new(&self.work);
        ctx.game_dir = Some(self.game.clone());
        ctx
    }

    /// `path` in the game's folder, as text.
    fn at(&self, path: &str) -> String {
        let path = crate::normalize(&self.game.join(path));
        path.display().to_string()
    }

    /// Every file and folder of the game, with what is in it.
    fn files(&self) -> Vec<(PathBuf, Option<String>)> {
        let mut out = Vec::new();
        let mut dirs = vec![self.game.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path.clone());
                }
                let text = fs::read_to_string(&path).ok();
                out.push((path, text));
            }
        }
        out.sort();
        out
    }
}

fn shell(ctx: &ToolContext, command: &str) -> ToolResult {
    Toolbox::standard().call(ctx, "shell", &json!({"command": command}).to_string())
}

#[track_caller]
fn no(ctx: &ToolContext, command: &str) {
    assert!(
        ctx.check_command(command).is_err(),
        "let through: {command}"
    );
}

#[track_caller]
fn yes(ctx: &ToolContext, command: &str) {
    let said = ctx.check_command(command);
    assert!(said.is_ok(), "refused: {command}: {said:?}");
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
fn the_shell_tool_leaves_the_game_folder_as_it_was() {
    let place = Place::new();
    let ctx = place.ctx();
    let before = place.files();
    let ini = place.at("settings.ini");
    let (write, remove) = if cfg!(windows) {
        ("Set-Content -Path", "Remove-Item")
    } else {
        ("tee", "rm")
    };
    for command in [
        format!("{write} '{ini}' x"),
        format!("{remove} '{ini}'"),
        format!("echo x > '{}'", place.at("new.txt")),
        "echo x > '../My Game/new.txt'".into(),
        format!("mkdir '{}'", place.at("mods")),
        format!("cp build/a.dll '{}'", place.at("bin")),
        format!("mv '{ini}' ."),
        format!("cd '{}'; echo x > new.txt", place.at("bin/x64")),
        format!("cd '{}'; mkdir mods", place.game.display()),
    ] {
        check::error(&shell(&ctx, &command), "GameReadOnly", false);
        let job = json!({"command": command, "background": true}).to_string();
        let job = Toolbox::standard().call(&ctx, "shell", &job);
        check::error(&job, "GameReadOnly", false);
        assert_eq!(place.files(), before, "{command}");
    }
    // Reading it, copying from it, and working beside it all run.
    let reader = if cfg!(windows) { "Get-Content" } else { "cat" };
    for command in [
        format!("{reader} '{ini}'"),
        format!("ls '{}'", place.at("bin")),
        format!("cp '{ini}' copy.ini"),
        format!("{reader} '{ini}' > read.ini"),
        "echo x > own.txt".into(),
    ] {
        let out = shell(&ctx, &command);
        assert!(out.ok, "{command}: {}", out.content);
    }
    for file in ["copy.ini", "read.ini", "own.txt"] {
        assert!(place.work.join(file).is_file(), "{file}");
    }
    assert_eq!(place.files(), before);
}

#[cfg(windows)]
#[test]
fn the_game_can_be_started() {
    let place = Place::new();
    let ctx = place.ctx();
    let before = place.files();
    let game = place.game.display().to_string();
    let start = place.at("game.cmd");
    for command in [
        format!("& '{start}'"),
        format!("cd '{game}'; .\\game.cmd"),
        format!("$game = '{game}'; & \"$game\\game.cmd\" -windowed"),
        format!("cmd /c '{start}'"),
    ] {
        let out = shell(&ctx, &command);
        assert!(
            out.ok && out.content.contains("started"),
            "{command}: {}",
            out.content
        );
    }
    for command in [
        format!("Start-Process '{start}'"),
        format!(
            "Start-Process -FilePath \"{start}\" -WorkingDirectory \"{game}\" -ArgumentList '-windowed','-dev'"
        ),
        format!("Start-Process game.cmd -WorkingDirectory '{game}' -Wait"),
        format!("cmd /c start \"\" \"{start}\""),
        format!("cmd /c start /wait \"{start}\""),
        format!("cmd /c 'cd /d \"{game}\" && game.cmd'"),
        format!("cargo build --release; Start-Process '{start}'; Start-Sleep 5; Get-Process game"),
        format!(
            "$p = Start-Process '{start}' -PassThru; Start-Sleep -Seconds 3; if ($p.HasExited) {{ exit 1 }}; $p.Kill()"
        ),
        format!(
            "$p = Start-Process '{start}' -PassThru; Write-Host \"pid $($p.Id)\"; Stop-Process -Id $p.Id"
        ),
        format!("& '{start}' -game '{game}' > run.log 2>&1"),
        "Start-Process steam://rungameid/730".into(),
        "& $env:MAKINGREST_WB target probe --path \"$env:MAKINGREST_GAME_DIR\\game.exe\"".into(),
    ] {
        yes(&ctx, &command);
    }
    // Starting something is no way to write there.
    for command in [
        format!("Start-Process '{start}' -RedirectStandardOutput '{game}\\out.log'"),
        format!("& '{start}' > '{game}\\out.log'"),
        format!("& '{game}\\unins000.exe' /S"),
        format!("Start-Process cmd -ArgumentList '/c','del','{start}'"),
        format!("cmd /c 'del \"{start}\"'"),
        format!(
            "cmd /c del {}\\\"My Game\"\\settings.ini",
            place.outer.display()
        ),
        format!("cmd /c 'cd /d \"{game}\" & del settings.ini'"),
        format!("powershell -Command \"Remove-Item '{start}'\""),
        format!("$r = & 'tool.exe' '{start}'"),
        format!("& $env:MAKINGREST_WB build --out '{game}\\menu.dll'"),
    ] {
        no(&ctx, &command);
    }
    assert_eq!(place.files(), before);
}

#[test]
fn every_spelling_of_the_folder_is_known() {
    let place = Place::new();
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    let slashes = game.replace('\\', "/");
    let mut spelled = vec![
        game.clone(),
        slashes.clone(),
        format!("{slashes}/bin/../bin"),
        format!("{}/work/../My Game", place.outer.display()),
        "../My Game".into(),
        "./build/../../My Game/bin".into(),
    ];
    if cfg!(windows) {
        spelled.extend([
            game.to_uppercase(),
            game.to_lowercase(),
            format!(r"\\?\{game}"),
            r"..\My Game\bin\x64".into(),
            r"..\MY GAME".into(),
            "$env:MAKINGREST_GAME_DIR".into(),
            "${env:MAKINGREST_GAME_DIR}/bin".into(),
            format!("Microsoft.PowerShell.Core\\FileSystem::{game}"),
        ]);
    }
    for dir in &spelled {
        for command in [
            format!("rm \"{dir}/settings.ini\""),
            format!("rm -r \"{dir}\""),
            format!("echo x > \"{dir}/new.txt\""),
            format!("cp build/a.dll \"{dir}/new.dll\""),
            format!("mkdir \"{dir}/a/b/c\""),
            format!("touch \"{dir}/new.txt\""),
        ] {
            no(&ctx, &command);
        }
        yes(&ctx, &format!("ls \"{dir}\""));
        yes(&ctx, &format!("cp \"{dir}/settings.ini\" build"));
    }
    // Paths from the folder the command changes to.
    for command in [
        "cd ..; rm 'My Game/settings.ini'",
        "cd '../My Game/bin'; rm x64/client.dll",
        "cd '../My Game'; cd bin; echo x > new.txt",
        "cd '../My Game' && cargo init",
        "pushd '../My Game'; mkdir mods; popd",
    ] {
        no(&ctx, command);
    }
    yes(&ctx, "pushd '../My Game'; ls; popd; mkdir mods");
    yes(&ctx, "cd '../My Game/bin'; cat x64/client.dll; ls ..");
    // Another folder whose name only starts the same.
    yes(&ctx, &format!("rm -r '{game} 2'"));
    yes(&ctx, "rm -r '../My Game Tools'; ls '../My Game'");
}

#[test]
fn folders_inside_the_game_are_kept_too() {
    let place = Place::new();
    let ctx = place.ctx();
    for path in ["bin", "bin/x64", "bin/x64/client.dll", "not/there/yet"] {
        let path = place.at(path);
        no(&ctx, &format!("rm -r '{path}'"));
        no(&ctx, &format!("mkdir '{path}/new'"));
        no(&ctx, &format!("echo x >> '{path}.txt'"));
        yes(&ctx, &format!("ls '{path}'"));
    }
    // Patterns, and the folders around it.
    let outer = place.outer.display();
    for command in [
        format!("rm '{}/*'", place.game.display()),
        format!("rm '{}/bin/*/client.*'", place.game.display()),
        format!("rm '{outer}/*/settings.ini'"),
        format!("rm -r '{outer}/My*'"),
        format!("rm -r '{outer}'"),
        "rm -r ../*".into(),
        format!("mv '{outer}' elsewhere"),
    ] {
        no(&ctx, &command);
    }
    yes(&ctx, "rm -r build; rm *.obj");
    yes(&ctx, "rm ../*.tmp");
}

#[test]
fn junctions_lead_where_they_lead() {
    let place = Place::new();
    link_folder(&place.work.join("link"), &place.game);
    link_folder(&place.work.join("deep"), &place.game.join("bin"));
    link_folder(&place.outer.join("Alias"), &place.game);
    let before = place.files();
    let mut ctx = place.ctx();
    let alias = place.outer.join("Alias");
    // Either name may be the one that was selected.
    for selected in [place.game.clone(), alias.clone()] {
        ctx.game_dir = Some(selected);
        for command in [
            "rm link/settings.ini".into(),
            "echo x > link/new.txt".into(),
            "echo x > deep/x64/new.txt".into(),
            "cp build/a.dll deep".into(),
            "rm deep/*.dll".into(),
            "cd link; rm settings.ini".into(),
            format!("rm '{}'", alias.join("settings.ini").display()),
            format!("rm '{}'", place.at("settings.ini")),
            "clang main.c -o deep/a.exe".into(),
        ] {
            check::error(&shell(&ctx, &command), "GameReadOnly", false);
        }
        yes(&ctx, "ls link; cat deep/x64/client.dll");
        yes(&ctx, "cp link/settings.ini build");
    }
    assert_eq!(place.files(), before);
}

#[test]
fn redirects_into_the_folder_are_refused() {
    let place = Place::new();
    let ctx = place.ctx();
    let log = place.at("out.log");
    let ini = place.at("settings.ini");
    for command in [
        format!("echo x > '{log}'"),
        format!("echo x >> '{log}'"),
        format!("echo x >'{log}'"),
        format!("cargo build 2> '{log}'"),
        format!("cargo build > build.log 2> '{log}'"),
        format!("cat '{ini}' > '{ini}'"),
        "echo x > '../My Game/out.log'".into(),
        "cat main.c > ../My*/out.log".into(),
        format!("cat main.c | tee '{log}'"),
    ] {
        no(&ctx, &command);
    }
    for command in [
        format!("cat '{ini}' > copy.ini"),
        format!("cat '{ini}' 2> errors.log | tee copy.ini"),
        format!("ls '{}' 2>&1", place.game.display()),
        format!("echo '{ini}' > notes.txt"),
    ] {
        yes(&ctx, &command);
    }
}

#[test]
fn build_output_does_not_go_to_the_folder() {
    let place = Place::with_game("Game");
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    let mut dirs = vec![game.clone(), game.replace('\\', "/"), "../Game".into()];
    if cfg!(windows) {
        dirs.push(r"..\Game\bin".into());
    }
    for dir in &dirs {
        for command in [
            format!("clang main.c -o {dir}/a.dll"),
            format!("clang main.c -o{dir}/a.dll"),
            format!("clang main.c -o \"{dir}/a.dll\""),
            format!("clang main.c -Wl,--out-implib,{dir}/a.lib"),
            format!("cl main.c /Fe{dir}/a.exe /Fobuild/"),
            format!("cl main.c /Fe:{dir}/a.exe"),
            format!("link main.obj /OUT:{dir}/a.dll"),
            format!("cargo build --target-dir {dir}/target"),
            format!("cargo build --target-dir={dir}/target"),
            format!("cargo install --path . --root {dir}"),
            format!("msbuild app.sln /p:OutDir={dir}/"),
            format!("msbuild app.sln \"/p:OutDir={dir}/;Configuration=Release\""),
            format!("cmake -S . -B {dir}/build"),
            format!("cmake -S . -B build -DCMAKE_INSTALL_PREFIX={dir}"),
            format!("dotnet publish -o {dir}"),
            format!("dumpbin /exports build/a.dll /OUT:{dir}/a.txt"),
            format!("cd {dir}; cargo build"),
        ] {
            no(&ctx, &command);
        }
    }
    for command in [
        "clang main.c -o build/a.dll -Wl,--out-implib,build/a.lib",
        "cl main.c /Fe:build/a.exe /Fobuild/",
        "cargo build --target-dir ../target",
        "msbuild app.sln /p:OutDir=build/",
        "clang main.c -o build/Game.exe",
    ] {
        yes(&ctx, command);
        // Also in a command that goes on to look at the game.
        yes(&ctx, &format!("{command}; ls {game}"));
    }
}

#[cfg(windows)]
#[test]
fn powershell_commands_are_told_apart() {
    let place = Place::new();
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    let ini = place.at("settings.ini");
    for command in [
        format!("New-Item -ItemType File -Path '{game}\\new.txt'"),
        format!("New-Item -ItemType Junction -Path link -Target '{game}'"),
        format!("Set-Content -LiteralPath:'{ini}' -Value x"),
        format!("'x' | Out-File -FilePath '{ini}' -Append"),
        format!("Get-Item '{ini}' | Set-Content -Value x"),
        format!("Get-Item '{ini}' | Remove-Item"),
        format!("Remove-Item (Join-Path '{game}' 'settings.ini')"),
        format!("Get-ChildItem '{game}' -Recurse | ForEach-Object {{ Remove-Item $_.FullName }}"),
        format!("Get-ChildItem '{game}' | ForEach-Object Delete"),
        format!("Get-ChildItem '{game}' | Where-Object {{ $_.Length }} | Remove-Item"),
        format!("$files = Get-ChildItem '{game}'; $files | Remove-Item"),
        format!("$f = '{ini}'; Remove-Item $f"),
        format!("$f = \"{game}\"; 'x' > \"$f\\new.txt\""),
        format!("$f = \"{game}\"; Copy-Item build/a.dll $f\\new.dll"),
        format!("$r=Remove-Item '{ini}'"),
        format!("[string]$r = Remove-Item '{ini}'"),
        format!("if (Test-Path '{ini}') {{ Remove-Item '{ini}' }}"),
        format!("(Get-Item '{ini}').Delete()"),
        format!("[IO.File]::WriteAllText('{ini}', 'x')"),
        format!("Copy-Item -Destination '{game}' -Path build/a.dll"),
        format!("Copy-Item build/a.dll -Dest '{game}'"),
        format!("Copy-Item '{ini}' '{ini}.bak'"),
        format!("Move-Item '{ini}' ."),
        format!("Rename-Item '{ini}' old.ini"),
        format!("Expand-Archive mod.zip '{game}'"),
        format!("Set-ItemProperty '{ini}' IsReadOnly $true"),
        format!("robocopy build '{game}' /MIR"),
        format!("robocopy '{game}' build /MOVE"),
        format!("robocopy build '{}' /MIR", place.outer.display()),
        format!("python patch.py '{ini}'"),
        format!("python -c \"open(r'{ini}', 'w')\""),
        "python -c \"import os; os.remove(os.environ['MAKINGREST_GAME_DIR'] + '/a')\"".into(),
        format!("git -C '{game}' init"),
        "Get-ChildItem .. -Recurse | Remove-Item".into(),
        format!("echo a `\n  > '{ini}'"),
        "Remove-Item ..\\My` Game\\settings.ini".into(),
    ] {
        no(&ctx, &command);
    }
    for command in [
        format!("(Get-Content '{ini}').Length"),
        format!("Get-Content '{ini}' | Set-Content copy.ini"),
        format!(
            "Get-ChildItem '{game}' -Recurse -Filter *.dll | Select-Object Name, Length | Sort-Object Length"
        ),
        format!(
            "Get-ChildItem '{game}' | Where-Object {{ $_.Length -gt 10 }} | ForEach-Object {{ $_.Name }}"
        ),
        format!("Get-ChildItem '{game}' -Filter *.dll | Copy-Item -Destination build"),
        format!("Get-ChildItem '{game}' | ForEach-Object {{ Copy-Item $_.FullName build }}"),
        format!("Copy-Item (Join-Path '{game}' 'settings.ini') ."),
        format!("Copy-Item '{ini}'"),
        format!("Copy-Item '{ini}','{game}\\game.cmd' build -Force"),
        format!("robocopy '{game}\\bin' build /E"),
        format!("rg --files '{game}'"),
        format!("Select-String -Path '{game}\\*.ini' -Pattern fov"),
        format!(
            "& 'C:\\Tools\\dumpbin.exe' /exports '{game}\\bin\\x64\\client.dll' | Select-String Create"
        ),
        format!("[IO.File]::ReadAllBytes('{ini}').Length"),
        format!("[Diagnostics.FileVersionInfo]::GetVersionInfo('{ini}')"),
        format!("if (-not (Test-Path '{ini}')) {{ exit 1 }}"),
        format!("cargo test; Get-Content '{ini}' # not > '{ini}'"),
        format!("Set-Content config.toml \"game = '{game}'\""),
        format!("@'\nrm '{ini}'\n'@ | Set-Content notes.txt"),
        "1..3 | ForEach-Object { Set-Content \"f$_.txt\" $_ }".into(),
        "Get-ChildItem build -Recurse | Remove-Item".into(),
        "git clean -fdx".into(),
        "python build.py $args".into(),
    ] {
        yes(&ctx, &command);
    }
}

#[cfg(windows)]
#[test]
fn game_files_open_to_read_only_through_dotnet() {
    let place = Place::new();
    let ctx = place.ctx();
    let dll = place.at("bin/x64/client.dll");
    let stream = |mode: &str, access: &str, share: &str| {
        format!("[IO.FileStream]::new('{dll}', {mode}, {access}, {share})")
    };
    for command in [
        stream(
            "[IO.FileMode]::Open",
            "[IO.FileAccess]::Read",
            "[IO.FileShare]::ReadWrite",
        ),
        stream(
            "[System.IO.FileMode]::Open",
            "[System.IO.FileAccess]::Read",
            "[System.IO.FileShare]::Read",
        ),
        format!(
            "$fs = [IO.FileStream]::new('{dll}', 'Open', 'Read', 'ReadWrite'); $b = New-Object byte[] 64; $null = $fs.Read($b, 0, 64); $fs.Close()"
        ),
        format!(
            "$v = (Get-Item '{dll}').VersionInfo; $s = [IO.File]::OpenRead('{dll}'); $s.Length; $s.Dispose(); $v.FileVersion"
        ),
        format!("(Get-Item '{dll}').VersionInfo.FileVersion"),
    ] {
        yes(&ctx, &command);
    }
    for command in [
        // Any mode but Open may create or empty the file, and any access but Read writes.
        stream(
            "[IO.FileMode]::Create",
            "[IO.FileAccess]::Read",
            "[IO.FileShare]::ReadWrite",
        ),
        stream(
            "[IO.FileMode]::OpenOrCreate",
            "[IO.FileAccess]::Read",
            "[IO.FileShare]::ReadWrite",
        ),
        stream("'Truncate'", "'Read'", "'ReadWrite'"),
        stream(
            "[IO.FileMode]::Open",
            "[IO.FileAccess]::Write",
            "[IO.FileShare]::ReadWrite",
        ),
        stream(
            "[IO.FileMode]::Open",
            "[IO.FileAccess]::ReadWrite",
            "[IO.FileShare]::ReadWrite",
        ),
        stream("[IO.FileMode]::Open", "[IO.FileAccess]::Read", "$share"),
        stream(
            "[IO.FileMode]::Open",
            "$access",
            "[IO.FileShare]::ReadWrite",
        ),
        // The access defaults to ReadWrite when it is left out.
        format!("[IO.FileStream]::new('{dll}', [IO.FileMode]::Open)"),
        format!("[IO.FileStream]::new('{dll}', 'Open', 'Read', 'ReadWrite', 4096, $true)"),
        format!("New-Object IO.FileStream('{dll}', 'Create')"),
        format!("[IO.File]::Open('{dll}', 'Open', 'Read', 'ReadWrite')"),
        format!("[IO.File]::OpenWrite('{dll}')"),
        format!("$s = [IO.File]::OpenRead('{dll}'); $s.Write($b, 0, 1)"),
        format!("$s = [IO.File]::OpenRead('{dll}'); $s.SetLength(0)"),
        format!("(Get-Item '{dll}').VersionInfo; [IO.File]::WriteAllBytes('{dll}', $b)"),
    ] {
        no(&ctx, &command);
    }
}

#[test]
fn a_game_in_the_working_folder_and_a_project_in_the_game() {
    // The game kept inside the working folder.
    let place = Place::with_game("work/game");
    let ctx = place.ctx();
    for command in [
        "rm game/settings.ini",
        "rm -r game",
        "echo x > game/new.txt",
        "clang main.c -ogame/a.dll",
        "rm -rf .",
        "git clean -fdx",
        "git stash -u",
        "rm -r *",
    ] {
        no(&ctx, command);
    }
    for command in ["ls game", "rm -r build", "cargo build", "git stash"] {
        yes(&ctx, command);
    }

    // A project kept inside the game's folder is open, and the rest of the folder is not.
    let mut ctx = ToolContext::new(place.game.join("bin"));
    ctx.game_dir = Some(place.game.clone());
    for command in [
        "echo x > new.txt",
        "rm -r x64; mkdir x64",
        "cargo build --target-dir target",
        "git clean -fdx",
    ] {
        yes(&ctx, command);
    }
    let project = place.at("bin/x64");
    yes(&ctx, &format!("rm '{project}/client.dll'"));
    for command in ["rm ../settings.ini", "cd ..; mkdir mods", "rm -r .."] {
        no(&ctx, command);
    }

    // With the game's folder itself to work on, or no game, nothing is refused.
    for game in [Some(place.game.clone()), Some(PathBuf::new()), None] {
        let mut ctx = ToolContext::new(&place.game);
        ctx.game_dir = game;
        yes(&ctx, &format!("rm '{}'", place.at("settings.ini")));
        yes(&ctx, "echo x > new.txt; git clean -fdx");
    }
}

impl Place {
    /// Runs a workbench command with a helper that only says `ran`.
    #[track_caller]
    fn workbench(&self, ctx: &ToolContext, command: &str) -> ToolResult {
        let helper = self
            .outer
            .join(if cfg!(windows) { "wb.bat" } else { "wb.sh" });
        let text = if cfg!(windows) {
            "@echo ran\r\n"
        } else {
            "#!/bin/sh\necho ran\n"
        };
        fs::write(&helper, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let state = self.outer.join("state");
        let mut profile = makingrest_wbcore::resolve(&makingrest_wbcore::ProfileInputs::default());
        for family in ["agent", "payload"] {
            profile.helper_commands.push(family.into());
        }
        let mut ctx = ctx.clone();
        ctx.workbench = Some(crate::workbench::context_for(
            helper,
            &state,
            state.join("runs/r/workbench"),
            None,
            profile.clone(),
        ));
        Toolbox::standard().with_workbench(&profile).call(
            &ctx,
            "workbench",
            &json!({"command": command}).to_string(),
        )
    }

    #[track_caller]
    fn wb_no(&self, ctx: &ToolContext, command: &str) {
        let out = self.workbench(ctx, command);
        assert!(!out.ok, "let through: {command}");
        check::error(&out, "GameReadOnly", false);
    }

    #[track_caller]
    fn wb_yes(&self, ctx: &ToolContext, command: &str) {
        let out = self.workbench(ctx, command);
        assert!(
            out.ok && out.content.contains("ran"),
            "refused: {command}: {}",
            out.content
        );
    }
}

#[test]
fn workbench_output_does_not_go_to_the_folder() {
    let place = Place::new();
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    let mut spelled = vec![
        game.clone(),
        game.replace('\\', "/"),
        format!("{}/work/../My Game/bin", place.outer.display()),
        "../My Game".into(),
        "./build/../../My Game/not/there/yet".into(),
    ];
    if cfg!(windows) {
        spelled.extend([game.to_uppercase(), r"..\MY GAME\bin".into()]);
        // A verbatim path is only split at backslashes.
        for command in [
            format!(r"db export --out '\\?\{game}\facts.jsonl'"),
            format!(r"build --spec '\\?\{game}\cheat.toml'"),
        ] {
            place.wb_no(&ctx, &command);
        }
    }
    for dir in &spelled {
        for command in [
            format!("db export --out '{dir}/facts.jsonl'"),
            format!("db export '--out={dir}/facts.jsonl' --format md"),
            format!("build --spec cheat.toml --out '{dir}'"),
            format!("build '--out={dir}' --spec cheat.toml --json"),
            format!("menu generate --template default --out '{dir}'"),
            format!("agent copy --dest '{dir}'"),
            format!("agent copy --to '{dir}'"),
            format!("payload manifest --pins p.toml --stage s --out '{dir}/m.json'"),
            // Without `--out` a build goes beside its spec.
            format!("build --spec '{dir}/cheat.toml'"),
            format!("launch --exe build/a.exe --args --log '{dir}/a.log'"),
            // An option that is not known to be only read.
            format!("dump import --file d.json --save '{dir}/d.json'"),
        ] {
            place.wb_no(&ctx, &command);
        }
    }
    for command in [
        "db export --out facts.jsonl".into(),
        "db export --out ../facts.jsonl".into(),
        "build --spec cheat.toml".into(),
        "build --spec cheat.toml --out build/menu".into(),
        "menu generate".into(),
        // Folders whose names only start the same.
        format!("build --spec cheat.toml --out '{game} 2'"),
        format!("db export --out '{game} (old)/facts.jsonl'"),
    ] {
        place.wb_yes(&ctx, &command);
    }
}

#[test]
fn the_workbench_reads_and_launches_from_the_folder() {
    let place = Place::new();
    let ctx = place.ctx();
    let before = place.files();
    for dir in [place.game.display().to_string(), "../My Game".into()] {
        for command in [
            format!("dump import --file '{dir}/dump.json' --binary '{dir}/bin/x64/client.dll'"),
            format!("dump import '--file={dir}/dump.json'"),
            format!("dump show --file '{dir}/dump.json'"),
            format!("dump run '{dir}/game.exe'"),
            format!("dump '{dir}/game.exe'"),
            format!("db import --file '{dir}/facts.jsonl'"),
            format!(
                "db carry --from '{dir}/old.exe' --to '{dir}/game.exe' --old-dump '{dir}/a' --new-dump '{dir}/b'"
            ),
            format!("static inspect --binary '{dir}/game.exe'"),
            format!("session init --binary '{dir}/game.exe'"),
            format!("menu check --template '{dir}/menu.json'"),
            format!("build --spec '{dir}/cheat.toml' --out build"),
            format!(
                "launch --exe '{dir}/game.exe' --workdir '{dir}' --args -windowed -game '{dir}'"
            ),
            format!("launch --spec '{dir}/cheat.toml'"),
            format!("mem scan --type cstr --value '{dir}/bin'"),
            format!("goal plan --goal 'more ammo in {dir}'"),
        ] {
            place.wb_yes(&ctx, &command);
        }
        // Reading from there is no leave to write there.
        for command in [
            format!("dump import --file '{dir}/dump.json' --out '{dir}/facts'"),
            format!("build --spec '{dir}/cheat.toml' --out '{dir}/build'"),
        ] {
            place.wb_no(&ctx, &command);
        }
    }
    assert_eq!(place.files(), before);
}

/// Every helper command that takes `--batch-file`, up to that option.
const BATCHES: &[&str] = &[
    "dump import",
    "goal bind",
    "db find",
    "static sig make --binary build/a.dll",
    "static sig find --module game.exe",
    "mem batch --session",
];

#[test]
fn batch_files_are_read_from_any_folder_as_other_input_files_are() {
    let place = Place::new();
    let ctx = place.ctx();
    let before = place.files();
    link_folder(&place.work.join("link"), &place.game);
    let game = place.game.display().to_string();
    let outside = place.outer.join("elsewhere").display().to_string();
    let state = place.outer.join("state").display().to_string();
    for dir in [
        ".",
        "build",
        place.work.to_str().unwrap(),
        &game,
        "../My Game",
        "link",
        &outside,
        "../elsewhere",
        &state,
    ] {
        place.wb_yes(&ctx, &format!("dump import --file '{dir}/a.json'"));
        for command in BATCHES {
            place.wb_yes(&ctx, &format!("{command} --batch-file '{dir}/a.json'"));
            place.wb_yes(&ctx, &format!("{command} '--batch-file={dir}/a.json'"));
        }
    }

    // Reading a batch is no leave to write, wherever the batch is.
    for batch in [&game, "build", &outside] {
        for command in BATCHES {
            let command = format!("{command} --batch-file '{batch}/a.json'");
            for out in [&game, "../My Game", "link"] {
                place.wb_no(&ctx, &format!("{command} --out '{out}/facts'"));
                place.wb_no(&ctx, &format!("{command} '--save={out}/facts'"));
            }
            let out = place.workbench(&ctx, &format!("{command} --out '{state}/goals.db'"));
            check::error(&out, "StateProtected", false);
        }
    }

    // The helper run from the shell is held to the same.
    for option in ["--file", "--batch-file"] {
        let command = format!("& $env:MAKINGREST_WB dump import {option}");
        yes(&ctx, &format!("{command} '{game}/a.json'"));
        yes(&ctx, &format!("{command} '{outside}/a.json'"));
        no(
            &ctx,
            &format!("{command} '{game}/a.json' --out '{game}/facts'"),
        );
    }
    assert_eq!(place.files(), before);
}

#[test]
fn entries_of_a_memory_read_may_name_a_module_by_its_path() {
    let place = Place::new();
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    let state = place.outer.join("state").display().to_string();
    for dir in [&game, "../My Game", "x/../../My Game", &state] {
        place.wb_yes(
            &ctx,
            &format!(
                "mem read --entry u32:game.exe+0x10 --entry 'cstr:{dir}/game.exe+0x20:64' '--entry=u64:{dir}/a.dll+0x8'"
            ),
        );
    }
    place.wb_no(
        &ctx,
        &format!("mem read --entry 'u32:{game}/game.exe+0x10' --entry u8:0x10 --out '{game}/a'"),
    );
    let out = place.workbench(
        &ctx,
        &format!("mem read --entry u32:game.exe+0x10 --out '{state}/goals.db'"),
    );
    check::error(&out, "StateProtected", false);
}

#[test]
fn workbench_output_through_links_is_refused() {
    let place = Place::new();
    link_folder(&place.work.join("link"), &place.game);
    link_folder(&place.work.join("deep"), &place.game.join("bin"));
    link_folder(&place.outer.join("Alias"), &place.game);
    let alias = place.outer.join("Alias");
    let mut ctx = place.ctx();
    for selected in [place.game.clone(), alias.clone()] {
        ctx.game_dir = Some(selected);
        for command in [
            "db export --out link/facts.jsonl".into(),
            "build --spec cheat.toml --out deep".into(),
            "build --spec link/cheat.toml".into(),
            "menu generate --out=deep/x64/new".into(),
            format!("db export --out '{}'", alias.join("facts.jsonl").display()),
            format!("db export --out '{}'", place.at("facts.jsonl")),
        ] {
            place.wb_no(&ctx, &command);
        }
        place.wb_yes(&ctx, "dump import --file link/dump.json");
        place.wb_yes(&ctx, "launch --exe link/game.cmd");
    }
    // The default folder of a build may be a link too.
    fs::remove_dir_all(place.work.join("build")).unwrap();
    link_folder(&place.work.join("build"), &place.game);
    place.wb_no(&ctx, "build --spec cheat.toml");
}

#[test]
fn workbench_output_in_a_project_inside_the_game_is_open() {
    // The game kept inside the working folder, where a plain word can name it.
    let place = Place::with_game("work/game");
    let ctx = place.ctx();
    place.wb_no(&ctx, "build --spec cheat.toml --out game");
    place.wb_no(&ctx, "db export --out game/facts.jsonl");
    place.wb_yes(&ctx, "session init --name game");

    let mut ctx = ToolContext::new(place.game.join("bin"));
    ctx.game_dir = Some(place.game.clone());
    let own = place.at("bin/out");
    for command in [
        "build --spec cheat.toml".to_string(),
        "db export --out facts.jsonl".into(),
        format!("menu generate --out '{own}'"),
    ] {
        place.wb_yes(&ctx, &command);
    }
    place.wb_no(&ctx, "db export --out ../facts.jsonl");
    place.wb_no(&ctx, "build --spec ../cheat.toml");

    // With the game's folder itself to work on, or no game, nothing is refused.
    for game in [Some(place.game.clone()), Some(PathBuf::new()), None] {
        let mut ctx = ToolContext::new(&place.game);
        ctx.game_dir = game;
        place.wb_yes(&ctx, &format!("db export --out '{own}'"));
    }
}

/// How a shell command names the bundled helper.
const WB: &str = if cfg!(windows) {
    "& $env:MAKINGREST_WB"
} else {
    "$MAKINGREST_WB"
};

#[test]
fn the_helper_run_from_the_shell_does_not_write_to_the_folder() {
    let place = Place::new();
    link_folder(&place.work.join("link"), &place.game);
    let ctx = place.ctx();
    let before = place.files();
    let game = place.game.display().to_string();
    for dir in [game.as_str(), "../My Game", "link"] {
        for args in [
            format!("db export --out '{dir}/facts.jsonl'"),
            format!("db export --out='{dir}/facts.jsonl'"),
            format!("menu generate --out '{dir}'"),
            format!("agent copy --dest '{dir}'"),
            format!("agent copy --dest='{dir}'"),
            format!("agent copy --to '{dir}'"),
            format!("build --spec cheat.toml --out '{dir}'"),
            format!("build --spec '{dir}/cheat.toml'"),
            format!("build --json --spec='{dir}/cheat.toml'"),
            format!("dump import --file '{dir}/d.json' --save '{dir}/e.json'"),
        ] {
            check::error(&shell(&ctx, &format!("{WB} {args}")), "GameReadOnly", false);
            no(&ctx, &format!("makingrest-wb {args}"));
        }
        for args in [
            format!("dump import --file '{dir}/d.json' --binary '{dir}/game.exe'"),
            format!("dump run '{dir}/game.exe'"),
            format!("db carry --from '{dir}/old.exe' --to '{dir}/game.exe'"),
            format!("build --spec '{dir}/cheat.toml' --out build"),
            format!("static inspect --binary '{dir}/game.exe'; {WB} db export --out facts.jsonl"),
            format!("goal plan --goal 'more ammo in {dir}'"),
            format!("agent copy --dest build; ls '{dir}'"),
        ] {
            yes(&ctx, &format!("{WB} {args}"));
        }
    }
    // From the folder the command changes to.
    for command in [
        format!("cd '{game}'; {WB} build --spec cheat.toml"),
        format!("cd '{game}/bin'; {WB} agent copy --dest ."),
        format!("cd ..; {WB} db export --out 'My Game/facts.jsonl'"),
    ] {
        no(&ctx, &command);
    }
    yes(
        &ctx,
        &format!("cd '{game}'; {WB} static inspect --binary game.exe"),
    );
    yes(&ctx, &format!("cd build; {WB} build --spec ../cheat.toml"));
    // A project inside the game's folder is open, and the rest of it is not.
    let mut own = ToolContext::new(place.game.join("bin"));
    own.game_dir = Some(place.game.clone());
    yes(
        &own,
        &format!("{WB} build --spec cheat.toml; {WB} agent copy --to out"),
    );
    no(&own, &format!("{WB} build --spec ../cheat.toml"));
    assert_eq!(place.files(), before);
}

#[cfg(windows)]
#[test]
fn the_helper_is_known_by_variables_and_in_other_shells() {
    let place = Place::new();
    let ctx = place.ctx();
    let game = place.game.display().to_string();
    for command in [
        "& \"$env:MAKINGREST_WB\" agent copy --dest $env:MAKINGREST_GAME_DIR".into(),
        format!("$out = '{game}'; {WB} agent copy --dest \"$out\\bin\""),
        format!("{WB} agent copy --dest (Join-Path '{game}' 'bin')"),
        format!("cmd /c '%MAKINGREST_WB% build --spec \"{game}\\cheat.toml\"'"),
        format!("powershell -Command \"{WB} agent copy --to '{game}'\""),
        format!("$r = {WB} build --spec '{game}\\cheat.toml' | ConvertFrom-Json"),
        format!("& 'C:\\Tools\\makingrest-wb.exe' agent copy --dest '{game}'"),
    ] {
        no(&ctx, &command);
    }
}

/// Both ways to run the helper judge what it launches alike.
#[cfg(windows)]
#[test]
fn programs_the_helper_launches_leave_the_folder_alone() {
    let place = Place::new();
    link_folder(&place.work.join("link"), &place.game);
    let ctx = place.ctx();
    let before = place.files();
    let game = place.game.display().to_string();
    let system = r"C:\Windows\System32";
    let cmd = format!(r"{system}\cmd.exe");
    let pwsh = format!(r"{system}\WindowsPowerShell\v1.0\powershell.exe");
    for args in [
        format!("--exe build/a.exe --args --log '{game}\\a.log'"),
        "--exe build/a.exe --args --out=link/a.txt".into(),
        format!("--exe build/a.exe --args=--out='{game}\\a.txt'"),
        "--exe build/a.exe --args --out ../link/a.txt --workdir x".into(),
        format!("--exe build/a.exe --workdir '{game}' --args --out bin/a.txt"),
        format!("--spec cheat.toml --args -o '{game}\\a.txt'"),
        format!("--exe '{game}\\game.cmd' --args --log '{game}\\a.log'"),
        format!("--exe '{game}\\unins000.exe' --args /S"),
        format!("--exe '{cmd}' --args /c del '{game}\\settings.ini'"),
        format!("--exe '{cmd}' --args /c 'del \"{game}\\settings.ini\"'"),
        format!("--exe '{cmd}' --args=/c --args=del --args='{game}\\settings.ini'"),
        format!("--exe '{cmd}' --args /d /c 'echo x > \"{game}\\new.txt\"'"),
        format!("--exe '{cmd}' --args /c copy build\\a.dll '{game}'"),
        format!("--exe '{cmd}' --workdir '{game}' --args /c del settings.ini"),
        format!("--exe '{cmd}' --workdir . --args /c del link\\settings.ini"),
        format!(
            "--exe '{cmd}' --args /c rd /s /q '{}'",
            place.outer.display()
        ),
        format!("--exe ./cmd.exe --args /c del '{game}\\settings.ini'"),
        format!("--exe '{pwsh}' --args -NoProfile -Command \"Remove-Item '{game}\\settings.ini'\""),
        format!("--exe '{system}\\robocopy.exe' --args build '{game}' /MIR"),
        format!("--exe 'C:\\Python\\python.exe' --args patch.py '{game}\\settings.ini'"),
    ] {
        no(&ctx, &format!("{WB} launch {args}"));
        place.wb_no(&ctx, &format!("launch {args}"));
    }
    for args in [
        format!("--exe '{game}\\game.cmd'"),
        format!("--exe '{game}\\game.cmd' --workdir '{game}' --args -log -windowed -dir '{game}'"),
        "--exe link/game.cmd".into(),
        // The run's own program may be told where the game is.
        format!("--exe build/a.exe --args --game '{game}\\game.exe'"),
        format!("--exe build/a.exe --workdir '{game}' --args -log -windowed"),
        "--exe build/a.exe --args --log a.log".into(),
        format!("--spec cheat.toml --args --game '{game}'"),
        format!("--spec '{game}\\cheat.toml'"),
        format!("--exe '{cmd}' --args /c type '{game}\\settings.ini'"),
        format!("--exe '{cmd}' --args /c '\"{game}\\game.cmd\"'"),
        format!("--exe '{cmd}' --args /c del build\\a.dll"),
        format!(
            "--exe '{system}\\robocopy.exe' --args '{game}\\bin' '{}' /E",
            place.work.display()
        ),
    ] {
        yes(&ctx, &format!("{WB} launch {args}"));
        place.wb_yes(&ctx, &format!("launch {args}"));
    }
    assert_eq!(place.files(), before);
}

/// The limit the module and docs/usage.md describe. If one of these is caught one day, say
/// so there.
#[cfg(windows)]
#[test]
fn a_path_no_part_of_the_command_spells_out_is_not_seen() {
    let place = Place::new();
    let ctx = place.ctx();
    let outer = place.outer.display();
    for command in [
        "python patch_the_game.py".to_string(),
        format!("$p = '{outer}\\My' + ' Game'; Remove-Item \"$p\\settings.ini\""),
        "Remove-Item (Get-Content paths.txt)".into(),
    ] {
        yes(&ctx, &command);
    }
}
