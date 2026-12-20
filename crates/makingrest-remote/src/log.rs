//! Agent audit log: every remote action is recorded with the device id, and typed text
//! is logged by length only. JSONL, rotated at 1 MiB with three old files kept.

use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub const KEEP_OLD: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    pub result: String,
    pub bytes: u64,
}

pub struct AuditLog {
    path: PathBuf,
    inner: Mutex<()>,
    max_bytes: u64,
}

impl AuditLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            inner: Mutex::new(()),
            max_bytes: MAX_LOG_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max: u64) -> Self {
        self.max_bytes = max;
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one record. Errors are swallowed on purpose: logging must never fail an
    /// action.
    pub fn record(
        &self,
        device_id: Option<&str>,
        op: &str,
        window_id: Option<u64>,
        result: &str,
        bytes: u64,
    ) {
        let _guard = self.inner.lock();
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = self.rotate_if_needed();
        let record = LogRecord {
            at: makingrest_wbcore::error::now_ms(),
            device_id: device_id.map(str::to_string),
            op: op.to_string(),
            window_id,
            result: result.to_string(),
            bytes,
        };
        if let Ok(line) = serde_json::to_string(&record)
            && let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
        {
            let _ = writeln!(f, "{line}");
        }
    }

    fn rotate_if_needed(&self) -> std::io::Result<()> {
        let len = match std::fs::metadata(&self.path) {
            Ok(m) => m.len(),
            Err(_) => return Ok(()),
        };
        if len < self.max_bytes {
            return Ok(());
        }
        // audit.log.2 -> .3, .1 -> .2, current -> .1
        for i in (1..=KEEP_OLD).rev() {
            let from = if i == 1 {
                self.path.clone()
            } else {
                suffix(&self.path, i - 1)
            };
            let to = suffix(&self.path, i);
            if from.exists() {
                let _ = std::fs::rename(&from, &to);
            }
        }
        let _ = File::create(&self.path);
        Ok(())
    }
}

fn suffix(path: &Path, n: usize) -> PathBuf {
    PathBuf::from(format!("{}.{n}", path.display()))
}

/// Reads all records from a log file (used by tests and `agent status`).
pub fn read_records(path: &Path) -> Vec<LogRecord> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_record_carries_the_device_id_and_rotation_keeps_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let log = AuditLog::new(dir.path().join("agent.log")).with_max_bytes(200);
        for i in 0..20 {
            log.record(Some("dev-1"), "capture", Some(7), "ok", i);
        }
        let path = dir.path().join("agent.log");
        let records = read_records(&path);
        assert!(!records.is_empty());
        assert!(
            records
                .iter()
                .all(|r| r.device_id.as_deref() == Some("dev-1"))
        );
        assert!(dir.path().join("agent.log.1").exists());
        // At most three rotated files are kept.
        assert!(!dir.path().join("agent.log.4").exists());
    }
}
