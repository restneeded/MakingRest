use makingrest_payload::manifest::{EntryKind, EntrySource, Manifest};
use makingrest_payload::pins::{PinEntry, Pins};
use makingrest_payload::{MANIFEST_SCHEMA, Payload, PayloadError, TREE_DIGEST};
use std::collections::BTreeMap;
use std::path::Path;

fn pin(kind: EntryKind, path: &str, entry: &str, built: bool) -> PinEntry {
    PinEntry {
        version: Some("1.2.3".into()),
        protocol: None,
        kind,
        path: path.into(),
        entry: entry.into(),
        source: Some(EntrySource::Bundle),
        built,
        ..PinEntry::default()
    }
}

/// Builds a temp install root with a staged payload and its manifest.
fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("MakingRest");
    let payload_dir = root.join("payload");
    std::fs::create_dir_all(payload_dir.join("bin")).unwrap();
    std::fs::create_dir_all(payload_dir.join("tools/dnspyex/bin")).unwrap();
    std::fs::write(payload_dir.join("bin/makingrest-wb.exe"), b"MZ fake wb").unwrap();
    std::fs::write(
        payload_dir.join("tools/dnspyex/dnSpy.Console.exe"),
        b"MZ fake dnspy",
    )
    .unwrap();
    std::fs::write(payload_dir.join("tools/dnspyex/bin/dnSpy.dll"), b"dnspy").unwrap();

    let mut entries = BTreeMap::new();
    entries.insert(
        "makingrest-wb".into(),
        pin(
            EntryKind::File,
            "bin/makingrest-wb.exe",
            "bin/makingrest-wb.exe",
            true,
        ),
    );
    entries.insert(
        "dnspyex".into(),
        pin(
            EntryKind::Tree,
            "tools/dnspyex",
            "tools/dnspyex/dnSpy.Console.exe",
            false,
        ),
    );
    let pins = Pins {
        schema: 1,
        payload_revision: Some(3),
        entries,
    };
    let manifest = Manifest::from_pins(&pins, &payload_dir, "1.6.0", false).unwrap();
    assert_eq!(manifest.schema, MANIFEST_SCHEMA);
    assert_eq!(manifest.payload_version, "1.6.0+payload.3");
    manifest.write(&payload_dir.join("manifest.json")).unwrap();
    (dir, root)
}

#[test]
fn every_entry_resolves_from_the_install_root_and_verifies() {
    let (dir, root) = fixture();
    let payload = Payload::open(&root).unwrap();
    assert_eq!(payload.install_root(), root.as_path());
    assert_eq!(payload.manifest().entries.len(), 2);

    let wb = payload.resolve("makingrest-wb").unwrap();
    assert_eq!(wb.version, "1.2.3");
    assert_eq!(wb.path, root.join("payload/bin/makingrest-wb.exe"));

    let dnspyex = payload.resolve("dnspyex").unwrap();
    assert_eq!(
        dnspyex.path,
        root.join("payload/tools/dnspyex/dnSpy.Console.exe")
    );
    assert_eq!(dnspyex.root, root.join("payload/tools/dnspyex"));

    // Opening the payload directory itself works too.
    let by_dir = Payload::open(&root.join("payload")).unwrap();
    assert_eq!(by_dir.install_root(), root.as_path());

    drop(dir);
}

#[test]
fn verification_is_lazy_and_names_the_repair() {
    let (dir, root) = fixture();
    let payload = Payload::open(&root).unwrap();

    // Read the manifest and verify only the wb entry.
    let wb = payload.resolve("makingrest-wb").unwrap();
    assert!(wb.path.exists());

    // Corrupt dnspyex before it has ever been resolved.
    std::fs::write(
        root.join("payload/tools/dnspyex/bin/dnSpy.dll"),
        b"tampered",
    )
    .unwrap();

    // The already verified file is remembered in this process.
    assert!(payload.resolve("makingrest-wb").is_ok());

    let err = payload.resolve("dnspyex").unwrap_err();
    match &err {
        PayloadError::HashMismatch {
            tool,
            expected,
            actual,
            fix,
        } => {
            assert_eq!(tool, "dnspyex");
            assert_eq!(expected.len(), 64);
            assert_eq!(actual.len(), 64);
            assert_ne!(expected, actual);
            assert!(fix.contains("payload verify"));
        }
        other => panic!("expected HashMismatch, got {other:?}"),
    }
    assert_eq!(err.code(), "PayloadHashMismatch");

    // verify() re-hashes even after a success.
    assert!(payload.verify("makingrest-wb").is_ok());
    drop(dir);
}

#[test]
fn changing_a_tree_after_open_is_caught_on_first_resolve() {
    let (dir, root) = fixture();
    let payload = Payload::open(&root).unwrap();
    std::fs::write(root.join("payload/tools/dnspyex/new.txt"), b"added").unwrap();
    let err = payload.resolve("dnspyex").unwrap_err();
    assert!(matches!(err, PayloadError::HashMismatch { .. }));
    drop(dir);
}

#[test]
fn unknown_ids_and_missing_roots_are_typed() {
    let (dir, root) = fixture();
    let payload = Payload::open(&root).unwrap();
    let err = payload.resolve("no-such-tool").unwrap_err();
    assert!(matches!(err, PayloadError::UnknownTool { .. }));
    assert_eq!(err.code(), "UnknownTool");

    let missing = Payload::open(&dir.path().join("nope")).unwrap_err();
    assert!(matches!(missing, PayloadError::NotInstalled { .. }));
    assert_eq!(missing.code(), "PayloadNotInstalled");
    drop(dir);
}

#[test]
fn tree_manifest_records_the_tree_digest_and_bytes() {
    let (dir, root) = fixture();
    let manifest = Manifest::load(&root.join("payload/manifest.json")).unwrap();
    let dnspyex = &manifest.entries["dnspyex"];
    assert_eq!(dnspyex.kind, EntryKind::Tree);
    assert_eq!(dnspyex.sha256, None);
    assert_eq!(dnspyex.digest_alg.as_deref(), Some(TREE_DIGEST));
    assert!(dnspyex.sha256_tree.as_deref().unwrap().len() == 64);
    assert!(dnspyex.bytes > 0);
    let wb = &manifest.entries["makingrest-wb"];
    assert_eq!(wb.kind, EntryKind::File);
    assert!(wb.sha256.is_some());
    assert!(wb.sha256_tree.is_none());
    drop(dir);
}

#[test]
fn a_fetch_entry_resolves_from_the_cache() {
    let (dir, root) = fixture();
    let payload_dir = root.join("payload");
    let cached = payload_dir.join("cache-item.bin");
    std::fs::write(&cached, b"cached bytes").unwrap();

    let mut manifest = Manifest::load(&payload_dir.join("manifest.json")).unwrap();
    let mut entry = manifest.entries["makingrest-wb"].clone();
    let (hash, len) = makingrest_payload::sha256_file(&cached).unwrap();
    entry.kind = EntryKind::File;
    entry.path = "cache-item.bin".into();
    entry.entry = "cache-item.bin".into();
    entry.sha256 = Some(hash);
    entry.bytes = len;
    entry.source = EntrySource::Fetch;
    entry.url = Some("http://127.0.0.1:1/never".into());
    manifest.entries.insert("cached".into(), entry);
    manifest.write(&payload_dir.join("manifest.json")).unwrap();

    let cache = dir.path().join("cache");
    let payload = Payload::open(&root).unwrap().with_cache_root(cache);
    // The cache path is the default cache layout, not the payload directory.
    let err = payload.resolve("cached").unwrap_err();
    assert!(matches!(err, PayloadError::FetchFailed { .. }), "{err:?}");

    // Put the expected bytes into the cache layout, and it resolves without a network.
    let cached_path = payload
        .cache_root()
        .join(&payload.manifest().payload_version)
        .join("cache-item.bin");
    std::fs::create_dir_all(cached_path.parent().unwrap()).unwrap();
    std::fs::write(&cached_path, b"cached bytes").unwrap();
    let resolved = payload.resolve("cached").unwrap();
    assert_eq!(resolved.path, cached_path);
    drop(dir);
}

#[test]
fn missing_staged_file_blocks_manifest_generation_unless_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let mut entries = BTreeMap::new();
    entries.insert(
        "missing".into(),
        pin(EntryKind::File, "bin/missing.exe", "bin/missing.exe", false),
    );
    let pins = Pins {
        schema: 1,
        payload_revision: Some(1),
        entries,
    };
    let err = Manifest::from_pins(&pins, dir.path(), "1.6.0", false).unwrap_err();
    assert!(matches!(err, PayloadError::MissingFile { .. }));
    let manifest = Manifest::from_pins(&pins, dir.path(), "1.6.0", true).unwrap();
    assert!(manifest.entries.is_empty());
    let _ = Path::new("x");
}
