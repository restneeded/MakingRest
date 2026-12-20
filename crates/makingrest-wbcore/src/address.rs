//! Address references: module+RVA is the primary key; absolute addresses are a fallback
//! that is only valid until the next launch.

use crate::ids::parse_u64_any;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// A stable reference to an address. Module+RVA survives ASLR and relaunches; an
/// absolute address is a cache that must be re-resolved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AddressRef {
    ModuleRva { module: String, rva: u64 },
    Absolute { address: u64 },
}

impl AddressRef {
    pub fn module_rva(module: impl Into<String>, rva: u64) -> Self {
        Self::ModuleRva {
            module: module.into(),
            rva,
        }
    }

    pub fn absolute(address: u64) -> Self {
        Self::Absolute { address }
    }

    /// The module name when this is module-relative.
    pub fn module(&self) -> Option<&str> {
        match self {
            AddressRef::ModuleRva { module, .. } => Some(module),
            AddressRef::Absolute { .. } => None,
        }
    }

    pub fn rva(&self) -> Option<u64> {
        match self {
            AddressRef::ModuleRva { rva, .. } => Some(*rva),
            AddressRef::Absolute { .. } => None,
        }
    }

    /// Parses `module+0x1234` or `0x140001000`. A module name may contain spaces but not
    /// a `+`; the last `+` separates the RVA.
    pub fn parse_loose(text: &str, default_module: Option<&str>) -> Result<Self, String> {
        let t = text.trim();
        if let Some((module, rva)) = t.rsplit_once('+') {
            let module = module.trim();
            if module.is_empty() {
                return Err(format!("`{text}` has no module before +"));
            }
            return Ok(AddressRef::module_rva(module, parse_u64_any(rva)?));
        }
        let address = parse_u64_any(t)?;
        if let Some(module) = default_module {
            Ok(AddressRef::module_rva(module, address))
        } else {
            Ok(AddressRef::absolute(address))
        }
    }
}

impl FromStr for AddressRef {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_loose(s, None)
    }
}

impl fmt::Display for AddressRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddressRef::ModuleRva { module, rva } => write!(f, "{module}+0x{rva:x}"),
            AddressRef::Absolute { address } => write!(f, "0x{address:x}"),
        }
    }
}

/// A base followed by zero or more pointer dereferences and final offsets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PointerPath {
    pub base: AddressRef,
    #[serde(default)]
    pub offsets: Vec<u64>,
}

impl PointerPath {
    pub fn new(base: AddressRef, offsets: Vec<u64>) -> Self {
        Self { base, offsets }
    }
}

/// Parses a number written with or without `0x`.
pub fn parse_hex(text: &str) -> Result<u64, String> {
    parse_u64_any(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_rva_is_the_primary_form() {
        let r = AddressRef::parse_loose("game.dll+0x1a2b", None).unwrap();
        assert_eq!(r, AddressRef::module_rva("game.dll", 0x1a2b));
        assert_eq!(r.to_string(), "game.dll+0x1a2b");
        assert_eq!(r.module(), Some("game.dll"));
        assert_eq!(r.rva(), Some(0x1a2b));
    }

    #[test]
    fn absolute_is_a_fallback() {
        let r = AddressRef::parse_loose("0x7ff612340000", None).unwrap();
        assert_eq!(r, AddressRef::absolute(0x7ff6_1234_0000));
        assert_eq!(r.module(), None);
    }
}
