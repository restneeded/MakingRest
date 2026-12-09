//! Visual checks: does a frame meet a goal?
//!
//! A check can compare the frame with a reference image, ask a judge (a model that takes
//! images) whether the frame matches a description, or both. Every part that is set up
//! has to pass.

use crate::{Frame, PerceptionError, pixel_diff};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Pixels whose channels move by this much or less count as unchanged when comparing
/// with a reference.
pub const DIFF_TOLERANCE: u8 = 24;
/// Default share of pixels allowed to differ from the reference.
pub const DEFAULT_THRESHOLD: f64 = 0.01;
/// Frames are shrunk to fit this box before a judge sees them.
pub const JUDGE_MAX: (u32, u32) = (1280, 1280);

/// What a judge said about a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeVerdict {
    pub passed: bool,
    pub reason: String,
}

/// Something that looks at an image and decides whether it matches a description. The
/// runtime implements this with a model that takes images, and tests use a recording.
pub trait VisualJudge {
    /// A short label for logs, such as the model name.
    fn name(&self) -> &str;
    fn judge(&mut self, frame: &Frame, description: &str) -> Result<JudgeVerdict, PerceptionError>;
    /// Like judge, and when a reference is given the judge also sees it, as the visual
    /// goal the frame should match. Judges that cannot use a reference ignore it.
    fn judge_with_reference(
        &mut self,
        frame: &Frame,
        description: &str,
        reference: Option<&Frame>,
    ) -> Result<JudgeVerdict, PerceptionError> {
        let _ = reference;
        self.judge(frame, description)
    }
}

/// The question a model judge is asked.
pub fn judge_prompt(description: &str) -> String {
    format!(
        "You are checking a screenshot for an automated test. Look only at the image.\n\n\
         Requirement: {description}\n\n\
         Decide whether the image clearly meets the requirement. Small differences in color, \
         font, or spacing do not matter unless the requirement mentions them. If the text the \
         requirement names is misspelled, missing, or different, the requirement is not met.\n\n\
         Reply with only a JSON object and nothing else: {{\"pass\": true or false, \"reason\": \"one short sentence\"}}"
    )
}

/// The verdict in one JSON object, when it has a `pass` field.
fn verdict_in(value: &Value) -> Option<JudgeVerdict> {
    let passed = match value.get("pass").or_else(|| value.get("passed"))? {
        Value::Bool(b) => *b,
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "pass" | "yes" => true,
            "false" | "fail" | "no" => false,
            _ => return None,
        },
        _ => return None,
    };
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(JudgeVerdict { passed, reason })
}

/// Reads a judge's reply. It looks for a JSON object with a `pass` field first, the last
/// one when there are several (a model that thinks aloud gives its answer last), then
/// falls back to a reply whose first word is PASS or FAIL.
pub fn parse_judge_reply(text: &str) -> Result<JudgeVerdict, PerceptionError> {
    let trimmed = text.trim();
    let starts: Vec<usize> = trimmed.match_indices('{').map(|(i, _)| i).collect();
    for &start in starts.iter().rev() {
        // Reads one value from here and ignores what follows it.
        let mut values = serde_json::Deserializer::from_str(&trimmed[start..]).into_iter::<Value>();
        if let Some(Ok(value)) = values.next()
            && let Some(verdict) = verdict_in(&value)
        {
            return Ok(verdict);
        }
    }
    // The first word only, so "PASSWORD is empty" is not read as a pass.
    let word: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase();
    let passed = match word.as_str() {
        "PASS" | "PASSED" | "PASSES" => Some(true),
        "FAIL" | "FAILED" | "FAILS" => Some(false),
        _ => None,
    };
    if let Some(passed) = passed {
        let reason = trimmed[word.len()..]
            .trim_start_matches([':', '.', '-', ' '])
            .trim()
            .to_string();
        return Ok(JudgeVerdict { passed, reason });
    }
    Err(PerceptionError::Verify(format!(
        "the judge's reply did not say pass or fail: {}",
        trimmed.chars().take(200).collect::<String>()
    )))
}

/// How one visual check is set up.
#[derive(Debug, Clone)]
pub struct VisualCheck<'a> {
    /// What the frame should show, in words. The judge reads this.
    pub description: &'a str,
    /// Compare with this image when set.
    pub reference: Option<&'a Frame>,
    /// Share of pixels allowed to differ from the reference.
    pub threshold: f64,
    /// Ask the judge too. Checks without a reference always ask it.
    pub use_judge: bool,
    /// Compare pixels with the reference. Off for visual goal images, which a mockup
    /// rarely matches pixel for pixel. The judge then sees the reference as well.
    pub pixel_compare: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VisualOutcome {
    pub passed: bool,
    /// Share of pixels that differed from the reference, when there was one.
    pub diff: Option<f64>,
    pub judge: Option<JudgeVerdict>,
    /// One or two sentences for the model and the log.
    pub summary: String,
}

/// Runs a visual check on a frame. A reference of a different size is compared after
/// scaling the frame to the reference size, as long as the two have about the same shape.
/// A judge is needed when the check uses one, and its absence fails the check with a
/// reason instead of passing it.
pub fn run_visual_check(
    frame: &Frame,
    check: &VisualCheck<'_>,
    judge: Option<&mut (dyn VisualJudge + '_)>,
) -> Result<VisualOutcome, PerceptionError> {
    if frame.is_empty() {
        return Err(PerceptionError::BadFrame("the frame is empty".into()));
    }
    let mut parts = Vec::new();
    let mut passed = true;
    let mut diff = None;
    if let Some(reference) = check.reference
        && check.pixel_compare
    {
        let ratio = |w: u32, h: u32| w as f64 / h.max(1) as f64;
        let shape_gap =
            (ratio(frame.width, frame.height) - ratio(reference.width, reference.height)).abs();
        if shape_gap > 0.02 * ratio(reference.width, reference.height) {
            passed = false;
            parts.push(format!(
                "the frame is {}x{} but the reference is {}x{}, a different shape",
                frame.width, frame.height, reference.width, reference.height
            ));
        } else {
            let scaled = frame.resized(reference.width, reference.height);
            let d = pixel_diff(&scaled, reference, DIFF_TOLERANCE).unwrap_or(1.0);
            diff = Some(d);
            let ok = d <= check.threshold;
            passed &= ok;
            parts.push(format!(
                "{:.2}% of pixels differ from the reference (allowed {:.2}%)",
                d * 100.0,
                check.threshold * 100.0
            ));
        }
    }
    let mut verdict = None;
    if check.use_judge || check.reference.is_none() {
        match judge {
            Some(judge) => {
                let (small, _) = frame.fit_within(JUDGE_MAX.0, JUDGE_MAX.1);
                let small_reference = check
                    .reference
                    .filter(|_| !check.pixel_compare)
                    .map(|r| r.fit_within(JUDGE_MAX.0, JUDGE_MAX.1).0);
                let v = judge.judge_with_reference(
                    &small,
                    check.description,
                    small_reference.as_ref(),
                )?;
                passed &= v.passed;
                parts.push(format!(
                    "{} says it {}: {}",
                    judge.name(),
                    if v.passed {
                        "matches"
                    } else {
                        "does not match"
                    },
                    if v.reason.is_empty() {
                        "no reason given"
                    } else {
                        &v.reason
                    }
                ));
                verdict = Some(v);
            }
            None => {
                passed = false;
                parts.push(
                    "this check needs a judge model that takes images, and none is set up".into(),
                );
            }
        }
    }
    let mut summary = parts.join("; ");
    if !summary.ends_with(['.', '!', '?']) {
        summary.push('.');
    }
    Ok(VisualOutcome {
        passed,
        diff,
        judge: verdict,
        summary,
    })
}

/// One recorded answer from a real judge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedVerdict {
    /// Exact hash of the frame the judge saw, after shrinking (see `Frame::exact_hash`).
    pub frame_hash: String,
    pub description: String,
    pub pass: bool,
    pub reason: String,
    /// Which model gave the answer.
    #[serde(default)]
    pub model: String,
    /// The file the frame came from, for people reading the recording.
    #[serde(default)]
    pub image: String,
}

/// A judge that replays answers a real model gave earlier, keyed by the exact frame and
/// the description. It is how `--model fake` runs visual checks in CI: the verdicts are
/// real, recorded once with a live model, and replayed without a network or a key.
#[derive(Debug, Clone, Default)]
pub struct RecordedJudge {
    pub verdicts: Vec<RecordedVerdict>,
}

fn same_words(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    norm(a) == norm(b)
}

impl RecordedJudge {
    pub fn load(path: &Path) -> Result<Self, PerceptionError> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            PerceptionError::Verify(format!(
                "could not read the recording {}: {e}",
                path.display()
            ))
        })?;
        let verdicts: Vec<RecordedVerdict> = serde_json::from_str(&text).map_err(|e| {
            PerceptionError::Verify(format!("{} is not a valid recording: {e}", path.display()))
        })?;
        Ok(Self { verdicts })
    }

    pub fn save(&self, path: &Path) -> Result<(), PerceptionError> {
        let text = serde_json::to_string_pretty(&self.verdicts)
            .map_err(|e| PerceptionError::Verify(e.to_string()))?;
        std::fs::write(path, text + "\n").map_err(|e| {
            PerceptionError::Verify(format!("could not write {}: {e}", path.display()))
        })
    }

    /// Adds or replaces the answer for a frame and description.
    pub fn insert(&mut self, verdict: RecordedVerdict) {
        self.verdicts.retain(|v| {
            !(v.frame_hash == verdict.frame_hash
                && same_words(&v.description, &verdict.description))
        });
        self.verdicts.push(verdict);
    }
}

impl VisualJudge for RecordedJudge {
    fn name(&self) -> &str {
        "the recorded judge"
    }

    fn judge(&mut self, frame: &Frame, description: &str) -> Result<JudgeVerdict, PerceptionError> {
        let hash = frame.exact_hash();
        self.verdicts
            .iter()
            .find(|v| v.frame_hash == hash && same_words(&v.description, description))
            .map(|v| JudgeVerdict {
                passed: v.pass,
                reason: if v.model.is_empty() {
                    v.reason.clone()
                } else {
                    format!("{} (recorded from {})", v.reason.trim_end_matches('.'), v.model)
                },
            })
            .ok_or_else(|| {
                PerceptionError::Verify(format!(
                    "the recording has no answer for this image (hash {hash}) and description. Record one with a real model first"
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    struct Always(bool);

    impl VisualJudge for Always {
        fn name(&self) -> &str {
            "always"
        }
        fn judge(&mut self, _: &Frame, _: &str) -> Result<JudgeVerdict, PerceptionError> {
            Ok(JudgeVerdict {
                passed: self.0,
                reason: "fixed answer".into(),
            })
        }
    }

    #[test]
    fn replies_parse() {
        let v = parse_judge_reply("```json\n{\"pass\": false, \"reason\": \"typo\"}\n```").unwrap();
        assert_eq!(
            v,
            JudgeVerdict {
                passed: false,
                reason: "typo".into()
            }
        );
        assert!(parse_judge_reply("{\"pass\": \"yes\"}").unwrap().passed);
        let v = parse_judge_reply("PASS: the heading is right").unwrap();
        assert!(v.passed);
        assert_eq!(v.reason, "the heading is right");
        assert!(!parse_judge_reply("fail - wrong color").unwrap().passed);
        assert!(parse_judge_reply("maybe").is_err());
        // A word that only starts like PASS is not a verdict.
        assert!(parse_judge_reply("PASSWORD field is empty").is_err());
        assert!(!parse_judge_reply("FAILED: no button").unwrap().passed);
        // The last object wins, and braces elsewhere do not get in the way.
        let v = parse_judge_reply(
            r#"At first {"pass": true} seemed right, but the {button} is gray. {"pass": false, "reason": "gray"}"#,
        )
        .unwrap();
        assert!(!v.passed);
        assert_eq!(v.reason, "gray");
        assert!(judge_prompt("a blue button").contains("a blue button"));
    }

    #[test]
    fn reference_diff_and_judge_both_count() {
        let reference = Frame::solid(100, 50, [255, 255, 255, 255]);
        let mut frame = reference.clone();
        frame.fill(Rect::new(0, 0, 10, 50), [0, 0, 0, 255]);
        let check = VisualCheck {
            description: "white",
            reference: Some(&reference),
            threshold: 0.05,
            use_judge: false,
            pixel_compare: true,
        };
        let out = run_visual_check(&frame, &check, None).unwrap();
        assert!(!out.passed);
        assert!((out.diff.unwrap() - 0.10).abs() < 1e-9);
        let loose = VisualCheck {
            threshold: 0.2,
            ..check.clone()
        };
        assert!(run_visual_check(&frame, &loose, None).unwrap().passed);

        let bigger = reference.resized(200, 100);
        assert!(run_visual_check(&bigger, &check, None).unwrap().passed);
        let other_shape = Frame::solid(100, 100, [255; 4]);
        assert!(!run_visual_check(&other_shape, &check, None).unwrap().passed);

        let with_judge = VisualCheck {
            use_judge: true,
            ..loose
        };
        let out = run_visual_check(&frame, &with_judge, Some(&mut Always(false))).unwrap();
        assert!(!out.passed);
        assert!(out.summary.contains("does not match"));
        let no_judge = VisualCheck {
            reference: None,
            ..with_judge
        };
        let out = run_visual_check(&frame, &no_judge, None).unwrap();
        assert!(!out.passed);
        assert!(out.summary.contains("needs a judge"));
        assert!(
            run_visual_check(&frame, &no_judge, Some(&mut Always(true)))
                .unwrap()
                .passed
        );
    }

    #[test]
    fn recordings_replay_by_frame_and_words() {
        let frame = Frame::solid(8, 8, [1, 2, 3, 255]);
        let mut judge = RecordedJudge::default();
        judge.insert(RecordedVerdict {
            frame_hash: frame.exact_hash(),
            description: "the  heading reads MakingRest".into(),
            pass: true,
            reason: "it does".into(),
            model: "test".into(),
            image: "x.png".into(),
        });
        assert!(
            judge
                .judge(&frame, "The heading reads MakingRest")
                .unwrap()
                .passed
        );
        assert!(judge.judge(&frame, "something else").is_err());
        assert!(
            judge
                .judge(&Frame::solid(8, 8, [0; 4]), "the heading reads MakingRest")
                .is_err()
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec.json");
        judge.save(&path).unwrap();
        assert_eq!(RecordedJudge::load(&path).unwrap().verdicts, judge.verdicts);
    }
}
