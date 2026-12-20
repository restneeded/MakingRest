//! Writer tracing through the CE bridge's hardware watchpoint. No code patch and no
//! injected module; when debugging is unavailable the result is a typed degraded value
//! pointing at static xrefs.

use crate::roots::ce::CeClient;
use makingrest_wbcore::address::AddressRef;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WriteSite {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rva: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    #[serde(default)]
    pub registers: Value,
    #[serde(default)]
    pub stack: Vec<String>,
    pub via: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceDegraded {
    pub reason: String,
    pub fix: String,
    #[serde(default)]
    pub xrefs: Vec<AddressRef>,
}

/// Either a write site or a typed degradation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TraceOutcome {
    WriteSite(WriteSite),
    Degraded(TraceDegraded),
}

/// Asks the CE bridge for a hardware write watchpoint on `[addr, addr+size)`. The fork
/// returns `TraceUnavailable` when attaching a debugger is refused; that becomes a
/// `Degraded` outcome, not an error. Other failures stay typed errors.
pub fn trace_writer_with_ce(
    client: &CeClient,
    pid: u32,
    addr: u64,
    size: u32,
) -> WbResult<TraceOutcome> {
    let request = serde_json::json!({
        "op": "trace",
        "pid": pid,
        "addr": format!("0x{addr:x}"),
        "size": size,
    });
    match client.request(request) {
        Ok(reply) => {
            if let Some(site) = reply.get("write_site") {
                let site: WriteSite = serde_json::from_value(site.clone()).map_err(|e| {
                    TypedFailure::new(
                        "CeBadReply",
                        format!("CE trace reply has an unexpected shape: {e}"),
                        "update the stealth CE fork",
                    )
                })?;
                return Ok(TraceOutcome::WriteSite(site));
            }
            if let Some(deg) = reply.get("degraded") {
                let degraded: TraceDegraded = serde_json::from_value(deg.clone()).map_err(|e| {
                    TypedFailure::new(
                        "CeBadReply",
                        format!("CE trace degraded reply has an unexpected shape: {e}"),
                        "update the stealth CE fork",
                    )
                })?;
                return Ok(TraceOutcome::Degraded(degraded));
            }
            // A flat reply with rva/instruction is accepted as a write site.
            let site: WriteSite = serde_json::from_value(reply).map_err(|e| {
                TypedFailure::new(
                    "CeBadReply",
                    format!("CE trace reply has no write site: {e}"),
                    "update the stealth CE fork",
                )
            })?;
            Ok(TraceOutcome::WriteSite(site))
        }
        Err(e) if e.code == "TraceUnavailable" => Ok(TraceOutcome::Degraded(TraceDegraded {
            reason: e.message,
            fix: e.fix,
            xrefs: vec![],
        })),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    struct Mock(Value, Option<TypedFailure>);
    impl crate::roots::ce::CeTransport for Mock {
        fn request(&self, _: &Value) -> WbResult<Value> {
            if let Some(e) = &self.0.get("__err").and_then(|_| self.1.clone()) {
                return Err(e.clone());
            }
            Ok(self.0.clone())
        }
    }

    fn client(reply: Value, err: Option<TypedFailure>) -> CeClient {
        CeClient::new(Arc::new(Mock(reply, err)), "test")
    }

    #[test]
    fn a_write_site_reply_is_returned() {
        let c = client(
            json!({"ok": true, "write_site": {"module": "game.exe", "rva": 4096, "instruction": "mov [rcx], eax", "via": "hardware_watchpoint"}}),
            None,
        );
        match trace_writer_with_ce(&c, 1, 0x1000, 4).unwrap() {
            TraceOutcome::WriteSite(site) => {
                assert_eq!(site.rva, Some(4096));
                assert_eq!(site.module.as_deref(), Some("game.exe"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_refused_debugger_degrades_with_a_fix() {
        let c = client(
            json!({"__err": true}),
            Some(TypedFailure::new(
                "TraceUnavailable",
                "debugger attach rejected",
                "use makingrest-wb static xrefs",
            )),
        );
        match trace_writer_with_ce(&c, 1, 0x1000, 4).unwrap() {
            TraceOutcome::Degraded(d) => {
                assert_eq!(d.reason, "debugger attach rejected");
                assert!(d.fix.contains("static xrefs"));
            }
            other => panic!("{other:?}"),
        }
    }
}
