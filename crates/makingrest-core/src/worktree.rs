//! A cheap fingerprint of the working directory, used to notice when nothing is changing.
//!
//! It hashes relative paths, sizes, and contents of files up to 1 MiB (larger files by
//! size and modification time), in sorted order. Build output and tool folders are
//! skipped: `.git`, `target`, `node_modules`, `__pycache__`, `.venv`, `dist`, and `build`.
//! It stops after 20,000 files and says so in the hash input, so a huge tree still gets a
//! stable answer.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const SKIP_DIRS: [&str; 7] = [
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    "dist",
    "build",
];
const MAX_FILES: usize = 20_000;
const MAX_CONTENT_BYTES: u64 = 1024 * 1024;

/// A 16 hex digit hash of the tree under `root`.
pub fn tree_hash(root: &Path) -> String {
    let mut hasher = Sha256::new();
    let mut count = 0usize;
    walk(root, root, &mut hasher, &mut count);
    hasher
        .finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Hash of one file's bytes, or None when it cannot be read. Used to tell whether an edit
/// changed anything. The file is read in pieces, so a large one is not held in memory.
pub fn file_hash(path: &Path) -> Option<String> {
    Some(
        digest_file(path)?
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn digest_file(path: &Path) -> Option<[u8; 32]> {
    use std::io::Read;
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(hasher.finalize().into())
}

/// Content digests by path, with the size and modification time they were taken at. The
/// fingerprint runs after every step, and most files have not changed since the last one,
/// so it reads only the files whose size or time moved.
///
/// A file's time only moves in ticks of the system clock, so a file rewritten at the same
/// size within one tick of being read keeps the time it was read at. A digest taken while
/// the file's time was that close to the clock is not trusted later, and the file is read
/// again; one entry holds the digest and whether it can be trusted.
///
/// Entries are keyed by a hash of the path rather than the path itself, which keeps an
/// entry under a hundred bytes. Two paths with the same hash would also need the same
/// size and time to be mistaken for each other.
type DigestCache = HashMap<u64, (u64, u128, [u8; 32], bool)>;
/// How close to now a file's time must be for its digest to be read again next time. The
/// system clock ticks every 16 ms or less, and file systems that keep coarser times (FAT
/// keeps two seconds) are covered too.
const RACY_NANOS: u128 = 3_000_000_000;
static DIGESTS: Mutex<Option<DigestCache>> = Mutex::new(None);
/// The cache is dropped and rebuilt past this many entries: two full work folders.
const DIGESTS_MAX: usize = 2 * MAX_FILES;

fn path_key(path: &Path) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    // A fixed hasher, so a path's key is the same for the life of the process.
    let mut hasher =
        std::hash::BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default()
            .build_hasher();
    hasher.write(path.as_os_str().as_encoded_bytes());
    hasher.finish()
}

fn cached_digest(path: &Path, len: u64, modified: u128) -> Option<[u8; 32]> {
    let mut guard = DIGESTS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(HashMap::new);
    let key = path_key(path);
    if let Some(&(l, m, digest, trusted)) = cache.get(&key)
        && trusted
        && l == len
        && m == modified
        && modified != 0
    {
        return Some(digest);
    }
    // Read before the file is: a write that lands while it is read is then also too close.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let digest = digest_file(path)?;
    if cache.len() >= DIGESTS_MAX {
        cache.clear();
    }
    let trusted = modified != 0 && now >= modified && now - modified > RACY_NANOS;
    cache.insert(key, (len, modified, digest, trusted));
    Some(digest)
}

/// The `n` biggest files under `root` modified at or after `since`, `.git` left out, as
/// paths relative to `root` with their sizes, biggest first. Looks at most at
/// `max_files` files.
pub fn largest_since(
    root: &Path,
    since: std::time::SystemTime,
    n: usize,
    max_files: usize,
) -> Vec<(String, u64)> {
    let mut found: Vec<(String, u64)> = Vec::new();
    let mut seen = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if entry.file_name() != ".git" {
                    stack.push(entry.path());
                }
                continue;
            }
            seen += 1;
            if seen > max_files {
                break;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.modified().is_ok_and(|m| m >= since) {
                let path = entry.path();
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                found.push((rel, meta.len()));
            }
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found.truncate(n);
    found
}

/// The number of files and their total size under `root`, build and tool folders
/// included except `.git`, up to `max_files` files. Reads no content.
pub fn tree_size(root: &Path, max_files: usize) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if entry.file_name() != ".git" {
                    stack.push(entry.path());
                }
            } else if kind.is_file() {
                files += 1;
                bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
                if files >= max_files {
                    return (files, bytes);
                }
            }
        }
    }
    (files, bytes)
}

/// Folders and files a build, a test, or a run of the program writes. Writing one changes
/// nothing that was being tested.
const OUTPUT_DIRS: [&str; 5] = ["out", "bin", "obj", "logs", "coverage"];
const OUTPUT_FILES: [&str; 24] = [
    "log",
    "tmp",
    "obj",
    "o",
    "pdb",
    "ilk",
    "lib",
    "a",
    "exp",
    "dll",
    "so",
    "exe",
    "tlog",
    "idb",
    "png",
    "jpg",
    "jpeg",
    "bmp",
    "db",
    "sqlite",
    "db-wal",
    "db-shm",
    "db-journal",
    "dmp",
];

/// When a file of the work under `root` was last changed, in milliseconds since the Unix
/// epoch, or 0 for an empty folder. Build and tool folders, folders whose name starts with
/// a dot, and files that are output are left out, and so is the folder `skip` lies in,
/// which is where the run keeps its own data. Reads no content.
pub fn newest_change(root: &Path, skip: Option<&Path>) -> u64 {
    let now = std::time::SystemTime::now();
    let full = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let root = full(root);
    let skip = skip.map(full);
    let mut newest = 0u64;
    let mut files = 0usize;
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let path = entry.path();
            if kind.is_dir() {
                if !name.starts_with('.')
                    && !SKIP_DIRS.contains(&name.as_str())
                    && !OUTPUT_DIRS.contains(&name.as_str())
                    && !skip.as_ref().is_some_and(|s| s.starts_with(&path))
                {
                    stack.push(path);
                }
                continue;
            }
            let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
            if !kind.is_file() || extension.is_some_and(|e| OUTPUT_FILES.contains(&e.as_str())) {
                continue;
            }
            files += 1;
            if files > MAX_FILES {
                return newest;
            }
            // A time in the future says nothing about when the file changed.
            if let Ok(at) = entry.metadata().and_then(|m| m.modified())
                && at <= now
                && let Ok(since) = at.duration_since(UNIX_EPOCH)
            {
                newest = newest.max(since.as_millis() as u64);
            }
        }
    }
    newest
}

fn walk(root: &Path, dir: &Path, hasher: &mut Sha256, count: &mut usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if *count >= MAX_FILES {
            hasher.update(b"[truncated]");
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if kind.is_dir() {
            if SKIP_DIRS.contains(&entry.file_name().to_string_lossy().as_ref()) {
                continue;
            }
            walk(root, &path, hasher, count);
        } else if kind.is_file() {
            *count += 1;
            hasher.update(rel.as_bytes());
            hasher.update([0]);
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            hasher.update(meta.len().to_le_bytes());
            let modified = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            if meta.len() <= MAX_CONTENT_BYTES {
                if let Some(digest) = cached_digest(&path, meta.len(), modified) {
                    hasher.update(digest);
                }
            } else {
                hasher.update(modified.to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_changes_with_content_but_not_with_build_output() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "one").unwrap();
        let first = tree_hash(dir.path());
        assert_eq!(first, tree_hash(dir.path()));
        fs::create_dir(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("target").join("out.bin"), "x").unwrap();
        assert_eq!(first, tree_hash(dir.path()));
        fs::write(dir.path().join("a.txt"), "two").unwrap();
        assert_ne!(first, tree_hash(dir.path()));
        assert!(file_hash(&dir.path().join("a.txt")).is_some());
        assert!(file_hash(&dir.path().join("missing.txt")).is_none());
    }

    #[test]
    fn the_newest_change_leaves_out_output_and_the_runs_own_data() {
        use std::time::{Duration, SystemTime};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(newest_change(root, None), 0);
        let put = |name: &str, at: SystemTime| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = fs::File::create(&path).unwrap();
            file.set_modified(at).unwrap();
        };
        let start = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let later = start + Duration::from_secs(60);
        put("src/a.c", start);
        for output in ["target/x.c", "Out/x.c", ".git/x", "game.LOG", "a.dll"] {
            put(output, later);
        }
        put("state/runs/r1/notes.txt", later);
        put("future.c", SystemTime::now() + Duration::from_secs(3600));
        let run_dir = root.join("state/runs/r1");
        assert_eq!(newest_change(root, Some(&run_dir)), 1_700_000_000_000);
        put("src/b.c", later);
        assert_eq!(newest_change(root, Some(&run_dir)), 1_700_000_060_000);
    }

    #[test]
    fn a_rewrite_with_the_same_size_still_changes_the_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        fs::write(&file, "aaaa").unwrap();
        let first = tree_hash(dir.path());
        // Same length, new content, and a later time, as an editor would leave it.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&file, "bbbb").unwrap();
        assert_ne!(first, tree_hash(dir.path()));
        assert_eq!(tree_hash(dir.path()), tree_hash(dir.path()));
    }

    #[test]
    fn the_biggest_new_files_are_listed_first() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("old.bin"), vec![0u8; 5000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let since = std::time::SystemTime::now() - std::time::Duration::from_millis(5);
        fs::create_dir_all(dir.path().join("out")).unwrap();
        fs::write(dir.path().join("out/big.bin"), vec![0u8; 3000]).unwrap();
        fs::write(dir.path().join("small.txt"), "x").unwrap();
        let found = largest_since(dir.path(), since, 5, 100);
        assert_eq!(found[0], ("out/big.bin".to_string(), 3000));
        assert!(!found.iter().any(|(p, _)| p == "old.bin"));
        assert_eq!(largest_since(dir.path(), since, 1, 100).len(), 1);
    }

    #[test]
    fn tree_size_counts_files_and_bytes_but_not_git() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.bin"), vec![0u8; 1000]).unwrap();
        fs::create_dir_all(dir.path().join("out/deep")).unwrap();
        fs::write(dir.path().join("out/deep/b.bin"), vec![0u8; 500]).unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/pack"), vec![0u8; 9999]).unwrap();
        assert_eq!(tree_size(dir.path(), 100), (2, 1500));
        assert_eq!(tree_size(dir.path(), 1).0, 1);
    }
}
