//! "Ready to use" checks for Settings. Each probe is independent and returns the same
//! item shape, so one missing tool never hides the state of the rest.

use crate::backend;
use makingrest_core::paths;
use makingrest_payload::Payload;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessState {
    Ready,
    Missing,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessItem {
    pub id: String,
    pub title: String,
    pub state: ReadinessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Optional hardware checks (the DMA card and paired agent) are reported but do not
    /// hold back the overall "everything is installed" result.
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessReport {
    pub ready: bool,
    pub summary: String,
    pub checked_at_ms: u64,
    pub items: Vec<ReadinessItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeOutcome {
    state: ReadinessState,
    version: Option<String>,
    detail: String,
    fix: Option<String>,
    action: Option<String>,
}

impl ProbeOutcome {
    fn ready(detail: impl Into<String>, version: Option<String>) -> Self {
        Self {
            state: ReadinessState::Ready,
            version,
            detail: detail.into(),
            fix: None,
            action: None,
        }
    }

    fn missing(detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            state: ReadinessState::Missing,
            version: None,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn stale(detail: impl Into<String>, fix: impl Into<String>, version: Option<String>) -> Self {
        Self {
            state: ReadinessState::Stale,
            version,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn unavailable(detail: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            state: ReadinessState::Unavailable,
            version: None,
            detail: detail.into(),
            fix: Some(fix.into()),
            action: Some("recheck".into()),
        }
    }

    fn with_action(mut self, action: &str) -> Self {
        self.action = Some(action.into());
        self
    }
}

trait ProbeRunner {
    fn cli(&self) -> ProbeOutcome;
    fn payload(&self) -> ProbeOutcome;
    fn workbench(&self) -> ProbeOutcome;
    fn analysis(&self) -> ProbeOutcome;
    fn cheat_engine(&self) -> ProbeOutcome;
    fn dma(&self) -> ProbeOutcome;
    fn target(&self) -> ProbeOutcome;
    fn agent(&self) -> ProbeOutcome;
    fn menu_templates(&self) -> ProbeOutcome;
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn compose(runner: &dyn ProbeRunner) -> ReadinessReport {
    let checks: [(&str, &str, bool, ProbeOutcome); 9] = [
        ("cli", "MakingRest CLI", true, runner.cli()),
        ("payload", "Bundled tools", true, runner.payload()),
        ("workbench", "Workbench helper", true, runner.workbench()),
        (
            "analysis",
            "Binary analysis (Ghidra)",
            true,
            runner.analysis(),
        ),
        (
            "cheat_engine",
            "Cheat Engine bridge",
            true,
            runner.cheat_engine(),
        ),
        ("dma_card", "DMA card", false, runner.dma()),
        (
            "target",
            "Screen, capture and admin probes",
            true,
            runner.target(),
        ),
        ("agent", "DMA helper pairing", false, runner.agent()),
        (
            "menu_templates",
            "Menu templates",
            true,
            runner.menu_templates(),
        ),
    ];
    let items: Vec<ReadinessItem> = checks
        .into_iter()
        .map(|(id, title, required, outcome)| ReadinessItem {
            id: id.into(),
            title: title.into(),
            state: outcome.state,
            version: outcome.version,
            detail: outcome.detail,
            fix: if outcome.state == ReadinessState::Ready {
                None
            } else {
                Some(outcome.fix.unwrap_or_else(|| "Check again.".into()))
            },
            action: if outcome.state == ReadinessState::Ready {
                None
            } else {
                Some(outcome.action.unwrap_or_else(|| "recheck".into()))
            },
            required,
        })
        .collect();
    let ready_count = items
        .iter()
        .filter(|item| item.state == ReadinessState::Ready)
        .count();
    let blocking: Vec<&ReadinessItem> = items
        .iter()
        .filter(|item| item.required && item.state != ReadinessState::Ready)
        .collect();
    let ready = blocking.is_empty();
    let summary = if ready {
        format!("{ready_count} of {} checks ready", items.len())
    } else {
        format!(
            "{} check{} {} attention \u{00b7} {ready_count} of {} ready",
            blocking.len(),
            if blocking.len() == 1 { "" } else { "s" },
            if blocking.len() == 1 { "needs" } else { "need" },
            items.len()
        )
    };
    ReadinessReport {
        ready,
        summary,
        checked_at_ms: now_ms(),
        items,
    }
}

/// Runs every probe against the live install and state folder.
pub fn report(state_dir: &Path) -> ReadinessReport {
    compose(&SystemProbes {
        state_dir: state_dir.to_path_buf(),
    })
}

/// Runs one short workbench helper command and returns the JSON it prints. A command that
/// fails with a report of its own still returns that report.
pub fn run_helper(state_dir: &Path, args: &[&str]) -> Result<Value, String> {
    SystemProbes {
        state_dir: state_dir.to_path_buf(),
    }
    .run_helper(args)
}

struct SystemProbes {
    state_dir: PathBuf,
}

impl SystemProbes {
    fn helper(&self) -> Option<(PathBuf, String)> {
        if let Ok(payload) = Payload::discover()
            && let Ok(resolved) = payload.resolve("makingrest-wb")
        {
            return Some((resolved.path, resolved.version));
        }
        let name = format!("makingrest-wb{}", std::env::consts::EXE_SUFFIX);
        let mut candidates = Vec::new();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            candidates.push(dir.join(&name));
            candidates.push(dir.join("bin").join(&name));
        }
        if let Some(cli) = backend::find_cli()
            && let Some(dir) = cli.parent()
        {
            candidates.push(dir.join(&name));
        }
        candidates
            .into_iter()
            .find(|candidate| candidate.is_file())
            .map(|path| (path, env!("CARGO_PKG_VERSION").to_string()))
    }

    fn run_helper(&self, args: &[&str]) -> Result<Value, String> {
        let (helper, _) = self.helper().ok_or_else(|| {
            "makingrest-wb was not found in the payload or beside the CLI".to_string()
        })?;
        let output = backend::cli_command(&helper)
            .args(args)
            .env(paths::HOME_ENV, &self.state_dir)
            .output()
            .map_err(|e| format!("could not start {}: {e}", helper.display()))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if stdout.trim_start().starts_with('{') {
            return serde_json::from_str(&stdout)
                .map_err(|e| format!("could not read helper output: {e}"));
        }
        if output.status.success() {
            return serde_json::from_str(&stdout)
                .map_err(|e| format!("could not read helper output: {e}"));
        }
        let message = if stderr.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        Err(message.trim().to_string())
    }

    fn helper_failure(&self, what: &str, error: &str) -> ProbeOutcome {
        ProbeOutcome::missing(
            format!("{what} could not run: {error}"),
            "reinstall MakingRest so the payload and makingrest-wb are present",
        )
    }
}

impl ProbeRunner for SystemProbes {
    fn cli(&self) -> ProbeOutcome {
        match backend::find_cli() {
            Some(path) => ProbeOutcome::ready(
                path.display().to_string(),
                Some(env!("CARGO_PKG_VERSION").into()),
            ),
            None => ProbeOutcome::missing(
                "the makingrest command line program was not found",
                "install MakingRest, or set MAKINGREST_CLI to the makingrest executable",
            ),
        }
    }

    fn payload(&self) -> ProbeOutcome {
        let payload = match Payload::discover() {
            Ok(payload) => payload,
            Err(e) => {
                let fix = e.fix();
                let outcome = if e.code().contains("Schema") {
                    ProbeOutcome::stale(e.to_string(), fix, None)
                } else {
                    ProbeOutcome::missing(e.to_string(), fix)
                };
                return outcome.with_action("recheck");
            }
        };
        let version = payload.manifest().payload_version.clone();
        let results = payload.verify_all();
        let total = results.len();
        let failures: Vec<(String, String, String)> = results
            .into_iter()
            .filter_map(|(id, result)| {
                result
                    .err()
                    .map(|e| (id, e.to_string(), e.fix().to_string()))
            })
            .collect();
        if failures.is_empty() {
            return ProbeOutcome::ready(format!("{total} bundled tools verified"), Some(version));
        }
        let detail = format!(
            "{} of {total} bundled tools failed: {}",
            failures.len(),
            failures
                .iter()
                .take(3)
                .map(|(id, error, _)| format!("{id}: {error}"))
                .collect::<Vec<_>>()
                .join("; ")
        );
        ProbeOutcome::missing(detail, failures[0].2.clone())
    }

    fn workbench(&self) -> ProbeOutcome {
        match self.helper() {
            Some((path, version)) => ProbeOutcome::ready(path.display().to_string(), Some(version)),
            None => ProbeOutcome::missing(
                "makingrest-wb was not found in the payload or beside the CLI",
                "reinstall MakingRest so payload\\bin\\makingrest-wb.exe is present",
            ),
        }
    }

    fn analysis(&self) -> ProbeOutcome {
        let payload = match Payload::discover() {
            Ok(payload) => payload,
            Err(e) => return ProbeOutcome::missing(e.to_string(), e.fix()),
        };
        let ghidra = match payload.resolve("ghidra") {
            Ok(resolved) => resolved,
            Err(e) => {
                return ProbeOutcome::missing(
                    format!("Ghidra headless is not available: {e}"),
                    e.fix(),
                );
            }
        };
        let jdk = match payload.resolve("jdk") {
            Ok(resolved) => resolved,
            Err(e) => {
                return ProbeOutcome::missing(
                    format!("the JDK Ghidra runs on is not available: {e}"),
                    e.fix(),
                );
            }
        };
        let extras: Vec<String> = ["dnspyex", "x64dbg", "detect-it-easy"]
            .iter()
            .filter_map(|id| {
                payload
                    .resolve(id)
                    .ok()
                    .map(|resolved| format!("{} {}", resolved.id, resolved.version))
            })
            .collect();
        let detail = if extras.is_empty() {
            format!(
                "Ghidra {} \u{00b7} JDK {} \u{00b7} local PE and crash tools ready",
                ghidra.version, jdk.version
            )
        } else {
            format!(
                "Ghidra {} \u{00b7} JDK {} \u{00b7} {}",
                ghidra.version,
                jdk.version,
                extras.join(" \u{00b7} ")
            )
        };
        ProbeOutcome::ready(detail, Some(ghidra.version))
    }

    fn cheat_engine(&self) -> ProbeOutcome {
        let payload = match Payload::discover() {
            Ok(payload) => payload,
            Err(e) => return ProbeOutcome::missing(e.to_string(), e.fix()),
        };
        let engine = match payload.resolve("cheat-engine") {
            Ok(resolved) => resolved,
            Err(e) => {
                return ProbeOutcome::missing(e.to_string(), e.fix());
            }
        };
        if let Err(e) = payload.resolve("cheat-engine-driver") {
            return ProbeOutcome::missing(e.to_string(), e.fix());
        }
        if self.helper().is_none() {
            return ProbeOutcome::missing(
                "makingrest-wb is needed to drive the Cheat Engine bridge",
                "reinstall MakingRest so payload\\bin\\makingrest-wb.exe is present",
            );
        }
        let detail = match self.run_helper(&["ce", "status"]) {
            Ok(value) if value["ok"].as_bool() == Some(true) => format!(
                "Cheat Engine {} installed \u{00b7} bridge responding",
                engine.version
            ),
            Ok(_) | Err(_) => format!(
                "Cheat Engine {} installed \u{00b7} bridge idle, starts on demand",
                engine.version
            ),
        };
        ProbeOutcome::ready(detail, Some(engine.version))
    }

    fn dma(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["dma", "probe", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("DMA card probe", &e),
        };
        if value["state"].as_str() == Some("ok") {
            let card = &value["card"];
            let label = card["model"]
                .as_str()
                .or_else(|| card["id"].as_str())
                .unwrap_or("DMA card");
            return ProbeOutcome::ready(format!("DMA card detected: {label}"), None);
        }
        let failure = &value["failure"];
        let detail = failure["message"]
            .as_str()
            .unwrap_or("no DMA card was detected");
        let fix = failure["fix"]
            .as_str()
            .unwrap_or("connect the DMA card and its FPGA, then check again");
        ProbeOutcome::unavailable(detail, fix)
    }

    fn target(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["target", "probe", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("target probe", &e),
        };
        let state = |key: &str| {
            value[key]["state"]
                .as_str()
                .unwrap_or("unavailable")
                .to_string()
        };
        let capture_state = state("capture");
        let admin_state = state("admin");
        if capture_state == "ok" && admin_state == "ok" {
            let devices = value["capture"]["value"]
                .as_array()
                .map(Vec::len)
                .unwrap_or(0);
            let elevated = value["admin"]["value"]["elevated"]
                .as_bool()
                .unwrap_or(false);
            return ProbeOutcome::ready(
                format!(
                    "{devices} capture device{} \u{00b7} {} \u{00b7} OCR ready",
                    if devices == 1 { "" } else { "s" },
                    if elevated {
                        "elevated"
                    } else {
                        "standard user"
                    }
                ),
                None,
            );
        }
        let failing = if capture_state != "ok" {
            &value["capture"]["failure"]
        } else {
            &value["admin"]["failure"]
        };
        let detail = failing["message"]
            .as_str()
            .unwrap_or("screen capture or admin probes are unavailable");
        let fix = failing["fix"]
            .as_str()
            .unwrap_or("run the app in an interactive desktop session and check again");
        ProbeOutcome::unavailable(detail, fix)
    }

    fn agent(&self) -> ProbeOutcome {
        let value = match self.run_helper(&["agent", "status", "--json"]) {
            Ok(value) => value,
            Err(e) => return self.helper_failure("DMA helper status", &e),
        };
        let paired = value["paired"].as_bool().unwrap_or(false);
        let reachable = value["reachable"].as_bool().unwrap_or(false);
        if paired && reachable {
            let status = &value["status"];
            let version = status["agent_version"]
                .as_str()
                .or_else(|| value["agent_version"].as_str())
                .map(str::to_string);
            let endpoint = value["endpoint"].as_str().unwrap_or("?");
            let device = value["device_id"].as_str().unwrap_or("?");
            return ProbeOutcome::ready(
                format!("DMA helper {endpoint} reachable \u{00b7} device {device}"),
                version,
            );
        }
        let failure = &value["failure"];
        let detail = failure["message"].as_str().unwrap_or(if paired {
            "the paired DMA helper is unreachable"
        } else {
            "no DMA helper is paired yet"
        });
        let fix = failure["fix"]
            .as_str()
            .unwrap_or("copy the helper to the game PC, run it, then pair in the DMA helper card");
        let mut outcome = if failure["code"].as_str() == Some("AgentStale") {
            ProbeOutcome::stale(detail, fix, None)
        } else {
            ProbeOutcome::unavailable(detail, fix)
        };
        if !paired {
            outcome = outcome.with_action("pair");
        }
        outcome
    }

    fn menu_templates(&self) -> ProbeOutcome {
        match makingrest_wbcore::menu::list_templates(&self.state_dir) {
            Ok(list) => {
                let count = list.templates.len();
                let mut detail = format!(
                    "{count} saved menu template{} \u{00b7} folder writable",
                    if count == 1 { "" } else { "s" }
                );
                // The other menus still work, so a broken file is named, not a failed check.
                for broken in &list.broken {
                    detail.push_str(&format!(" \u{00b7} could not read {}", broken.path));
                }
                ProbeOutcome::ready(detail, None)
            }
            Err(e) => ProbeOutcome::missing(format!("menu template store: {}", e.message), e.fix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeProbes {
        overrides: std::collections::HashMap<&'static str, ProbeOutcome>,
    }

    impl FakeProbes {
        fn all_ready() -> Self {
            Self {
                overrides: std::collections::HashMap::new(),
            }
        }

        fn with(mut self, id: &'static str, outcome: ProbeOutcome) -> Self {
            self.overrides.insert(id, outcome);
            self
        }

        fn get(&self, id: &'static str) -> ProbeOutcome {
            self.overrides
                .get(id)
                .cloned()
                .unwrap_or_else(|| ProbeOutcome::ready("working", Some("1.1.0".into())))
        }
    }

    impl ProbeRunner for FakeProbes {
        fn cli(&self) -> ProbeOutcome {
            self.get("cli")
        }
        fn payload(&self) -> ProbeOutcome {
            self.get("payload")
        }
        fn workbench(&self) -> ProbeOutcome {
            self.get("workbench")
        }
        fn analysis(&self) -> ProbeOutcome {
            self.get("analysis")
        }
        fn cheat_engine(&self) -> ProbeOutcome {
            self.get("cheat_engine")
        }
        fn dma(&self) -> ProbeOutcome {
            self.get("dma_card")
        }
        fn target(&self) -> ProbeOutcome {
            self.get("target")
        }
        fn agent(&self) -> ProbeOutcome {
            self.get("agent")
        }
        fn menu_templates(&self) -> ProbeOutcome {
            self.get("menu_templates")
        }
    }

    #[test]
    fn readiness_reports_ready_when_every_probe_succeeds() {
        let report = compose(&FakeProbes::all_ready());
        assert!(report.ready, "{}", report.summary);
        assert_eq!(report.items.len(), 9);
        assert!(
            report
                .items
                .iter()
                .all(|i| i.state == ReadinessState::Ready)
        );
        assert!(report.items.iter().all(|i| i.fix.is_none()));
        assert!(report.summary.contains("9 of 9"), "{}", report.summary);
        let ids: Vec<&str> = report.items.iter().map(|i| i.id.as_str()).collect();
        for expected in [
            "cli",
            "payload",
            "workbench",
            "analysis",
            "cheat_engine",
            "dma_card",
            "target",
            "agent",
            "menu_templates",
        ] {
            assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
        }
        assert!(!ids.contains(&"rea"), "old REA check is gone: {ids:?}");
        let analysis = report.items.iter().find(|i| i.id == "analysis").unwrap();
        assert_eq!(analysis.title, "Binary analysis (Ghidra)");
        assert!(analysis.required);
        assert!(
            !report.items.iter().any(|i| i.title.contains("REA")),
            "no REA wording remains"
        );
    }

    #[test]
    fn analysis_missing_reports_a_fix_without_an_install_action() {
        let report = compose(&FakeProbes::all_ready().with(
            "analysis",
            ProbeOutcome::missing(
                "Ghidra headless is not available",
                "run `makingrest-wb payload verify ghidra`, or reinstall MakingRest",
            ),
        ));
        let item = report.items.iter().find(|i| i.id == "analysis").unwrap();
        assert_eq!(item.state, ReadinessState::Missing);
        assert_eq!(item.action.as_deref(), Some("recheck"));
        assert!(item.fix.as_deref().unwrap().contains("payload verify"));
        assert!(!report.ready);
    }

    #[test]
    fn readiness_lists_each_check_and_marks_missing_with_a_fix() {
        let report = compose(&FakeProbes::all_ready().with(
            "cheat_engine",
            ProbeOutcome::missing(
                "Cheat Engine is not installed",
                "reinstall MakingRest so the payload is complete",
            ),
        ));
        assert!(!report.ready);
        assert!(
            report.summary.contains("1 check needs attention"),
            "{}",
            report.summary
        );
        let engine = report
            .items
            .iter()
            .find(|item| item.id == "cheat_engine")
            .unwrap();
        assert_eq!(engine.state, ReadinessState::Missing);
        assert_eq!(
            engine.fix.as_deref(),
            Some("reinstall MakingRest so the payload is complete")
        );
        assert_eq!(engine.action.as_deref(), Some("recheck"));
        let others: Vec<&ReadinessItem> = report
            .items
            .iter()
            .filter(|item| item.id != "cheat_engine")
            .collect();
        assert_eq!(others.len(), 8);
        assert!(
            others
                .iter()
                .all(|item| item.state == ReadinessState::Ready)
        );
    }

    #[test]
    fn optional_hardware_checks_do_not_hold_back_the_overall_result() {
        let report = compose(
            &FakeProbes::all_ready()
                .with(
                    "dma_card",
                    ProbeOutcome::unavailable(
                        "no DMA card was detected",
                        "connect the DMA card and check again",
                    ),
                )
                .with(
                    "agent",
                    ProbeOutcome::unavailable(
                        "no DMA helper is paired yet",
                        "pair in the DMA helper card",
                    )
                    .with_action("pair"),
                ),
        );
        assert!(report.ready, "{}", report.summary);
        let card = report.items.iter().find(|i| i.id == "dma_card").unwrap();
        assert_eq!(card.state, ReadinessState::Unavailable);
        assert!(!card.required);
        assert_eq!(
            card.fix.as_deref(),
            Some("connect the DMA card and check again")
        );
        let agent = report.items.iter().find(|i| i.id == "agent").unwrap();
        assert_eq!(agent.action.as_deref(), Some("pair"));
    }
}
