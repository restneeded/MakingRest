//! Result types for writer tracing: a write site, or a typed degraded value pointing at
//! static xrefs.

use makingrest_wbcore::address::AddressRef;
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
