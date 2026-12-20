//! `makingrest-wb verify number`: poll the screen until a number matches twice, and
//! revert through a configured write or key action on failure.

use crate::common;
use clap::{Args, Subcommand};
use makingrest_control::{
    Action, CaptureTarget, ControlError, Desktop, TreeLimits, UiNode, native_desktop,
};
use makingrest_remote::RemoteDesktop;
use makingrest_wbcore::ids::ValueType;
use makingrest_wbcore::{TypedFailure, WbResult};
use serde_json::json;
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
    /// Window title (substring, ignoring case) whose screen shows the number.
    #[arg(long)]
    pub window: String,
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
    let target_window = windows
        .iter()
        .find(|w| {
            w.title
                .to_ascii_lowercase()
                .contains(&args.window.to_ascii_lowercase())
        })
        .cloned()
        .ok_or_else(|| {
            TypedFailure::new(
                "WindowNotFound",
                format!("no visible window title contains `{}`", args.window),
                "list windows with the desktop tools, or fix --window",
            )
        })?;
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

    let start = Instant::now();
    let deadline = start + timeout;
    let mut consecutive = 0u32;
    let mut reads = 0u32;
    let mut observed: Option<(f64, String)> = None;
    let mut last_seen: Option<f64> = None;

    loop {
        reads += 1;
        let found = detect_number(
            desktop.as_mut(),
            target_window.id,
            overlay_window.as_ref().map(|w| w.id),
            &expected,
        );
        match found {
            Some((value, via)) => {
                consecutive += 1;
                observed = Some((value, via.clone()));
                if consecutive >= 2 {
                    let elapsed = start.elapsed().as_millis();
                    common::print_json(&json!({
                        "ok": true,
                        "passed": true,
                        "value": value,
                        "via": via,
                        "reads": reads,
                        "consecutive": consecutive,
                        "elapsed_ms": elapsed,
                    }))?;
                    return Ok(ExitCode::SUCCESS);
                }
            }
            None => {
                consecutive = 0;
                if let Some(n) = last_number_seen(
                    desktop.as_mut(),
                    target_window.id,
                    overlay_window.as_ref().map(|w| w.id),
                ) {
                    last_seen = Some(n);
                }
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let observed_text = observed
        .as_ref()
        .map(|(v, _)| v.to_string())
        .or_else(|| last_seen.map(|v| v.to_string()))
        .unwrap_or_else(|| "no number".into());

    let revert_spec = args.revert.as_deref();
    if let Some(spec) = revert_spec {
        match revert(desktop.as_mut(), &args, spec)? {
            RevertOutcome::Written { value, address } => {
                common::print_json(&json!({
                    "ok": false,
                    "passed": false,
                    "error": {
                        "code": "VerifyFailed",
                        "message": format!("expected {} but observed {}", expected.text, observed_text),
                        "fix": "the value did not reach the expected number; check the cheat and the verification window",
                    },
                    "reverted": true,
                    "revert": {"kind": "write", "address": address, "after_revert": value},
                    "observed": observed_text,
                    "expected": expected.text,
                    "reads": reads,
                    "elapsed_ms": start.elapsed().as_millis(),
                }))?;
                return Ok(ExitCode::FAILURE);
            }
            RevertOutcome::Keyed { combo, after } => {
                common::print_json(&json!({
                    "ok": false,
                    "passed": false,
                    "error": {
                        "code": "VerifyFailed",
                        "message": format!("expected {} but observed {}", expected.text, observed_text),
                        "fix": "the value did not reach the expected number; the configured key revert was sent",
                    },
                    "reverted": true,
                    "revert": {"kind": "key", "combo": combo, "after": after},
                    "observed": observed_text,
                    "expected": expected.text,
                    "reads": reads,
                    "elapsed_ms": start.elapsed().as_millis(),
                }))?;
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Err(TypedFailure::new(
        "VerifyFailed",
        format!(
            "expected {} but observed {} within {:?}",
            expected.text, observed_text, timeout
        ),
        "check the cheat updates the target and the number is visible on the verified window; configure --revert to restore the original value",
    ))
}

enum RevertOutcome {
    Written { value: String, address: String },
    Keyed { combo: String, after: String },
}

fn revert(
    desktop: &mut dyn Desktop,
    args: &VerifyNumberArgs,
    spec: &str,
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
        let pid = common::resolve_pid(args.pid, session.is_some())?;
        let root = common::open_root(&args.root, pid, None)?;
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
            .map_err(desktop_error)?;
        std::thread::sleep(Duration::from_millis(250));
        let after = capture_text(desktop, 0).unwrap_or_default();
        Ok(RevertOutcome::Keyed { combo, after })
    } else {
        Err(TypedFailure::invalid_argument(
            format!("unknown revert `{spec}`"),
            "use --revert write:<addr>=<old> or --revert key:<combo>",
        ))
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
            "approve the window on the game machine (`
makingrest-wb agent approve --window <id>`)",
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

fn detect_number(
    desktop: &mut dyn Desktop,
    window: u64,
    overlay: Option<u64>,
    expected: &Expected,
) -> Option<(f64, String)> {
    // 1. Accessibility tree.
    if let Ok(tree) = desktop.ui_tree(window, TreeLimits::default()) {
        let mut numbers = Vec::new();
        collect_numbers(&tree, &mut numbers);
        if let Some(n) = numbers.into_iter().find(|n| expected.matches(*n)) {
            return Some((n, "ui_tree".into()));
        }
    }
    // 2. OCR on the window capture.
    if let Some(n) = ocr_number(desktop, window, expected) {
        return Some((n, "ocr".into()));
    }
    // 3. The overlay window (ImGui has no UI tree; OCR is the usual fallback).
    if let Some(overlay) = overlay {
        if let Ok(tree) = desktop.ui_tree(overlay, TreeLimits::default()) {
            let mut numbers = Vec::new();
            collect_numbers(&tree, &mut numbers);
            if let Some(n) = numbers.into_iter().find(|n| expected.matches(*n)) {
                return Some((n, "overlay_ui_tree".into()));
            }
        }
        if let Some(n) = ocr_number(desktop, overlay, expected) {
            return Some((n, "overlay_ocr".into()));
        }
    }
    None
}

fn ocr_number(desktop: &mut dyn Desktop, window: u64, expected: &Expected) -> Option<f64> {
    let capture = desktop.capture(&CaptureTarget::Window(window)).ok()?;
    let lines = desktop.read_text(&capture.frame).ok()?;
    for line in lines {
        if let Some(n) = extract_numbers(&line.text)
            .into_iter()
            .find(|n| expected.matches(*n))
        {
            return Some(n);
        }
    }
    None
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

fn last_number_seen(desktop: &mut dyn Desktop, window: u64, overlay: Option<u64>) -> Option<f64> {
    let mut numbers = Vec::new();
    for id in [Some(window), overlay].into_iter().flatten() {
        if let Ok(tree) = desktop.ui_tree(id, TreeLimits::default()) {
            collect_numbers(&tree, &mut numbers);
        }
        if let Ok(capture) = desktop.capture(&CaptureTarget::Window(id))
            && let Ok(lines) = desktop.read_text(&capture.frame)
        {
            for line in lines {
                numbers.extend(extract_numbers(&line.text));
            }
        }
    }
    numbers.into_iter().next_back()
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
