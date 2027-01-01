//! Keeps the runs of these tests away from the official RestMemory server, which a run
//! uses when its config does not turn it off.

use std::path::Path;

pub const OFFLINE: &str = "[restmemory]\nenabled = false\n";

/// Gives the state folder a config that turns RestMemory off, unless the test wrote its own.
pub fn offline(state: &Path) {
    let config = state.join("config.toml");
    if !config.exists() {
        std::fs::write(config, OFFLINE).unwrap();
    }
}
