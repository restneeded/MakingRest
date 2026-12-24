//! Where the parts of a widget go, in which colours, and which values a slider can take.
//!
//! The menu builder's canvas follows the same rules in `menu-layout.ts`, and both have to
//! match `layout.json` and `layout-2.json` in `fixtures/menu`. Rectangles are logical pixels on
//! the menu's canvas and never depend on how wide a text turns out, since the two sides measure
//! text differently. What depends on a value, such as the slider grab, is in the generated C++
//! instead.

use makingrest_wbcore::menu::{MenuAlign, MenuStyle, MenuWidget, MenuWidgetKind, parse_hex_color};

/// Red, green, blue, alpha.
pub type Rgba = [u8; 4];

const GAP: f64 = 8.0;
const INSET: f64 = 8.0;
const ROW: f64 = 16.0;
const CHECK: f64 = 18.0;
const SLIDER_VALUE: f64 = 64.0;
/// A widget narrower than this has no room for a label beside its control.
const SPLIT_MIN: f64 = 48.0;
const CONTROL_SHARE: f64 = 0.55;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// Room for text inside a filled box, unless the box is too narrow to spare any.
    fn inset(self) -> Self {
        if self.w > INSET * 2.0 {
            Self::new(self.x + INSET, self.y, self.w - INSET * 2.0, self.h)
        } else {
            self
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WidgetLayout {
    /// Where the label text goes, or none for a widget that shows none.
    pub label: Option<Rect>,
    pub align: MenuAlign,
    /// The part that is filled, and that reacts to the pointer on a control.
    pub control: Option<Rect>,
    /// Where a slider's number, a keybind's key, or a list's choice goes, in the style's text
    /// colour, or a status's text, in the mark colour.
    pub value: Option<Rect>,
    pub value_align: Option<MenuAlign>,
    /// The square at the right end of a combo or multi-select with its arrow.
    pub arrow: Option<Rect>,
    /// The label text.
    pub text: Option<Rgba>,
    pub fill: Option<Rgba>,
    pub border: Option<Rgba>,
    /// The check mark, slider grab, arrow, line under the open tab, or text of a status.
    pub mark: Option<Rgba>,
}

/// A colour with its own alpha scaled by `alpha`.
pub fn rgba(hex: &str, alpha: f64) -> Rgba {
    let [r, g, b, a] = parse_hex_color(hex).unwrap_or([255; 4]);
    let alpha = (f64::from(a) / 255.0 * alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    [r, g, b, alpha]
}

pub fn layout_widget(widget: &MenuWidget, style: &MenuStyle) -> WidgetLayout {
    use MenuWidgetKind::*;
    let MenuWidget { x, y, w, h, .. } = *widget;
    let bounds = Rect::new(x, y, w, h);
    let named = !widget.label.trim().is_empty();
    // The widget's own colour brings its own alpha.
    let own = widget.color.as_deref().map(|hex| rgba(hex, 1.0));
    let mut out = WidgetLayout {
        label: None,
        // Only a label and a button take the widget's own alignment.
        align: match widget.kind {
            Label => widget.align.unwrap_or(MenuAlign::Left),
            Button => widget.align.unwrap_or(MenuAlign::Center),
            _ => MenuAlign::Left,
        },
        control: None,
        value: None,
        value_align: None,
        arrow: None,
        text: None,
        fill: None,
        border: None,
        mark: None,
    };
    if !matches!(widget.kind, Panel | Group | Separator) {
        out.text = Some(own.unwrap_or_else(|| rgba(&style.text, 1.0)));
    }
    if widget.kind.is_control() && widget.kind != Button {
        out.fill = Some(rgba(&style.text, 0.12));
    }
    if !matches!(
        widget.kind,
        Label | Separator | Group | Panel | Button | Keybind | ColorPicker
    ) {
        out.mark = Some(rgba(&style.accent, 1.0));
    }
    if widget.kind == Status {
        // Its own colour is for the text that changes.
        out.text = Some(rgba(&style.text, 1.0));
        out.mark = own.or(out.mark);
    }

    match widget.kind {
        Panel | Group => {
            out.control = Some(bounds);
            out.fill = Some(own.unwrap_or_else(|| rgba(&style.panel, style.opacity)));
            out.border = Some(rgba(&style.accent, 0.22));
            if widget.kind == Group && named && w > 24.0 && h >= 24.0 {
                out.label = Some(Rect::new(x + 12.0, y + 8.0, w - 24.0, ROW));
                out.text = Some(rgba(&style.accent, 1.0));
            }
        }
        Label => out.label = named.then_some(bounds),
        Separator => {
            out.control = Some(Rect::new(x, y + h / 2.0 - 0.5, w, 1.0));
            out.fill = Some(own.unwrap_or_else(|| rgba(&style.text, 0.18)));
        }
        Button => {
            out.control = Some(bounds);
            out.fill = Some(rgba(&style.accent, 0.22));
            out.label = named.then(|| bounds.inset());
        }
        Checkbox => {
            let side = CHECK.min(w).min(h);
            out.control = Some(Rect::new(x, y + (h - side) / 2.0, side, side));
            let used = side + GAP;
            out.label = (named && w > used).then(|| Rect::new(x + used, y, w - used, h));
        }
        Slider | IntSlider => {
            // The label and the number share a row above the slider, which takes the rest.
            let row = ROW.min(h / 2.0);
            let value_w = SLIDER_VALUE.min(w / 2.0);
            out.value = Some(Rect::new(x + w - value_w, y, value_w, row));
            out.value_align = Some(MenuAlign::Right);
            out.control = Some(Rect::new(x, y + row, w, h - row));
            let label_w = w - value_w - GAP;
            out.label = (named && label_w > 0.0).then(|| Rect::new(x, y, label_w, row));
        }
        // The pages share the control in equal widths.
        Tabs => out.control = Some(bounds),
        Keybind | Combo | MultiSelect | ColorPicker | Status => {
            let split = named && w >= SPLIT_MIN;
            let control_w = if split {
                ((w - GAP) * CONTROL_SHARE).round()
            } else {
                w
            };
            let control = Rect::new(x + w - control_w, y, control_w, h);
            out.label = split.then(|| Rect::new(x, y, w - GAP - control_w, h));
            if widget.kind == Status {
                out.value = Some(control);
                out.value_align = Some(if split {
                    MenuAlign::Right
                } else {
                    MenuAlign::Left
                });
                return out;
            }
            out.control = Some(control);
            if widget.kind == Keybind {
                out.value = Some(control.inset());
                out.value_align = Some(MenuAlign::Center);
            } else if widget.kind != ColorPicker {
                let arrow_w = h.min(control_w / 2.0);
                let value_w = (control_w - INSET - arrow_w).max(0.0);
                out.arrow = Some(Rect::new(x + w - arrow_w, y, arrow_w, h));
                out.value = Some(Rect::new(control.x + INSET, y, value_w, h));
                out.value_align = Some(MenuAlign::Left);
            }
        }
    }
    out
}

/// What a slider can be set to. Steps count from `min`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderRange {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    /// The decimals its value is shown with: those its range, step, and default need.
    pub places: usize,
}

pub fn slider_range(widget: &MenuWidget) -> SliderRange {
    let min = widget.min.unwrap_or(0.0);
    let max = widget.max.unwrap_or(100.0);
    let step = widget.step.unwrap_or(1.0);
    let places = [min, max, step, slider_default(widget)].map(decimals);
    SliderRange {
        min,
        max,
        step,
        places: places.into_iter().max().unwrap_or(0),
    }
}

pub fn slider_default(widget: &MenuWidget) -> f64 {
    let own = widget.default.as_ref().and_then(|value| value.as_f64());
    own.or(widget.min).unwrap_or(0.0)
}

fn decimals(value: f64) -> usize {
    (0..6)
        .find(|places| format!("{value:.places$}").parse() == Ok(value))
        .unwrap_or(6)
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_wbcore::menu::MenuTemplate;
    use serde_json::{Value, json};

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../../../../fixtures/menu/layout.json")).unwrap()
    }

    fn schema_2_fixture() -> Value {
        serde_json::from_str(include_str!("../../../../../fixtures/menu/layout-2.json")).unwrap()
    }

    fn assert_rect(found: Option<Rect>, expected: &Value, what: &str) {
        let found = found.map(|r| [r.x, r.y, r.w, r.h]);
        let expected: Option<[f64; 4]> = serde_json::from_value(expected.clone()).unwrap();
        let same = match (found, expected) {
            (Some(a), Some(b)) => a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.001),
            (a, b) => a == b,
        };
        assert!(same, "{what}: {found:?} is not {expected:?}");
    }

    #[test]
    fn layout_agrees_with_the_cases_shared_with_the_builder() {
        for fixture in [fixture(), schema_2_fixture()] {
            let template: MenuTemplate =
                serde_json::from_value(fixture["template"].clone()).unwrap();
            template.validate().unwrap();
            let cases = fixture["widgets"].as_array().unwrap();
            assert_eq!(cases.len(), template.widgets.len());
            for (widget, expected) in template.widgets.iter().zip(cases) {
                let id = &widget.id;
                assert_eq!(expected["id"], json!(id));
                let found = layout_widget(widget, &template.style);
                for (part, rect) in [
                    ("label", found.label),
                    ("control", found.control),
                    ("value", found.value),
                    ("arrow", found.arrow),
                ] {
                    assert_rect(rect, &expected[part], &format!("{id} {part}"));
                }
                assert_eq!(json!(found.align), expected["align"], "{id}");
                assert_eq!(json!(found.value_align), expected["value_align"], "{id}");
                for (part, color) in [
                    ("text", found.text),
                    ("fill", found.fill),
                    ("border", found.border),
                    ("mark", found.mark),
                ] {
                    assert_eq!(json!(color), expected[part], "{id} {part}");
                }
            }
        }
    }

    #[test]
    fn no_part_leaves_its_widget_however_small() {
        let style = MenuStyle::default();
        for kind in MenuWidgetKind::ALL {
            for (w, h) in [
                (8.0, 8.0),
                (20.0, 12.0),
                (47.0, 9.0),
                (48.0, 40.0),
                (300.0, 200.0),
            ] {
                let widget: MenuWidget = serde_json::from_value(json!({
                    "id": "a", "kind": kind, "label": "Label", "x": 5, "y": 7, "w": w, "h": h
                }))
                .unwrap();
                let found = layout_widget(&widget, &style);
                for part in [found.label, found.control, found.value, found.arrow] {
                    let Some(part) = part else { continue };
                    assert!(
                        part.w >= 0.0
                            && part.h >= 0.0
                            && part.x >= 5.0
                            && part.y >= 7.0
                            && part.x + part.w <= 5.0 + w + 0.001
                            && part.y + part.h <= 7.0 + h + 0.001,
                        "{kind:?} {w}x{h}: {part:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn slider_values_have_the_decimals_of_the_shared_cases() {
        for case in fixture()["steps"].as_array().unwrap() {
            let mut widget = json!({"id": "a", "kind": "slider", "x": 0, "y": 0, "w": 9, "h": 9});
            for field in ["min", "max", "step"] {
                if let Some(value) = case.get(field) {
                    widget[field] = value.clone();
                }
            }
            let range = slider_range(&serde_json::from_value(widget).unwrap());
            let text = format!("{:.*}", range.places, case["value"].as_f64().unwrap());
            assert_eq!(case["text"], text, "{case}");
        }
    }
}
