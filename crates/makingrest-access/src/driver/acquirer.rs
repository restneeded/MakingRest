//! Driver acquisition order: configured existing service, then the bundled stealth DBK
//! service, then the CE bridge, then a process handle. Acquisition never panics and each
//! failure names the fix.

use crate::driver::{DriverConfig, DriverRoot};
use crate::roots::MemoryAccess;
use crate::roots::ce::CeClient;
use crate::roots::process::ProcessRoot;
use makingrest_wbcore::{TypedFailure, WbResult};

/// Which root was opened.
pub struct Acquired {
    pub root: Box<dyn MemoryAccess>,
    pub attempts: Vec<String>,
}

/// Opens a root for `pid` following the documented fallback order. If every root fails,
/// the process-handle error is returned (it is always available in external mode).
pub fn acquire_auto(pid: u32, driver: &DriverConfig) -> WbResult<Acquired> {
    let mut attempts = Vec::new();
    if driver.prefer_existing {
        match DriverRoot::open(pid, driver) {
            Ok(root) => {
                attempts.push(format!("driver:{}", driver.service));
                return Ok(Acquired {
                    root: Box::new(root),
                    attempts,
                });
            }
            Err(e) => attempts.push(format!("driver:{}: {}", driver.service, e.code)),
        }
    }
    let client = CeClient::from_env();
    match client
        .ping()
        .and_then(|_| crate::roots::ce::CeRoot::attach(pid, client))
    {
        Ok(root) => {
            attempts.push("ce".into());
            return Ok(Acquired {
                root: Box::new(root),
                attempts,
            });
        }
        Err(e) => attempts.push(format!("ce: {}", e.code)),
    }
    match ProcessRoot::open(pid) {
        Ok(root) => {
            attempts.push("process".into());
            Ok(Acquired {
                root: Box::new(root),
                attempts,
            })
        }
        Err(e) => Err(TypedFailure::new(
            e.code.clone(),
            format!("{} (attempts: {})", e.message, attempts.join("; ")),
            e.fix.clone(),
        )),
    }
}
