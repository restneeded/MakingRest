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
