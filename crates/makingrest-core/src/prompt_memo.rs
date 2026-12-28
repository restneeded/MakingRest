//! Keeps the byte-stable part of a supervised system prompt between constructions.
//!
//! A planner starts many executors from the same choices, and each start used to resolve
//! the tool profile and format the same long guidance again. `StableInputs` holds
//! everything that text is built from, and is compared whole, so a changed input can only
//! miss. Text that depends on the run's progress stays out: the goal and its requirements,
//! the team brief, the project card, and the game brief.

use makingrest_wbcore::{CeLifecycle, ToolProfile, WorkbenchSettings};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// How many different prompts are kept. A run needs one for its planner and one or two
/// for its executors, and each side by side executor has its own working directory.
const KEPT: usize = 16;

/// What the prompt says about the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScreenInput {
    /// A planner. `control` is None without a screen, else whether executors may use the
    /// mouse and keyboard. `paired` is whether the screen is a paired desktop on another
    /// machine.
    Planner {
        control: Option<bool>,
        side_by_side: bool,
        paired: bool,
    },
    /// The desktop's own paragraph. It is an input as text, so the approved windows, the
    /// monitor, control, and whether the model takes images are all part of the key.
    Desktop(String),
    /// No desktop tools.
    None,
}

/// Every input of the stable text. Paths are kept as they are spelled: `Path` calls `a/b`
/// and `a/./b` equal, but the prompt prints them differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StableInputs {
    pub workdir: OsString,
    pub planner: bool,
    pub game_dir: Option<OsString>,
    pub workbench: Option<WorkbenchSettings>,
    /// Whether the run's desktop settings allow control, which the fallback profile uses.
    pub profile_control: bool,
    pub screen: ScreenInput,
    /// Whether the planner is offered side by side work in its analysis guidance.
    pub parallel: bool,
    /// Whether a planner answers this run's questions.
    pub asks_planner: bool,
    /// Whether the task came with a plan to mark.
    pub marks_plan: bool,
}

/// What is built from `StableInputs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stable {
    pub text: Arc<str>,
    /// The profile a run without a stored one starts with.
    pub profile: Option<ToolProfile>,
}

/// The path as the prompt spells it.
pub(crate) fn spelled(path: &Path) -> OsString {
    path.as_os_str().to_os_string()
}

/// The workbench settings that reach the prompt or the profile. The others, such as the
/// run's own workbench folder, differ from run to run without changing a byte. Every field
/// is named here, so a new one has to be sorted into one group or the other.
pub(crate) fn workbench_inputs(settings: &WorkbenchSettings) -> WorkbenchSettings {
    let WorkbenchSettings {
        enabled,
        mode,
        verify_timeout_ms: _,
        overlay_process,
        bridge: _,
        root: _,
        workbench_dir: _,
        cheat_engine_lifecycle: _,
        cheat_engine_visible: _,
        remote_endpoint: _,
        dma_root: _,
        dma_launch: _,
        dma_transport: _,
        remote_target_exe,
        remote_game_dir,
        menu_template,
        menu_template_hash: _,
        profile,
    } = settings;
    WorkbenchSettings {
        enabled: *enabled,
        mode: *mode,
        verify_timeout_ms: 0,
        overlay_process: overlay_process.clone(),
        bridge: None,
        root: None,
        workbench_dir: None,
        cheat_engine_lifecycle: CeLifecycle::default(),
        cheat_engine_visible: false,
        remote_endpoint: None,
        dma_root: None,
        dma_launch: String::new(),
        dma_transport: String::new(),
        // A paired planner is told which installed program it may have started.
        remote_target_exe: remote_target_exe.clone(),
        remote_game_dir: remote_game_dir.clone(),
        menu_template: menu_template.clone(),
        menu_template_hash: None,
        profile: profile.clone(),
    }
}

/// The last few stable prompts, the most recently used one last.
#[derive(Default)]
pub(crate) struct PromptMemo {
    kept: Mutex<VecDeque<(StableInputs, Stable)>>,
}

impl PromptMemo {
    pub(crate) const fn new() -> Self {
        Self {
            kept: Mutex::new(VecDeque::new()),
        }
    }

    /// The text for `inputs`, built with `build` when it is not kept. `build` gets nothing
    /// but the inputs, so what it returns cannot depend on anything outside the key. It
    /// runs without the lock held.
    pub(crate) fn get(
        &self,
        inputs: StableInputs,
        build: impl FnOnce(&StableInputs) -> Stable,
    ) -> Stable {
        {
            let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(at) = kept.iter().position(|(key, _)| *key == inputs)
                && let Some(entry) = kept.remove(at)
            {
                let stable = entry.1.clone();
                kept.push_back(entry);
                return stable;
            }
        }
        let stable = build(&inputs);
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        // Another thread may have built the same text meanwhile.
        kept.retain(|(key, _)| *key != inputs);
        while kept.len() >= KEPT {
            kept.pop_front();
        }
        kept.push_back((inputs, stable.clone()));
        stable
    }
}

#[cfg(not(test))]
static SHARED: PromptMemo = PromptMemo::new();

// Tests run side by side in one process. One memo each keeps them from pushing out each
// other's prompts, so what a test counts as built is its own.
#[cfg(test)]
thread_local! {
    static SHARED: PromptMemo = const { PromptMemo::new() };
}

/// `PromptMemo::get` on the memo every run in this process shares.
pub(crate) fn stable(inputs: StableInputs, build: impl FnOnce(&StableInputs) -> Stable) -> Stable {
    #[cfg(not(test))]
    return SHARED.get(inputs, build);
    #[cfg(test)]
    SHARED.with(|memo| memo.get(inputs, build))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn inputs(workdir: &str) -> StableInputs {
        StableInputs {
            workdir: workdir.into(),
            planner: false,
            game_dir: None,
            workbench: None,
            profile_control: false,
            screen: ScreenInput::None,
            parallel: false,
            asks_planner: false,
            marks_plan: false,
        }
    }

    /// Asks for `key` and says whether it had to be built.
    fn built(memo: &PromptMemo, key: StableInputs) -> bool {
        let ran = Cell::new(false);
        let text = format!("{key:?}");
        let got = memo.get(key, |inputs| {
            ran.set(true);
            Stable {
                text: format!("{inputs:?}").into(),
                profile: None,
            }
        });
        assert_eq!(&*got.text, text, "the text is the one for these inputs");
        ran.get()
    }

    #[test]
    fn the_same_inputs_build_once_and_share_the_text() {
        let memo = PromptMemo::new();
        assert!(built(&memo, inputs("a")));
        assert!(!built(&memo, inputs("a")));
        assert!(built(&memo, inputs("b")));
        assert!(!built(&memo, inputs("a")));
    }

    #[test]
    fn two_spellings_of_one_folder_are_two_prompts() {
        let (plain, dotted) = (Path::new("a/b"), Path::new("a/./b"));
        assert_eq!(plain, dotted, "why the key is not a path");
        let memo = PromptMemo::new();
        let key = |path| StableInputs {
            workdir: spelled(path),
            ..inputs("")
        };
        assert!(built(&memo, key(plain)));
        assert!(built(&memo, key(dotted)));
    }

    #[test]
    fn the_least_recently_used_text_is_dropped_first() {
        let memo = PromptMemo::new();
        for i in 0..KEPT {
            assert!(built(&memo, inputs(&i.to_string())));
        }
        assert!(!built(&memo, inputs("0")));
        assert!(built(&memo, inputs("one more")));
        assert_eq!(memo.kept.lock().unwrap().len(), KEPT);
        assert!(!built(&memo, inputs("0")), "it was used last");
        assert!(built(&memo, inputs("1")), "it was the oldest");
    }

    #[test]
    fn the_workbench_settings_left_out_of_the_key_do_not_reach_the_prompt() {
        let mut full = WorkbenchSettings {
            overlay_process: Some("overlay.exe".into()),
            menu_template: Some("classic".into()),
            ..Default::default()
        };
        let plain = makingrest_wbcore::prompt(&full);
        full.verify_timeout_ms = 9;
        full.bridge = serde_json::from_str(r#"{"executable":"left-out"}"#).unwrap();
        full.root = Some("C:\\left-out".into());
        full.workbench_dir = Some("C:\\left-out".into());
        full.cheat_engine_lifecycle = CeLifecycle::ShortLived;
        full.cheat_engine_visible = true;
        full.remote_endpoint = Some("left-out".into());
        full.dma_root = Some("C:\\left-out".into());
        full.dma_launch = "left-out".into();
        full.dma_transport = "left-out".into();
        full.menu_template_hash = Some("left-out".into());
        assert_eq!(makingrest_wbcore::prompt(&full), plain);
        assert_eq!(makingrest_wbcore::prompt(&workbench_inputs(&full)), plain);
    }
}
