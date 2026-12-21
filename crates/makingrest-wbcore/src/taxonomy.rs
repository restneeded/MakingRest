//! The taxonomy axes and provenance values stored with every fact.

use serde::{Deserialize, Serialize};

/// Engine family. Unknown is the normal default and never fails a run.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineFamily {
    #[default]
    Unknown,
    Unreal,
    #[serde(rename = "unity_il2cpp")]
    UnityIl2Cpp,
    #[serde(rename = "unity_mono")]
    UnityMono,
    #[serde(rename = "dotnet", alias = "dot_net")]
    DotNet,
    Source,
    Custom(String),
}

impl EngineFamily {
    pub fn as_str(&self) -> &str {
        match self {
            EngineFamily::Unknown => "unknown",
            EngineFamily::Unreal => "unreal",
            EngineFamily::UnityIl2Cpp => "unity_il2cpp",
            EngineFamily::UnityMono => "unity_mono",
            EngineFamily::DotNet => "dotnet",
            EngineFamily::Source => "source",
            EngineFamily::Custom(name) => name,
        }
    }

    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "unknown" | "" => EngineFamily::Unknown,
            "unreal" | "ue" | "ue4" | "ue5" => EngineFamily::Unreal,
            "unity_il2cpp" | "il2cpp" => EngineFamily::UnityIl2Cpp,
            "unity_mono" | "mono" | "unity" => EngineFamily::UnityMono,
            "dotnet" | ".net" => EngineFamily::DotNet,
            "source" => EngineFamily::Source,
            other => EngineFamily::Custom(other.to_string()),
        }
    }
}

impl std::fmt::Display for EngineFamily {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Anti-cheat class, independent of engine family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AntiCheatClass {
    None,
    UserMode,
    Kernel,
    DmaAware,
    #[default]
    Unknown,
}

impl AntiCheatClass {
    pub fn as_str(&self) -> &'static str {
        match self {
            AntiCheatClass::None => "none",
            AntiCheatClass::UserMode => "user_mode",
            AntiCheatClass::Kernel => "kernel",
            AntiCheatClass::DmaAware => "dma_aware",
            AntiCheatClass::Unknown => "unknown",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "none" => Some(AntiCheatClass::None),
            "user_mode" | "usermode" | "user" => Some(AntiCheatClass::UserMode),
            "kernel" => Some(AntiCheatClass::Kernel),
            "dma_aware" | "dma-aware" | "dma" => Some(AntiCheatClass::DmaAware),
            "unknown" | "" => Some(AntiCheatClass::Unknown),
            _ => None,
        }
    }
}

impl std::fmt::Display for AntiCheatClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether the harness process is elevated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminStatus {
    Elevated,
    Standard,
    #[default]
    Unknown,
}

/// How sure a fact is. `Confirmed` requires a second read or independent source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    #[default]
    Low,
    Medium,
    High,
}

/// Fact lifecycle, mirroring the evidence store's ordering: observed/inferred can be
/// confirmed or refuted later; nothing is silently overwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactStatus {
    #[default]
    Inferred,
    Observed,
    Confirmed,
    Refuted,
}

impl FactStatus {
    pub fn rank(&self) -> u8 {
        match self {
            FactStatus::Confirmed => 0,
            FactStatus::Observed => 1,
            FactStatus::Inferred => 2,
            FactStatus::Refuted => 3,
        }
    }
}

/// A value with its status, confidence, and evidence. Engine and anti-cheat facts are
/// separate `Fact`s, never one combined enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact<T> {
    pub value: T,
    #[serde(default)]
    pub status: FactStatus,
    #[serde(default)]
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

impl<T: Default> Default for Fact<T> {
    fn default() -> Self {
        Self {
            value: T::default(),
            status: FactStatus::Inferred,
            confidence: Confidence::Low,
            evidence: vec![],
            source: None,
            updated_at: 0,
        }
    }
}

impl<T> Fact<T> {
    pub fn inferred(value: T) -> Self {
        Self {
            value,
            status: FactStatus::Inferred,
            confidence: Confidence::Low,
            evidence: vec![],
            source: None,
            updated_at: 0,
        }
    }
}
