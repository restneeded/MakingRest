//! Address references: module+RVA is the primary key; absolute addresses are a fallback
//! that is only valid until the next launch.

use crate::ids::parse_u64_any;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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

/// The module of a stored `static_path`. One that names none is of an IL2CPP game.
pub fn static_path_module(path: &Value) -> Result<&str, String> {
    let Some(module) = path.get("module") else {
        return Ok("GameAssembly.dll");
    };
    module
        .as_str()
        .filter(|name| is_module_name(name))
        .ok_or_else(|| format!("{module} is not the file name of a module"))
}

/// A file name with no folder. A `+` would be read as the start of the RVA.
fn is_module_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.ends_with('.')
        && !name.contains(|c: char| c.is_control() || r#"\/:*?"<>|+"#.contains(c))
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
    fn the_module_of_a_static_path_is_a_file_name() {
        use serde_json::json;
        assert_eq!(static_path_module(&json!({})).unwrap(), "GameAssembly.dll");
        for name in ["Game.exe", "My Game-Win64-Shipping.exe", "game"] {
            let path = json!({ "module": name });
            assert_eq!(static_path_module(&path).unwrap(), name);
            let text = AddressRef::module_rva(name, 0x10).to_string();
            let read = AddressRef::parse_loose(&text, None).unwrap();
            assert_eq!(read.module(), Some(name));
        }
        for module in [
            json!(null),
            json!(5),
            json!(["Game.exe"]),
            json!(""),
            json!(" "),
            json!(" Game.exe"),
            json!("."),
            json!(".."),
            json!("../Game.exe"),
            json!("bin\\Game.exe"),
            json!("C:Game.exe"),
            json!("Game.exe+0x10"),
            json!("Game\n.exe"),
        ] {
            let error = static_path_module(&json!({ "module": module })).unwrap_err();
            assert!(error.contains("is not the file name"), "{error}");
        }
    }

    #[test]
    fn absolute_is_a_fallback() {
        let r = AddressRef::parse_loose("0x7ff612340000", None).unwrap();
        assert_eq!(r, AddressRef::absolute(0x7ff6_1234_0000));
        assert_eq!(r.module(), None);
    }
}
