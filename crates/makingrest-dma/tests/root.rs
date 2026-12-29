use makingrest_access::MemoryAccess;
use makingrest_control::{Action, CaptureTarget, ControlError, Desktop, MouseButton, Rect};
use makingrest_dma::capture_card::{FakeCaptureSource, probe_capture_card};
use makingrest_dma::memprocfs::MemProcFsConfig;
use makingrest_dma::{
    CaptureCardDesktop, FakeHidSink, HidSink, MemProcFsRoot, SerialHidSink, card_info_from_json,
    launch_unsupported, probe_card_with,
};
use makingrest_perception::Frame;
use std::sync::Arc;

fn write_mount(root: &std::path::Path, pid: u32) {
    let dir = root.join("pid").join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let mut mem = vec![0u8; 0x3000];
    mem[0x1000..0x1004].copy_from_slice(&42u32.to_le_bytes());
    std::fs::write(dir.join("memory.pmem"), mem).unwrap();
    std::fs::write(
        dir.join("maps.txt"),
        "0x1000 0x1000 rw private\n# comment\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("modules.txt"),
        "game.exe \t 0x1000\t\t0x80   C:\\games\\game.exe\n",
    )
    .unwrap();
}

fn config(root: &std::path::Path) -> MemProcFsConfig {
    MemProcFsConfig {
        root: root.to_path_buf(),
        pid: 1234,
        writable: true,
        side: "harness".into(),
        card: "fixture".into(),
    }
}

#[test]
fn a_synthetic_memprocfs_root_reads_writes_and_reports_typed_failures() {
    let dir = tempfile::tempdir().unwrap();
    write_mount(dir.path(), 1234);
    let root = MemProcFsRoot::open(config(dir.path())).unwrap();
    assert_eq!(root.info().kind, "dma");
    assert!(root.info().writable);

    let regions = root.regions().unwrap();
    assert_eq!(regions.len(), 1);
    assert_eq!(regions[0].base, 0x1000);
    assert!(regions[0].contains(0x1000));
    assert!(regions[0].readable());

    let modules = root.modules().unwrap();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].name, "game.exe");
    assert_eq!(modules[0].base, 0x1000);
    assert_eq!(modules[0].path, "C:\\games\\game.exe");

    // Spacing inside a path is kept, and a missing path falls back to the module name.
    std::fs::write(
        dir.path().join("pid/1234/modules.txt"),
        "a.dll\t0x2000  16\t C:\\Program Files\\My  Game\\a.dll  \r\nb.dll 0x3000 0x10\n",
    )
    .unwrap();
    let modules = root.modules().unwrap();
    assert_eq!(modules[0].size, 16);
    assert_eq!(modules[0].path, "C:\\Program Files\\My  Game\\a.dll");
    assert_eq!(modules[1].path, "b.dll");

    let raw = root.read(0x1000, 4).unwrap();
    assert_eq!(u32::from_le_bytes(raw.try_into().unwrap()), 42);
    root.write(0x1000, &99u32.to_le_bytes()).unwrap();
    let raw = root.read(0x1000, 4).unwrap();
    assert_eq!(u32::from_le_bytes(raw.try_into().unwrap()), 99);

    // Out-of-range read is a typed DMA failure, never a panic.
    let err = root.read(0x4000, 4).unwrap_err();
    assert_eq!(err.code, "DmaReadFailed");

    // Missing mount names the side and the setting to fix.
    let missing = config(&dir.path().join("nope"));
    let err = MemProcFsRoot::open(missing).unwrap_err();
    assert_eq!(err.code, "MountUnavailable");
    assert!(err.message.contains("harness"));
    assert!(err.fix.contains("memprocfs_root"));

    // A read-only card reports DmaReadOnly on write.
    let mut ro = config(dir.path());
    ro.writable = false;
    let root = MemProcFsRoot::open(ro).unwrap();
    assert_eq!(
        root.write(0x1000, &[1, 2, 3, 4]).unwrap_err().code,
        "DmaReadOnly"
    );
}

/// Writes the process folder MemProcFS 5.19 serves, with rows as its format strings give them.
/// `header` is its default; `-fileinfoheader 0` turns it off.
fn write_real_mount(root: &std::path::Path, header: bool) -> std::path::PathBuf {
    let dir = root.join("pid").join("1234");
    let table = |name: &str, title: &str, width: usize, rows: &[String]| {
        let mut text = String::new();
        if header {
            text += &format!("{title:<width$}\n{:-<1$}\n", "", title.len());
        }
        for row in rows {
            text += &format!("{row:<width$}\n");
        }
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let page = |i: u32, start: u64, last: u64, flags: &str, text: &str| {
        let pages = (last + 1 - start) >> 12;
        format!(
            "{i:05x}{:7} {pages:8x} {start:016x}-{last:016x} {flags}    {text}",
            1234
        )
    };
    table(
        "memmap/pte.txt",
        "    #    PID    Pages      Range Start-End              FLAGS   Description",
        127,
        &[
            page(0, 0x1000, 0x1fff, "-r--", "My Game.exe"),
            page(1, 0x2000, 0x4fff, "-rw-", "My Game.exe"),
            page(2, 0x7ff6_0000_0000, 0x7ff6_0000_0fff, "-r-x", ""),
            page(3, 0x7ff7_0000_0000, 0x7ff7_0000_0fff, "srw-", ""),
        ],
    );
    let range = |i: u32, start: u64, last: u64, kind: &str, flags: &str, text: &str| {
        let pages = (last + 1 - start) >> 12;
        format!(
            "{i:04x}{:7} {:016x} {pages:8x} {pages:8x} 1 {start:016x}-{last:016x} {kind:5} {flags} {text}",
            1234, 0xffff_8000_1234_5678u64
        )
    };
    table(
        "memmap/vad.txt",
        "   #    PID   Object Address    Pages     Commit      Range Start-End              Type  FLAGS  Description",
        160,
        &[
            range(0, 0x1000, 0x2fff, "Image", "---wxc", r"\Games\My Game.exe"),
            range(1, 0x3000, 0x3fff, "", "p-rw--", ""),
            range(2, 0x7ff6_0000_0000, 0x7ff6_000f_ffff, "File", "--r---", ""),
        ],
    );
    let module = |i: u32, start: u64, last: u64, wow: &str, name: &str| {
        let pages = (last + 1 - start) >> 12;
        format!(
            "{i:04x}{:7} {pages:8x} {start:016x}-{last:016x} {wow:2} {name}",
            1234
        )
    };
    table(
        "modules/modules.txt",
        "   #    PID    Pages      Range Start-End                 Description",
        122,
        &[
            module(0, 0x1000, 0x2fff, "", "My Game.exe"),
            module(1, 0x7ff6_0000_0000, 0x7ff6_0000_0fff, "32", "ntdll.dll"),
        ],
    );
    let exe = dir.join("modules").join("My Game.exe");
    std::fs::create_dir_all(&exe).unwrap();
    std::fs::write(exe.join("fullname.txt"), r"C:\Games\My Game.exe").unwrap();
    let mut memory = vec![0u8; 0x5000];
    memory[0x1000..0x1004].copy_from_slice(&42u32.to_le_bytes());
    std::fs::write(dir.join("memory.vmem"), memory).unwrap();
    dir
}

#[test]
fn the_real_memprocfs_layout_gives_memory_regions_and_modules() {
    for header in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let process = write_real_mount(dir.path(), header);
        // Files of the flat test layout are ignored next to the real ones.
        std::fs::write(process.join("memory.pmem"), [0xEE; 0x5000]).unwrap();
        std::fs::write(process.join("maps.txt"), "0x9000 0x1000 rw private\n").unwrap();
        std::fs::write(process.join("modules.txt"), "wrong.exe 0x9000 0x1000\n").unwrap();
        let root = MemProcFsRoot::open(config(dir.path())).unwrap();

        assert_eq!(root.read(0x1000, 4).unwrap(), 42u32.to_le_bytes());
        root.write(0x1000, &99u32.to_le_bytes()).unwrap();
        assert_eq!(root.read(0x1000, 4).unwrap(), 99u32.to_le_bytes());
        assert_eq!(root.read(0x5000, 4).unwrap_err().code, "DmaReadFailed");

        // The writable pages are split where the image ends, and the kernel's are left out.
        let regions = root.regions().unwrap();
        let regions: Vec<_> = regions
            .iter()
            .map(|r| (r.base, r.size, r.protection.as_str(), r.kind.as_str()))
            .collect();
        assert_eq!(
            regions,
            [
                (0x1000, 0x1000, "r", "image"),
                (0x2000, 0x1000, "rw", "image"),
                (0x3000, 0x1000, "rw", "private"),
                (0x4000, 0x1000, "rw", ""),
                (0x7ff6_0000_0000, 0x1000, "rx", "mapped"),
            ]
        );

        let modules = root.modules().unwrap();
        let modules: Vec<_> = modules
            .iter()
            .map(|m| (m.name.as_str(), m.base, m.size, m.path.as_str()))
            .collect();
        assert_eq!(
            modules,
            [
                ("My Game.exe", 0x1000, 0x2000, r"C:\Games\My Game.exe"),
                ("ntdll.dll", 0x7ff6_0000_0000, 0x1000, "ntdll.dll"),
            ]
        );

        // The flat files do not hide a missing real one.
        std::fs::remove_file(process.join("memmap/pte.txt")).unwrap();
        std::fs::remove_file(process.join("modules/modules.txt")).unwrap();
        assert_eq!(root.regions().unwrap_err().code, "RegionsUnavailable");
        assert_eq!(root.modules().unwrap_err().code, "ModulesUnavailable");
    }
}

#[test]
fn a_minidump_is_copied_whole_or_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let process = write_real_mount(dir.path(), true);
    let root = MemProcFsRoot::open(config(dir.path())).unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let dest = out.join("game.dmp");
    let files = || std::fs::read_dir(&out).unwrap().count();

    assert_eq!(
        root.copy_minidump(&dest).unwrap_err().code,
        "MinidumpMissing"
    );
    let source = process.join("minidump").join("minidump.dmp");
    std::fs::create_dir(source.parent().unwrap()).unwrap();
    for invalid in [&b""[..], b"MDM", b"PMDM and more"] {
        std::fs::write(&source, invalid).unwrap();
        assert_eq!(
            root.copy_minidump(&dest).unwrap_err().code,
            "MinidumpInvalid"
        );
    }
    assert_eq!(files(), 0);

    // More than two chunks, with a different byte at every nearby offset.
    let mut dump: Vec<u8> = (0..2 * 1024 * 1024 + 123u32)
        .map(|i| (i % 251) as u8)
        .collect();
    dump[..4].copy_from_slice(b"MDMP");
    std::fs::write(&source, &dump).unwrap();
    std::fs::write(&dest, "an older dump").unwrap();
    assert_eq!(root.copy_minidump(&dest).unwrap(), dump.len() as u64);
    assert!(std::fs::read(&dest).unwrap() == dump);
    assert_eq!(files(), 1);

    // A destination that cannot be written is a copy failure and leaves nothing behind.
    let missing = out.join("missing").join("game.dmp");
    assert_eq!(
        root.copy_minidump(&missing).unwrap_err().code,
        "MinidumpCopyFailed"
    );
    let folder = dir.path().join("folder");
    std::fs::create_dir_all(folder.join("game.dmp").join("full")).unwrap();
    assert_eq!(
        root.copy_minidump(&folder.join("game.dmp"))
            .unwrap_err()
            .code,
        "MinidumpCopyFailed"
    );
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn a_fake_card_probe_and_missing_card_are_typed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.json");
    std::fs::write(
        &path,
        r#"{"id":"c1","model":"FPGA","firmware":"1","transport":"usb","can_write":true}"#,
    )
    .unwrap();
    let card = probe_card_with(None, Some(&path)).unwrap();
    assert_eq!(card.id, "c1");
    assert!(card.can_write);
    let err = probe_card_with(None, None).unwrap_err();
    assert_eq!(err.code, "CardMissing");
    assert!(err.fix.contains("capture-card"));
    let parsed = card_info_from_json(r#"{"id":"x","model":"m","can_write":false}"#).unwrap();
    assert!(!parsed.can_write);
    assert!(card_info_from_json("nope").is_err());
}

fn nonblack_frame(w: u32, h: u32) -> Frame {
    Frame::solid(w, h, [20, 40, 60, 255])
}

#[test]
fn capture_card_desktop_captures_and_sends_hid_reports() {
    let (hid, events) = FakeHidSink::new();
    let source = FakeCaptureSource::new(vec![nonblack_frame(64, 32)]);
    let calls = source.calls();
    let mut desktop = CaptureCardDesktop::new(Box::new(source), Some(Box::new(hid)), 64, 32)
        .with_card_name("HDMI-1");
    assert_eq!(desktop.backend(), "capture_card");
    let monitors = desktop.monitors().unwrap();
    assert_eq!(monitors.len(), 1);
    assert_eq!(monitors[0].friendly_name, "HDMI-1");
    assert_eq!(monitors[0].bounds, Rect::new(0, 0, 64, 32));
    let windows = desktop.windows().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].id, 1);
    assert_eq!(windows[0].title, "Captured Game");
    assert_eq!(desktop.window_at(10, 10).unwrap(), Some(1));
    assert_eq!(desktop.window_at(100, 100).unwrap(), None);
    assert_eq!(desktop.foreground().unwrap(), Some(1));

    let capture = desktop.capture(&CaptureTarget::Desktop).unwrap();
    assert_eq!(capture.method, "capture_card");
    assert_eq!(capture.area, Rect::new(0, 0, 64, 32));
    assert_eq!(capture.frame.width, 64);
    assert_eq!(*calls.lock().unwrap(), 1);
    let region = desktop
        .capture(&CaptureTarget::Region(Rect::new(0, 0, 8, 8)))
        .unwrap();
    assert_eq!(region.frame.width, 8);
    assert_eq!(*calls.lock().unwrap(), 2);

    desktop
        .perform(&Action::Click {
            x: 5,
            y: 6,
            button: MouseButton::Right,
            count: 2,
        })
        .unwrap();
    desktop
        .perform(&Action::TypeText { text: "hi".into() })
        .unwrap();
    desktop
        .perform(&Action::Key {
            combo: "ctrl+s".into(),
        })
        .unwrap();
    desktop
        .perform(&Action::Drag {
            from_x: 1,
            from_y: 2,
            to_x: 3,
            to_y: 4,
        })
        .unwrap();
    desktop
        .perform(&Action::Scroll {
            x: 7,
            y: 8,
            dx: 0,
            dy: -1,
        })
        .unwrap();
    let events = events.lock().unwrap();
    assert_eq!(
        *events,
        vec![
            "C 5 6 2".to_string(),
            "C 5 6 2".to_string(),
            "T 6869".to_string(),
            "K ctrl+s".to_string(),
            "D 1 2 3 4".to_string(),
            "S 7 8 0 -1".to_string(),
        ]
    );

    // UI tree, OCR, close, and identify are explicitly unsupported; focus is a no-op for
    // the sole synthetic window.
    assert!(matches!(
        desktop.ui_tree(1, Default::default()),
        Err(ControlError::Unsupported(_))
    ));
    assert!(matches!(
        desktop.read_text(&nonblack_frame(64, 32)),
        Err(ControlError::Unsupported(_))
    ));
    desktop.focus(1).unwrap();
    assert!(matches!(desktop.focus(2), Err(ControlError::NotFound(_))));
    assert!(matches!(
        desktop.identify(std::time::Duration::from_millis(10)),
        Err(ControlError::Unsupported(_))
    ));
    assert!(matches!(
        desktop.close_window(1),
        Err(ControlError::Unsupported(_))
    ));
    assert!(!desktop.locked());
}

#[test]
fn capture_card_error_paths_are_typed() {
    // No HID configured: input is unsupported with a fix.
    let source = FakeCaptureSource::new(vec![nonblack_frame(8, 8)]);
    let mut desktop = CaptureCardDesktop::new(Box::new(source), None, 8, 8);
    let err = desktop
        .perform(&Action::Click {
            x: 1,
            y: 1,
            button: MouseButton::Left,
            count: 1,
        })
        .unwrap_err();
    assert!(matches!(err, ControlError::Unsupported(m) if m.contains("hid_port")));

    // A black frame reports the fullscreen-exclusive hint.
    let black = Frame::solid(8, 8, [0, 0, 0, 255]);
    let source = FakeCaptureSource::new(vec![black]);
    let mut desktop = CaptureCardDesktop::new(Box::new(source), None, 8, 8);
    let err = desktop.capture(&CaptureTarget::Desktop).unwrap_err();
    assert!(
        matches!(err, ControlError::Failed(m) if m.contains("CaptureBlackOrExclusive") && m.contains("borderless"))
    );

    // Launch is not possible without an agent.
    let err = launch_unsupported();
    assert_eq!(err.code, "LaunchUnsupported");
    assert!(err.fix.contains("started by hand"));
    let err = probe_capture_card(Some("HDMI-1")).unwrap_err();
    assert_eq!(err.code, "Unsupported");
    let err = probe_capture_card(None).unwrap_err();
    assert_eq!(err.code, "CaptureCardMissing");
}

#[test]
fn serial_hid_sink_writes_the_line_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hid.txt");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    let mut sink = SerialHidSink::from_writer("test-port", Box::new(file));
    sink.click(10, 20, MouseButton::Left).unwrap();
    sink.key("enter").unwrap();
    sink.type_text("ab").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("C 10 20 1"));
    assert!(text.contains("K enter"));
    assert!(text.contains("T 6162"));
    // Missing port is a typed HidDeviceMissing.
    let missing = dir.path().join("no-such-folder").join("port");
    let err = SerialHidSink::open(missing.to_str().unwrap())
        .err()
        .unwrap();
    assert_eq!(err.code, "HidDeviceMissing");
    // Fake sink failure is typed too.
    let mut failing = FakeHidSink::failing();
    assert_eq!(failing.mouse_move(1, 2).unwrap_err().code, "HidWriteFailed");
    let _ = Arc::new(());
}
