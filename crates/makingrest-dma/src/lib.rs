//! DMA mode support: a MemProcFS read root, card identifiers, and the capture-card plus
//! Arduino-HID `Desktop` fallback used when the user refuses the LAN agent.

pub mod capture_card;
pub mod desktop;
pub mod hid;
pub mod memprocfs;
pub mod probe;
pub mod vmm_api;

pub use desktop::{CaptureCardDesktop, launch_unsupported};
pub use hid::{FakeHidSink, HidSink, SerialHidSink};
pub use memprocfs::MemProcFsRoot;
pub use probe::{CardInfo, card_info_from_json, probe_card, probe_card_with};
