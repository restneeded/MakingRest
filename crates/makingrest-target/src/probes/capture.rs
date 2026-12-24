//! Capture device enumeration. Monitors come from the same desktop backend the screen
//! tools use; capture cards are reported as their own kind when present.

use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

/// One monitor or capture device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureDevice {
    pub id: String,
    pub name: String,
    /// `display`, `capture_card`, or `synthetic`.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Enumerates capture-capable outputs.
pub fn probe_capture() -> WbResult<Vec<CaptureDevice>> {
    let mut desktop = makingrest_control::native_desktop().map_err(|e| {
        TypedFailure::new(
            "EnumerationFailed",
            format!("could not open the desktop backend: {e}"),
            "run on a Windows desktop session, or use the paired agent",
        )
    })?;
    let monitors = desktop.monitors().map_err(|e| {
        TypedFailure::new(
            "EnumerationFailed",
            format!("monitor enumeration failed: {e}"),
            "run in an interactive desktop session",
        )
    })?;
    let mut out: Vec<CaptureDevice> = monitors
        .into_iter()
        .map(|m| CaptureDevice {
            id: if m.id.is_empty() {
                format!("monitor-{}", m.index)
            } else {
                m.id
            },
            name: if m.friendly_name.is_empty() {
                m.name
            } else {
                m.friendly_name
            },
            kind: "display".into(),
            width: Some(m.bounds.width),
            height: Some(m.bounds.height),
        })
        .collect();
    for (index, name) in capture_card_names().into_iter().enumerate() {
        out.push(CaptureDevice {
            id: format!("capture-card-{index}"),
            name,
            kind: "capture_card".into(),
            width: None,
            height: None,
        });
    }
    if out.is_empty() {
        return Err(TypedFailure::new(
            "CaptureUnavailable",
            "no monitors or capture devices were found",
            "connect a display or capture device, or use the paired agent",
        ));
    }
    Ok(out)
}

/// Capture-card names from the config/env seam. Hardware enumeration of cards is
/// optional; a configured card is reported so it can be selected.
fn capture_card_names() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(name) = std::env::var("MAKINGREST_CAPTURE_CARD") {
        push_name(&mut out, &name);
    }
    if let Ok(dma) = makingrest_remote::dma_config()
        && let Some(name) = dma.capture_device
    {
        push_name(&mut out, &name);
    }
    out
}

fn push_name(out: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty()
        && !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(name))
    {
        out.push(name.to_string());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn duplicate_capture_card_names_are_reported_once() {
        let mut names = Vec::new();
        super::push_name(&mut names, " HDMI-1 ");
        super::push_name(&mut names, "hdmi-1");
        super::push_name(&mut names, "HDMI-2");
        assert_eq!(names, ["HDMI-1", "HDMI-2"]);
    }
}
