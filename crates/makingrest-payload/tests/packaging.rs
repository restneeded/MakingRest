//! What the repository says the release ships. `scripts/test-packaging.ps1` checks the staged
//! files and the built installers.

use makingrest_payload::manifest::EntrySource;
use makingrest_payload::pins::Pins;
use std::path::{Path, PathBuf};

fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

#[test]
fn dnspyex_ships() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let dnspyex = &pins.entries["dnspyex"];
    assert_eq!(dnspyex.entry, "tools/dnspyex/dnSpy.Console.exe");
    assert_eq!(dnspyex.source, Some(EntrySource::Bundle));
}

#[test]
fn zword_ships() {
    let pins = Pins::load(&repo("payload/pins.toml")).unwrap();
    let zword = &pins.entries["zword"];
    assert_eq!(zword.path, "tools/zword");
    assert_eq!(zword.entry, "tools/zword/zword-mcp.exe");
    assert_eq!(zword.source, Some(EntrySource::Bundle));
    // The archive holds one versioned folder, which is not part of the entry path.
    assert_eq!(zword.strip, Some(1));
}
