//! Listing a window's elements with a screenshot asks where the window is for each one.
//! That must not list every window on the desktop each time.

#![cfg(feature = "agent")]

use makingrest_control::{
    Approval, FakeDesktop, FakeWindow, MonitorChoice, Rect, Scope, StopSignal, UiNode,
};
use makingrest_core::desktop::{DesktopSession, DesktopSettings};
use serde_json::json;

/// What a screenshot of a window with `buttons` more buttons says, and how many times
/// it listed the windows.
fn screenshot(buttons: i32, bounds: Rect) -> (String, u32) {
    let mut window = FakeWindow::new(1, "Helper", bounds);
    window.more = (0..buttons)
        .map(|i| UiNode {
            role: "button".into(),
            name: format!("B{i}"),
            bounds: Some(Rect::new(
                bounds.x + 10 + (i % 20) * 20,
                bounds.y + 40 + (i / 20) * 10,
                16,
                8,
            )),
            enabled: true,
            ..UiNode::default()
        })
        .collect();
    let desktop = FakeDesktop::new(vec![window]);
    let probe = desktop.clone();
    let folder = tempfile::tempdir().unwrap();
    let mut session = DesktopSession::new(
        Box::new(desktop),
        DesktopSettings::new(Scope {
            approvals: vec![Approval::Title("helper".into())],
            allow_control: true,
            monitor: MonitorChoice::All,
        }),
        StopSignal::new(),
        folder.path().join("screens"),
        folder.path(),
        true,
    );
    let reply = session.call("screenshot", &json!({}));
    assert!(reply.ok, "{}", reply.content);
    assert_eq!(probe.tree_reads(), 1);
    (reply.content, probe.window_lists())
}

#[test]
fn listing_400_elements_lists_the_windows_at_most_twice() {
    let bounds = Rect::new(100, 100, 500, 400);
    // A screenshot lists the windows to pick one, to check it, and to mask what covers
    // it, before it gets to the elements.
    const BEFORE_LISTING: u32 = 3;
    let (few, lists_for_few) = screenshot(0, bounds);
    let (many, lists_for_many) = screenshot(400, bounds);
    assert!(few.contains("[e3] button \"Done\""), "{few}");
    assert!(many.contains("[e4] button \"B0\" at (18, 44)"), "{many}");
    // The field, the Done button, and 28 of the 400 are listed.
    assert!(many.contains("(372 more not listed."), "{many}");
    assert_eq!(lists_for_many, lists_for_few);
    assert!(lists_for_many <= BEFORE_LISTING + 2, "{lists_for_many}");
}
