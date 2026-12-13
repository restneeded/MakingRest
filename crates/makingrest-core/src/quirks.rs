//! What runs have learned about each model the hard way, kept across runs.
//!
//! A provider's refusal says more than its documentation: a model that turned out not to
//! take images, or whose real context window is smaller than the guess, should not cost
//! the next run the same failed request. Facts are kept per model spec in
//! `model_quirks.json` in the state folder, written when a run learns one and read when
//! a run starts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const QUIRKS_FILE: &str = "model_quirks.json";

/// What is known about one model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelQuirks {
    /// The provider refused images from this model.
    pub no_images: bool,
    /// The provider accepted images only within these limits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_limit: Option<ImageLimit>,
    /// The context window the provider reported when a request was too long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Steps the model's last verified executor runs took, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub executor_steps: Vec<u32>,
}

/// Verified executor runs remembered per model.
pub const EXECUTOR_HISTORY: usize = 20;
/// Runs needed before the history changes the step budget.
pub const EXECUTOR_HISTORY_MIN: usize = 5;

impl ModelQuirks {
    /// Adds the steps of a verified executor run, keeping the newest few.
    pub fn note_executor_steps(&mut self, steps: u32) {
        self.executor_steps.push(steps);
        let extra = self.executor_steps.len().saturating_sub(EXECUTOR_HISTORY);
        self.executor_steps.drain(..extra);
    }

    /// The step budget the history suggests for a handoff: a quarter more than four in
    /// five verified runs needed, never below `cap` and at most twice it. None until there
    /// is enough history, or when `cap` is already enough.
    pub fn learned_budget(&self, cap: u32) -> Option<u32> {
        if self.executor_steps.len() < EXECUTOR_HISTORY_MIN {
            return None;
        }
        let mut sorted = self.executor_steps.clone();
        sorted.sort_unstable();
        let at = (sorted.len() * 4 / 5).min(sorted.len() - 1);
        let wanted = (sorted[at] * 5)
            .div_ceil(4)
            .clamp(cap, cap.saturating_mul(2));
        (wanted > cap).then_some(wanted)
    }
}

/// Limits on the pictures one request may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLimit {
    /// Most images in one request.
    pub max_images: usize,
    /// Longest side in pixels.
    pub max_side: u32,
    /// Most bytes of one encoded image.
    pub max_bytes: usize,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(QUIRKS_FILE)
}

fn read_all(state_dir: &Path) -> BTreeMap<String, ModelQuirks> {
    fs::read_to_string(path(state_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// What is known about `model`, empty when nothing is.
pub fn load(state_dir: &Path, model: &str) -> ModelQuirks {
    read_all(state_dir).remove(model).unwrap_or_default()
}

/// Changes what is known about `model` and writes it back. A failure to write is
/// ignored: the run goes on, and only the next run misses the lesson.
pub fn update(state_dir: &Path, model: &str, change: impl FnOnce(&mut ModelQuirks)) {
    let mut all = read_all(state_dir);
    change(all.entry(model.to_string()).or_default());
    if let Ok(text) = serde_json::to_string_pretty(&all) {
        let target = path(state_dir);
        let temp = target.with_extension("json.tmp");
        if fs::write(&temp, text).is_ok() {
            let _ = fs::rename(&temp, &target);
        }
    }
}

/// The run's folder is `<state>/runs/<id>`, so its state folder is two levels up.
pub fn state_dir_of(run_dir: &Path) -> Option<&Path> {
    run_dir.parent()?.parent()
}

/// Whether a provider error says the request had images the model will not take, or
/// more or bigger ones than it allows.
pub fn refused_images(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    let about_images = [
        "image",
        "photo",
        "picture",
        "vision",
        "multimodal",
        "image_url",
    ]
    .iter()
    .any(|w| m.contains(w));
    let refusal = [
        "not support",
        "unsupported",
        "require",
        "not allowed",
        "invalid",
        "too many",
        "too large",
        "exceed",
        "at most",
        "only",
        "cannot",
        "can't",
        "does not",
        "doesn't",
    ]
    .iter()
    .any(|w| m.contains(w));
    about_images && refusal
}

/// The image limits a refusal names, such as "up to 3 inline JPEG or PNG images, each at
/// most 128 KB and 512 by 512 pixels". None when it names none of them.
pub fn image_limit_in(message: &str) -> Option<ImageLimit> {
    let m = message.to_ascii_lowercase();
    let words: Vec<&str> = m
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .filter(|w| !w.is_empty())
        .collect();
    let number = |w: &str| w.trim_end_matches('.').parse::<f64>().ok();
    let mut max_images = None;
    let mut max_side = None;
    let mut max_bytes = None;
    for (i, word) in words.iter().enumerate() {
        let Some(n) = number(word) else {
            continue;
        };
        let next = words.get(i + 1).copied().unwrap_or("");
        let after: Vec<&str> = words.iter().skip(i + 1).take(5).copied().collect();
        if (next == "kb" || next == "kib") && max_bytes.is_none() {
            max_bytes = Some((n * 1024.0) as usize);
        } else if (next == "mb" || next == "mib") && max_bytes.is_none() {
            max_bytes = Some((n * 1024.0 * 1024.0) as usize);
        } else if next == "by" || next == "x" || next == "px" || next == "pixels" {
            max_side = max_side.or(Some(n as u32));
        } else if after
            .iter()
            .any(|w| w.starts_with("image") || w.starts_with("photo"))
            && max_images.is_none()
            && n >= 1.0
            && n <= 20.0
        {
            max_images = Some(n as usize);
        }
    }
    if max_images.is_none() && max_side.is_none() && max_bytes.is_none() {
        return None;
    }
    Some(ImageLimit {
        max_images: max_images.unwrap_or(1),
        max_side: max_side.unwrap_or(768),
        max_bytes: max_bytes.unwrap_or(256 * 1024),
    })
}

/// Whether a provider error says the request was longer than the model's context.
pub fn too_long(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "reduce the length",
        "exceeds the context",
    ]
    .iter()
    .any(|w| m.contains(w))
}

/// The context window a too long error names: the first number of tokens it gives as a
/// maximum, such as "maximum context length is 131072 tokens".
pub fn window_in(message: &str) -> Option<u32> {
    let m = message.to_ascii_lowercase();
    let words: Vec<&str> = m
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == ','))
        .filter(|w| !w.is_empty())
        .collect();
    for (i, word) in words.iter().enumerate() {
        let digits = word.replace(',', "");
        let Ok(n) = digits.parse::<u32>() else {
            continue;
        };
        if n < 1_000 {
            continue;
        }
        let near: Vec<&str> = words
            .iter()
            .skip(i.saturating_sub(4))
            .take(6)
            .copied()
            .collect();
        if near.iter().any(|w| {
            matches!(
                *w,
                "maximum" | "max" | "limit" | "context" | "length" | "window"
            )
        }) {
            return Some(n);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quirks_are_kept_per_model_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path(), "x:m"), ModelQuirks::default());
        update(dir.path(), "x:m", |q| q.no_images = true);
        update(dir.path(), "x:other", |q| q.context_window = Some(32_000));
        assert!(load(dir.path(), "x:m").no_images);
        assert_eq!(load(dir.path(), "x:other").context_window, Some(32_000));
        assert!(!load(dir.path(), "x:other").no_images);
        let run = dir.path().join("runs").join("r1");
        assert_eq!(state_dir_of(&run), Some(dir.path()));
    }

    #[test]
    fn the_step_budget_follows_what_verified_runs_needed() {
        let mut q = ModelQuirks::default();
        for steps in [30, 35, 38, 44, 50] {
            assert_eq!(q.learned_budget(40), None);
            q.note_executor_steps(steps);
        }
        // Four in five needed 50 or fewer: 50 and a quarter is 63.
        assert_eq!(q.learned_budget(40), Some(63));
        // Never more than twice the cap, and nothing when the cap is enough.
        assert_eq!(q.learned_budget(20), Some(40));
        assert_eq!(q.learned_budget(70), None);
        for _ in 0..30 {
            q.note_executor_steps(10);
        }
        assert_eq!(q.executor_steps.len(), EXECUTOR_HISTORY);
        assert_eq!(q.learned_budget(40), None);
    }

    #[test]
    fn image_refusals_and_their_limits_are_read() {
        let message = "model provider returned HTTP 400: Photos require GLM 5.3 Flash: up to 3 inline JPEG or PNG images, each at most 128 KB and 512 by 512 pixels. External URLs and other media are unsupported.";
        assert!(refused_images(message));
        assert_eq!(
            image_limit_in(message),
            Some(ImageLimit {
                max_images: 3,
                max_side: 512,
                max_bytes: 128 * 1024,
            })
        );
        assert!(refused_images("This model does not support image input"));
        assert_eq!(
            image_limit_in("This model does not support image input"),
            None
        );
        assert!(!refused_images("rate limit exceeded"));
        assert!(!refused_images("invalid api key"));
    }

    #[test]
    fn too_long_errors_give_the_window() {
        let openai = "This model's maximum context length is 131072 tokens. However, your messages resulted in 140000 tokens.";
        assert!(too_long(openai));
        assert_eq!(window_in(openai), Some(131_072));
        let other = "prompt is too long: 210,000 tokens > 200,000 maximum";
        assert!(too_long(other));
        assert_eq!(window_in(other), Some(200_000));
        assert!(!too_long("rate limited"));
    }
}
