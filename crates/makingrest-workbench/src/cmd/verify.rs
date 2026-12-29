//! `makingrest-wb verify number`: poll the screen until a number matches twice, and
//! revert through a configured write or key action on failure.

use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::{Args, Subcommand};
use makingrest_control::{
    Action, CaptureTarget, ControlError, Desktop, TreeLimits, UiNode, WindowInfo, native_desktop,
};
use makingrest_remote::RemoteDesktop;
use makingrest_wbcore::ids::ValueType;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::{Value, json};
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct VerifyCmd {
    #[command(subcommand)]
    pub action: VerifyAction,
}

#[derive(Subcommand)]
pub enum VerifyAction {
    /// Verify that a number is shown on the window (UI tree, OCR, or overlay OCR).
    Number(VerifyNumberArgs),
}

#[derive(Args)]
pub struct VerifyNumberArgs {
    /// Window title (substring, ignoring case) whose screen shows the number. It must match
    /// exactly one window.
    #[arg(long, required_unless_present = "window_id")]
    pub window: Option<String>,
    /// Exact window id, for when a title matches more than one window.
    #[arg(long, conflicts_with = "window")]
    pub window_id: Option<u64>,
    /// Optional overlay window title; its UI tree/OCR is used when the game window has no number.
    #[arg(long)]
    pub overlay: Option<String>,
    /// Expected value.
    #[arg(long)]
    pub expect: Option<f64>,
    /// Inclusive range `a..b`.
    #[arg(long)]
    pub range: Option<String>,
    #[arg(long, default_value = "5s")]
    pub timeout: String,
    /// Revert action on mismatch: `write:<addr>=<old>` or `key:<combo>`.
    #[arg(long)]
    pub revert: Option<String>,
    /// Use the paired LAN agent desktop.
    #[arg(long)]
    pub remote: bool,
    /// Value type for a `write:` revert (default u32).
    #[arg(long = "type", default_value = "u32")]
    pub ty: String,
    #[arg(long)]
    pub pid: Option<u32>,
    #[arg(long, default_value = "auto")]
    pub root: String,
    #[arg(long)]
    pub module: Option<String>,
}

pub fn run(cmd: VerifyCmd) -> Result<ExitCode, TypedFailure> {
    match cmd.action {
        VerifyAction::Number(args) => verify_number(args),
    }
}

struct Expected {
    expect: Option<f64>,
    range: Option<(f64, f64)>,
    text: String,
}

impl Expected {
    fn parse(args: &VerifyNumberArgs) -> WbResult<Self> {
        let range = match &args.range {
            Some(r) => {
                let (a, b) = r.split_once("..").ok_or_else(|| {
                    TypedFailure::invalid_argument(
                        format!("range `{r}` is not a..b"),
                        "pass --range 90..100",
                    )
                })?;
                let a: f64 = a.trim().parse().map_err(|_| {
                    TypedFailure::invalid_argument(
                        format!("bad range start `{a}`"),
                        "pass --range 90..100",
                    )
                })?;
                let b: f64 = b.trim().parse().map_err(|_| {
                    TypedFailure::invalid_argument(
                        format!("bad range end `{b}`"),
                        "pass --range 90..100",
                    )
                })?;
                Some((a, b))
            }
            None => None,
        };
        if args.expect.is_none() && range.is_none() {
            return Err(TypedFailure::invalid_argument(
                "no expected value was given",
                "pass --expect <n> or --range <a..b>",
            ));
        }
        let text = match (args.expect, &range) {
            (Some(n), _) => format!("{n}"),
            (None, Some((a, b))) => format!("{a}..{b}"),
            _ => String::new(),
        };
        Ok(Self {
            expect: args.expect,
            range,
            text,
        })
    }

    fn matches(&self, n: f64) -> bool {
        if let Some(e) = self.expect {
            return (n - e).abs() <= 1e-3 * e.abs().max(1.0);
        }
        if let Some((a, b)) = self.range {
            return n >= a && n <= b;
        }
        false
    }

    /// How far `n` is from the expected value, or from the nearest end of the range.
    fn distance(&self, n: f64) -> f64 {
        match (self.expect, self.range) {
            (Some(e), _) => (n - e).abs(),
            (None, Some((a, b))) => (a - n).max(n - b).max(0.0),
            (None, None) => f64::INFINITY,
        }
    }

    /// The `NEAREST_SHOWN` distinct numbers closest to the expected value, closest first.
    /// Equally close numbers keep reading order.
    fn nearest(&self, mut seen: Vec<Candidate>) -> Vec<Candidate> {
        seen.retain(|c| c.value.is_finite());
        seen.sort_by(|a, b| self.distance(a.value).total_cmp(&self.distance(b.value)));
        let mut out: Vec<Candidate> = Vec::new();
        for candidate in seen {
            if out.len() == NEAREST_SHOWN {
                break;
            }
            if !out.iter().any(|c| c.value == candidate.value) {
                out.push(candidate);
            }
        }
        out
    }
}

/// How many near misses a failed check reports.
const NEAREST_SHOWN: usize = 3;

/// A number read off the screen and where it was read.
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    value: f64,
    via: &'static str,
}

/// Picks the window to check: the exact id when one is given, otherwise the only window
/// whose title contains `title`.
fn select_window(
    windows: &[WindowInfo],
    title: Option<&str>,
    id: Option<u64>,
) -> WbResult<WindowInfo> {
    if let Some(id) = id {
        return windows.iter().find(|w| w.id == id).cloned().ok_or_else(|| {
            TypedFailure::new(
                "WindowNotFound",
                format!("no visible window has id {id}"),
                "list windows with the desktop tools, or fix --window-id",
            )
        });
    }
    let title = title.unwrap_or_default();
    let needle = title.to_lowercase();
    let matches: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| w.title.to_lowercase().contains(&needle))
        .collect();
    match matches.as_slice() {
        [] => Err(TypedFailure::new(
            "WindowNotFound",
            format!("no visible window title contains `{title}`"),
            "list windows with the desktop tools, or fix --window",
        )),
        [only] => Ok((*only).clone()),
        many => {
            let list = many
                .iter()
                .map(|w| {
                    format!(
                        "{} `{}` ({}, pid {})",
                        w.id, w.title, w.process_name, w.process_id
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            Err(TypedFailure::new(
                "WindowAmbiguous",
                format!("`{title}` matches {} windows: {list}", many.len()),
                "pass --window-id <id> with one of the listed ids, or a longer --window title",
            ))
        }
    }
}

fn verify_number(args: VerifyNumberArgs) -> Result<ExitCode, TypedFailure> {
    let expected = Expected::parse(&args)?;
    let timeout = common::parse_duration(&args.timeout)
        .map_err(|e| TypedFailure::invalid_argument(e, "use a duration like 5s or 2m"))?;
    let remote = args.remote;
    let mut desktop: Box<dyn Desktop> = if remote {
        Box::new(RemoteDesktop::connect_stored(None)?)
    } else {
        native_desktop().map_err(|e| {
            TypedFailure::new(
                "DesktopUnavailable",
                format!("could not open the desktop: {e}"),
                "run on a Windows desktop session, or pass --remote with a paired agent",
            )
        })?
    };
    let windows = desktop.windows().map_err(desktop_error)?;
    let target_window = select_window(&windows, args.window.as_deref(), args.window_id)?;
    let overlay_window = args.overlay.as_ref().and_then(|title| {
        windows
            .iter()
            .find(|w| {
                w.title
                    .to_ascii_lowercase()
                    .contains(&title.to_ascii_lowercase())
            })
            .cloned()
    });
    if remote
        && args
            .revert
            .as_deref()
            .is_some_and(|r| r.starts_with("key:"))
    {
        // Input needs an approved window on the agent side.
        let approver = RemoteDesktop::connect_stored(None)?;
        approver.approve_window(target_window.id)?;
        if let Some(o) = &overlay_window {
            approver.approve_window(o.id)?;
        }
    }

    let report = check_number(
        desktop.as_mut(),
        &args,
        &expected,
        timeout,
        target_window.id,
        overlay_window.as_ref().map(|w| w.id),
    )?;
    common::print_json(&report)?;
    Ok(if report["passed"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Polls until the number matches twice in a row or the timeout passes, reverts on failure
/// when asked to, and returns the JSON report. A failed check has the same fields whether
/// or not a revert ran.
fn check_number(
    desktop: &mut dyn Desktop,
    args: &VerifyNumberArgs,
    expected: &Expected,
    timeout: Duration,
    window: u64,
    overlay: Option<u64>,
) -> WbResult<Value> {
    let start = Instant::now();
    let deadline = start + timeout;
    let mut consecutive = 0u32;
    let mut reads = 0u32;
    let mut matched = false;
    // Everything seen on the latest read that showed any number.
    let mut seen: Vec<Candidate> = Vec::new();

    loop {
        reads += 1;
        let mut now = Vec::new();
        let found = detect_number(desktop, window, overlay, expected, &mut now);
        if !now.is_empty() {
            seen = now;
        }
        if let Some(Candidate { value, via }) = found {
            matched = true;
            consecutive += 1;
            if consecutive >= 2 {
                return Ok(json!({
                    "ok": true,
                    "passed": true,
                    "value": value,
                    "via": via,
                    "reads": reads,
                    "consecutive": consecutive,
                    "elapsed_ms": start.elapsed().as_millis(),
                }));
            }
        } else {
            consecutive = 0;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let nearest = expected.nearest(seen);
    let numbers = nearest
        .iter()
        .map(|c| c.value.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut message = if matched {
        format!(
            "expected {} but it did not hold for two reads in a row",
            expected.text
        )
    } else {
        format!("expected {} but it was not seen", expected.text)
    };
    message.push_str(&if numbers.is_empty() {
        format!(" within {timeout:?}; no number was visible")
    } else {
        format!(" within {timeout:?}; nearest numbers: {numbers}")
    });

    let (revert, fix) = match args.revert.as_deref() {
        Some(spec) => match revert(desktop, args, spec, window)? {
            RevertOutcome::Written { value, address } => (
                json!({"kind": "write", "address": address, "after_revert": value}),
                "the value did not reach the expected number; check the cheat and the verification window",
            ),
            RevertOutcome::Keyed { combo, after } => (
                json!({"kind": "key", "combo": combo, "after": after}),
                "the value did not reach the expected number; the configured key revert was sent",
            ),
        },
        None => (
            Value::Null,
            "check the cheat updates the target and the number is visible on the verified window; configure --revert to restore the original value",
        ),
    };
    let failure = ErrorEnvelope::from(TypedFailure::new("VerifyFailed", message, fix));
    Ok(failure.with_result(json!({
        "passed": false,
        "reverted": !revert.is_null(),
        "revert": revert,
        "nearest": nearest
            .iter()
            .map(|c| json!({
                "value": c.value,
                "distance": expected.distance(c.value),
                "via": c.via,
            }))
            .collect::<Vec<_>>(),
        "expected": expected.text,
        "reads": reads,
        "elapsed_ms": start.elapsed().as_millis(),
    })))
}

enum RevertOutcome {
    Written { value: String, address: String },
    Keyed { combo: String, after: String },
}

fn revert(
    desktop: &mut dyn Desktop,
    args: &VerifyNumberArgs,
    spec: &str,
    window: u64,
) -> WbResult<RevertOutcome> {
    if let Some(rest) = spec.strip_prefix("write:") {
        let (addr_text, old_value) = rest.split_once('=').ok_or_else(|| {
            TypedFailure::invalid_argument(
                format!("revert `{spec}` must be write:<addr>=<old>"),
                "use --revert write:game.exe+0x10=100",
            )
        })?;
        let ty = args.ty.parse::<ValueType>().map_err(|e| {
            TypedFailure::invalid_argument(e, "pass --type u32/f32/... for the write revert")
        })?;
        let session = common::load_session().ok().flatten();
        let (_, root) = common::open_target(args.pid, session.is_some(), &args.root, None)?;
        let reference = makingrest_wbcore::address::AddressRef::parse_loose(
            addr_text.trim(),
            args.module.as_deref(),
        )
        .map_err(|e| {
            TypedFailure::invalid_argument(
                e,
                "use --revert write:module+0xRVA=old or 0xADDRESS=old",
            )
        })?;
        let va = makingrest_access::roots::resolve_address(root.as_ref(), &reference)?;
        makingrest_access::write_at(root.as_ref(), va, ty, old_value.trim())?;
        let raw = root.read_exact(va, makingrest_access::encode(ty, old_value.trim())?.len())?;
        let decoded = makingrest_access::decode(ty, &raw)?;
        let expected =
            makingrest_access::decode(ty, &makingrest_access::encode(ty, old_value.trim())?)?;
        if decoded.value != expected.value {
            return Err(TypedFailure::new(
                "RevertFailed",
                format!(
                    "wrote {old_value} at 0x{va:x} but read back {}",
                    decoded.display
                ),
                "check the write root is writable and the address is stable",
            ));
        }
        Ok(RevertOutcome::Written {
            value: decoded.display,
            address: format!("0x{va:x}"),
        })
    } else if let Some(combo) = spec.strip_prefix("key:") {
        let combo = combo.trim().to_string();
        desktop
            .perform(&Action::Key {
                combo: combo.clone(),
            })
            .map_err(revert_key_error)?;
        std::thread::sleep(Duration::from_millis(250));
        let after = capture_text(desktop, window).unwrap_or_default();
        Ok(RevertOutcome::Keyed { combo, after })
    } else {
        Err(TypedFailure::invalid_argument(
            format!("unknown revert `{spec}`"),
            "use --revert write:<addr>=<old> or --revert key:<combo>",
        ))
    }
}

/// No answer does not mean the key was not pressed, so a timeout here is not one to retry.
fn revert_key_error(e: ControlError) -> TypedFailure {
    match e {
        ControlError::Timeout(m) => TypedFailure::new(
            "DeliveredUnknown",
            m,
            "check on screen whether the revert key took effect before sending it again",
        ),
        e => desktop_error(e),
    }
}

fn desktop_error(e: ControlError) -> TypedFailure {
    match e {
        ControlError::Unsupported(m) => TypedFailure::new(
            "Unsupported",
            m,
            "use a desktop backend that supports this operation",
        ),
        ControlError::Refused(m) => TypedFailure::new(
            "Refused",
            m,
            "approve the window on the game machine (`makingrest-wb agent approve --window <id>`)",
        ),
        ControlError::Timeout(m) => TypedFailure::new("Timeout", m, "retry the action"),
        ControlError::NotFound(m) => TypedFailure::new("NotFound", m, "check the window title"),
        ControlError::Gone(m) => TypedFailure::new("Gone", m, "relist windows"),
        ControlError::Stopped => {
            TypedFailure::new("Stopped", "the person asked to stop", "start again")
        }
        ControlError::Failed(m) => TypedFailure::new(
            "DesktopFailed",
            m,
            "check the window is visible and the desktop backend can read it",
        ),
    }
}

fn collect_numbers(node: &UiNode, out: &mut Vec<f64>) {
    let mut texts = vec![node.name.clone()];
    if let Some(v) = &node.value {
        texts.push(v.clone());
    }
    if let Some(h) = &node.help {
        texts.push(h.clone());
    }
    for text in texts {
        out.extend(extract_numbers(&text));
    }
    for child in &node.children {
        collect_numbers(child, out);
    }
}

/// Reads the screen once and returns the first number that matches. Every number read on
/// the way is added to `seen`, so a failed check can say what was on screen.
fn detect_number(
    desktop: &mut dyn Desktop,
    window: u64,
    overlay: Option<u64>,
    expected: &Expected,
    seen: &mut Vec<Candidate>,
) -> Option<Candidate> {
    // The accessibility tree first, then OCR. The overlay comes last (ImGui has no UI
    // tree, so OCR is its usual fallback).
    let sources = [
        (Some(window), "ui_tree", "ocr"),
        (overlay, "overlay_ui_tree", "overlay_ocr"),
    ];
    for (id, tree_via, ocr_via) in sources {
        let Some(id) = id else { continue };
        let mut numbers = Vec::new();
        if let Ok(tree) = desktop.ui_tree(id, TreeLimits::default()) {
            collect_numbers(&tree, &mut numbers);
        }
        if let Some(hit) = first_match(numbers, tree_via, expected, seen) {
            return Some(hit);
        }
        let numbers = extract_numbers(&capture_text(desktop, id).unwrap_or_default());
        if let Some(hit) = first_match(numbers, ocr_via, expected, seen) {
            return Some(hit);
        }
    }
    None
}

fn first_match(
    numbers: Vec<f64>,
    via: &'static str,
    expected: &Expected,
    seen: &mut Vec<Candidate>,
) -> Option<Candidate> {
    let from = seen.len();
    seen.extend(numbers.into_iter().map(|value| Candidate { value, via }));
    seen[from..]
        .iter()
        .find(|c| expected.matches(c.value))
        .cloned()
}

fn capture_text(desktop: &mut dyn Desktop, window: u64) -> Option<String> {
    let capture = desktop.capture(&CaptureTarget::Window(window)).ok()?;
    let lines = desktop.read_text(&capture.frame).ok()?;
    Some(
        lines
            .into_iter()
            .map(|l| l.text)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Extracts numeric tokens from text, tolerating signs, decimal separators, and thousands
/// commas. Returns values in reading order.
pub fn extract_numbers(text: &str) -> Vec<f64> {
    let mut out = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        let signed = (c == '-' || c == '+')
            && i + 1 < chars.len()
            && (chars[i + 1].is_ascii_digit()
                || (chars[i + 1] == '.' && i + 2 < chars.len() && chars[i + 2].is_ascii_digit()));
        let dotted = c == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
        let starts = c.is_ascii_digit() || signed || dotted;
        if !starts {
            i += 1;
            continue;
        }
        let mut token = String::new();
        if c == '-' || c == '+' {
            if c == '-' {
                token.push('-');
            }
            i += 1;
        }
        let mut has_dot = false;
        while i < chars.len() {
            let ch = chars[i];
            if ch.is_ascii_digit() {
                token.push(ch);
                i += 1;
            } else if ch == '.' && !has_dot && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()
            {
                has_dot = true;
                token.push(ch);
                i += 1;
            } else if ch == ',' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
                token.push(ch);
                i += 1;
            } else {
                break;
            }
        }
        let normalized = normalize_number(&token);
        if let Ok(v) = normalized.parse::<f64>() {
            out.push(v);
        }
    }
    out
}

fn normalize_number(token: &str) -> String {
    let has_dot = token.contains('.');
    let has_comma = token.contains(',');
    let mut t = token.to_string();
    if has_dot && has_comma {
        t = t.replace(',', "");
    } else if has_comma {
        let parts: Vec<&str> = token.split(',').collect();
        let thousands =
            parts.len() >= 2 && !parts[0].is_empty() && parts[1..].iter().all(|p| p.len() == 3);
        if thousands {
            t = token.replace(',', "");
        } else if parts.len() == 2 {
            t = token.replace(',', ".");
        } else {
            let (head, tail) = token.rsplit_once(',').unwrap();
            t = format!("{}.{}", head.replace(',', ""), tail);
        }
    }
    if t.starts_with('.') {
        t.insert(0, '0');
    } else if let Some(rest) = t.strip_prefix("-.") {
        t = format!("-0.{rest}");
    }
    t.trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use makingrest_control::{FakeDesktop, FakeWindow, Rect, TextLine};

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        args: VerifyNumberArgs,
    }

    fn parse(args: &[&str]) -> Result<VerifyNumberArgs, clap::Error> {
        TestCli::try_parse_from([&["verify"], args].concat()).map(|cli| cli.args)
    }

    /// A window that draws its own text, so its numbers are only readable through OCR.
    fn drawn(id: u64, title: &str, lines: &[&str]) -> FakeWindow {
        let bounds = Rect::new(10, 10, 400, 300);
        let mut window = FakeWindow::new(id, title, bounds);
        window.drawn = lines
            .iter()
            .map(|text| TextLine {
                text: (*text).into(),
                bounds,
            })
            .collect();
        window
    }

    /// One read of window 7, with a window in front of it that shows other numbers.
    fn check(lines: &[&str], args: &[&str]) -> (Value, FakeDesktop) {
        let mut desktop = FakeDesktop::new(vec![
            drawn(3, "Decoy", &["decoy 101"]),
            drawn(7, "Game", lines),
        ]);
        let args = parse(&[&["--window-id", "7"], args].concat()).unwrap();
        let expected = Expected::parse(&args).unwrap();
        let report = check_number(&mut desktop, &args, &expected, Duration::ZERO, 7, None).unwrap();
        (report, desktop)
    }

    fn values(report: &Value) -> Vec<f64> {
        report["nearest"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["value"].as_f64().unwrap())
            .collect()
    }

    #[test]
    fn a_failed_check_reports_the_three_nearest_numbers() {
        let lines = ["ammo 500 hp 98", "gold 110 hp 98", "level 95", "fps 7"];
        let (report, _) = check(&lines, &["--expect", "100"]);
        assert_eq!(values(&report), [98.0, 95.0, 110.0], "{report}");
        assert_eq!(report["nearest"][0]["distance"], 2.0);
        assert_eq!(report["nearest"][0]["via"], "ocr");
        let message = report["message"].as_str().unwrap();
        assert!(
            message.ends_with("nearest numbers: 98, 95, 110"),
            "{message}"
        );

        let (report, _) = check(&["80 130 94 300"], &["--range", "100..120"]);
        assert_eq!(values(&report), [94.0, 130.0, 80.0], "{report}");

        let (report, _) = check(&["loading"], &["--expect", "100"]);
        assert_eq!(report["nearest"], json!([]));
        let message = report["message"].as_str().unwrap();
        assert!(message.ends_with("no number was visible"), "{message}");
    }

    #[test]
    fn a_number_seen_once_is_not_reported_as_missing() {
        let (report, _) = check(&["hp 100"], &["--expect", "100"]);
        assert_eq!(report["passed"], false);
        let message = report["message"].as_str().unwrap();
        assert!(message.contains("did not hold for two reads"), "{message}");
    }

    #[test]
    fn two_matching_reads_pass() {
        let mut desktop = FakeDesktop::new(vec![drawn(7, "Game", &["hp 100"])]);
        let args = parse(&["--window", "game", "--expect", "100"]).unwrap();
        let expected = Expected::parse(&args).unwrap();
        let timeout = Duration::from_secs(5);
        let report = check_number(&mut desktop, &args, &expected, timeout, 7, None).unwrap();
        assert_eq!(report["passed"], true, "{report}");
        assert_eq!(report["reads"], 2);
        assert_eq!(report["via"], "ocr");
    }

    #[test]
    fn a_failed_check_has_one_envelope_with_and_without_a_revert() {
        let (plain, _) = check(&["hp 98"], &["--expect", "100"]);
        let (reverted, _) = check(&["hp 98"], &["--expect", "100", "--revert", "key:f5"]);
        let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(&plain), keys(&reverted));
        for report in [&plain, &reverted] {
            crate::envelope_check::assert_failed_result(report);
            assert_eq!(report["passed"], false);
            assert_eq!(report["code"], "VerifyFailed");
            assert_eq!(report["retryable"], false);
        }
        assert_eq!(plain["reverted"], false);
        assert!(plain["revert"].is_null());
        assert_eq!(reverted["reverted"], true);
    }

    #[test]
    fn desktop_failures_are_envelopes_and_an_unanswered_revert_key_is_not_retryable() {
        let envelope = |failure| json!(ErrorEnvelope::from(failure));
        for error in [
            ControlError::Unsupported("m".into()),
            ControlError::Refused("m".into()),
            ControlError::Timeout("m".into()),
            ControlError::NotFound("m".into()),
            ControlError::Gone("m".into()),
            ControlError::Stopped,
            ControlError::Failed("m".into()),
        ] {
            let retryable = matches!(error, ControlError::Timeout(_));
            let value = envelope(desktop_error(error));
            crate::envelope_check::assert_error(&value);
            assert_eq!(value["retryable"], retryable, "{value}");
        }
        let value = envelope(revert_key_error(ControlError::Timeout("m".into())));
        crate::envelope_check::assert_error(&value);
        assert_eq!(value["code"], "DeliveredUnknown");
        assert_eq!(value["retryable"], false);
    }

    #[test]
    fn a_key_revert_captures_the_target_window_afterwards() {
        let (report, desktop) = check(&["hp 98"], &["--expect", "100", "--revert", "key:f5"]);
        assert_eq!(
            report["revert"],
            json!({"kind": "key", "combo": "f5", "after": "hp 98"})
        );
        assert_eq!(desktop.actions(), [Action::Key { combo: "f5".into() }]);
    }

    /// A write revert opens the target through the provider the session selected. The session
    /// and bridge come from the environment, so each revert runs in a copy of this program.
    #[cfg(windows)]
    mod write_revert {
        use super::*;
        use makingrest_wbcore::provider::BRIDGE_ENV;
        use makingrest_wbcore::{Mode, ProcessInfo, ProviderId, WorkbenchSession};
        use std::path::PathBuf;
        use std::process::Command;
        use std::sync::atomic::{AtomicU32, Ordering};

        const ARGS_ENV: &str = "MAKINGREST_TEST_REVERT_ARGS";
        /// How a report shows the value read back after a revert to 7.
        const REVERTED: &str = "7 (0x00000007)";

        struct Env {
            dir: tempfile::TempDir,
            bridge: Option<String>,
            /// Lies in this process, which a process handle can write.
            marker: Box<AtomicU32>,
        }

        impl Env {
            /// A session on this process. The fake bridge serves 64 bytes at 0x1000 and
            /// writes each request it gets to `requests`.
            fn new(mode: Option<&str>, selected: Option<ProviderId>) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let requests = dir.path().join("requests");
                std::fs::write(&requests, "").unwrap();
                let bridge = mode.map(|mode| {
                    let exe = std::env::current_exe().unwrap();
                    // Cargo versions differ in how deep below the profile folder tests lie.
                    let fake: PathBuf = exe
                        .ancestors()
                        .skip(1)
                        .map(|dir| dir.join("makingrest-target-fixture.exe"))
                        .find(|path| path.is_file())
                        .expect("build the workspace first");
                    json!({
                        "executable": fake,
                        "args": ["bridge", mode, requests],
                        "timeout_ms": 20_000,
                    })
                    .to_string()
                });
                let pid = std::process::id();
                let mut session = WorkbenchSession::new(Mode::External);
                session.process = Some(ProcessInfo {
                    pid,
                    name: String::new(),
                    start_time: makingrest_target::PinnedProcess::open(pid)
                        .unwrap()
                        .start_time(),
                    arch: None,
                });
                if let Some(provider) = selected {
                    session.select_provider(provider).unwrap();
                }
                session.save(&dir.path().join("session.json")).unwrap();
                Self {
                    dir,
                    bridge,
                    marker: Box::new(AtomicU32::new(5)),
                }
            }

            fn requests(&self) -> String {
                std::fs::read_to_string(self.dir.path().join("requests")).unwrap()
            }

            fn marker_address(&self) -> String {
                format!("0x{:x}", self.marker.as_ptr() as usize)
            }

            fn marker(&self) -> u32 {
                self.marker.load(Ordering::SeqCst)
            }

            /// Fails a check that reverts `address` to 7, and returns its report or error.
            fn revert(&self, address: &str, root: &str) -> Value {
                let args = json!([
                    "--expect",
                    "100",
                    "--revert",
                    format!("write:{address}=7"),
                    "--root",
                    root,
                ]);
                let mut command = Command::new(std::env::current_exe().unwrap());
                command
                    .args(["--ignored", "--exact"])
                    .arg("cmd::verify::tests::write_revert::reverts_as_the_environment_says")
                    .env(ARGS_ENV, args.to_string())
                    .env("MAKINGREST_WORKBENCH_DIR", self.dir.path())
                    .env("MAKINGREST_DMA_ROOT", self.dir.path().join("mount"))
                    .env_remove(BRIDGE_ENV);
                if let Some(bridge) = &self.bridge {
                    command.env(BRIDGE_ENV, bridge);
                }
                let out = command.output().unwrap();
                assert!(out.status.success(), "{out:?}");
                let report = std::fs::read_to_string(self.dir.path().join("report")).unwrap();
                serde_json::from_str(&report).unwrap()
            }
        }

        #[test]
        #[ignore = "the other tests here run it with an environment"]
        fn reverts_as_the_environment_says() {
            let args: Vec<String> =
                serde_json::from_str(&std::env::var(ARGS_ENV).unwrap()).unwrap();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let args = parse(&[&["--window-id", "7"], args.as_slice()].concat()).unwrap();
            let expected = Expected::parse(&args).unwrap();
            let mut desktop = FakeDesktop::new(vec![drawn(7, "Game", &["hp 98"])]);
            let report = check_number(&mut desktop, &args, &expected, Duration::ZERO, 7, None)
                .unwrap_or_else(|e| json!(ErrorEnvelope::from(e)));
            std::fs::write(common::workbench_dir().join("report"), report.to_string()).unwrap();
        }

        #[test]
        fn uses_the_selected_bridge() {
            for root in ["auto", "process"] {
                let env = Env::new(Some("ok"), Some(ProviderId::ConfiguredBridge));
                let report = env.revert("0x1000", root);
                assert_eq!(report["reverted"], true, "{report}");
                assert_eq!(report["revert"]["after_revert"], REVERTED, "{report}");
                let requests = env.requests();
                let (_, after) = requests.split_once("write").expect(&requests);
                assert!(after.contains("read"), "{requests}");
            }
        }

        #[test]
        fn without_a_selection_uses_the_process() {
            let env = Env::new(Some("ok"), None);
            let report = env.revert(&env.marker_address(), "auto");
            assert_eq!(report["revert"]["after_revert"], REVERTED, "{report}");
            assert_eq!(env.marker(), 7);
            assert_eq!(env.requests(), "");
        }

        #[test]
        fn never_uses_the_process_after_the_bridge_fails() {
            for (mode, code) in [
                (Some("refuse"), Some("BridgeFailed")),
                (None, Some("BridgeNotConfigured")),
                (Some("read-only"), None),
                (Some("service-only"), None),
                (Some("exit-read"), None),
            ] {
                let env = Env::new(mode, Some(ProviderId::ConfiguredBridge));
                let error = env.revert(&env.marker_address(), "auto");
                crate::envelope_check::assert_error(&error);
                assert_ne!(error["code"], "VerifyFailed", "{mode:?}: {error}");
                if let Some(code) = code {
                    assert_eq!(error["code"], code, "{error}");
                    assert!(error["attempts"].is_array(), "{error}");
                }
                assert_eq!(env.marker(), 5, "{mode:?}");
            }
        }

        #[test]
        fn explicit_dma_ignores_the_selection() {
            let env = Env::new(Some("ok"), Some(ProviderId::ConfiguredBridge));
            // A stand-in for a MemProcFS mount.
            let pid = std::process::id().to_string();
            let process = env.dir.path().join("mount").join("pid").join(pid);
            std::fs::create_dir_all(&process).unwrap();
            let memory = process.join("memory.pmem");
            std::fs::write(&memory, vec![0xAB; 0x2000]).unwrap();
            let report = env.revert("0x1000", "dma");
            assert_eq!(report["revert"]["after_revert"], REVERTED, "{report}");
            assert_eq!(
                std::fs::read(&memory).unwrap()[0x1000..0x1004],
                [7, 0, 0, 0]
            );
            assert_eq!(env.requests(), "");
        }

        /// The session's pid is one no local process has, and the bridge would serve the write.
        #[test]
        fn a_dma_session_reverts_through_dma() {
            const REMOTE_PID: u32 = 0xdead_beef;
            let env = Env::new(Some("ok"), Some(ProviderId::ConfiguredBridge));
            let path = env.dir.path().join("session.json");
            let mut session = WorkbenchSession::load(&path).unwrap().unwrap();
            session.mode = makingrest_wbcore::Mode::Dma;
            session.process.as_mut().unwrap().pid = REMOTE_PID;
            session.save(&path).unwrap();

            let processes = env.dir.path().join("mount").join("pid");
            std::fs::create_dir_all(&processes).unwrap();
            let error = env.revert("0x1000", "auto");
            assert_eq!(error["code"], "ProcessNotFound", "{error}");

            let process = processes.join(REMOTE_PID.to_string());
            std::fs::create_dir_all(&process).unwrap();
            let memory = process.join("memory.pmem");
            std::fs::write(&memory, vec![0xAB; 0x2000]).unwrap();
            let report = env.revert("0x1000", "auto");
            assert_eq!(report["revert"]["after_revert"], REVERTED, "{report}");
            assert_eq!(
                std::fs::read(&memory).unwrap()[0x1000..0x1004],
                [7, 0, 0, 0]
            );

            session.process = None;
            session.save(&path).unwrap();
            let error = env.revert("0x1000", "auto");
            assert_eq!(error["code"], "SessionNoProcess", "{error}");
            assert_eq!(env.requests(), "");
        }
    }

    #[test]
    fn a_window_is_picked_by_exact_id_or_by_a_title_only_it_has() {
        let windows = FakeDesktop::new(vec![
            drawn(12, "Game Launcher", &[]),
            drawn(1, "GAME", &[]),
            drawn(2, "Notes", &[]),
        ])
        .windows()
        .unwrap();
        assert_eq!(select_window(&windows, None, Some(1)).unwrap().id, 1);
        assert_eq!(select_window(&windows, Some("note"), None).unwrap().id, 2);

        let error = select_window(&windows, Some("game"), None).unwrap_err();
        assert_eq!(error.code, "WindowAmbiguous");
        assert!(error.message.contains("matches 2 windows"), "{error}");
        assert!(
            error
                .message
                .contains("12 `Game Launcher` (fake.exe, pid 1012)"),
            "{error}"
        );
        assert!(
            error.message.contains("1 `GAME` (fake.exe, pid 1001)"),
            "{error}"
        );
        assert!(!error.message.contains("Notes"), "{error}");
        assert!(error.fix.contains("--window-id"), "{error}");

        for (title, id) in [(Some("absent"), None), (None, Some(99))] {
            let error = select_window(&windows, title, id).unwrap_err();
            assert_eq!(error.code, "WindowNotFound");
        }
    }

    #[test]
    fn exactly_one_window_selector_is_required() {
        assert_eq!(parse(&["--window-id", "7"]).unwrap().window_id, Some(7));
        assert_eq!(
            parse(&["--window", "Game"]).unwrap().window.as_deref(),
            Some("Game")
        );
        assert!(parse(&["--expect", "1"]).is_err());
        assert!(parse(&["--window", "Game", "--window-id", "7"]).is_err());
    }

    #[test]
    fn numbers_are_extracted_from_ui_text() {
        assert_eq!(extract_numbers("Health: 100 / 100"), vec![100.0, 100.0]);
        assert_eq!(extract_numbers("speed -12.5 m/s"), vec![-12.5]);
        assert_eq!(extract_numbers("gold 1,234"), vec![1234.0]);
        assert_eq!(extract_numbers("ratio 0,75"), vec![0.75]);
        assert_eq!(extract_numbers("no digits here"), Vec::<f64>::new());
        assert_eq!(extract_numbers("v1.2.3"), vec![1.2, 0.3]);
    }

    #[test]
    fn expected_matches_with_tolerance_and_range() {
        let e = Expected {
            expect: Some(100.0),
            range: None,
            text: "100".into(),
        };
        assert!(e.matches(100.0));
        assert!(e.matches(100.04));
        assert!(!e.matches(101.0));
        let r = Expected {
            expect: None,
            range: Some((90.0, 100.0)),
            text: "90..100".into(),
        };
        assert!(r.matches(90.0));
        assert!(r.matches(100.0));
        assert!(!r.matches(89.9));
    }
}
