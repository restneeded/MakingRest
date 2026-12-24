//! Where a path the model gave really points.
//!
//! An executor that works beside others runs in a linked git worktree, while its task and
//! the planner's notes often name files by their absolute path in the main working tree.
//! Such a path is rewritten to the same file in the run's own worktree, so a call never
//! reads or changes the copy other runs share. The relationship is read from git's own
//! files (`.git` and `commondir`), which is what `git worktree add` leaves behind, so it
//! costs no process and needs nothing passed to the run.

use crate::normalize;
use std::borrow::Cow;
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};

/// A path's parts in a form that compares. On Windows letter case does not count, and
/// `\\?\C:\x` is the same as `C:\x`.
pub(crate) fn key(path: &Path) -> Vec<String> {
    let fold = |s: &std::ffi::OsStr| {
        let s = s.to_string_lossy();
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.into_owned()
        }
    };
    path.components()
        .map(|c| match c {
            Component::Prefix(p) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    format!("{}:", char::from(d).to_ascii_lowercase())
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    format!("//{}/{}", fold(server), fold(share))
                }
                _ => fold(p.as_os_str()),
            },
            other => fold(other.as_os_str()),
        })
        .collect()
}

/// What is left of `path` below `root`, or None when it is not inside it. Both must be
/// normalized.
pub(crate) fn below(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = key(root);
    key(path)
        .starts_with(&root)
        .then(|| path.components().skip(root.len()).collect())
}

/// `root` joined with `rest`, without the trailing separator an empty `rest` would add.
fn under(root: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rest)
    }
}

pub(crate) fn is_inside(root: &Path, path: &Path) -> bool {
    below(&normalize(root), &normalize(path)).is_some()
}

/// The linked worktree `dir` is in: its top folder, and the top of the repository's main
/// working tree. None in the main tree itself, in a submodule, outside git, and for a
/// bare repository, which has no main tree.
fn linked_worktree(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let (top, link) = dir.ancestors().find_map(|top| {
        let link = top.join(".git");
        link.exists().then_some((top, link))
    })?;
    // In the main tree `.git` is a folder, and reading it as a file fails.
    let text = fs::read_to_string(&link).ok()?;
    let git_dir = top.join(text.trim().strip_prefix("gitdir:")?.trim());
    // Only a linked worktree's git folder has `commondir`; a submodule's does not.
    let common = fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = normalize(&git_dir.join(common.trim()));
    if common.file_name()? != ".git" {
        return None;
    }
    Some((top.to_path_buf(), common.parent()?.to_path_buf()))
}

/// `requested` against `workdir`, normalized, with nothing rewritten or refused.
pub(crate) fn as_given(workdir: &Path, requested: &str) -> PathBuf {
    normalize(&base(workdir, requested).join(requested))
}

/// `workdir`, made absolute when `requested` is, so the two compare.
fn base(workdir: &Path, requested: &str) -> PathBuf {
    if Path::new(requested).has_root()
        && workdir.is_relative()
        && let Ok(full) = std::path::absolute(workdir)
    {
        return full;
    }
    workdir.to_path_buf()
}

/// The path inside `workdir` that `requested` stands for, spelled the way `workdir` is.
/// An absolute path into the main working tree becomes the same path in the worktree
/// `workdir` is in. None when it lands outside `workdir`.
pub(crate) fn locate(workdir: &Path, requested: &str) -> Option<PathBuf> {
    let work = normalize(&base(workdir, requested));
    let path = as_given(workdir, requested);
    if let Some(rest) = below(&work, &path) {
        return Some(under(&work, &rest));
    }
    // A relative path that climbs out of the working directory is refused, not guessed at.
    if !Path::new(requested).has_root() {
        return None;
    }
    let (top, main) = linked_worktree(&work)?;
    let rest = below(&main, &path)?;
    // Git's own files are not part of the tree. Neither is another worktree that happens
    // to be kept inside the main one: its files are a different run's work.
    let first = rest.components().next();
    if first.is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
        || linked_worktree(&path).is_some()
    {
        return None;
    }
    let rest = below(&work, &under(&top, &rest))?;
    Some(under(&work, &rest))
}

/// How a result names the file it used: a relative path as it was given, since it starts
/// at the working directory, and an absolute one as the path really used.
pub(crate) fn shown<'a>(requested: &'a str, used: &Path) -> Cow<'a, str> {
    if Path::new(requested).has_root() {
        Cow::Owned(used.display().to_string())
    } else {
        Cow::Borrowed(requested)
    }
}

/// A line that says a path was rewritten, for a result that would not show it otherwise.
/// None when `used` is the file that was asked for.
pub(crate) fn rewrite_note(workdir: &Path, requested: &str, used: &Path) -> Option<String> {
    (key(&as_given(workdir, requested)) != key(used)).then(|| {
        format!(
            "[`{requested}` is in the main working tree; used this run's copy: {}]\n",
            used.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ToolContext, Toolbox, resolve_in_workdir, resolve_read_path};
    use serde_json::json;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A repository, and two worktrees kept inside its main tree as a run folder in the
    /// project keeps them: `main`, `x1`, `x2`.
    fn trees() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        // Git writes the long, link-free path, and a temp folder may be spelled another way.
        let real = fs::canonicalize(dir.path()).unwrap();
        let text = real.to_str().unwrap();
        let main = Path::new(text.strip_prefix(r"\\?\").unwrap_or(text)).join("Main");
        fs::create_dir_all(main.join("src")).unwrap();
        fs::write(main.join("src/a.txt"), "main\n").unwrap();
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["add", "--all"]);
        git(&main, &["commit", "-q", "-m", "init"]);
        let trees = main.join(".runs/r/worktrees");
        let (x1, x2) = (trees.join("x1"), trees.join("x2"));
        for tree in [&x1, &x2] {
            let tree = tree.to_str().unwrap();
            git(&main, &["worktree", "add", "-q", "--detach", tree]);
        }
        fs::write(x1.join("src/a.txt"), "tree\n").unwrap();
        (dir, normalize(&main), normalize(&x1), normalize(&x2))
    }

    fn at(workdir: &Path, requested: &Path) -> Result<PathBuf, String> {
        resolve_in_workdir(workdir, requested.to_str().unwrap())
    }

    #[test]
    fn main_tree_paths_become_worktree_paths() {
        let (_dir, main, x1, x2) = trees();
        let a = x1.join("src").join("a.txt");
        assert_eq!(at(&x1, &main.join("src/a.txt")).unwrap(), a);
        assert_eq!(at(&x1, &main.join("src/../src/./a.txt")).unwrap(), a);
        assert_eq!(at(&x1, &main).unwrap(), x1);
        // The target need not exist, nor its folder.
        let new = at(&x1, &main.join("new/deep/b.txt")).unwrap();
        assert_eq!(new, x1.join("new").join("deep").join("b.txt"));
        // The run's own paths stay as they are, though they are inside the main tree too.
        assert_eq!(at(&x1, &a).unwrap(), a);
        assert_eq!(at(&x1, &x1.join("no.txt")).unwrap(), x1.join("no.txt"));
        assert_eq!(at(&x1, &x1).unwrap(), x1);
        // Another run's worktree, git's own files, and the rest of the disk are not mapped.
        assert!(at(&x1, &x2.join("src/a.txt")).is_err());
        assert!(at(&x1, &main.join(".git/config")).is_err());
        assert!(at(&x1, &main.with_file_name("Main2").join("a.txt")).is_err());
        assert!(at(&x1, &main.join("../other.txt")).is_err());
        // In the main tree nothing is rewritten.
        let own = main.join("src").join("a.txt");
        assert_eq!(at(&main, &own).unwrap(), own);
    }

    #[test]
    fn relative_paths_keep_starting_at_the_workdir() {
        let (_dir, _main, x1, _x2) = trees();
        let get = |p: &str| resolve_in_workdir(&x1, p);
        assert_eq!(get("src/a.txt").unwrap(), x1.join("src").join("a.txt"));
        assert_eq!(get("new/b.txt").unwrap(), x1.join("new").join("b.txt"));
        assert_eq!(get(".").unwrap(), x1);
        // Climbing out into the main tree is still refused.
        assert!(get("../../../../src/a.txt").is_err());
    }

    #[test]
    fn a_run_in_a_subfolder_maps_only_that_subfolder() {
        let (_dir, main, x1, _x2) = trees();
        let work = x1.join("src");
        assert_eq!(
            at(&work, &main.join("src/a.txt")).unwrap(),
            work.join("a.txt")
        );
        assert!(at(&work, &main.join("other/a.txt")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_spellings_of_a_path_are_the_same_path() {
        let (_dir, main, x1, _x2) = trees();
        let a = x1.join("src").join("a.txt");
        let main_a = main.join("src").join("a.txt");
        for from in [&main_a, &a] {
            let text = from.to_str().unwrap();
            for spelled in [
                text.to_uppercase(),
                text.to_lowercase(),
                text.replace('\\', "/"),
                format!(r"\\?\{text}"),
                text[2..].to_string(),
            ] {
                let got = resolve_in_workdir(&x1, &spelled).unwrap();
                assert_eq!(key(&got), key(&a), "{spelled}");
                assert!(got.starts_with(&x1), "{spelled}: {}", got.display());
            }
        }
        // The working directory may be the verbatim one, as `canonicalize` gives it.
        let verbatim = PathBuf::from(format!(r"\\?\{}", x1.display()));
        let got = at(&verbatim, &main_a).unwrap();
        assert_eq!(got, verbatim.join("src").join("a.txt"));
        assert_eq!(fs::read_to_string(got).unwrap(), "tree\n");
    }

    #[test]
    fn file_tools_use_the_worktree_and_say_so() {
        let (_dir, main, x1, _x2) = trees();
        let ctx = ToolContext::new(&x1);
        let tools = Toolbox::standard();
        let call = |name: &str, args: serde_json::Value| tools.call(&ctx, name, &args.to_string());
        let (main_a, a) = (main.join("src/a.txt"), x1.join("src").join("a.txt"));
        let used = a.display().to_string();

        let read = call("read_file", json!({"path": main_a}));
        assert!(read.ok && read.content.ends_with("tree\n"), "{read:?}");
        assert!(read.content.contains(&used), "{read:?}");
        // Nothing is added when the path was right.
        assert_eq!(call("read_file", json!({"path": a})).content, "tree\n");

        let edit = call(
            "edit_file",
            json!({"path": main_a, "old_text": "tree", "new_text": "edited"}),
        );
        assert_eq!(edit.content, format!("replaced 1 match in {used}"));
        let new = x1.join("new").join("b.txt").display().to_string();
        let wrote = call(
            "write_file",
            json!({"path": main.join("new/b.txt"), "content": "hi"}),
        );
        assert_eq!(wrote.content, format!("wrote 2 bytes to {new}"));
        let relative = call("write_file", json!({"path": "c.txt", "content": "hi"}));
        assert_eq!(relative.content, "wrote 2 bytes to c.txt");
        let missing = call("read_file", json!({"path": main.join("no.txt")}));
        let no = x1.join("no.txt").display().to_string();
        let missing = crate::failure::check::error(&missing, "NotFound", false);
        assert!(
            missing["message"].as_str().unwrap().contains(&no),
            "{missing}"
        );

        assert_eq!(fs::read_to_string(&a).unwrap(), "edited\n");
        assert_eq!(fs::read_to_string(&main_a).unwrap(), "main\n");
        assert!(!main.join("new").exists() && Path::new(&new).exists());

        let diff = crate::git::GitDiff;
        let diff = crate::Tool::call(&diff, &ctx, &json!({"paths": [main_a]}));
        assert!(diff.ok && diff.content.contains("+edited"), "{diff:?}");
        assert!(diff.content.contains(&used), "{diff:?}");
    }

    #[test]
    fn ownership_is_checked_on_the_rewritten_path() {
        let (_dir, main, x1, _x2) = trees();
        let mut ctx = ToolContext::new(&x1);
        ctx.only_in = vec!["src/".into()];
        let tools = Toolbox::standard();
        let write = |path: PathBuf| {
            let args = json!({"path": path, "content": "x"}).to_string();
            tools.call(&ctx, "write_file", &args).ok
        };
        assert!(write(main.join("src/b.txt")));
        assert!(!write(main.join("b.txt")));
        assert!(!main.join("src/b.txt").exists() && !x1.join("b.txt").exists());
    }

    #[test]
    fn read_only_folders_inside_the_main_tree_are_read_where_they_are() {
        let (_dir, main, x1, _x2) = trees();
        let game = main.join("game");
        let run = main.join(".runs").join("r-x1");
        let read = |game: Option<&Path>, path: &Path| {
            resolve_read_path(&x1, game, Some(&run), path.to_str().unwrap()).unwrap()
        };
        let dll = game.join("client.dll");
        assert_eq!(read(Some(&game), &dll), dll);
        let menu = run.join("menu.json");
        assert_eq!(read(Some(&game), &menu), menu);
        assert!(at(&x1, &dll).unwrap().starts_with(&x1));
        // A project kept inside the game's folder still reads its worktree.
        let a = x1.join("src").join("a.txt");
        assert_eq!(read(main.parent(), &main.join("src/a.txt")), a);
        // A file only the game's folder has, such as an ignored one, is read from there.
        let pak = main.join("data.pak");
        fs::write(&pak, "pak").unwrap();
        assert_eq!(read(Some(&main), &pak), pak);
    }
}
