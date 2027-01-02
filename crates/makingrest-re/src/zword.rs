//! Native analysis through the bundled Zword MCP server.
//!
//! One stdio server is kept per analysis engine. Its content-addressed store is shared by
//! all runs, while the model continues to see only MakingRest's compact RE tools.

use crate::bindiff::{self, BinaryDiffRequest};
use makingrest_static::PeFile;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

const PROTOCOL: &str = "2025-06-18";

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hex(value: u64) -> String {
    format!("{value:#x}")
}

fn number(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
    digits.map_or_else(|| text.parse().ok(), |d| u64::from_str_radix(d, 16).ok())
}

fn address(value: &Value) -> Option<u64> {
    value.as_str().and_then(number)
}

#[derive(Debug)]
struct Connection {
    child: Child,
    stdin: ChildStdin,
    responses: Receiver<Value>,
    next_id: u64,
}

impl Connection {
    fn spawn(tool: &Path, store: &Path, max_output: usize) -> Result<Self, String> {
        std::fs::create_dir_all(store)
            .map_err(|e| format!("could not create Zword store {}: {e}", store.display()))?;
        let mut child = Command::new(tool)
            .args(["--store"])
            .arg(store)
            .args([
                "--allow-path-open",
                "--tools",
                "compact",
                "--jobs",
                "1",
                "--workers",
                "1",
                "--call-budget-ms",
                "5000",
                "--idle-shutdown-secs",
                "600",
                "--max-output-bytes",
            ])
            .arg(max_output.clamp(65_536, 3_145_728).to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not start Zword MCP {}: {e}", tool.display()))?;
        let stdin = child.stdin.take().expect("piped Zword stdin");
        let stdout = child.stdout.take().expect("piped Zword stdout");
        let stderr = child.stderr.take().expect("piped Zword stderr");
        let (send, responses) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(stdout).lines();
            while let Some(Ok(line)) = lines.next() {
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str(&line) {
                    Ok(value) => {
                        if send.send(value).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buffer = [0u8; 8192];
            while reader.read(&mut buffer).is_ok_and(|n| n > 0) {}
        });
        let mut connection = Self {
            child,
            stdin,
            responses,
            next_id: 1,
        };
        connection.rpc(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "makingrest", "version": env!("CARGO_PKG_VERSION")},
            }),
            &|| false,
            Duration::from_secs(30),
        )?;
        connection
            .stdin
            .write_all(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#)
            .and_then(|()| connection.stdin.write_all(b"\n"))
            .and_then(|()| connection.stdin.flush())
            .map_err(|e| format!("could not initialize Zword MCP: {e}"))?;
        Ok(connection)
    }

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        cancel: &dyn Fn() -> bool,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        self.stdin
            .write_all(serde_json::to_string(&request).unwrap().as_bytes())
            .and_then(|()| self.stdin.write_all(b"\n"))
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("could not write to Zword MCP: {e}"))?;
        let start = Instant::now();
        loop {
            if cancel() {
                return Err("Zword analysis was cancelled".into());
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(format!("Zword MCP {method} timed out after {timeout:?}"));
            }
            match self
                .responses
                .recv_timeout(remaining.min(Duration::from_millis(50)))
            {
                Ok(value) if value["id"].as_u64() == Some(id) => {
                    if let Some(error) = value.get("error") {
                        return Err(format!("Zword MCP {method}: {error}"));
                    }
                    return Ok(value["result"].clone());
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("Zword MCP closed its response stream".into());
                }
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug)]
struct BinaryStamp {
    len: u64,
    modified: Option<SystemTime>,
    id: String,
}

/// How a tool call ended.
enum Reply {
    /// The server refused it, with the content of its error.
    Refused(Value),
    Done(Value),
}

/// A persistent connection to Zword, created only when native analysis needs it.
#[derive(Debug)]
pub(crate) struct ZwordAnalysis {
    tool: Option<PathBuf>,
    store: PathBuf,
    timeout: Duration,
    max_output: usize,
    connection: Mutex<Option<Connection>>,
    binaries: Mutex<HashMap<PathBuf, BinaryStamp>>,
}

impl ZwordAnalysis {
    pub(crate) fn new(
        tool: Option<PathBuf>,
        store: PathBuf,
        timeout: Duration,
        max_output: usize,
    ) -> Self {
        Self {
            tool,
            store,
            timeout,
            max_output,
            connection: Mutex::new(None),
            binaries: Mutex::new(HashMap::new()),
        }
    }

    fn image_base(path: &Path) -> u64 {
        PeFile::open(path).map_or(0, |pe| pe.image_base)
    }

    fn target(path: &Path, binaries: &HashMap<PathBuf, BinaryStamp>) -> (PathBuf, Option<String>) {
        let Ok(meta) = std::fs::metadata(path) else {
            return (path.to_path_buf(), None);
        };
        let modified = meta.modified().ok();
        if let Some(old) = binaries.get(path)
            && old.len == meta.len()
            && old.modified == modified
        {
            return (path.to_path_buf(), Some(old.id.clone()));
        }
        (path.to_path_buf(), None)
    }

    fn remember(&self, path: PathBuf, response: &Value) {
        let Some(id) = response["binary_id"].as_str() else {
            return;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            return;
        };
        lock(&self.binaries).insert(
            path,
            BinaryStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
                id: id.to_string(),
            },
        );
    }

    fn call(
        &self,
        path: &Path,
        name: &str,
        mut args: Value,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let (path, binary_id) = Self::target(path, &lock(&self.binaries));
        if let Some(object) = args.as_object_mut() {
            object.remove("path");
            object.remove("binary_id");
        }
        if let Some(id) = binary_id {
            args["binary_id"] = json!(id);
        } else {
            args["path"] = json!(path);
        }
        args["budget_ms"] = json!(self.budget_ms());
        let value = match self.settle(name, &args, cancel, &|value| {
            self.remember(path.clone(), value);
        })? {
            Reply::Done(value) => value,
            Reply::Refused(content) => return Err(format!("Zword {name}: {content}")),
        };
        match value["status"].as_str() {
            Some("failed" | "unsupported" | "not_found" | "unavailable") => Err(format!(
                "Zword {name}: {}",
                value["message"]
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string)
            )),
            _ => Ok(value),
        }
    }

    fn budget_ms(&self) -> u64 {
        self.timeout.as_millis().min(600_000) as u64
    }

    /// Calls a tool until it has an answer and not only a promise of one. `seen` gets every
    /// answer on the way.
    fn settle(
        &self,
        name: &str,
        args: &Value,
        cancel: &dyn Fn() -> bool,
        seen: &dyn Fn(&Value),
    ) -> Result<Reply, String> {
        let Some(tool) = &self.tool else {
            return Err(
                "Zword MCP is not available; reinstall MakingRest with the Zword payload".into(),
            );
        };
        let deadline = Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Zword analysis timed out".into());
            }
            let result = {
                let mut slot = lock(&self.connection);
                if slot.is_none() {
                    *slot = Some(Connection::spawn(tool, &self.store, self.max_output)?);
                }
                let connection = slot.as_mut().unwrap();
                connection.rpc(
                    "tools/call",
                    json!({"name": name, "arguments": args}),
                    cancel,
                    remaining,
                )
            };
            let result = match result {
                Ok(value) => value,
                Err(error) => {
                    *lock(&self.connection) = None;
                    return Err(error);
                }
            };
            if result["isError"].as_bool() == Some(true) {
                return Ok(Reply::Refused(result["content"].clone()));
            }
            let text = result["content"]
                .as_array()
                .and_then(|rows| rows.iter().find_map(|row| row["text"].as_str()))
                .ok_or_else(|| format!("Zword {name} returned no text result"))?;
            let value: Value = serde_json::from_str(text)
                .map_err(|e| format!("Zword {name} returned invalid JSON: {e}"))?;
            seen(&value);
            match value["status"].as_str() {
                Some("preparing" | "busy" | "server_closing") => {
                    std::thread::sleep(Duration::from_millis(
                        value["retry_after_ms"].as_u64().unwrap_or(25).min(250),
                    ));
                }
                _ => return Ok(Reply::Done(value)),
            }
            if cancel() {
                return Err("Zword analysis was cancelled".into());
            }
        }
    }

    /// Compares two binaries. Both are given by path each time, so that the answer is always
    /// about the files as they are now.
    pub(crate) fn binary_diff(
        &self,
        req: &BinaryDiffRequest,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        if self.tool.is_none() {
            return Err(bindiff::unavailable("it needs Zword"));
        }
        let mut args = req.args.clone();
        args["budget_ms"] = json!(self.budget_ms());
        // The compact tool set the server runs with reaches this tool only by name.
        let call = json!({"name": "diff_binaries", "arguments": args});
        match self.settle("invoke_tool", &call, cancel, &|_| ())? {
            Reply::Done(value) => bindiff::shape(req, value),
            Reply::Refused(content) => Err(bindiff::refused(req, &content)),
        }
    }

    pub(crate) fn decompile(
        &self,
        path: &Path,
        address_va: Option<u64>,
        function: Option<&str>,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let mut args = json!({
            "max_bytes": limit.unwrap_or(65_536).clamp(1024, 1_048_576),
            "max_reply_bytes": self.max_output.clamp(65_536, 1_572_864),
        });
        if let Some(address) = address_va {
            args["address"] = json!(hex(address));
        } else if let Some(function) = function {
            args["name"] = json!(function);
        }
        let mut value = self.call(path, "decompile", args, cancel)?;
        let va = address(&value["address"]).or(address_va);
        let rva = va.map(|va| va.saturating_sub(Self::image_base(path)));
        let mut pseudocode = String::new();
        loop {
            let Some(page) = value["pseudocode"].as_str() else {
                return Err(format!(
                    "Zword decompile: {}",
                    value["message"]
                        .as_str()
                        .unwrap_or("no pseudocode was returned")
                ));
            };
            pseudocode.push_str(page);
            if value["complete_text"].as_bool() != Some(false)
                || value["next_call"]["tool"] != "decompile"
                || pseudocode.len() >= 1_048_576
            {
                break;
            }
            let next = value["next_call"]["arguments"].clone();
            if !next.is_object() {
                break;
            }
            value = self.call(path, "decompile", next, cancel)?;
        }
        Ok(json!({
            "function": value["name"].as_str().or(function).unwrap_or("sub_unknown"),
            "address": va.map(hex),
            "rva": rva.map(hex),
            "pseudocode": pseudocode,
            "source": "zword",
            "binary_id": value["binary_id"],
            "status": value["status"],
            "analysis_status": value["analysis_status"],
            "complete_text": value["complete_text"],
            "next_call": value["next_call"],
            "decompilation": value["decompilation"],
        }))
    }

    pub(crate) fn references(
        &self,
        path: &Path,
        address_va: Option<u64>,
        function: Option<&str>,
        view: &str,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let mut args = json!({"limit": limit.unwrap_or(200).clamp(1, 256)});
        if let Some(address) = address_va {
            args["address"] = json!(hex(address));
        } else if let Some(function) = function {
            args["name"] = json!(function);
        }
        let value = self.call(path, view, args, cancel)?;
        let base = Self::image_base(path);
        let rows = value[view]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let va = address(&row["address"])?;
                let rva = va.saturating_sub(base);
                let mut out = json!({
                    "rva": hex(rva),
                    "va": hex(va),
                    "name": row["name"],
                    "function": row["name"],
                    "kind": row["via"].as_str().unwrap_or("call"),
                    "source": "zword",
                    "call_sites": row["call_sites"],
                    "library": row["library"],
                });
                if view == "callers" {
                    out["from_rva"] = json!(hex(rva));
                    out["from_va"] = json!(hex(va));
                }
                Some(out)
            })
            .collect::<Vec<_>>();
        let va = address(&value["subject"]["function"]["address"]).or(address_va);
        Ok(json!({
            "function": value["subject"]["function"]["name"].as_str().or(function),
            "address": va.map(hex),
            "rva": va.map(|va| hex(va.saturating_sub(base))),
            view: rows,
            "count": value[view].as_array().map_or(0, Vec::len),
            "total": value["total"],
            "next_offset": value["next_offset"],
            "status": value["status"],
            "partial": value["partial"],
            "source": "zword",
            "binary_id": value["binary_id"],
        }))
    }

    pub(crate) fn procedures(
        &self,
        path: &Path,
        query: &str,
        limit: Option<usize>,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Value, String> {
        let limit = limit.unwrap_or(100).clamp(1, 256);
        let (tool, args) = if query.is_empty() {
            ("list_functions", json!({"limit": limit}))
        } else {
            (
                "find_function",
                json!({"name": query, "contains": true, "ignore_case": true, "limit": limit}),
            )
        };
        let value = self.call(path, tool, args, cancel)?;
        let rows_key = if query.is_empty() {
            "functions"
        } else {
            "matches"
        };
        let base = Self::image_base(path);
        let rows = value[rows_key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["decompilable"].as_bool() != Some(false))
            .filter_map(|row| {
                let va = address(&row["address"])?;
                let rva = va.saturating_sub(base);
                Some(json!({
                    "name": row["name"].as_str().unwrap_or("sub_unknown"),
                    "rva": hex(rva),
                    "va": hex(va),
                    "address": hex(va),
                    "end": row["end"],
                    "confidence": row["confidence"],
                    "kind": row["kind"],
                    "library": row["library"],
                    "source": "zword",
                }))
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "procedures": rows,
            "count": rows.len(),
            "total": value["total"],
            "next_offset": value["next_offset"],
            "status": value["status"],
            "partial": value["partial"],
            "source": "zword",
            "binary_id": value["binary_id"],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_accept_decimal_and_hex() {
        assert_eq!(number("0x140001000"), Some(0x140001000));
        assert_eq!(number("4096"), Some(4096));
        assert_eq!(number("main"), None);
    }
}
