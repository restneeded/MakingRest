//! Fetch-and-cache path for entries whose source is `fetch`. At v1 every row is bundled;
//! this path exists for repair and for tests.

use crate::manifest::{Entry, EntrySource};
use crate::verify::sha256_file;
use crate::{Payload, PayloadError};
use std::io::Read;
use std::path::{Path, PathBuf};

/// `%LOCALAPPDATA%\MakingRest\cache\payload` (or the platform equivalent).
pub fn default_cache_root() -> PathBuf {
    if let Some(cache) = std::env::var_os("MAKINGREST_CACHE_DIR") {
        return PathBuf::from(cache);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("MakingRest")
            .join("cache")
            .join("payload");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".cache")
            .join("makingrest")
            .join("payload");
    }
    std::env::temp_dir().join("makingrest-cache")
}

/// Returns the cache path for `id`, fetching from `entry.url` if needed.
pub fn ensure_fetched(payload: &Payload, id: &str, entry: &Entry) -> Result<PathBuf, PayloadError> {
    if entry.source != EntrySource::Fetch {
        return Ok(payload.entry_root(entry));
    }
    let cache = payload
        .cache_root()
        .join(&payload.manifest().payload_version);
    let path = cache.join(&entry.path);
    if path.exists() {
        verify_cached(id, entry, &path)?;
        return Ok(path);
    }
    let url = entry.url.clone().ok_or_else(|| PayloadError::FetchFailed {
        tool: id.to_string(),
        url: "(none)".into(),
        reason: "the manifest entry has no url".into(),
        substitute: entry.substitute.clone(),
    })?;
    std::fs::create_dir_all(path.parent().unwrap_or(&cache)).map_err(|e| {
        PayloadError::FetchFailed {
            tool: id.to_string(),
            url: url.clone(),
            reason: e.to_string(),
            substitute: entry.substitute.clone(),
        }
    })?;
    let part = path.with_extension("part");
    download(&url, &part).map_err(|reason| PayloadError::FetchFailed {
        tool: id.to_string(),
        url: url.clone(),
        reason,
        substitute: entry.substitute.clone(),
    })?;
    verify_cached(id, entry, &part)?;
    std::fs::rename(&part, &path).map_err(|e| PayloadError::FetchFailed {
        tool: id.to_string(),
        url,
        reason: format!("could not move the download into place: {e}"),
        substitute: entry.substitute.clone(),
    })?;
    Ok(path)
}

fn verify_cached(id: &str, entry: &Entry, path: &Path) -> Result<(), PayloadError> {
    let (actual, _) = sha256_file(path).map_err(|e| PayloadError::Io {
        tool: id.to_string(),
        path: path.to_path_buf(),
        reason: e.to_string(),
    })?;
    let expected = entry.sha256.clone().unwrap_or_default();
    if actual != expected {
        return Err(PayloadError::HashMismatch {
            tool: id.to_string(),
            expected,
            actual,
            fix: "delete the cached copy and verify again, or reinstall MakingRest".into(),
        });
    }
    Ok(())
}

fn download(url: &str, to: &Path) -> Result<(), String> {
    let response = ureq::get(url)
        .call()
        .map_err(|e| format!("request failed: {e}"))?;
    let mut reader = response.into_reader();
    let mut file =
        std::fs::File::create(to).map_err(|e| format!("could not create {}: {e}", to.display()))?;
    std::io::copy(&mut reader, &mut file).map_err(|e| format!("download failed: {e}"))?;
    // Read to EOF to make sure the connection completed cleanly.
    let mut tail = [0u8; 1];
    let _ = reader.read(&mut tail);
    Ok(())
}
