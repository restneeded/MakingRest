//! The stealth Cheat Engine bridge. The harness sends newline-delimited JSON over a named
//! pipe to the hidden `makingrest-ce.exe --bridge`; CE stays an external scanner/debugger
//! and never injects into the target.

use super::{MemoryAccess, ModuleInfo, Region, RootInfo};
use makingrest_wbcore::ids::unhex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::sync::Arc;

/// Default bridge pipe name. The fork creates the same name unless configured otherwise.
pub const DEFAULT_PIPE: &str = "makingrest-ce-bridge";

/// A transport that sends one JSON request and returns one JSON reply. Tests use an
/// in-memory implementation; production uses the named pipe.
pub trait CeTransport: Send + Sync {
    fn request(&self, request: &Value) -> WbResult<Value>;
}

/// Talks to a CE bridge.
#[derive(Clone)]
pub struct CeClient {
    transport: Arc<dyn CeTransport>,
    pipe: String,
}

impl CeClient {
    pub fn new(transport: Arc<dyn CeTransport>, pipe: impl Into<String>) -> Self {
        Self {
            transport,
            pipe: pipe.into(),
        }
    }

    /// The client for the configured pipe (`MAKINGREST_CE_PIPE` or the default name).
    pub fn from_env() -> Self {
        let pipe = std::env::var("MAKINGREST_CE_PIPE").unwrap_or_else(|_| DEFAULT_PIPE.to_string());
        Self {
            transport: Arc::new(CePipeTransport::new(pipe.clone())),
            pipe,
        }
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe
    }

    /// Sends one request and unwraps `ok: false` into a typed failure.
    pub fn request(&self, request: Value) -> WbResult<Value> {
        let reply = self.transport.request(&request)?;
        if reply.get("ok").and_then(Value::as_bool) == Some(false) {
            let code = reply
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("CeError")
                .to_string();
            let message = reply
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Cheat Engine bridge returned an error")
                .to_string();
            let fix = reply
                .get("fix")
                .and_then(Value::as_str)
                .unwrap_or("check that the hidden makingrest-ce.exe bridge is running")
                .to_string();
            return Err(TypedFailure::new(code, message, fix));
        }
        Ok(reply)
    }

    pub fn ping(&self) -> WbResult<Value> {
        self.request(json!({"op": "ping"}))
    }

    pub fn attach(&self, pid: u32) -> WbResult<()> {
        self.request(json!({"op": "attach", "pid": pid}))?;
        Ok(())
    }

    pub fn script(&self, lua: &str) -> WbResult<Value> {
        self.request(json!({"op": "script", "lua": lua}))
    }

    pub fn stop(&self) -> WbResult<()> {
        self.request(json!({"op": "stop"}))?;
        Ok(())
    }
}

/// A CE root for one target process.
pub struct CeRoot {
    pid: u32,
    client: CeClient,
}

impl CeRoot {
    pub fn attach(pid: u32, client: CeClient) -> WbResult<Self> {
        client.attach(pid)?;
        Ok(Self { pid, client })
    }

    pub fn client(&self) -> &CeClient {
        &self.client
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
}

impl MemoryAccess for CeRoot {
    fn info(&self) -> RootInfo {
        RootInfo {
            kind: "ce".into(),
            pid: Some(self.pid),
            writable: true,
            detail: Some(format!("bridge pipe {}", self.client.pipe_name())),
        }
    }

    fn regions(&self) -> WbResult<Vec<Region>> {
        let reply = self
            .client
            .request(json!({"op": "regions", "pid": self.pid}))?;
        let value = reply.get("regions").cloned().unwrap_or(Value::Null);
        serde_json::from_value(value).map_err(|e| {
            TypedFailure::new(
                "CeBadReply",
                format!("CE returned regions in an unexpected shape: {e}"),
                "update the stealth Cheat Engine fork to match the harness",
            )
        })
    }

    fn modules(&self) -> WbResult<Vec<ModuleInfo>> {
        let reply = self
            .client
            .request(json!({"op": "modules", "pid": self.pid}))?;
        let value = reply.get("modules").cloned().unwrap_or(Value::Null);
        serde_json::from_value(value).map_err(|e| {
            TypedFailure::new(
                "CeBadReply",
                format!("CE returned modules in an unexpected shape: {e}"),
                "update the stealth Cheat Engine fork to match the harness",
            )
        })
    }

    fn read(&self, addr: u64, len: usize) -> WbResult<Vec<u8>> {
        let reply = self.client.request(json!({
            "op": "read",
            "pid": self.pid,
            "addr": format!("0x{addr:x}"),
            "len": len,
        }))?;
        let hex = reply.get("bytes").and_then(Value::as_str).ok_or_else(|| {
            TypedFailure::new(
                "CeBadReply",
                "CE read reply has no `bytes` field",
                "update the stealth Cheat Engine fork to match the harness",
            )
        })?;
        let bytes = unhex(hex).map_err(|e| {
            TypedFailure::new(
                "CeBadReply",
                format!("CE returned bad hex: {e}"),
                "update the CE fork",
            )
        })?;
        if bytes.len() < len {
            return Err(TypedFailure::partial_read(len, bytes.len(), addr));
        }
        Ok(bytes)
    }

    fn write(&self, addr: u64, bytes: &[u8]) -> WbResult<()> {
        let hex = makingrest_wbcore::ids::hex(bytes);
        self.client.request(json!({
            "op": "write",
            "pid": self.pid,
            "addr": format!("0x{addr:x}"),
            "bytes": hex,
        }))?;
        Ok(())
    }
}

/// The production named-pipe transport. Each request opens the pipe, writes one line and
/// reads one line; no CE process is started or changed by the harness.
pub struct CePipeTransport {
    pipe: String,
}

impl CePipeTransport {
    pub fn new(pipe: impl Into<String>) -> Self {
        Self { pipe: pipe.into() }
    }

    pub fn pipe(&self) -> &str {
        &self.pipe
    }
}

impl CeTransport for CePipeTransport {
    fn request(&self, request: &Value) -> WbResult<Value> {
        #[cfg(windows)]
        {
            let line = serde_json::to_string(request).map_err(|e| {
                TypedFailure::new("CeBadRequest", e.to_string(), "report this as a bug")
            })?;
            let reply = pipe_roundtrip(&self.pipe, &line)?;
            serde_json::from_str(&reply).map_err(|e| {
                TypedFailure::new(
                    "CeBadReply",
                    format!("CE bridge did not return JSON: {e}: {reply}"),
                    "check that makingrest-ce.exe --bridge is the stealth fork build",
                )
            })
        }
        #[cfg(not(windows))]
        {
            let _ = request;
            Err(TypedFailure::new(
                "CeUnavailable",
                "the Cheat Engine bridge named pipe is Windows-only",
                "run the helper on Windows, or use --root process in tests",
            ))
        }
    }
}

#[cfg(windows)]
fn pipe_roundtrip(name: &str, line: &str) -> WbResult<String> {
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile, WriteFile,
    };
    use windows::core::PCWSTR;

    let path: Vec<u16> = format!("\\\\.\\pipe\\{name}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| {
        TypedFailure::new(
            "CeUnavailable",
            format!("could not open CE bridge pipe {}: {e}", name),
            "start `payload\\tools\\cheat-engine\\makingrest-ce.exe --bridge` or check MAKINGREST_CE_PIPE",
        )
    })?;
    let mut payload = line.as_bytes().to_vec();
    payload.push(b'\n');
    let mut written = 0u32;
    let write_res = unsafe { WriteFile(handle, Some(&payload), Some(&mut written), None) };
    if let Err(e) = write_res {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(TypedFailure::new(
            "CeBridgeWriteFailed",
            format!("could not write to CE bridge pipe: {e}"),
            "restart makingrest-ce.exe --bridge",
        ));
    }
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut got = 0u32;
        let read_res = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut got), None) };
        if let Err(e) = read_res {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(TypedFailure::new(
                "CeBridgeReadFailed",
                format!("could not read from CE bridge pipe: {e}"),
                "restart makingrest-ce.exe --bridge",
            ));
        }
        if got == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..got as usize]);
        if out.contains(&b'\n') {
            break;
        }
    }
    unsafe {
        let _ = CloseHandle(handle);
    }
    let text = String::from_utf8_lossy(&out);
    Ok(text.lines().next().unwrap_or("").trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Mock {
        requests: Mutex<Vec<Value>>,
        reply: Value,
    }

    impl CeTransport for Mock {
        fn request(&self, request: &Value) -> WbResult<Value> {
            self.requests.lock().unwrap().push(request.clone());
            if request["op"] == "ping" {
                return Ok(json!({"ok": true, "version": "7.5-mr.1"}));
            }
            if request["op"] == "attach" {
                return Ok(json!({"ok": true}));
            }
            if request["op"] == "read" {
                let len = request["len"].as_u64().unwrap() as usize;
                return Ok(json!({"ok": true, "bytes": "78".repeat(len)}));
            }
            Ok(self.reply.clone())
        }
    }

    #[test]
    fn ce_root_reads_through_the_bridge_and_converts_errors() {
        let mock = Arc::new(Mock {
            requests: Mutex::new(Vec::new()),
            reply: json!({"ok": false, "code": "CeDriverUnavailable", "message": "no driver", "fix": "start it"}),
        });
        let client = CeClient::new(mock.clone(), "test-pipe");
        assert!(client.ping().is_ok());
        let root = CeRoot::attach(0x1234, client).unwrap();
        assert_eq!(root.info().kind, "ce");
        assert_eq!(root.info().pid, Some(0x1234));
        let bytes = root.read(0x1000, 4).unwrap();
        assert_eq!(bytes, vec![0x78; 4]);
        let err = root.modules().unwrap_err();
        assert_eq!(err.code, "CeDriverUnavailable");
        let requests = mock.requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .any(|r| r["op"] == "attach" && r["pid"] == 0x1234)
        );
        assert!(
            requests
                .iter()
                .any(|r| r["op"] == "read" && r["addr"] == "0x1000")
        );
    }

    #[test]
    fn a_bad_reply_is_typed_not_a_panic() {
        struct Bad;
        impl CeTransport for Bad {
            fn request(&self, _: &Value) -> WbResult<Value> {
                Ok(json!({"ok": true, "bytes": "aa"}))
            }
        }
        let root = CeRoot::attach(1, CeClient::new(Arc::new(Bad), "bad")).unwrap();
        let err = root.read(0, 2).unwrap_err();
        assert_eq!(err.code, "PartialRead");

        struct BadHex;
        impl CeTransport for BadHex {
            fn request(&self, _: &Value) -> WbResult<Value> {
                Ok(json!({"ok": true, "bytes": "zz"}))
            }
        }
        let root = CeRoot::attach(1, CeClient::new(Arc::new(BadHex), "bad")).unwrap();
        let err = root.read(0, 2).unwrap_err();
        assert_eq!(err.code, "CeBadReply");
    }
}
