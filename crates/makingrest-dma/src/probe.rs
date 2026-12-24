//! DMA card identifiers. The probe loads the bundled LeechCore when present; a fixture
//! JSON lets CI exercise the success path without hardware.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardInfo {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub firmware: String,
    #[serde(default)]
    pub transport: String,
    pub can_write: bool,
}

impl CardInfo {
    pub fn fixture() -> Self {
        Self {
            id: "fpga-0".into(),
            model: "PCILeech FPGA".into(),
            firmware: "4.10".into(),
            transport: "usb".into(),
            can_write: true,
        }
    }
}

/// Parses a fake card description (tests and `--fake-card`).
pub fn card_info_from_json(text: &str) -> WbResult<CardInfo> {
    serde_json::from_str(text).map_err(|e| {
        TypedFailure::new(
            "CardMissing",
            format!("fake card description is not valid JSON: {e}"),
            "write {\"id\",\"model\",\"firmware\",\"transport\",\"can_write\"}",
        )
    })
}

/// Probes a card with `leechcore.dll` from the payload. A missing card or driver is typed
/// and exit code stays 0 in a probe report.
pub fn probe_card(leechcore_path: Option<&Path>) -> WbResult<CardInfo> {
    probe_card_with(leechcore_path, None)
}

pub fn probe_card_with(leechcore_path: Option<&Path>, fake: Option<&Path>) -> WbResult<CardInfo> {
    if let Some(fake) = fake {
        let text = std::fs::read_to_string(fake).map_err(|e| {
            TypedFailure::new(
                "CardMissing",
                format!("could not read fake card {}: {e}", fake.display()),
                "pass a readable JSON card fixture, or omit --fake-card to probe hardware",
            )
        })?;
        return card_info_from_json(&text);
    }
    if let Ok(fake_env) = std::env::var("MAKINGREST_FAKE_CARD")
        && let Ok(text) = std::fs::read_to_string(&fake_env)
    {
        return card_info_from_json(&text);
    }
    let Some(dll) = leechcore_path else {
        return Err(TypedFailure::new(
            "CardMissing",
            "no DMA card was found (LeechCore path is not configured)",
            "connect a DMA card and install its vendor driver, set [dma] device, or use capture-card mode",
        ));
    };
    if !dll.is_file() {
        return Err(TypedFailure::new(
            "CardMissing",
            format!("no DMA card was found (LeechCore not at {})", dll.display()),
            "run `makingrest-wb payload verify leechcore`, connect the card, or use capture-card mode",
        ));
    }
    // Only check that the library loads and has the expected export. Opening the card is
    // not implemented, so a successful load must not be reported as a detected card.
    #[cfg(windows)]
    {
        if let Err(e) = load_leechcore(dll) {
            return Err(TypedFailure::new(
                "LeechCoreLoadFailed",
                format!("could not load {}: {e}", dll.display()),
                "install the card vendor driver (FTD3XX/WinUSB as required) or use capture-card mode",
            ));
        }
    }
    Err(TypedFailure::unsupported(
        format!(
            "DMA hardware probing through {} is not implemented; loading LeechCore does not identify a card",
            dll.display()
        ),
        "use --fake-card for a synthetic probe, or configure capture-card mode",
    ))
}

#[cfg(windows)]
fn load_leechcore(path: &Path) -> Result<(), String> {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::PCWSTR;
    let wide: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
        .map_err(|e| format!("LoadLibraryW failed: {e}"))?;
    let name = b"LcCreate\0";
    let proc = unsafe { GetProcAddress(module, windows::core::PCSTR(name.as_ptr())) };
    let result = if proc.is_none() {
        Err("leechcore.dll has no LcCreate export".into())
    } else {
        Ok(())
    };
    unsafe {
        let _ = FreeLibrary(module);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_card_is_typed_and_fake_fixture_succeeds() {
        let err = probe_card_with(Some(Path::new("Z:\\no-such\\leechcore.dll")), None).unwrap_err();
        assert_eq!(err.code, "CardMissing");
        assert!(!err.fix.is_empty());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.json");
        std::fs::write(
            &path,
            r#"{"id":"fpga-7","model":"PCILeech","firmware":"4.1","transport":"pcie","can_write":false}"#,
        )
        .unwrap();
        let info = probe_card_with(None, Some(&path)).unwrap();
        assert_eq!(info.id, "fpga-7");
        assert_eq!(info.model, "PCILeech");
        assert!(!info.can_write);
        assert_eq!(CardInfo::fixture().transport, "usb");
    }
}
