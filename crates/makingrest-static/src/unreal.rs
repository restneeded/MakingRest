//! Names of an Unreal game's native functions, from imported metadata. They need no Ghidra.

use makingrest_wbcore::BinaryId;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Where the names are kept for the binary with this hash: an address and a name on each line.
fn names_path(cache_dir: &Path, sha: &str) -> PathBuf {
    cache_dir.join("unreal").join(format!("{sha}.tsv"))
}

/// Where what RestDecomp reads is kept for the binary with this hash: these names, and the layouts
/// of classes and structures. An import without addresses writes none.
pub fn unreal_metadata_path(cache_dir: &Path, sha: &str) -> PathBuf {
    cache_dir.join("unreal").join(format!("{sha}.meta.tsv"))
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Keeps names for `functions`, each an address, a class and a function. An address that
/// several functions share gets none, as nothing says which of them the code is. Without any
/// address, the names from an earlier import stay.
pub fn save_unreal_names<'a>(
    cache_dir: &Path,
    sha: &str,
    functions: impl Iterator<Item = (u64, &'a str, &'a str)>,
) -> std::io::Result<()> {
    // None for a shared address.
    let mut owners: BTreeMap<u64, Option<(&str, &str)>> = BTreeMap::new();
    for (rva, class, function) in functions.filter(|(rva, ..)| *rva != 0) {
        let owner = Some((class, function));
        let known = owners.entry(rva).or_insert(owner);
        if *known != owner {
            *known = None;
        }
    }
    if owners.is_empty() {
        return Ok(());
    }
    let mut text = String::new();
    for (rva, owner) in owners {
        let Some((class, function)) = owner else {
            continue;
        };
        // Classes with one name have their path instead, such as `/Script/Engine.Actor`.
        let class = class.rsplit(['.', '/']).next().unwrap_or(class);
        if is_name(class) && is_name(function) {
            text.push_str(&format!("{rva:x}\t{class}::{function}\n"));
        }
    }
    let path = names_path(cache_dir, sha);
    std::fs::create_dir_all(cache_dir.join("unreal"))?;
    std::fs::write(path, text)
}

/// The names kept in `cache_dir` for a binary, by address, such as `Actor::SetOwner`.
pub fn unreal_names(cache_dir: &Path, binary: &Path) -> HashMap<u64, String> {
    let text = BinaryId::of_file(binary)
        .and_then(|id| std::fs::read_to_string(names_path(cache_dir, &id.0)))
        .unwrap_or_default();
    let named = |line: &str| {
        let (rva, name) = line.split_once('\t')?;
        Some((u64::from_str_radix(rva, 16).ok()?, name.to_string()))
    };
    text.lines().filter_map(named).collect()
}
