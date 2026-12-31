//! The built-in runtime drivers an external build spec can name in `driver`.
//!
//! The list is `payload/data/runtime-drivers.json`. It is compiled in, so a spec can be
//! checked before the payload is found.
//!
//! A user can add a named driver package. Each one is stored in
//! `<state_dir>/runtime-drivers/<id>.json`.

use crate::error::{TypedFailure, WbResult};
use crate::menu::valid_slug;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The catalog schema this build reads.
pub const RUNTIME_DRIVER_SCHEMA: u32 = 1;

/// The variable that carries the run's selected runtime driver to the workbench helper.
pub const RUNTIME_DRIVER_ENV: &str = "MAKINGREST_RUNTIME_DRIVER";

const BUILTIN: &str = include_str!("../../../payload/data/runtime-drivers.json");

/// One runtime driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDriver {
    /// The stable id a build spec names.
    pub id: String,
    pub name: String,
    /// The fixed generated-payload adapter selected by this entry.
    pub adapter: String,
    /// Where the entry comes from, such as `builtin`.
    pub source: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u32,
    drivers: Vec<RuntimeDriver>,
}

/// The drivers this build ships.
pub fn builtin() -> WbResult<Vec<RuntimeDriver>> {
    parse(BUILTIN)
}

/// Parses and checks a catalog.
pub fn parse(text: &str) -> WbResult<Vec<RuntimeDriver>> {
    let catalog: Catalog =
        serde_json::from_str(text).map_err(|e| invalid(format!("not a valid catalog: {e}")))?;
    if catalog.schema != RUNTIME_DRIVER_SCHEMA {
        return Err(invalid(format!(
            "schema {} is not supported; this build supports schema {RUNTIME_DRIVER_SCHEMA}",
            catalog.schema
        )));
    }
    let mut seen = BTreeSet::new();
    for driver in &catalog.drivers {
        let id = driver.id.as_str();
        if !valid_slug(id) {
            return Err(invalid(format!("`{id}` is not a valid driver id")));
        }
        if !seen.insert(id) {
            return Err(invalid(format!("driver id `{id}` is listed twice")));
        }
        for (field, value) in [
            ("name", &driver.name),
            ("adapter", &driver.adapter),
            ("source", &driver.source),
        ] {
            if value.trim().is_empty() {
                return Err(invalid(format!("driver `{id}` has a blank {field}")));
            }
        }
    }
    Ok(catalog.drivers)
}

fn invalid(reason: String) -> TypedFailure {
    TypedFailure::new(
        "RuntimeDriverCatalogInvalid",
        format!("runtime driver catalog: {reason}"),
        "fix the runtime driver catalog; if it is the built-in one, report this as a bug",
    )
}

/// The fixed adapters, plus a driver package uploaded by the user.
const ADAPTERS: [&str; 2] = ["ironshield", "custom"];

/// The `source` of every driver that comes from an alias.
const USER_SOURCE: &str = "user";

/// A user's own name for one of the adapters, as it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserRuntimeDriver {
    pub id: String,
    pub name: String,
    pub adapter: String,
    /// Folder to upload for a custom driver. Omitted when renaming an existing upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl UserRuntimeDriver {
    fn validate(&self) -> WbResult<()> {
        let id = self.id.as_str();
        check_id(id)?;
        if is_builtin(id)? {
            return Err(invalid_user(format!(
                "`{id}` is the id of a built-in runtime driver"
            )));
        }
        if self.name.trim().is_empty() {
            return Err(invalid_user(format!("runtime driver `{id}` needs a name")));
        }
        if !ADAPTERS.contains(&self.adapter.as_str()) {
            return Err(invalid_user(format!(
                "runtime driver `{id}` has unknown adapter `{}`; use one of: {}",
                self.adapter,
                ADAPTERS.join(", ")
            )));
        }
        Ok(())
    }

    fn into_driver(self) -> RuntimeDriver {
        RuntimeDriver {
            id: self.id,
            name: self.name,
            adapter: self.adapter,
            source: USER_SOURCE.into(),
        }
    }
}

/// A stored file that is not a usable alias. It is left as it is so it can be repaired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenRuntimeDriver {
    /// The id the file name takes up.
    pub id: String,
    pub path: String,
    pub error: String,
}

/// Every usable alias, and the files that could not be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRuntimeDriverList {
    pub drivers: Vec<RuntimeDriver>,
    pub broken: Vec<BrokenRuntimeDriver>,
}

/// Lists the user's aliases by name. A file that cannot be used is reported with its path
/// instead of hiding the rest of the store.
pub fn list_user(state_dir: &Path) -> WbResult<UserRuntimeDriverList> {
    let mut list = UserRuntimeDriverList {
        drivers: Vec::new(),
        broken: Vec::new(),
    };
    let dir = store_dir(state_dir);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(list),
        Err(e) => return Err(io_failure(&dir, "read folder", e)),
    };
    for entry in entries {
        let path = entry
            .map_err(|e| io_failure(&dir, "read folder", e))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let id = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        match read_user(&path, &id) {
            Ok(alias) => list.drivers.push(alias.into_driver()),
            Err(e) => list.broken.push(BrokenRuntimeDriver {
                id,
                path: path.display().to_string(),
                error: e.message,
            }),
        }
    }
    list.drivers
        .sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
    list.broken.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(list)
}

/// Checks and saves an alias under its id. A file that already has the id, even a broken
/// one, is only replaced when `replace` is set.
pub fn save_user(
    state_dir: &Path,
    alias: &UserRuntimeDriver,
    replace: bool,
) -> WbResult<RuntimeDriver> {
    alias.validate()?;
    let mut alias = alias.clone();
    alias.name = alias.name.trim().to_string();
    let path = user_path(state_dir, &alias.id);
    if !replace && path.exists() {
        return Err(TypedFailure::new(
            "RuntimeDriverExists",
            format!("runtime driver `{}` already exists", alias.id),
            "pick another id, or replace the saved runtime driver",
        ));
    }
    if alias.adapter == "custom" {
        if let Some(folder) = alias.folder.clone() {
            import_folder(Path::new(&folder), &user_files_dir(state_dir, &alias.id))?;
        } else if !folder_has_files(&user_files_dir(state_dir, &alias.id)) {
            return Err(invalid_user(format!(
                "choose a folder containing the files for `{}`",
                alias.name
            )));
        }
        alias.folder = None;
    }
    let text = serde_json::to_string_pretty(&alias).map_err(|e| invalid_user(e.to_string()))?;
    write_atomic(&path, format!("{text}\n").as_bytes())?;
    Ok(alias.into_driver())
}

/// Deletes the stored file for an id. The file does not have to be usable, so one that is
/// broken or shadowed by a built-in driver can be removed too.
pub fn remove_user(state_dir: &Path, id: &str) -> WbResult<()> {
    check_id(id)?;
    let path = user_path(state_dir, id);
    std::fs::remove_file(&path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => missing(id),
        _ => io_failure(&path, "delete", e),
    })?;
    let files = user_files_dir(state_dir, id);
    if files.exists() {
        std::fs::remove_dir_all(&files).map_err(|e| io_failure(&files, "delete folder", e))?;
    }
    Ok(())
}

/// Finds a driver by id. A built-in driver wins over a stored file with the same id.
pub fn resolve(state_dir: &Path, id: &str) -> WbResult<RuntimeDriver> {
    if let Some(driver) = builtin()?.into_iter().find(|driver| driver.id == id) {
        return Ok(driver);
    }
    check_id(id)?;
    read_user(&user_path(state_dir, id), id).map(UserRuntimeDriver::into_driver)
}

/// The uploaded package for a custom driver.
pub fn user_files_dir(state_dir: &Path, id: &str) -> PathBuf {
    store_dir(state_dir).join(id).join("files")
}

fn store_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("runtime-drivers")
}

fn folder_has_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_file() || kind.is_dir())
        })
}

fn import_folder(source: &Path, target: &Path) -> WbResult<()> {
    if !source.is_dir() || !folder_has_files(source) {
        return Err(invalid_user(format!(
            "driver folder {} does not exist or has no files",
            source.display()
        )));
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| io_failure(parent, "create folder", e))?;
    let staging = parent.join(format!(
        ".upload-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    copy_folder(source, &staging)?;
    if target.exists() {
        std::fs::remove_dir_all(target).map_err(|e| io_failure(target, "replace folder", e))?;
    }
    std::fs::rename(&staging, target).map_err(|e| io_failure(target, "save folder", e))
}

fn copy_folder(source: &Path, target: &Path) -> WbResult<()> {
    std::fs::create_dir_all(target).map_err(|e| io_failure(target, "create folder", e))?;
    for entry in std::fs::read_dir(source).map_err(|e| io_failure(source, "read folder", e))? {
        let entry = entry.map_err(|e| io_failure(source, "read folder", e))?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|e| io_failure(&from, "inspect", e))?;
        if kind.is_dir() {
            copy_folder(&from, &to)?;
        } else if kind.is_file() {
            std::fs::copy(&from, &to).map_err(|e| io_failure(&from, "copy", e))?;
        }
    }
    Ok(())
}

fn user_path(state_dir: &Path, id: &str) -> PathBuf {
    store_dir(state_dir).join(format!("{id}.json"))
}

/// Reads one stored alias, which has to carry the id its file is named after.
fn read_user(path: &Path, id: &str) -> WbResult<UserRuntimeDriver> {
    let bytes = std::fs::read(path).map_err(|e| match e.kind() {
        ErrorKind::NotFound => missing(id),
        _ => io_failure(path, "read", e),
    })?;
    let label = path.display();
    let alias: UserRuntimeDriver = serde_json::from_slice(&bytes)
        .map_err(|e| invalid_user(format!("{label} is not a valid runtime driver: {e}")))?;
    if alias.id != id {
        return Err(invalid_user(format!(
            "{label} has id `{}`, which does not match its file name",
            alias.id
        )));
    }
    alias.validate()?;
    if alias.adapter == "custom" {
        let files = path.with_extension("").join("files");
        if !folder_has_files(&files) {
            return Err(invalid_user(format!(
                "driver `{id}` has no uploaded files; replace its files or remove it"
            )));
        }
    }
    Ok(alias)
}

fn is_builtin(id: &str) -> WbResult<bool> {
    Ok(builtin()?.iter().any(|driver| driver.id == id))
}

/// Checks that an id is safe to use as a file name.
fn check_id(id: &str) -> WbResult<()> {
    if !valid_slug(id) {
        return Err(invalid_user(format!(
            "runtime driver id `{id}` must be 1 to 64 lowercase letters, digits, '-' or '_', starting with a letter or digit"
        )));
    }
    if is_reserved_file_name(id) {
        return Err(invalid_user(format!(
            "runtime driver id `{id}` is a reserved file name on Windows"
        )));
    }
    Ok(())
}

/// Whether Windows reads this slug as a device, even with an extension.
fn is_reserved_file_name(slug: &str) -> bool {
    let numbered = |prefix| {
        slug.strip_prefix(prefix)
            .is_some_and(|n: &str| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    matches!(slug, "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> WbResult<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_failure(parent, "create folder", e))?;
    }
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let written = std::fs::write(&tmp, bytes)
        .map_err(|e| io_failure(&tmp, "write", e))
        .and_then(|()| std::fs::rename(&tmp, path).map_err(|e| io_failure(path, "replace", e)));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

fn missing(id: &str) -> TypedFailure {
    TypedFailure::new(
        "RuntimeDriverMissing",
        format!("runtime driver `{id}` was not found"),
        "pick a built-in runtime driver, or save one under this id",
    )
}

fn invalid_user(message: impl Into<String>) -> TypedFailure {
    TypedFailure::new(
        "RuntimeDriverInvalid",
        message,
        "fix the runtime driver and save it again, or remove it",
    )
}

fn io_failure(path: &Path, action: &str, error: std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "RuntimeDriverIoFailed",
        format!("could not {action} {}: {error}", path.display()),
        "check the folder is writable and try again",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn alias(id: &str, name: &str, adapter: &str) -> UserRuntimeDriver {
        UserRuntimeDriver {
            id: id.into(),
            name: name.into(),
            adapter: adapter.into(),
            folder: None,
        }
    }

    /// Puts a file in the store without any checks.
    fn store(state_dir: &Path, stem: &str, text: &str) {
        std::fs::create_dir_all(store_dir(state_dir)).unwrap();
        std::fs::write(user_path(state_dir, stem), text).unwrap();
    }

    #[test]
    fn aliases_round_trip_and_can_be_removed() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        assert_eq!(list_user(state).unwrap().drivers, []);
        assert!(!store_dir(state).exists(), "listing creates nothing");

        let saved = save_user(state, &alias("mine", "  My driver ", "ironshield"), false).unwrap();
        assert_eq!(
            saved,
            RuntimeDriver {
                id: "mine".into(),
                name: "My driver".into(),
                adapter: "ironshield".into(),
                source: "user".into(),
            }
        );
        let other = save_user(state, &alias("a", "Other", "ironshield"), false).unwrap();
        assert_eq!(resolve(state, "mine").unwrap(), saved);
        let list = list_user(state).unwrap();
        assert_eq!(list.drivers, [saved, other]);
        assert_eq!(list.broken, []);

        let bytes = std::fs::read(user_path(state, "mine")).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"id": "mine", "name": "My driver", "adapter": "ironshield"})
        );
        let files = std::fs::read_dir(store_dir(state)).unwrap().count();
        assert_eq!(files, 2, "no temporary file is left");

        remove_user(state, "mine").unwrap();
        for failure in [
            resolve(state, "mine").unwrap_err(),
            remove_user(state, "mine").unwrap_err(),
        ] {
            assert_eq!(failure.code, "RuntimeDriverMissing");
        }
    }

    #[test]
    fn custom_driver_packages_round_trip_and_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let package = dir.path().join("package");
        std::fs::create_dir_all(package.join("nested")).unwrap();
        std::fs::write(package.join("nested/driver.cpp"), "// driver").unwrap();
        std::fs::write(package.join("driver.sys"), "sys").unwrap();
        let mut uploaded = alias("mine", "My cracked driver", "custom");
        uploaded.folder = Some(package.display().to_string());
        let saved = save_user(&state, &uploaded, false).unwrap();
        assert_eq!(saved.adapter, "custom");
        let files = user_files_dir(&state, "mine");
        assert!(files.join("nested/driver.cpp").is_file());
        assert!(files.join("driver.sys").is_file());
        assert_eq!(resolve(&state, "mine").unwrap(), saved);
        std::fs::remove_file(package.join("driver.sys")).unwrap();
        assert!(
            files.join("driver.sys").is_file(),
            "the upload owns its copy"
        );

        let renamed = alias("mine", "Renamed", "custom");
        save_user(&state, &renamed, true).unwrap();
        assert!(
            files.join("nested/driver.cpp").is_file(),
            "renaming keeps files"
        );
        remove_user(&state, "mine").unwrap();
        assert!(!files.exists());
    }

    #[test]
    fn collisions_need_replace_and_builtins_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        save_user(state, &alias("mine", "First", "ironshield"), false).unwrap();
        let second = alias("mine", "Second", "ironshield");
        let failure = save_user(state, &second, false).unwrap_err();
        assert_eq!(failure.code, "RuntimeDriverExists");
        assert_eq!(resolve(state, "mine").unwrap().name, "First");
        save_user(state, &second, true).unwrap();
        assert_eq!(resolve(state, "mine").unwrap(), second.into_driver());

        // A broken file is not overwritten by accident either.
        store(state, "bad", "{");
        let repaired = alias("bad", "Repaired", "ironshield");
        let failure = save_user(state, &repaired, false).unwrap_err();
        assert_eq!(failure.code, "RuntimeDriverExists");
        save_user(state, &repaired, true).unwrap();

        let failure =
            save_user(state, &alias("ironshield", "Name", "ironshield"), true).unwrap_err();
        assert_eq!(failure.code, "RuntimeDriverInvalid");
        assert!(failure.message.contains("built-in"), "{}", failure.message);
    }

    #[test]
    fn invalid_aliases_are_rejected_on_save_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        for (alias, reason) in [
            (alias("mine", "Name", "other"), "unknown adapter `other`"),
            (
                alias("mine", "Name", "process"),
                "unknown adapter `process`",
            ),
            (alias("mine", "Name", "Process"), "unknown adapter"),
            (alias("mine", " ", "ironshield"), "needs a name"),
        ] {
            store(state, "mine", &serde_json::to_string(&alias).unwrap());
            for failure in [
                save_user(state, &alias, true).unwrap_err(),
                resolve(state, "mine").unwrap_err(),
            ] {
                assert_eq!(failure.code, "RuntimeDriverInvalid");
                assert!(failure.message.contains(reason), "{}", failure.message);
            }
        }
        for id in [
            "", "Mine", "-a", "a b", "../a", "a.b", "con", "nul", "com1", "lpt9",
        ] {
            for failure in [
                save_user(state, &alias(id, "Name", "ironshield"), true).unwrap_err(),
                resolve(state, id).unwrap_err(),
                remove_user(state, id).unwrap_err(),
            ] {
                assert_eq!(failure.code, "RuntimeDriverInvalid", "{id}");
            }
        }
        for id in ["console", "com", "com10", "lpt-1"] {
            save_user(state, &alias(id, "Name", "ironshield"), false).unwrap();
        }
    }

    #[test]
    fn broken_files_are_listed_apart_and_do_not_block_others() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let good = save_user(state, &alias("good", "Good", "ironshield"), false).unwrap();
        let cases = [
            (
                "extra",
                r#"{"id":"extra","name":"N","adapter":"process","source":"user"}"#,
                "unknown field `source`",
            ),
            ("malformed", "{", "not a valid runtime driver"),
            (
                "moved",
                r#"{"id":"good","name":"N","adapter":"process"}"#,
                "does not match its file name",
            ),
            (
                "partial",
                r#"{"id":"partial","name":"N"}"#,
                "missing field `adapter`",
            ),
        ];
        for (stem, text, _) in cases {
            store(state, stem, text);
        }
        let list = list_user(state).unwrap();
        assert_eq!(list.drivers, std::slice::from_ref(&good));
        assert_eq!(list.broken.len(), cases.len());
        for (broken, (stem, _, reason)) in list.broken.iter().zip(cases) {
            assert_eq!(broken.id, stem);
            assert_eq!(broken.path, user_path(state, stem).display().to_string());
            assert!(broken.error.contains(reason), "{}", broken.error);
            let failure = resolve(state, stem).unwrap_err();
            assert_eq!(failure.message, broken.error);
        }
        assert_eq!(resolve(state, "good").unwrap(), good);
        for (stem, _, _) in cases {
            remove_user(state, stem).unwrap();
        }
        assert_eq!(list_user(state).unwrap().broken, []);
    }

    #[test]
    fn a_file_shadowed_by_a_builtin_is_broken_but_removable() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let shadowed = alias("ironshield", "Mine", "process");
        store(
            state,
            "ironshield",
            &serde_json::to_string(&shadowed).unwrap(),
        );
        assert_eq!(resolve(state, "ironshield").unwrap(), builtin().unwrap()[0]);
        let list = list_user(state).unwrap();
        assert_eq!(list.drivers, []);
        assert_eq!(list.broken[0].id, "ironshield");
        assert!(list.broken[0].error.contains("built-in"));

        remove_user(state, "ironshield").unwrap();
        assert!(!user_path(state, "ironshield").exists());
        assert_eq!(resolve(state, "ironshield").unwrap(), builtin().unwrap()[0]);
    }

    fn entry(id: &str) -> Value {
        json!({"id": id, "name": "Name", "adapter": "adapter", "source": "builtin"})
    }

    fn catalog(drivers: Value) -> Value {
        json!({"schema": 1, "drivers": drivers})
    }

    fn rejected(catalog: &Value, reason: &str) {
        let failure = parse(&catalog.to_string()).unwrap_err();
        assert_eq!(failure.code, "RuntimeDriverCatalogInvalid");
        let message = failure.to_string();
        assert!(message.contains(reason), "{reason}: {message}");
    }

    #[test]
    fn the_builtin_catalog_contains_ironshield() {
        let drivers = builtin().unwrap();
        assert_eq!(drivers.len(), 1);
        assert_eq!(drivers[0].id, "ironshield");
        assert_eq!(drivers[0].adapter, "ironshield");
    }

    #[test]
    fn other_schemas_are_rejected() {
        for schema in [0, 2] {
            rejected(
                &json!({"schema": schema, "drivers": [entry("a")]}),
                "supports schema 1",
            );
        }
        rejected(&json!({"drivers": []}), "missing field `schema`");
    }

    #[test]
    fn unknown_and_missing_fields_are_rejected() {
        let mut top = catalog(json!([entry("a")]));
        top["extra"] = json!(1);
        rejected(&top, "unknown field `extra`");

        let mut driver = entry("a");
        driver["extra"] = json!(1);
        rejected(&catalog(json!([driver])), "unknown field `extra`");

        for field in ["id", "name", "adapter", "source"] {
            let mut driver = entry("a");
            driver.as_object_mut().unwrap().remove(field);
            rejected(
                &catalog(json!([driver])),
                &format!("missing field `{field}`"),
            );
        }
    }

    #[test]
    fn invalid_and_duplicate_ids_are_rejected() {
        for id in ["", " ", "Process", "-a", "a b", "../a"] {
            rejected(&catalog(json!([entry(id)])), "not a valid driver id");
        }
        rejected(&catalog(json!([entry("a"), entry("a")])), "listed twice");
        let ids = parse(&catalog(json!([entry("a"), entry("b")])).to_string()).unwrap();
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn blank_metadata_is_rejected() {
        for field in ["name", "adapter", "source"] {
            for blank in ["", "  "] {
                let mut driver = entry("a");
                driver[field] = json!(blank);
                rejected(&catalog(json!([driver])), &format!("blank {field}"));
            }
        }
    }
}
