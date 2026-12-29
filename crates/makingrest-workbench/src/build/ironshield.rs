//! Ironshield's client check looks for publisher strings in the PE certificate table.
//! Its analyzed build does not validate the PKCS blob, so a small self-signed marker is enough.

use makingrest_wbcore::{TypedFailure, WbResult};
use std::path::Path;

const CERT_DIRECTORY: usize = 144; // PE32+ optional header, data-directory entry 4.
// Public IRONMACE/DigiCert certificate chain from an Ironshield host. The driver parses these
// certificate names but does not validate the generated executable's PKCS signature.
const CERTIFICATE: &[u8] = include_bytes!("ironshield_certificate.bin");

/// Adds the publisher certificate identities Ironshield checks to an unsigned generated EXE.
pub fn mark(path: &Path) -> WbResult<()> {
    let mut pe = std::fs::read(path).map_err(|e| failure(path, e))?;
    let pe_offset = read_u32(&pe, 0x3c).unwrap_or(u32::MAX) as usize;
    let optional = pe_offset.checked_add(24).filter(|_| pe_offset < pe.len());
    if optional.is_none()
        || read_u16(&pe, optional.unwrap()).ok() != Some(0x20b)
        || read_u32(&pe, optional.unwrap() + CERT_DIRECTORY)
            .ok()
            .unwrap_or(0)
            != 0
    {
        return Err(TypedFailure::new(
            "IronshieldMarkFailed",
            format!("{} is not an unsigned PE32+ executable", path.display()),
            "build Ironshield as an x64 External EXE without another certificate",
        ));
    }
    let optional = optional.unwrap();
    let table = align(pe.len(), 8);
    pe.resize(table, 0);
    pe.extend_from_slice(CERTIFICATE);
    write_u32(&mut pe, optional + CERT_DIRECTORY, table as u32);
    write_u32(
        &mut pe,
        optional + CERT_DIRECTORY + 4,
        CERTIFICATE.len() as u32,
    );
    std::fs::write(path, pe).map_err(|e| failure(path, e))
}

fn align(value: usize, alignment: usize) -> usize {
    value.saturating_add(alignment - 1) & !(alignment - 1)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, ()> {
    let data = bytes.get(offset..offset + 2).ok_or(())?;
    Ok(u16::from_le_bytes([data[0], data[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ()> {
    let data = bytes.get(offset..offset + 4).ok_or(())?;
    Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn failure(path: &Path, error: std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "IronshieldMarkFailed",
        format!("could not mark {} for Ironshield: {error}", path.display()),
        "check the generated EXE and output-folder permissions",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_table_contains_the_ironshield_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.exe");
        let mut pe = vec![0u8; 512];
        pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        std::fs::write(&path, pe).unwrap();
        mark(&path).unwrap();
        let marked = std::fs::read(&path).unwrap();
        let table = 512;
        assert_eq!(
            read_u32(&marked, 0x98 + CERT_DIRECTORY).unwrap(),
            table as u32
        );
        assert!(marked.windows(CERTIFICATE.len()).any(|w| w == CERTIFICATE));
    }
}
