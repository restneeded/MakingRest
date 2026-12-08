//! Memory v2 phase 1: project ids. Two folders with the same name get different ids, and
//! a clone somewhere else, under another name, gets the same id as the original.

use makingrest_memory::{ProjectIdentity, SqliteStore};
use std::path::Path;
use std::process::Command;

/// Runs git in `dir` with a fixed identity and no hooks or signing from the machine's
/// config, so the test does not depend on how git is set up here. Returns false when
/// git is not installed.
fn git(dir: &Path, args: &[&str]) -> bool {
    let hooks = dir.join(".no-hooks");
    let status = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
        ])
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args(args)
        .output();
    match status {
        Ok(out) if out.status.success() => true,
        Ok(out) => panic!(
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(_) => false,
    }
}

#[test]
fn two_folders_with_the_same_name_get_different_ids() {
    let base = tempfile::tempdir().unwrap();
    let a = base.path().join("one").join("app");
    let b = base.path().join("two").join("app");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let id_a = ProjectIdentity::resolve(&a);
    let id_b = ProjectIdentity::resolve(&b);
    assert_eq!(id_a.name, "app");
    assert_eq!(id_b.name, "app");
    assert_ne!(id_a.id, id_b.id);
    // The same folder gives the same id every time.
    assert_eq!(ProjectIdentity::resolve(&a).id, id_a.id);

    // Both are kept apart in the projects table, and only the first one claims legacy
    // records named `app`.
    let mut store = SqliteStore::in_memory().unwrap();
    store.resolve_project(&id_a).unwrap();
    store.resolve_project(&id_b).unwrap();
    let named = store.projects_named("app").unwrap();
    assert_eq!(named.len(), 2);
}

#[test]
fn a_clone_elsewhere_gets_the_same_id_and_a_subfolder_resolves_to_the_root() {
    let base = tempfile::tempdir().unwrap();
    let original = base.path().join("app");
    std::fs::create_dir_all(original.join("src")).unwrap();
    std::fs::write(original.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    if !git(&original, &["init", "-q"]) {
        eprintln!("git is not installed, skipping the clone check");
        return;
    }
    git(&original, &["add", "."]);
    git(&original, &["commit", "-q", "-m", "first"]);

    let elsewhere = base.path().join("somewhere").join("renamed");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    git(
        base.path(),
        &[
            "clone",
            "-q",
            &original.to_string_lossy(),
            &elsewhere.to_string_lossy(),
        ],
    );

    let first = ProjectIdentity::resolve(&original);
    let clone = ProjectIdentity::resolve(&elsewhere);
    assert!(first.root_commit.is_some());
    assert_eq!(first.root_commit, clone.root_commit);
    assert_eq!(first.id, clone.id);
    assert_eq!(clone.name, "renamed");

    let sub = ProjectIdentity::resolve(&original.join("src"));
    assert_eq!(sub.id, first.id);
    assert_eq!(sub.name, "app");

    // A later commit does not change the id.
    std::fs::write(original.join("README.md"), "hello\n").unwrap();
    git(&original, &["add", "."]);
    git(&original, &["commit", "-q", "-m", "second"]);
    assert_eq!(ProjectIdentity::resolve(&original).id, first.id);

    // The clone is recorded as another folder of the same project, under the first name.
    let mut store = SqliteStore::in_memory().unwrap();
    store.resolve_project(&first).unwrap();
    store.resolve_project(&clone).unwrap();
    let projects = store.projects().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "app");
    assert_eq!(projects[0].paths.split(',').count(), 2);
}
