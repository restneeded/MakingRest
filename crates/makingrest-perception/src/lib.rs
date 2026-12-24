//! What the agent sees: frames, PNG files, frame comparison, and visual checks.
//!
//! Capturing the screen is a desktop backend's job (see `makingrest-control`). This crate
//! only works with the pixels once they exist, so it builds and tests the same way on
//! every platform and needs no display.

mod frame;
mod visual;

pub use frame::{Cells, Frame, Rect};
pub use visual::{
    DEFAULT_THRESHOLD, DIFF_TOLERANCE, JUDGE_MAX, JudgeVerdict, RecordedJudge, RecordedVerdict,
    VisualCheck, VisualJudge, VisualOutcome, judge_prompt, parse_judge_reply, run_visual_check,
};

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerceptionError {
    BadFrame(String),
    Capture(String),
    Image(String),
    Verify(String),
}

impl fmt::Display for PerceptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PerceptionError::BadFrame(m) => write!(f, "bad frame: {m}"),
            PerceptionError::Capture(m) => write!(f, "capture failed: {m}"),
            PerceptionError::Image(m) => write!(f, "image problem: {m}"),
            PerceptionError::Verify(m) => write!(f, "visual check failed: {m}"),
        }
    }
}

impl std::error::Error for PerceptionError {}

/// Fraction of bytes that differ between two frames, from 0.0 to 1.0.
/// Returns None when the frames are different sizes.
pub fn diff_ratio(a: &Frame, b: &Frame) -> Option<f64> {
    if a.width != b.width || a.height != b.height {
        return None;
    }
    if a.rgba.is_empty() {
        return Some(0.0);
    }
    let differing = a.rgba.iter().zip(&b.rgba).filter(|(x, y)| x != y).count();
    Some(differing as f64 / a.rgba.len() as f64)
}

/// Fraction of pixels whose color differs by more than `tolerance` in any channel, from
/// 0.0 to 1.0. A small tolerance keeps font smoothing and color management from counting
/// as a change. Returns None when the frames are different sizes.
pub fn pixel_diff(a: &Frame, b: &Frame, tolerance: u8) -> Option<f64> {
    if a.width != b.width || a.height != b.height {
        return None;
    }
    let pixels = a.rgba.len() / 4;
    if pixels == 0 {
        return Some(0.0);
    }
    let differing = a
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.rgba.as_chunks::<4>().0)
        .filter(|(p, q)| {
            p.iter()
                .zip(q.iter())
                .take(3)
                .any(|(x, y)| x.abs_diff(*y) > tolerance)
        })
        .count();
    Some(differing as f64 / pixels as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_ratio_counts_changed_bytes() {
        let a = Frame::new(1, 2, vec![0; 8]).unwrap();
        let mut bytes = vec![0; 8];
        bytes[0] = 255;
        bytes[1] = 255;
        let b = Frame::new(1, 2, bytes).unwrap();
        assert_eq!(diff_ratio(&a, &a), Some(0.0));
        assert_eq!(diff_ratio(&a, &b), Some(0.25));
        let c = Frame::new(2, 1, vec![0; 8]).unwrap();
        assert_eq!(diff_ratio(&a, &c), None);
    }

    #[test]
    fn pixel_diff_ignores_small_shifts_and_alpha() {
        let a = Frame::solid(4, 1, [100, 100, 100, 255]);
        let mut b = a.clone();
        b.rgba[0] = 110;
        b.rgba[7] = 0;
        assert_eq!(pixel_diff(&a, &b, 16), Some(0.0));
        b.rgba[4] = 200;
        assert_eq!(pixel_diff(&a, &b, 16), Some(0.25));
        assert_eq!(pixel_diff(&a, &Frame::solid(2, 2, [0, 0, 0, 255]), 0), None);
    }
}
