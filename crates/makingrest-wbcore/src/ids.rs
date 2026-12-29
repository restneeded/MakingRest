//! Binary, module, address, and value-type identifiers.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

/// SHA-256 of a binary or loaded module image, lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BinaryId(pub String);

impl BinaryId {
    pub fn new(hex: impl Into<String>) -> Self {
        Self(hex.into().to_ascii_lowercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// First 16 characters, for compact display.
    pub fn short(&self) -> &str {
        &self.0[..self.0.len().min(16)]
    }

    pub fn of_file(path: &Path) -> std::io::Result<Self> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(Self(hex(&hasher.finalize())))
    }

    pub fn of_bytes(bytes: &[u8]) -> Self {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self(hex(&hasher.finalize()))
    }
}

impl fmt::Display for BinaryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lowercase hex for any byte slice.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Decodes a hex string (with or without `0x`, whitespace ignored).
pub fn unhex(text: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = text
        .trim()
        .strip_prefix("0x")
        .unwrap_or(text.trim())
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if !cleaned.len().is_multiple_of(2) {
        return Err("hex payload has an odd number of digits".into());
    }
    let mut out = Vec::with_capacity(cleaned.len() / 2);
    let bytes = cleaned.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let pair = std::str::from_utf8(&bytes[i..i + 2]).map_err(|e| e.to_string())?;
        out.push(u8::from_str_radix(pair, 16).map_err(|e| format!("bad hex `{pair}`: {e}"))?);
    }
    Ok(out)
}

/// A loaded module, identified by its on-disk name and the binary it came from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModuleId {
    pub name: String,
    pub binary_id: BinaryId,
}

/// Offset from the start of a module or file image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Rva(pub u64);

impl fmt::Display for Rva {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:x}", self.0)
    }
}

/// An absolute virtual address, with the time it was captured when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Va {
    pub address: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<u64>,
}

impl Va {
    pub fn new(address: u64) -> Self {
        Self {
            address,
            captured_at: None,
        }
    }
}

/// A struct, field, or signature identifier inside a binary's knowledge. Keys are
/// title-agnostic names supplied by dumps, symbols, or the model.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StructId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FieldId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SignatureId(pub String);

/// How a value is read or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Bool,
    Ptr,
    Bytes,
    CStr,
    WStr,
}

impl ValueType {
    /// Fixed byte size, or None for variable-length types.
    pub fn fixed_size(&self) -> Option<usize> {
        Some(match self {
            ValueType::U8 | ValueType::I8 | ValueType::Bool => 1,
            ValueType::U16 | ValueType::I16 => 2,
            ValueType::U32 | ValueType::I32 | ValueType::F32 => 4,
            ValueType::U64 | ValueType::I64 | ValueType::F64 | ValueType::Ptr => 8,
            ValueType::Bytes | ValueType::CStr | ValueType::WStr => return None,
        })
    }
}

impl fmt::Display for ValueType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ValueType::U8 => "u8",
            ValueType::U16 => "u16",
            ValueType::U32 => "u32",
            ValueType::U64 => "u64",
            ValueType::I8 => "i8",
            ValueType::I16 => "i16",
            ValueType::I32 => "i32",
            ValueType::I64 => "i64",
            ValueType::F32 => "f32",
            ValueType::F64 => "f64",
            ValueType::Bool => "bool",
            ValueType::Ptr => "ptr",
            ValueType::Bytes => "bytes",
            ValueType::CStr => "cstr",
            ValueType::WStr => "wstr",
        })
    }
}

impl FromStr for ValueType {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "u8" | "byte" | "uint8" | "uint8_t" => Ok(ValueType::U8),
            "u16" | "short" | "uint16" | "uint16_t" => Ok(ValueType::U16),
            "u32" | "uint" | "dword" | "uint32" | "uint32_t" => Ok(ValueType::U32),
            "u64" | "qword" | "uint64" | "uint64_t" => Ok(ValueType::U64),
            "i8" | "sbyte" | "int8" | "int8_t" => Ok(ValueType::I8),
            "i16" | "int16" | "int16_t" => Ok(ValueType::I16),
            "i32" | "int" | "int32" | "int32_t" => Ok(ValueType::I32),
            "i64" | "long" | "int64" | "int64_t" => Ok(ValueType::I64),
            "f32" | "float" => Ok(ValueType::F32),
            "f64" | "double" => Ok(ValueType::F64),
            "bool" | "boolean" => Ok(ValueType::Bool),
            "ptr" | "pointer" | "u64ptr" => Ok(ValueType::Ptr),
            "bytes" | "hex" => Ok(ValueType::Bytes),
            "cstr" | "string" | "ascii" => Ok(ValueType::CStr),
            "wstr" | "wstring" | "utf16" => Ok(ValueType::WStr),
            other => Err(format!(
                "unknown value type `{other}`; use u8..u64, i8..i64, f32, f64, bool, ptr, bytes, cstr, or wstr"
            )),
        }
    }
}

/// Parses an unsigned hex or decimal number.
pub fn parse_u64_any(text: &str) -> Result<u64, String> {
    let t = text.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(&hex.replace('_', ""), 16)
            .map_err(|e| format!("`{text}` is not a hex number: {e}"))
    } else {
        t.replace('_', "")
            .parse::<u64>()
            .map_err(|e| format!("`{text}` is not a number: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fixed_width_c_name_is_its_value_type() {
        for sign in ["u", ""] {
            for bits in [8, 16, 32, 64] {
                let short = format!("{}{bits}", if sign.is_empty() { "i" } else { "u" });
                let wanted: ValueType = short.parse().unwrap();
                for name in [format!("{sign}int{bits}"), format!("{sign}int{bits}_t")] {
                    assert_eq!(name.parse(), Ok(wanted), "{name}");
                }
            }
        }
    }
}
