//! The named bridges in `[workbench.bridge_catalog]` of config.toml. Saving and removing edit
//! the file in place and keep everything else in it, `[workbench.bridge]` and comments
//! included. Nothing here runs or selects a bridge.

use crate::backend::{config_path, config_write_lock};
use makingrest_models::config::Config;
use makingrest_wbcore::{BRIDGE_CATALOG_VERSION, BridgeCatalog, NamedBridge};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, TableLike, Value, value};

/// The saved bridges. Entries that would not validate are listed too, so they can be repaired.
pub fn list(state_dir: &Path) -> Result<Vec<NamedBridge>, String> {
    let _guard = config_write_lock();
    entries(&read_raw(&config_path(state_dir).0)?)
}

/// Replaces the bridge with this id, or adds it at the end.
pub fn save(state_dir: &Path, entry: &NamedBridge) -> Result<Vec<NamedBridge>, String> {
    edit(state_dir, |raw| apply_save(raw, entry))
}

/// Removes the bridge with this id. An id that is not there is an error.
pub fn remove(state_dir: &Path, id: &str) -> Result<Vec<NamedBridge>, String> {
    edit(state_dir, |raw| apply_remove(raw, id))
}

fn edit(
    state_dir: &Path,
    change: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Vec<NamedBridge>, String> {
    let _guard = config_write_lock();
    let (path, _) = config_path(state_dir);
    let text = change(&read_raw(&path)?)?;
    let saved = entries(&text)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    fs::write(&path, text).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(saved)
}

/// The file's text. Only a missing file counts as empty, so one that cannot be read is never
/// replaced.
fn read_raw(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

/// Reads the config, refusing a catalog version this build does not know.
fn parse(raw: &str) -> Result<Config, String> {
    let config = Config::parse(raw).map_err(|e| e.to_string())?;
    if let Some(catalog) = &config.workbench.bridge_catalog
        && catalog.version != BRIDGE_CATALOG_VERSION
    {
        return Err(format!(
            "bridge catalog version {} is not supported, so it was left alone",
            catalog.version
        ));
    }
    Ok(config)
}

fn entries(raw: &str) -> Result<Vec<NamedBridge>, String> {
    let catalog = parse(raw)?.workbench.bridge_catalog;
    Ok(catalog.map(|c| c.entries).unwrap_or_default())
}

fn apply_save(raw: &str, entry: &NamedBridge) -> Result<String, String> {
    let mut expected = parse(raw)?;
    let catalog = expected
        .workbench
        .bridge_catalog
        .get_or_insert_with(|| BridgeCatalog {
            version: BRIDGE_CATALOG_VERSION,
            entries: Vec::new(),
        });
    let index = catalog.entries.iter().position(|e| e.id == entry.id);
    let old = index.map(|i| std::mem::replace(&mut catalog.entries[i], entry.clone()));
    if old.is_none() {
        catalog.entries.push(entry.clone());
    }
    catalog.validate().map_err(|e| e.to_string())?;

    let mut doc = document(raw)?;
    let tables = entry_tables(&mut doc)?;
    match index {
        Some(i) => {
            let table = tables.get_mut(i).ok_or_else(unexpected)?;
            write_entry(table, entry, old.as_ref())?;
        }
        None => {
            let mut table = Table::new();
            write_entry(&mut table, entry, None)?;
            tables.push(table);
        }
    }
    checked(doc, &expected)
}

fn apply_remove(raw: &str, id: &str) -> Result<String, String> {
    let mut expected = parse(raw)?;
    let missing = || format!("there is no bridge with the id `{id}`");
    let catalog = expected
        .workbench
        .bridge_catalog
        .as_mut()
        .ok_or_else(missing)?;
    let before = catalog.entries.len();
    catalog.entries.retain(|e| e.id != id);
    if catalog.entries.len() == before {
        return Err(missing());
    }
    let last = catalog.entries.is_empty();

    let mut doc = document(raw)?;
    entry_tables(&mut doc)?.retain(|t| t.get("id").and_then(Item::as_str) != Some(id));
    if last {
        // Versions of MakingRest without the catalog can then read the file again.
        expected.workbench.bridge_catalog = None;
        if let Some(workbench) = doc["workbench"].as_table_mut() {
            workbench.remove("bridge_catalog");
        }
    }
    checked(doc, &expected)
}

fn document(raw: &str) -> Result<DocumentMut, String> {
    raw.parse()
        .map_err(|e| format!("config.toml could not be read, so nothing was changed: {e}"))
}

fn unexpected() -> String {
    "[workbench.bridge_catalog] in config.toml is not written as plain tables with [[workbench.bridge_catalog.entries]], so it was left alone".into()
}

/// The catalog's entries, made when absent. Inline tables and arrays are refused.
fn entry_tables(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, String> {
    let workbench = doc
        .entry("workbench")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or_else(unexpected)?;
    let catalog = workbench
        .entry("bridge_catalog")
        .or_insert_with(|| {
            let mut table = Table::new();
            table["version"] = value(i64::from(BRIDGE_CATALOG_VERSION));
            Item::Table(table)
        })
        .as_table_mut()
        .ok_or_else(unexpected)?;
    catalog
        .entry("entries")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(unexpected)
}

/// Writes the fields that differ from `old`, or all of them for a new entry.
fn write_entry(
    table: &mut Table,
    entry: &NamedBridge,
    old: Option<&NamedBridge>,
) -> Result<(), String> {
    let (config, was) = (&entry.config, old.map(|o| &o.config));
    if old.is_none() {
        set(table, "id", entry.id.as_str().into());
    }
    if old.is_none_or(|o| o.name != entry.name) {
        set(table, "name", entry.name.as_str().into());
    }
    let out = table
        .entry("config")
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or_else(unexpected)?;
    if was.is_none_or(|w| w.executable != config.executable) {
        let path = config
            .executable
            .to_str()
            .ok_or("the bridge executable's path is not valid Unicode")?;
        set(out, "executable", path.into());
    }
    if was.is_none_or(|w| w.args != config.args) {
        // Arguments are kept exactly as given, blank ones included.
        let args: Array = config.args.iter().map(String::as_str).collect();
        set(out, "args", args.into());
    }
    if was.is_none_or(|w| w.timeout_ms != config.timeout_ms) {
        let timeout = i64::try_from(config.timeout_ms).map_err(|e| e.to_string())?;
        set(out, "timeout_ms", timeout.into());
    }
    if was.is_none_or(|w| w.max_message_bytes != config.max_message_bytes) {
        let limit = i64::try_from(config.max_message_bytes).map_err(|e| e.to_string())?;
        set(out, "max_message_bytes", limit.into());
    }
    Ok(())
}

/// Sets a value, keeping a comment beside the one it replaces.
fn set(table: &mut dyn TableLike, key: &str, mut new: Value) {
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            table.insert(key, value(new));
        }
    }
}

/// The new text, once it reads back as exactly the config that was meant.
fn checked(doc: DocumentMut, expected: &Config) -> Result<String, String> {
    let text = doc.to_string();
    if parse(&text)? != *expected {
        return Err("config.toml could not be edited safely, so nothing was changed".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::defaults::{self, Defaults};
    use makingrest_wbcore::BridgeConfig;

    fn bridge(id: &str, name: &str) -> NamedBridge {
        NamedBridge {
            id: id.into(),
            name: name.into(),
            config: BridgeConfig {
                executable: std::env::temp_dir().join(format!("{id}.exe")),
                args: Vec::new(),
                timeout_ms: 5_000,
                max_message_bytes: 16 * 1024 * 1024,
            },
        }
    }

    fn ids(raw: &str) -> Vec<String> {
        entries(raw).unwrap().into_iter().map(|e| e.id).collect()
    }

    /// Three bridges, in the order one, two, three.
    fn three() -> String {
        ["one", "two", "three"]
            .iter()
            .fold(String::new(), |raw, id| {
                apply_save(&raw, &bridge(id, id)).unwrap()
            })
    }

    #[test]
    fn new_bridges_are_appended_and_known_ones_updated_in_place() {
        let raw = three();
        assert!(raw.contains("version = 1"), "{raw}");
        assert_eq!(ids(&raw), ["one", "two", "three"]);

        let mut changed = bridge("two", "Renamed");
        changed.config.executable = std::env::temp_dir().join("other.exe");
        changed.config.timeout_ms = 9_000;
        changed.config.max_message_bytes = 8_192;
        let raw = apply_save(&raw, &changed).unwrap();
        assert_eq!(
            entries(&raw).unwrap(),
            [bridge("one", "one"), changed, bridge("three", "three")]
        );
    }

    #[test]
    fn arguments_are_kept_exactly() {
        let mut entry = bridge("lab", "Lab");
        entry.config.args = ["", "  ", " a b ", "\"q\"", "C:\\x\\", "line\nbreak"]
            .map(String::from)
            .to_vec();
        let raw = apply_save("", &entry).unwrap();
        assert_eq!(entries(&raw).unwrap(), [entry.clone()]);
        entry.config.args.reverse();
        let raw = apply_save(&raw, &entry).unwrap();
        assert_eq!(entries(&raw).unwrap(), [entry]);
    }

    #[test]
    fn the_rest_of_the_file_is_kept() {
        let program = std::env::temp_dir().join("bridge.exe");
        let head = format!(
            "# my notes\ndefault_model = \"ollama:llama3.2\"\n\n\
             [workbench] # cheats\nmode = \"internal\"\n\n\
             # the one in use\n[workbench.bridge]\nexecutable = '{}'\nargs = [\"--device\", \"a b\"] # card\n",
            program.display()
        );
        let tail = "\n# work server\n[providers.work]\nbase_url = \"http://localhost:1234/v1\"\n";
        let raw = format!("{head}{tail}");

        let one = apply_save(&raw, &bridge("one", "One")).unwrap();
        let two = apply_save(&one, &bridge("two", "Two")).unwrap();
        for text in [&one, &two] {
            assert!(text.starts_with(&head), "{text}");
            assert!(text.contains(tail), "{text}");
        }
        let back = apply_remove(&two, "two").unwrap();
        assert_eq!(back, one);
        assert_eq!(apply_remove(&back, "one").unwrap(), raw);
    }

    #[test]
    fn an_update_keeps_comments_in_the_entry_and_omitted_defaults() {
        let raw = format!(
            "[workbench.bridge_catalog]\nversion = 1\n\n\
             # mine\n[[workbench.bridge_catalog.entries]]\nid = \"lab\"\nname = \"Lab\" # shown\n\
             config = {{ executable = '{}' }} # inline\n",
            bridge("lab", "").config.executable.display()
        );
        let text = apply_save(&raw, &bridge("lab", "New")).unwrap();
        assert_eq!(text, raw.replace("\"Lab\"", "\"New\""));
    }

    #[test]
    fn removing_takes_one_entry_and_the_last_takes_the_table() {
        let raw = apply_remove(&three(), "two").unwrap();
        assert_eq!(ids(&raw), ["one", "three"]);
        let unknown = apply_remove(&raw, "two").unwrap_err();
        assert!(unknown.contains("`two`"), "{unknown}");
        assert!(apply_remove("", "two").is_err());

        let raw = apply_remove(&raw, "one").unwrap();
        let raw = apply_remove(&raw, "three").unwrap();
        assert!(!raw.contains("workbench"), "{raw}");
    }

    #[test]
    fn a_bad_entry_can_be_listed_then_repaired_or_removed() {
        let raw = three().replace("name = \"two\"", "name = \" \"");
        assert_eq!(ids(&raw), ["one", "two", "three"]);
        // Another entry cannot be saved around it.
        assert!(apply_save(&raw, &bridge("four", "Four")).is_err());
        let repaired = apply_save(&raw, &bridge("two", "Two")).unwrap();
        assert_eq!(entries(&repaired).unwrap()[1].name, "Two");
        assert_eq!(ids(&apply_remove(&raw, "two").unwrap()), ["one", "three"]);
        assert_eq!(ids(&apply_remove(&raw, "one").unwrap()), ["two", "three"]);

        let bad_id = three().replace("id = \"two\"", "id = \"Not A Slug\"");
        let removed = apply_remove(&bad_id, "Not A Slug").unwrap();
        assert_eq!(ids(&removed), ["one", "three"]);
    }

    #[test]
    fn refused_changes_leave_the_file_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = config_path(dir.path()).0;
        let refuse = |raw: &str, entry: &NamedBridge, part: &str| {
            fs::write(&path, raw).unwrap();
            let error = save(dir.path(), entry).unwrap_err();
            assert!(error.contains(part), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        };
        let good = bridge("lab", "Lab");
        let raw = three();
        refuse(&raw, &bridge("Bad Id", "Lab"), "BridgeCatalogInvalid");
        refuse(&raw, &bridge("lab", "  "), "BridgeCatalogInvalid");
        let mut relative = good.clone();
        relative.config.executable = "lab.exe".into();
        refuse(&raw, &relative, "BridgeConfigInvalid");
        refuse("not = [toml", &good, "not valid");

        let version = raw.replace("version = 1", "version = 2");
        let inline = "[workbench.bridge_catalog]\nversion = 1\nentries = [{ id = \"one\", name = \"One\", config = { executable = 'C:\\one.exe' } }]\n";
        let inline_catalog = "[workbench]\nbridge_catalog = { version = 1, entries = [{ id = \"one\", name = \"One\", config = { executable = 'C:\\one.exe' } }] }\n";
        for (raw, part) in [
            (version.as_str(), "not supported"),
            (inline, "left alone"),
            (inline_catalog, "left alone"),
        ] {
            refuse(raw, &good, part);
            let error = remove(dir.path(), "one").unwrap_err();
            assert!(error.contains(part), "{error}");
            assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        }
        fs::write(&path, &version).unwrap();
        assert!(list(dir.path()).unwrap_err().contains("not supported"));
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = config_path(dir.path()).0;
        let bytes = b"# caf\xe9\n";
        fs::write(&path, bytes).unwrap();
        assert!(list(dir.path()).is_err());
        assert!(save(dir.path(), &bridge("lab", "Lab")).is_err());
        assert!(remove(dir.path(), "lab").is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn bridges_round_trip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let path = config_path(&state).0;
        assert!(list(&state).unwrap().is_empty());
        assert!(remove(&state, "lab").is_err());
        assert!(!path.exists());

        let lab = bridge("lab", "Lab");
        assert_eq!(save(&state, &lab).unwrap(), [lab.clone()]);
        assert_eq!(list(&state).unwrap(), [lab]);
        assert!(remove(&state, "lab").unwrap().is_empty());
        assert!(list(&state).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn saves_at_the_same_time_do_not_lose_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        std::thread::scope(|scope| {
            for n in 0..8 {
                scope.spawn(move || save(state, &bridge(&format!("b{n}"), "B")).unwrap());
                scope.spawn(move || {
                    let d = Defaults {
                        max_steps: Some(20),
                        ..Default::default()
                    };
                    defaults::save(state, &d).unwrap()
                });
            }
        });
        assert_eq!(list(state).unwrap().len(), 8);
        assert_eq!(defaults::read(state).unwrap().max_steps, Some(20));
    }
}
