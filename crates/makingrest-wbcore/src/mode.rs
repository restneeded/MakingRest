//! Modes describe the produced cheat. The harness never injects in any mode.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// How the produced cheat runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Separate EXE on this machine, reading through the selected local memory provider. No
    /// harness injection.
    #[default]
    External,
    /// DLL plus a loader the model writes; the loader injects the DLL.
    Internal,
    /// Cheat reads against a DMA card; screen/input/launch come from the paired agent or
    /// the capture-card plus Arduino HID fallback.
    Dma,
}

impl Mode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Mode::External => "external",
            Mode::Internal => "internal",
            Mode::Dma => "dma",
        }
    }

    /// The guidance line unique to this mode.
    pub fn guidance(&self) -> &'static str {
        match self {
            Mode::External => {
                "External mode: the produced cheat is a separate EXE on this machine. Read through the selected local memory provider, by default the process handle. A provider counts as working only once it has read the target; until then, make no live-memory claims, but continue static, source, analysis, build, and menu work. Build with `makingrest-wb build`; an overlay, when used, is a separate window."
            }
            Mode::Internal => {
                "Internal mode: the produced cheat is a DLL plus a loader EXE the model writes. The loader injects the DLL; the harness never injects. Rendering belongs in the game's frame callback."
            }
            Mode::Dma => {
                "DMA mode: the game runs on the paired machine and the cheat reads against a DMA card through MemProcFS or the scaffold. Screen, input, and launch go through the paired agent, or the capture-card plus Arduino HID fallback; the target is the paired machine."
            }
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "external" => Ok(Mode::External),
            "internal" => Ok(Mode::Internal),
            "dma" => Ok(Mode::Dma),
            other => Err(format!(
                "unknown mode `{other}`; use external, internal, or dma"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_and_display() {
        for (text, mode) in [
            ("external", Mode::External),
            ("internal", Mode::Internal),
            ("dma", Mode::Dma),
        ] {
            assert_eq!(text.parse::<Mode>().unwrap(), mode);
            assert_eq!(mode.to_string(), text);
        }
        assert!("other".parse::<Mode>().is_err());
        assert_eq!(Mode::default(), Mode::External);
    }
}
