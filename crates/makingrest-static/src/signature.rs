//! AOB signatures: make, parse, scan files and live modules.

use makingrest_wbcore::ids::hex;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

/// A byte pattern with a per-byte mask (0xFF exact, 0x00 wildcard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub bytes: Vec<u8>,
    pub mask: Vec<u8>,
}

impl Signature {
    /// `48 8B ?? 05` style display.
    pub fn pattern(&self) -> String {
        self.bytes
            .iter()
            .zip(self.mask.iter())
            .map(|(b, m)| {
                if *m == 0 {
                    "??".to_string()
                } else {
                    format!("{b:02X}")
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Parses `48 8B ?? 05` (or `??` wildcard) into bytes and mask.
pub fn parse_pattern(text: &str) -> WbResult<Signature> {
    let mut bytes = Vec::new();
    let mut mask = Vec::new();
    for token in text.split_whitespace() {
        let t = token.trim();
        if t == "?" || t == "??" {
            bytes.push(0);
            mask.push(0);
        } else {
            let b = u8::from_str_radix(t, 16).map_err(|_| {
                TypedFailure::invalid_argument(
                    format!("`{t}` is not a hex byte or `??`"),
                    "use space-separated hex bytes such as `48 8B ?? 05`",
                )
            })?;
            bytes.push(b);
            mask.push(0xFF);
        }
    }
    if bytes.is_empty() {
        return Err(TypedFailure::invalid_argument(
            "empty signature",
            "pass at least one byte",
        ));
    }
    Ok(Signature { bytes, mask })
}

/// Builds a signature from bytes already read at an anchor. With `wildcard` set, relative
/// call/jump immediates and RIP-relative displacements are wildcarded.
pub fn make_signature(bytes: &[u8], wildcard: bool) -> Signature {
    let mut mask = vec![0xFFu8; bytes.len()];
    if wildcard {
        let mut i = 0usize;
        while i < bytes.len() {
            let op = bytes[i];
            // E8/E9 rel32
            if (op == 0xE8 || op == 0xE9) && i + 5 <= bytes.len() {
                for m in &mut mask[i + 1..i + 5] {
                    *m = 0;
                }
                i += 5;
                continue;
            }
            // REX-prefixed or plain RIP-relative ModRM (mod=00, rm=101).
            let (prefix, op_at) = if matches!(op, 0x48 | 0x4C | 0x40 | 0x44) && i + 1 < bytes.len()
            {
                (1usize, i + 1)
            } else {
                (0usize, i)
            };
            if matches!(
                bytes.get(op_at).copied(),
                Some(0x8B | 0x89 | 0x8D | 0x3B | 0x39 | 0x03 | 0x01 | 0x2B | 0x29)
            ) && op_at + 5 < bytes.len()
                && (bytes[op_at + 1] & 0xC7) == 0x05
            {
                for m in &mut mask[op_at + 2..op_at + 6] {
                    *m = 0;
                }
                i = op_at + 6;
                let _ = prefix;
                continue;
            }
            i += 1;
        }
    }
    Signature {
        bytes: bytes.to_vec(),
        mask,
    }
}

/// Lowercase hex byte/mask pair for storage in the binary DB.
pub fn signature_to_hex(sig: &Signature) -> (String, String) {
    (hex(&sig.bytes), hex(&sig.mask))
}

/// All match offsets in `haystack`.
pub fn find_all(haystack: &[u8], sig: &Signature) -> Vec<usize> {
    let len = sig.bytes.len();
    if len == 0 || haystack.len() < len {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..=haystack.len() - len {
        if sig
            .bytes
            .iter()
            .zip(sig.mask.iter())
            .enumerate()
            .all(|(j, (b, m))| *m == 0 || haystack[i + j] == *b)
        {
            out.push(i);
        }
    }
    out
}

/// Exactly one match or a typed `SignatureNotFound` / `SignatureAmbiguous`.
pub fn find_unique(haystack: &[u8], sig: &Signature) -> WbResult<usize> {
    let matches = find_all(haystack, sig);
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(TypedFailure::new(
            "SignatureNotFound",
            "the signature did not match this binary",
            "the game may have updated; run `makingrest-wb db carry` or make a new signature",
        )),
        n => Err(TypedFailure::new(
            "SignatureAmbiguous",
            format!("the signature matched {n} places: {matches:?}"),
            "make the pattern longer or add a unique surrounding instruction",
        )),
    }
}

/// Makes a signature from a file at `rva` using the PE mapping.
pub fn make_signature_from_file(
    path: &std::path::Path,
    rva: u64,
    len: usize,
    wildcard: bool,
) -> WbResult<Signature> {
    let bytes = std::fs::read(path).map_err(|e| {
        TypedFailure::new(
            "FileReadFailed",
            format!("could not read {}: {e}", path.display()),
            "check the binary path",
        )
    })?;
    let pe = crate::pe::PeFile::parse(bytes)?;
    let raw = pe.bytes_at_rva(rva, len).ok_or_else(|| {
        TypedFailure::new(
            "RvaNotInFile",
            format!("rva 0x{rva:x} of {len} bytes is not backed by the file"),
            "check the RVA and length against `static inspect` sections",
        )
    })?;
    Ok(make_signature(raw, wildcard))
}

/// Scans a module through an open memory root. Returns all module-relative matches.
pub fn scan_module(
    root: &dyn makingrest_access::MemoryAccess,
    module: &makingrest_access::ModuleInfo,
    sig: &Signature,
) -> Vec<u64> {
    let chunk = 1usize << 20;
    let overlap = sig.bytes.len().saturating_sub(1);
    let mut out = Vec::new();
    let mut offset = 0u64;
    while offset < module.size {
        let want = ((module.size - offset) as usize).min(chunk + overlap);
        let Ok(bytes) = root.read(module.base + offset, want) else {
            offset += chunk as u64;
            continue;
        };
        if bytes.is_empty() {
            offset += chunk as u64;
            continue;
        }
        for pos in find_all(&bytes, sig) {
            let absolute = offset + pos as u64;
            if absolute >= module.size {
                continue;
            }
            let rva = absolute;
            if !out.contains(&rva) {
                out.push(rva);
            }
        }
        if want < chunk {
            break;
        }
        offset += chunk as u64;
    }
    out.sort_unstable();
    out
}

/// Scans a live module and requires a unique match.
pub fn scan_live(
    root: &dyn makingrest_access::MemoryAccess,
    module_name: &str,
    sig: &Signature,
) -> WbResult<u64> {
    let modules = root.modules()?;
    let module = makingrest_access::find_module(&modules, module_name)?;
    let matches = scan_module(root, &module, sig);
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(TypedFailure::new(
            "SignatureNotFound",
            format!("signature not found in module {}", module.name),
            "check the module name and that the game has not updated",
        )),
        n => Err(TypedFailure::new(
            "SignatureAmbiguous",
            format!(
                "signature matched {n} places in {}: {matches:?}",
                module.name
            ),
            "make the pattern longer",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_round_trips_and_matches_with_wildcards() {
        let sig = parse_pattern("48 8B ?? 05 11 22").unwrap();
        assert_eq!(sig.pattern(), "48 8B ?? 05 11 22");
        let hay = [0x00, 0x48, 0x8B, 0x99, 0x05, 0x11, 0x22, 0x00];
        assert_eq!(find_all(&hay, &sig), vec![1]);
        assert_eq!(find_unique(&hay, &sig).unwrap(), 1);
        assert_eq!(
            find_unique(&[1, 2, 3], &sig).unwrap_err().code,
            "SignatureNotFound"
        );
    }

    #[test]
    fn make_wildcards_relative_immediates() {
        // 48 8B 05 <disp32> C3
        let bytes = [0x48, 0x8B, 0x05, 0x11, 0x22, 0x33, 0x44, 0xC3];
        let sig = make_signature(&bytes, true);
        assert_eq!(sig.mask, vec![0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0xFF]);
        // E8 rel32
        let call = [0xE8, 0x01, 0x02, 0x03, 0x04];
        let sig = make_signature(&call, true);
        assert_eq!(sig.mask, vec![0xFF, 0, 0, 0, 0]);
    }

    #[test]
    fn ambiguity_is_typed() {
        let sig = parse_pattern("AA BB").unwrap();
        let err = find_unique(&[0xAA, 0xBB, 0, 0xAA, 0xBB], &sig).unwrap_err();
        assert_eq!(err.code, "SignatureAmbiguous");
    }

    #[test]
    fn hex_storage_round_trips() {
        let sig = parse_pattern("DE AD ?? EF").unwrap();
        let (bytes, mask) = signature_to_hex(&sig);
        assert_eq!(bytes, "dead00ef");
        assert_eq!(mask, "ffff00ff");
    }
}
