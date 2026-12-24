//! Choosing one monitor for computer control.
//!
//! A run can be limited to one monitor: screenshots then show only that monitor, the
//! model's coordinates count from its top left, and the guard refuses input that lands
//! anywhere else. The choice is `primary` (the default), `all`, or a stable id saved in
//! config.toml. When a saved id is not connected any more, the primary monitor is used.

use crate::{Monitor, Rect};
use serde::{Deserialize, Serialize};

/// Which monitor a run uses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MonitorChoice {
    #[default]
    Primary,
    All,
    /// A stable id, as `Monitor::id` reports it.
    Id(String),
}

impl Serialize for MonitorChoice {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_setting())
    }
}

impl<'de> Deserialize<'de> for MonitorChoice {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Ok(MonitorChoice::parse(&text))
    }
}

impl MonitorChoice {
    /// Reads `primary`, `all`, or a stable id. Case does not matter for the words.
    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "primary" => MonitorChoice::Primary,
            "all" => MonitorChoice::All,
            _ => MonitorChoice::Id(text.trim().to_string()),
        }
    }

    /// The text written to config.toml.
    pub fn to_setting(&self) -> String {
        match self {
            MonitorChoice::Primary => "primary".into(),
            MonitorChoice::All => "all".into(),
            MonitorChoice::Id(id) => id.clone(),
        }
    }
}

/// The monitor a choice resolved to.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMonitor {
    /// The monitor's rectangle on the virtual desktop. `None` means every monitor.
    pub area: Option<Rect>,
    /// Its index in the monitor list, for `CaptureTarget::Monitor`.
    pub index: Option<usize>,
    /// A short description for messages.
    pub label: String,
    /// Set when a saved id was not found and the primary monitor is used instead.
    pub fell_back_from: Option<String>,
}

fn describe(m: &Monitor) -> String {
    let name = if m.friendly_name.is_empty() {
        m.name.clone()
    } else {
        m.friendly_name.clone()
    };
    format!(
        "monitor {}{}: {name}, {}x{} at ({}, {}), scale {:.2}",
        m.index,
        if m.primary { " (primary)" } else { "" },
        m.bounds.width,
        m.bounds.height,
        m.bounds.x,
        m.bounds.y,
        m.scale
    )
}

fn primary_of(monitors: &[Monitor]) -> Option<&Monitor> {
    monitors.iter().find(|m| m.primary).or(monitors.first())
}

/// Finds the monitor for a choice.
///
/// * `primary` is the primary monitor.
/// * `all` is every monitor.
/// * a number is a position in the monitor list, counting from 0, as `makingrest windows`
///   numbers them.
/// * anything else is matched against stable ids, then device names.
pub fn resolve_monitor(choice: &MonitorChoice, monitors: &[Monitor]) -> ResolvedMonitor {
    let one = |m: &Monitor, fell_back_from: Option<String>| ResolvedMonitor {
        area: Some(m.bounds),
        index: Some(m.index),
        label: describe(m),
        fell_back_from,
    };
    match choice {
        MonitorChoice::All => ResolvedMonitor {
            area: None,
            index: None,
            label: "all monitors".into(),
            fell_back_from: None,
        },
        MonitorChoice::Primary => match primary_of(monitors) {
            Some(m) => one(m, None),
            None => ResolvedMonitor {
                area: None,
                index: None,
                label: "all monitors".into(),
                fell_back_from: None,
            },
        },
        MonitorChoice::Id(id) => {
            let by_number = id
                .parse::<usize>()
                .ok()
                .and_then(|i| monitors.iter().find(|m| m.index == i));
            let found = by_number
                .or_else(|| monitors.iter().find(|m| m.id.eq_ignore_ascii_case(id)))
                .or_else(|| monitors.iter().find(|m| m.name.eq_ignore_ascii_case(id)));
            match (found, primary_of(monitors)) {
                (Some(m), _) => one(m, None),
                (None, Some(p)) => one(p, Some(id.clone())),
                (None, None) => ResolvedMonitor {
                    area: None,
                    index: None,
                    label: "all monitors".into(),
                    fell_back_from: Some(id.clone()),
                },
            }
        }
    }
}

/// The smallest rectangle holding every monitor: the virtual desktop. Its corner is
/// negative when a monitor sits left of or above the primary. `None` without monitors.
#[cfg(any(windows, test))]
pub(crate) fn desktop_bounds(monitors: &[Monitor]) -> Option<Rect> {
    monitors
        .iter()
        .map(|m| m.bounds)
        .reduce(|acc, bounds| acc.union(&bounds))
}

/// Checks that the outputs a capture path found are the monitors it has to read for
/// `area`. A monitor with no output would come back as a black hole, and an output with
/// another rectangle, as when one side is in scaled pixels, would be read at the wrong
/// offset. Either way the pixels would not be the ones asked for.
#[cfg(any(windows, test))]
pub(crate) fn outputs_cover(
    area: Rect,
    monitors: &[Monitor],
    outputs: &[Rect],
) -> Result<(), String> {
    for m in monitors {
        if m.bounds.intersect(&area).is_some() && !outputs.contains(&m.bounds) {
            return Err(format!(
                "no output matches monitor {}, which is {}",
                m.index, m.bounds
            ));
        }
    }
    Ok(())
}

/// Maps a pixel in an image of `area` to the virtual desktop. `image_scale` is image
/// pixels per desktop pixel, 1.0 for a full size image and less when it was shrunk.
/// `area` may start at a negative point when the monitor is left of or above the primary.
pub fn image_to_desktop(area: Rect, image_scale: f64, x: f64, y: f64) -> (i32, i32) {
    let scale = if image_scale > 0.0 { image_scale } else { 1.0 };
    (
        area.x + (x / scale).round() as i32,
        area.y + (y / scale).round() as i32,
    )
}

/// The reverse: a desktop point as a pixel in an image of `area`.
pub fn desktop_to_image(area: Rect, image_scale: f64, x: i32, y: i32) -> (f64, f64) {
    (
        (x - area.x) as f64 * image_scale,
        (y - area.y) as f64 * image_scale,
    )
}

/// The part of `capture` that lies on the chosen monitor, in the capture's own pixels,
/// and where that part sits on the desktop. `None` when they do not overlap.
pub fn clip_to_monitor(capture: Rect, monitor: Rect) -> Option<(Rect, Rect)> {
    let part = capture.intersect(&monitor)?;
    let local = Rect::new(
        part.x - capture.x,
        part.y - capture.y,
        part.width,
        part.height,
    );
    Some((local, part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn mon(
        index: usize,
        id: &str,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        scale: f64,
        primary: bool,
    ) -> Monitor {
        Monitor {
            index,
            name: format!("\\\\.\\DISPLAY{}", index + 1),
            friendly_name: String::new(),
            id: id.into(),
            bounds: Rect::new(x, y, w, h),
            work_area: Rect::new(x, y, w, h),
            scale,
            primary,
        }
    }

    fn side_by_side() -> Vec<Monitor> {
        vec![
            mon(0, "path-a", 0, 0, 1920, 1080, 1.0, true),
            mon(1, "path-b", 1920, 0, 2560, 1440, 1.5, false),
        ]
    }

    fn left_of_primary() -> Vec<Monitor> {
        vec![
            mon(0, "path-a", 0, 0, 1920, 1080, 1.0, true),
            mon(1, "path-b", -2560, -360, 2560, 1440, 1.25, false),
        ]
    }

    fn stacked() -> Vec<Monitor> {
        vec![
            mon(0, "path-a", 0, 0, 2880, 1920, 2.0, true),
            mon(1, "path-b", 0, -1080, 1920, 1080, 1.0, false),
        ]
    }

    #[test]
    fn choices_parse_and_write_back() {
        assert_eq!(MonitorChoice::parse("Primary"), MonitorChoice::Primary);
        assert_eq!(MonitorChoice::parse("ALL"), MonitorChoice::All);
        assert_eq!(MonitorChoice::parse(""), MonitorChoice::Primary);
        assert_eq!(
            MonitorChoice::parse("\\\\?\\DISPLAY#GSM5B09#1"),
            MonitorChoice::Id("\\\\?\\DISPLAY#GSM5B09#1".into())
        );
        let json = serde_json::to_string(&MonitorChoice::All).unwrap();
        assert_eq!(json, "\"all\"");
        let back: MonitorChoice = serde_json::from_str("\"path-b\"").unwrap();
        assert_eq!(back, MonitorChoice::Id("path-b".into()));
    }

    #[test]
    fn primary_all_numbers_and_ids_resolve() {
        let m = side_by_side();
        assert_eq!(resolve_monitor(&MonitorChoice::Primary, &m).index, Some(0));
        assert_eq!(resolve_monitor(&MonitorChoice::All, &m).area, None);
        assert_eq!(
            resolve_monitor(&MonitorChoice::Id("1".into()), &m).index,
            Some(1)
        );
        assert_eq!(
            resolve_monitor(&MonitorChoice::Id("path-b".into()), &m).index,
            Some(1)
        );
        assert_eq!(
            resolve_monitor(&MonitorChoice::Id("\\\\.\\DISPLAY2".into()), &m).index,
            Some(1)
        );
    }

    #[test]
    fn a_missing_monitor_falls_back_to_primary() {
        let m = left_of_primary();
        let r = resolve_monitor(&MonitorChoice::Id("unplugged".into()), &m);
        assert_eq!(r.index, Some(0));
        assert_eq!(r.fell_back_from.as_deref(), Some("unplugged"));
        let r = resolve_monitor(&MonitorChoice::Id("7".into()), &m);
        assert_eq!(r.index, Some(0));
    }

    #[test]
    fn image_points_map_to_side_by_side_monitors() {
        let m = side_by_side();
        let second = resolve_monitor(&MonitorChoice::Id("1".into()), &m)
            .area
            .unwrap();
        assert_eq!(image_to_desktop(second, 1.0, 10.0, 20.0), (1930, 20));
        // Shrunk to half size: an image pixel is two desktop pixels.
        assert_eq!(image_to_desktop(second, 0.5, 10.0, 20.0), (1940, 40));
    }

    #[test]
    fn negative_origins_and_stacked_layouts_map_correctly() {
        let left = resolve_monitor(&MonitorChoice::Id("path-b".into()), &left_of_primary())
            .area
            .unwrap();
        assert_eq!(image_to_desktop(left, 1.0, 0.0, 0.0), (-2560, -360));
        assert_eq!(image_to_desktop(left, 1.0, 2559.0, 1439.0), (-1, 1079));
        assert_eq!(desktop_to_image(left, 1.0, -2560, -360), (0.0, 0.0));

        let above = resolve_monitor(&MonitorChoice::Id("1".into()), &stacked())
            .area
            .unwrap();
        assert_eq!(image_to_desktop(above, 1.0, 100.0, 50.0), (100, -1030));
        // The primary is scaled 200 percent, but coordinates are physical pixels either way.
        let primary = resolve_monitor(&MonitorChoice::Primary, &stacked())
            .area
            .unwrap();
        assert_eq!(image_to_desktop(primary, 0.25, 100.0, 50.0), (400, 200));
    }

    #[test]
    fn window_captures_are_clipped_to_the_monitor() {
        let second = side_by_side()[1].bounds;
        // A window straddling the two monitors.
        let window = Rect::new(1800, 100, 400, 300);
        let (local, part) = clip_to_monitor(window, second).unwrap();
        assert_eq!(part, Rect::new(1920, 100, 280, 300));
        assert_eq!(local, Rect::new(120, 0, 280, 300));
        // A window wholly on the other monitor.
        assert_eq!(clip_to_monitor(Rect::new(0, 0, 500, 500), second), None);
    }

    #[test]
    fn windows_over_a_left_or_top_edge_are_clipped_at_the_right_offset() {
        let layout = left_of_primary();
        // Half on the left monitor, half on the primary.
        let window = Rect::new(-200, 100, 400, 300);
        assert_eq!(
            clip_to_monitor(window, layout[0].bounds),
            Some((Rect::new(200, 0, 200, 300), Rect::new(0, 100, 200, 300)))
        );
        assert_eq!(
            clip_to_monitor(window, layout[1].bounds),
            Some((Rect::new(0, 0, 200, 300), Rect::new(-200, 100, 200, 300)))
        );
        // Across the edge between the primary and the monitor above it.
        let window = Rect::new(50, -100, 300, 250);
        let layout = stacked();
        assert_eq!(
            clip_to_monitor(window, layout[0].bounds),
            Some((Rect::new(0, 100, 300, 150), Rect::new(50, 0, 300, 150)))
        );
        assert_eq!(
            clip_to_monitor(window, layout[1].bounds),
            Some((Rect::new(0, 0, 300, 100), Rect::new(50, -100, 300, 100)))
        );
    }

    #[test]
    fn the_desktop_spans_monitors_left_of_and_above_the_primary() {
        assert_eq!(
            desktop_bounds(&left_of_primary()),
            Some(Rect::new(-2560, -360, 4480, 1440))
        );
        assert_eq!(
            desktop_bounds(&stacked()),
            Some(Rect::new(0, -1080, 2880, 3000))
        );
        assert_eq!(desktop_bounds(&[]), None);
    }

    #[test]
    fn outputs_must_match_every_monitor_the_area_touches() {
        let layout = left_of_primary();
        let (primary, left) = (layout[0].bounds, layout[1].bounds);
        let across = Rect::new(-100, 0, 200, 200);
        assert!(outputs_cover(across, &layout, &[primary, left]).is_ok());
        // A monitor desktop duplication cannot see would be left black.
        assert!(outputs_cover(across, &layout, &[primary]).is_err());
        assert!(outputs_cover(Rect::new(10, 10, 50, 50), &layout, &[primary]).is_ok());
        // The left monitor at 125 percent, in scaled pixels instead of physical ones.
        let scaled = Rect::new(-2048, -288, 2048, 1152);
        assert!(outputs_cover(across, &layout, &[primary, scaled]).is_err());
    }
}
