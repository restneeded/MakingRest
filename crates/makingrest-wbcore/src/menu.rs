//! Overlay menu templates: a small, versioned, machine-independent schema with local
//! file storage under `<state_dir>/menu-templates/<id>.json`.
//!
//! A template is the source of truth for the menu builder and for generated overlay code.
//! It holds no absolute paths: coordinates and sizes are logical pixels on its canvas.
//!
//! Schema 2 added tabs, whole-number sliders, multi-selects, colour pickers, live status text,
//! and the `page`, `visible_when`, and `enabled_when` fields. A schema 1 template is read as
//! schema 2 wherever it comes from, and its file is only rewritten when it is saved.

mod keys;
mod links;

pub use keys::{
    MAX_KEY_NAME, MENU_KEYS, MenuKey, RESERVED_BINDS, RESERVED_NUMBERED_BINDS, is_reserved_bind,
    menu_key,
};

use crate::error::TypedFailure;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const MENU_SCHEMA: u32 = 2;
pub const DEFAULT_TEMPLATE_ID: &str = "default";
pub const DEFAULT_CANVAS_WIDTH: f64 = 460.0;
pub const DEFAULT_CANVAS_HEIGHT: f64 = 560.0;
const MAX_SLUG: usize = 64;

/// The built-in menu template, used to seed an empty template store. It is compiled in so
/// the app and the CLI can seed the same template without a payload lookup.
const SEED_DEFAULT: &str = include_str!("../../../payload/templates/menu/default.json");

fn default_schema() -> u32 {
    MENU_SCHEMA
}

/// Everything schema 1 had means the same in schema 2, so moving up is only the number. Other
/// versions are kept for `diagnostics` to report.
fn migrate_schema<'de, D: Deserializer<'de>>(from: D) -> Result<u32, D::Error> {
    Ok(match u32::deserialize(from)? {
        1 => MENU_SCHEMA,
        other => other,
    })
}

fn default_canvas_width() -> f64 {
    DEFAULT_CANVAS_WIDTH
}

fn default_canvas_height() -> f64 {
    DEFAULT_CANVAS_HEIGHT
}

fn default_background() -> String {
    "#0E0E10".into()
}

fn default_panel() -> String {
    "#17171A".into()
}

fn default_text() -> String {
    "#F2F2F0".into()
}

fn default_accent() -> String {
    "#D7C7A3".into()
}

fn default_radius() -> f64 {
    6.0
}

fn default_opacity() -> f64 {
    0.94
}

/// The logical canvas a template lays its widgets out on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MenuCanvas {
    pub width: f64,
    pub height: f64,
}

impl Default for MenuCanvas {
    fn default() -> Self {
        Self {
            width: default_canvas_width(),
            height: default_canvas_height(),
        }
    }
}

/// Colours and rounding shared by every widget in a template. Colours are `#RRGGBB` or
/// `#RRGGBBAA`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MenuStyle {
    pub background: String,
    pub panel: String,
    pub text: String,
    pub accent: String,
    pub radius: f64,
    pub opacity: f64,
}

impl Default for MenuStyle {
    fn default() -> Self {
        Self {
            background: default_background(),
            panel: default_panel(),
            text: default_text(),
            accent: default_accent(),
            radius: default_radius(),
            opacity: default_opacity(),
        }
    }
}

/// Text alignment inside a widget's box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuAlign {
    Left,
    Center,
    Right,
}

/// The kinds of brick the builder offers and the overlay generator knows how to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuWidgetKind {
    Label,
    Checkbox,
    Slider,
    Keybind,
    Combo,
    Button,
    Separator,
    Group,
    Panel,
    /// A row of page names. Widgets go on a page with their `page` field.
    Tabs,
    /// A slider over whole numbers.
    IntSlider,
    /// A list in which any number of options can be on.
    MultiSelect,
    ColorPicker,
    /// Text the cheat changes while it runs.
    Status,
}

impl MenuWidgetKind {
    pub const ALL: [MenuWidgetKind; 14] = [
        MenuWidgetKind::Label,
        MenuWidgetKind::Checkbox,
        MenuWidgetKind::Slider,
        MenuWidgetKind::Keybind,
        MenuWidgetKind::Combo,
        MenuWidgetKind::Button,
        MenuWidgetKind::Separator,
        MenuWidgetKind::Group,
        MenuWidgetKind::Panel,
        MenuWidgetKind::Tabs,
        MenuWidgetKind::IntSlider,
        MenuWidgetKind::MultiSelect,
        MenuWidgetKind::ColorPicker,
        MenuWidgetKind::Status,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MenuWidgetKind::Label => "label",
            MenuWidgetKind::Checkbox => "checkbox",
            MenuWidgetKind::Slider => "slider",
            MenuWidgetKind::Keybind => "keybind",
            MenuWidgetKind::Combo => "combo",
            MenuWidgetKind::Button => "button",
            MenuWidgetKind::Separator => "separator",
            MenuWidgetKind::Group => "group",
            MenuWidgetKind::Panel => "panel",
            MenuWidgetKind::Tabs => "tabs",
            MenuWidgetKind::IntSlider => "int_slider",
            MenuWidgetKind::MultiSelect => "multi_select",
            MenuWidgetKind::ColorPicker => "color_picker",
            MenuWidgetKind::Status => "status",
        }
    }

    /// Whether the user can change or click it.
    pub fn is_control(self) -> bool {
        use MenuWidgetKind::*;
        !matches!(self, Label | Separator | Group | Panel | Status)
    }
}

/// How a keybind switches something on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuKeyMode {
    /// On while the key is down.
    #[default]
    Hold,
    /// Each press switches it on or off.
    Toggle,
    /// On whatever the key does.
    Always,
}

/// What a button does by itself, besides reporting its click.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuAction {
    /// Hides the menu.
    Close,
    /// Puts every setting back to its default.
    Reset,
    /// Writes the settings to a file beside the cheat.
    Save,
    /// Reads them back.
    Load,
}

/// The page of a tabs widget that a widget is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuPage {
    /// The id of the tabs widget.
    pub tabs: String,
    /// One of its options.
    pub name: String,
}

/// Something that is true or false while the menu runs: either what `control` is set to, or
/// whether a game is attached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuCondition {
    /// The id of a checkbox, keybind, combo, tabs, or multi-select.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    /// What the control has to be: true or false for a checkbox or keybind (none means true),
    /// the chosen option of a combo or tabs, or an option that is on in a multi-select (none
    /// means any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached: Option<bool>,
}

/// One brick on the canvas. `x`, `y`, `w`, and `h` are logical pixels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuWidget {
    pub id: String,
    pub kind: MenuWidgetKind,
    #[serde(default)]
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// How a keybind uses its key; none means hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<MenuKeyMode>,
    /// The name of this widget's member in the generated `State`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<String>,
    /// What a button does when it is clicked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MenuAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<MenuAlign>,
    /// Shown only while this page is open, and its tabs are shown themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<MenuPage>,
    /// Shown only while this holds. A hidden control keeps its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<MenuCondition>,
    /// Dimmed and not usable unless this holds. A disabled control keeps its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_when: Option<MenuCondition>,
}

impl MenuWidget {
    /// The key a keybind starts with. `key` is the field the inspector edits, so it wins
    /// over a `default` left by an older template.
    pub fn keybind_key(&self) -> Option<&'static MenuKey> {
        self.key.as_deref().and_then(menu_key)
    }
}

/// A complete overlay menu template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuTemplate {
    #[serde(default = "default_schema", deserialize_with = "migrate_schema")]
    pub schema: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub canvas: MenuCanvas,
    #[serde(default)]
    pub style: MenuStyle,
    #[serde(default)]
    pub widgets: Vec<MenuWidget>,
}

impl Default for MenuTemplate {
    fn default() -> Self {
        Self {
            schema: MENU_SCHEMA,
            id: "menu".into(),
            name: "Untitled menu".into(),
            canvas: MenuCanvas::default(),
            style: MenuStyle::default(),
            widgets: Vec::new(),
        }
    }
}

impl MenuTemplate {
    /// A fresh empty template with the default look and canvas.
    pub fn blank(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            ..Self::default()
        }
    }

    /// Checks every structural rule the builder and overlay generator rely on. The failure
    /// names every error, so one round of fixes is enough.
    pub fn validate(&self) -> Result<(), TypedFailure> {
        const SHOWN: usize = 6;
        let errors: Vec<String> = self
            .diagnostics()
            .into_iter()
            .filter(|found| found.severity == Severity::Error)
            .map(|found| found.message)
            .collect();
        if errors.is_empty() {
            return Ok(());
        }
        let mut message = errors[..errors.len().min(SHOWN)].join("; ");
        if errors.len() > SHOWN {
            message.push_str(&format!("; and {} more", errors.len() - SHOWN));
        }
        Err(invalid(message))
    }

    /// Every problem in the template, in template then widget order. The menu builder's
    /// `validateTemplate` applies the same rules while editing, and both are tested against
    /// `fixtures/menu/diagnostics.json`.
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        let mut found = Vec::new();
        let mut checks = Checks {
            widget: None,
            found: &mut found,
        };
        if self.schema != MENU_SCHEMA {
            checks.error(
                "schema",
                format!(
                    "menu template `{}` uses schema {}; this build supports schema {MENU_SCHEMA}",
                    self.id, self.schema
                ),
            );
        }
        if !valid_slug(&self.id) {
            checks.error(
                "id",
                format!(
                    "menu template id `{}` must be 1 to {MAX_SLUG} lowercase letters, digits, '-' or '_'",
                    self.id
                ),
            );
        }
        let name = self.name.trim();
        if name.is_empty() {
            checks.error("name", "a menu template needs a name");
        } else if name.chars().count() > 120 {
            checks.error("name", "a menu template name can be at most 120 characters");
        }
        check_canvas(&self.canvas, &mut checks);
        check_style(&self.style, &mut checks);

        let mut seen = std::collections::HashSet::new();
        let mut binds = std::collections::HashSet::new();
        for widget in &self.widgets {
            let mut checks = Checks {
                widget: Some(&widget.id),
                found: &mut found,
            };
            if !seen.insert(widget.id.as_str()) {
                checks.error("id", format!("duplicate widget id `{}`", widget.id));
            }
            if let Some(bind) = &widget.bind
                && !binds.insert(bind.as_str())
            {
                checks.error("bind", format!("duplicate bind name `{bind}`"));
            }
            check_widget(widget, &self.canvas, &mut checks);
            links::check_links(widget, self, &mut checks);
        }
        found
    }

    /// The first widget with this id.
    pub fn widget(&self, id: &str) -> Option<&MenuWidget> {
        self.widgets.iter().find(|widget| widget.id == id)
    }
}

/// How serious a diagnostic is. Only errors stop a template from being saved or built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

/// One problem in a template, tied to the field that has to change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    /// The widget it is about, or none for the template itself.
    pub widget: Option<String>,
    /// The JSON field, such as `max` or `style.accent`.
    pub field: String,
    pub message: String,
}

/// Collects what is found about one widget, or about the template itself.
struct Checks<'a> {
    widget: Option<&'a str>,
    found: &'a mut Vec<Diagnostic>,
}

impl Checks<'_> {
    fn add(&mut self, severity: Severity, field: &str, message: String) {
        self.found.push(Diagnostic {
            severity,
            widget: self.widget.map(str::to_string),
            field: field.to_string(),
            message,
        });
    }

    fn error(&mut self, field: &str, message: impl Into<String>) {
        self.add(Severity::Error, field, message.into());
    }

    fn warning(&mut self, field: &str, message: impl Into<String>) {
        self.add(Severity::Warning, field, message.into());
    }
}

fn check_canvas(canvas: &MenuCanvas, checks: &mut Checks) {
    for (field, name, value) in [
        ("canvas.width", "width", canvas.width),
        ("canvas.height", "height", canvas.height),
    ] {
        if !(160.0..=2000.0).contains(&value) {
            checks.error(
                field,
                format!("canvas {name} must be between 160 and 2000 logical pixels, not {value}"),
            );
        }
    }
}

fn check_style(style: &MenuStyle, checks: &mut Checks) {
    for (field, value) in [
        ("style.background", &style.background),
        ("style.panel", &style.panel),
        ("style.text", &style.text),
        ("style.accent", &style.accent),
    ] {
        if parse_hex_color(value).is_none() {
            checks.error(
                field,
                format!("{field} `{value}` is not a #RRGGBB or #RRGGBBAA colour"),
            );
        }
    }
    if !(0.0..=64.0).contains(&style.radius) {
        checks.error("style.radius", "style.radius must be between 0 and 64");
    }
    if !(0.0..=1.0).contains(&style.opacity) {
        checks.error("style.opacity", "style.opacity must be between 0 and 1");
    }
}

fn check_widget(widget: &MenuWidget, canvas: &MenuCanvas, checks: &mut Checks) {
    let id = &widget.id;
    if !valid_slug(id) {
        checks.error(
            "id",
            format!("widget id `{id}` must be lowercase letters, digits, '-' or '_'"),
        );
    }
    for (at_field, at, size_field, size, limit) in [
        ("x", widget.x, "w", widget.w, canvas.width),
        ("y", widget.y, "h", widget.h, canvas.height),
    ] {
        for (field, value) in [(at_field, at), (size_field, size)] {
            if !value.is_finite() {
                checks.error(
                    field,
                    format!("widget `{id}` {field} must be a finite number"),
                );
            }
        }
        if size <= 0.0 {
            checks.error(
                size_field,
                format!("widget `{id}` {size_field} must be greater than zero"),
            );
        }
        let end = at + size;
        if at < 0.0 {
            checks.error(
                at_field,
                format!("widget `{id}` starts at {at_field} {at}, outside the canvas"),
            );
        } else if end > limit + 0.001 {
            // The size is what has to change only when no position would fit.
            let field = if size > limit { size_field } else { at_field };
            checks.error(
                field,
                format!("widget `{id}` ends at {at_field} {end}, outside the canvas, which ends at {limit}"),
            );
        }
    }
    if let Some(z) = widget.z
        && !(-100..=100).contains(&z)
    {
        checks.error(
            "z",
            format!("widget `{id}` z-order {z} is outside -100 to 100"),
        );
    }
    if let Some(color) = &widget.color
        && parse_hex_color(color).is_none()
    {
        checks.error(
            "color",
            format!("widget `{id}` colour `{color}` is not a #RRGGBB or #RRGGBBAA colour"),
        );
    }
    for (field, value) in [
        ("min", widget.min),
        ("max", widget.max),
        ("step", widget.step),
    ] {
        if value.is_some_and(|value| !value.is_finite()) {
            checks.error(
                field,
                format!("widget `{id}` {field} must be a finite number"),
            );
        }
    }
    if widget.step.is_some_and(|step| step <= 0.0) {
        checks.error("step", format!("widget `{id}` step must be positive"));
    }
    if !matches!(
        widget.kind,
        MenuWidgetKind::Slider | MenuWidgetKind::IntSlider
    ) && let (Some(min), Some(max)) = (widget.min, widget.max)
        && max <= min
    {
        checks.error(
            "max",
            format!("widget `{id}` max ({max}) must be greater than min ({min})"),
        );
    }
    if let Some(options) = &widget.options {
        if options.is_empty() {
            checks.error(
                "options",
                format!("widget `{id}` needs at least one option"),
            );
        }
        if options.iter().any(|option| option.trim().is_empty()) {
            let what = match widget.kind {
                MenuWidgetKind::Tabs | MenuWidgetKind::MultiSelect => "option",
                _ => "combo option",
            };
            checks.error("options", format!("widget `{id}` has an empty {what}"));
        }
    }

    match widget.kind {
        MenuWidgetKind::Checkbox => {
            if widget.default.as_ref().is_some_and(|d| !d.is_boolean()) {
                checks.error(
                    "default",
                    format!("checkbox `{id}` default must be true or false"),
                );
            }
        }
        MenuWidgetKind::Slider => check_slider(widget, checks),
        MenuWidgetKind::IntSlider => check_int_slider(widget, checks),
        MenuWidgetKind::Combo | MenuWidgetKind::Tabs | MenuWidgetKind::MultiSelect => {
            check_choices(widget, checks);
        }
        MenuWidgetKind::Keybind => check_keybind(widget, checks),
        MenuWidgetKind::ColorPicker => {
            let color = |default: &Value| default.as_str().and_then(parse_hex_color);
            if widget.default.as_ref().is_some_and(|d| color(d).is_none()) {
                checks.error(
                    "default",
                    format!("color_picker `{id}` default must be a #RRGGBB or #RRGGBBAA colour"),
                );
            }
        }
        MenuWidgetKind::Status => {
            if widget.default.as_ref().is_some_and(|d| !d.is_string()) {
                checks.error("default", format!("status `{id}` default must be text"));
            }
        }
        other => {
            if widget.default.is_some() {
                checks.error(
                    "default",
                    format!("{} `{id}` does not use a default value", other.as_str()),
                );
            }
        }
    }
    if widget.mode.is_some() && widget.kind != MenuWidgetKind::Keybind {
        checks.error(
            "mode",
            format!("{} `{id}` does not use a key mode", widget.kind.as_str()),
        );
    }
    if widget.action.is_some() && widget.kind != MenuWidgetKind::Button {
        checks.error(
            "action",
            format!("{} `{id}` does not use an action", widget.kind.as_str()),
        );
    }
    if let Some(bind) = &widget.bind {
        check_bind(widget, bind, checks);
    }
}

fn check_keybind(widget: &MenuWidget, checks: &mut Checks) {
    let id = &widget.id;
    let text = widget.key.as_deref().unwrap_or_default().trim();
    let length = text.chars().count();
    let key = widget.keybind_key();
    if text.is_empty() {
        checks.error(
            "key",
            format!("keybind `{id}` needs a key, such as F1 or INSERT"),
        );
    } else if length > MAX_KEY_NAME {
        checks.error(
            "key",
            format!("keybind `{id}` key is {length} characters long; key names have at most {MAX_KEY_NAME}"),
        );
    } else if key.is_none() {
        checks.error(
            "key",
            format!("keybind `{id}` key `{text}` is not a known key, such as F1, INSERT or MOUSE4"),
        );
    }
    match (&widget.default, key) {
        (Some(Value::String(default)), Some(key)) if menu_key(default) != Some(key) => checks
            .warning(
                "default",
                format!("keybind `{id}` default is ignored; its key is {}", key.name),
            ),
        (None | Some(Value::String(_)), _) => {}
        (Some(_), _) => checks.error("default", format!("keybind `{id}` default must be text")),
    }
}

fn check_bind(widget: &MenuWidget, bind: &str, checks: &mut Checks) {
    use MenuWidgetKind::*;
    let id = &widget.id;
    if matches!(widget.kind, Label | Separator | Group | Panel) {
        checks.error(
            "bind",
            format!("{} `{id}` has no value to bind", widget.kind.as_str()),
        );
    } else if !valid_bind(bind) {
        checks.error(
            "bind",
            format!("bind name of `{id}` must be 1 to {MAX_SLUG} lowercase letters, digits or single '_', starting with a letter"),
        );
    } else if is_reserved_bind(bind) {
        checks.error(
            "bind",
            format!("bind name `{bind}` is reserved in the generated C++"),
        );
    }
}

fn check_slider(widget: &MenuWidget, checks: &mut Checks) {
    let (id, kind) = (&widget.id, widget.kind.as_str());
    let min = widget.min.unwrap_or(0.0);
    let max = widget.max.unwrap_or(100.0);
    if max <= min {
        checks.error(
            "max",
            format!("{kind} `{id}` max ({max}) must be greater than min ({min})"),
        );
    } else if let Some(step) = widget.step
        && step > max - min
    {
        checks.warning(
            "step",
            format!("{kind} `{id}` step ({step}) is larger than its whole range {min}..{max}"),
        );
    }
    let Some(default) = &widget.default else {
        return;
    };
    match default.as_f64() {
        None => checks.error("default", format!("{kind} `{id}` default must be a number")),
        // Against a backwards range every default is outside; only the range needs fixing.
        Some(value) if max > min && (value < min || value > max) => checks.error(
            "default",
            format!("{kind} `{id}` default {value} is outside {min}..{max}"),
        ),
        Some(_) => {}
    }
}

/// Whole numbers a C++ `int` can hold, and otherwise the rules of a slider.
fn check_int_slider(widget: &MenuWidget, checks: &mut Checks) {
    let id = &widget.id;
    let default = widget.default.as_ref().and_then(Value::as_f64);
    let mut whole = true;
    for (field, value) in [
        ("min", widget.min),
        ("max", widget.max),
        ("step", widget.step),
        ("default", default),
    ] {
        let fits =
            |n: f64| n.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&n);
        // One that is not finite has been reported already.
        if value.is_some_and(|n| n.is_finite() && !fits(n)) {
            whole = false;
            checks.error(
                field,
                format!(
                    "int_slider `{id}` {field} must be a whole number from {} to {}",
                    i32::MIN,
                    i32::MAX
                ),
            );
        }
    }
    if whole {
        check_slider(widget, checks);
    }
}

/// The options and default of a combo, tabs, or multi-select.
fn check_choices(widget: &MenuWidget, checks: &mut Checks) {
    let (id, kind) = (&widget.id, widget.kind.as_str());
    let Some(options) = &widget.options else {
        checks.error("options", format!("{kind} `{id}` needs an options list"));
        return;
    };
    let mut seen = std::collections::HashSet::new();
    if let Some(twice) = options.iter().find(|option| !seen.insert(option.as_str())) {
        // Pages and the options of a multi-select are found by name.
        let severity = match widget.kind {
            MenuWidgetKind::Combo => Severity::Warning,
            _ => Severity::Error,
        };
        checks.add(
            severity,
            "options",
            format!("{kind} `{id}` lists `{twice}` more than once"),
        );
    }
    let Some(default) = &widget.default else {
        return;
    };
    let several = widget.kind == MenuWidgetKind::MultiSelect;
    let chosen: Option<Vec<&str>> = match default {
        Value::String(text) if !several => Some(vec![text]),
        Value::Array(list) if several => list.iter().map(Value::as_str).collect(),
        _ => None,
    };
    let Some(chosen) = chosen else {
        let wanted = if several { "a list of text" } else { "text" };
        checks.error("default", format!("{kind} `{id}` default must be {wanted}"));
        return;
    };
    let unknown = |text: &&&str| !options.iter().any(|option| option == **text);
    if let Some(text) = chosen.iter().find(unknown)
        && !options.is_empty()
    {
        checks.error(
            "default",
            format!("{kind} `{id}` default `{text}` is not one of its options"),
        );
    }
}

/// Parses `#RRGGBB` or `#RRGGBBAA` into RGBA bytes.
pub fn parse_hex_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if hex.len() == 8 { byte(6)? } else { 255 },
    ])
}

/// Whether `text` is a safe template or widget id.
pub fn valid_slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_SLUG
        && text
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Whether `text` has the shape of a bind name. `is_reserved_bind` rules out more.
fn valid_bind(text: &str) -> bool {
    text.len() <= MAX_SLUG
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && !text.ends_with('_')
        && !text.contains("__")
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Makes a filesystem-safe template id from a display name.
pub fn slug_from_name(name: &str) -> String {
    let mut slug = String::new();
    let mut dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !slug.is_empty() {
                slug.push('-');
            }
            dash = false;
            slug.push(ch.to_ascii_lowercase());
        } else {
            dash = true;
        }
        if slug.len() >= MAX_SLUG {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() { "menu".into() } else { slug }
}

/// The folder holding every saved template.
pub fn store_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("menu-templates")
}

/// The file for one template id.
pub fn template_path(state_dir: &Path, id: &str) -> PathBuf {
    store_dir(state_dir).join(format!("{id}.json"))
}

/// A SHA-256 hex digest, used to pin a template snapshot to a run and a build.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn missing(spec: &str) -> TypedFailure {
    TypedFailure::new(
        "MenuTemplateMissing",
        format!("menu template `{spec}` was not found"),
        format!(
            "open Menus in the app and pick or recreate `{spec}`, or use `--menu-template default`"
        ),
    )
}

fn invalid(message: impl Into<String>) -> TypedFailure {
    TypedFailure::new(
        "MenuTemplateInvalid",
        message,
        "fix the highlighted field in the menu builder and save again",
    )
}

fn io_failure(path: &Path, action: &str, error: std::io::Error) -> TypedFailure {
    TypedFailure::new(
        "MenuTemplateIoFailed",
        format!("could not {action} {}: {error}", path.display()),
        "check the folder is writable and try again",
    )
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), TypedFailure> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_failure(parent, "create folder", e))?;
    }
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| io_failure(&tmp, "write", e))?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_failure(path, "replace", e));
    }
    Ok(())
}

/// Creates the template folder and seeds the built-in default template when it is absent.
pub fn ensure_store(state_dir: &Path) -> Result<(), TypedFailure> {
    let dir = store_dir(state_dir);
    std::fs::create_dir_all(&dir).map_err(|e| io_failure(&dir, "create folder", e))?;
    let path = template_path(state_dir, DEFAULT_TEMPLATE_ID);
    if !path.is_file() {
        let seed: MenuTemplate = serde_json::from_str(SEED_DEFAULT).map_err(|e| {
            TypedFailure::new(
                "MenuTemplateInvalid",
                format!("the built-in default menu template is not valid JSON: {e}"),
                "report this as a bug",
            )
        })?;
        seed.validate()?;
        let text = serde_json::to_string_pretty(&seed).map_err(|e| {
            TypedFailure::new("MenuTemplateInvalid", e.to_string(), "report this as a bug")
        })?;
        write_atomic(&path, format!("{text}\n").as_bytes())?;
    }
    Ok(())
}

fn parse_template_bytes(bytes: &[u8], label: &str) -> Result<MenuTemplate, TypedFailure> {
    let text =
        std::str::from_utf8(bytes).map_err(|e| invalid(format!("{label} is not UTF-8: {e}")))?;
    let template: MenuTemplate = serde_json::from_str(text)
        .map_err(|e| invalid(format!("{label} is not a valid menu template: {e}")))?;
    template.validate()?;
    Ok(template)
}

/// Reads, parses, validates, and hashes one template file.
pub fn read_template_file(path: &Path) -> Result<(MenuTemplate, Vec<u8>, String), TypedFailure> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            missing(&path.display().to_string())
        } else {
            io_failure(path, "read", e)
        }
    })?;
    let template = parse_template_bytes(&bytes, &path.display().to_string())?;
    let hash = sha256_hex(&bytes);
    Ok((template, bytes, hash))
}

/// Every readable template, and the files that could not be read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MenuTemplateList {
    pub templates: Vec<MenuTemplate>,
    pub broken: Vec<BrokenMenuTemplate>,
}

/// A stored file that is not a usable template. It is left as it is so it can be repaired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenMenuTemplate {
    /// The id the file name takes up. Saving a template under it would replace the file.
    pub id: String,
    pub path: String,
    pub error: String,
}

/// Lists every saved template, default first. A file that cannot be read is reported with
/// its path instead of hiding the rest of the store.
pub fn list_templates(state_dir: &Path) -> Result<MenuTemplateList, TypedFailure> {
    ensure_store(state_dir)?;
    let dir = store_dir(state_dir);
    let entries = std::fs::read_dir(&dir).map_err(|e| io_failure(&dir, "read folder", e))?;
    let mut templates = Vec::new();
    let mut broken = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match read_template_file(&path) {
            Ok((template, _, _)) => templates.push(template),
            Err(e) => broken.push(BrokenMenuTemplate {
                id: path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                path: path.display().to_string(),
                error: e.message,
            }),
        }
    }
    templates.sort_by(|a, b| {
        (a.id != DEFAULT_TEMPLATE_ID)
            .cmp(&(b.id != DEFAULT_TEMPLATE_ID))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    broken.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(MenuTemplateList { templates, broken })
}

/// Loads one template by id, seeding the store first.
pub fn load_template(state_dir: &Path, id: &str) -> Result<MenuTemplate, TypedFailure> {
    if !valid_slug(id) {
        return Err(invalid(format!("menu template id `{id}` is not a safe id")));
    }
    ensure_store(state_dir)?;
    let path = template_path(state_dir, id);
    if !path.is_file() {
        return Err(missing(id));
    }
    read_template_file(&path).map(|(template, _, _)| template)
}

/// Validates and saves a template under its id, atomically replacing an older file. Keys
/// are stored under their canonical names, without an older template's `default`.
pub fn save_template(
    state_dir: &Path,
    template: &MenuTemplate,
) -> Result<MenuTemplate, TypedFailure> {
    template.validate()?;
    ensure_store(state_dir)?;
    let mut normalized = template.clone();
    normalized.schema = MENU_SCHEMA;
    normalized.name = normalized.name.trim().to_string();
    for widget in &mut normalized.widgets {
        if let (MenuWidgetKind::Keybind, Some(key)) = (widget.kind, widget.keybind_key()) {
            widget.key = Some(key.name.to_string());
            widget.default = None;
        }
    }
    let text = serde_json::to_string_pretty(&normalized).map_err(|e| {
        TypedFailure::new("MenuTemplateInvalid", e.to_string(), "report this as a bug")
    })?;
    write_atomic(
        &template_path(state_dir, &normalized.id),
        format!("{text}\n").as_bytes(),
    )?;
    Ok(normalized)
}

/// Deletes a saved template. The built-in default stays available for new runs.
pub fn delete_template(state_dir: &Path, id: &str) -> Result<(), TypedFailure> {
    if !valid_slug(id) {
        return Err(invalid(format!("menu template id `{id}` is not a safe id")));
    }
    if id == DEFAULT_TEMPLATE_ID {
        return Err(TypedFailure::new(
            "MenuTemplateBuiltIn",
            "the built-in default menu template cannot be deleted",
            "duplicate it and edit the copy instead",
        ));
    }
    ensure_store(state_dir)?;
    let path = template_path(state_dir, id);
    if !path.is_file() {
        return Err(missing(id));
    }
    std::fs::remove_file(&path).map_err(|e| io_failure(&path, "delete", e))
}

/// Copies a template under a new id. Without a name the copy is called `<name> copy`.
pub fn duplicate_template(
    state_dir: &Path,
    id: &str,
    name: Option<&str>,
) -> Result<MenuTemplate, TypedFailure> {
    let source = load_template(state_dir, id)?;
    let new_name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{} copy", source.name));
    let base = slug_from_name(&new_name);
    let mut candidate = base.clone();
    let mut suffix = 2;
    while template_path(state_dir, &candidate).exists() {
        let tail = format!("-{suffix}");
        let mut stem: String = base.chars().take(MAX_SLUG - tail.len()).collect();
        stem = stem.trim_end_matches('-').to_string();
        candidate = format!("{stem}{tail}");
        suffix += 1;
    }
    let copy = MenuTemplate {
        schema: MENU_SCHEMA,
        id: candidate,
        name: new_name,
        canvas: source.canvas,
        style: source.style,
        widgets: source.widgets,
    };
    save_template(state_dir, &copy)
}

fn load_spec_bytes(state_dir: &Path, spec: &str) -> Result<(Vec<u8>, String), TypedFailure> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(invalid("no menu template was named"));
    }
    if valid_slug(spec) {
        ensure_store(state_dir)?;
        let path = template_path(state_dir, spec);
        if !path.is_file() {
            return Err(missing(spec));
        }
        let bytes = std::fs::read(&path).map_err(|e| io_failure(&path, "read", e))?;
        let label = path.display().to_string();
        parse_template_bytes(&bytes, &label)?;
        return Ok((bytes, label));
    }
    let path = Path::new(spec);
    if path.is_file() {
        let bytes = std::fs::read(path).map_err(|e| io_failure(path, "read", e))?;
        let label = path.display().to_string();
        parse_template_bytes(&bytes, &label)?;
        return Ok((bytes, label));
    }
    Err(missing(spec))
}

/// Resolves a template by id under `<state_dir>/menu-templates` or by file path, returning
/// the validated template, its exact bytes, and a SHA-256 of those bytes.
pub fn load_template_spec(
    state_dir: &Path,
    spec: &str,
) -> Result<(MenuTemplate, Vec<u8>, String), TypedFailure> {
    let (bytes, label) = load_spec_bytes(state_dir, spec)?;
    let template = parse_template_bytes(&bytes, &label)?;
    let hash = sha256_hex(&bytes);
    Ok((template, bytes, hash))
}

/// Copies a template's exact JSON bytes into a run snapshot. Later edits to the saved
/// template do not change a run that already pinned it.
pub fn snapshot_template(
    state_dir: &Path,
    spec: &str,
    dest: &Path,
) -> Result<(MenuTemplate, String), TypedFailure> {
    let (template, bytes, hash) = load_template_spec(state_dir, spec)?;
    write_atomic(dest, &bytes)?;
    Ok((template, hash))
}

/// Reads a pinned snapshot and checks its hash when one is stored.
pub fn verify_snapshot(path: &Path, expected_hash: Option<&str>) -> Result<String, TypedFailure> {
    let bytes = std::fs::read(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            TypedFailure::new(
                "MenuTemplateMissing",
                format!("the run's menu template snapshot {} is missing", path.display()),
                "open Menus in the app and recreate the template, then resume with `--menu-template <id>`",
            )
        } else {
            io_failure(path, "read", e)
        }
    })?;
    parse_template_bytes(&bytes, &path.display().to_string())?;
    let hash = sha256_hex(&bytes);
    if let Some(expected) = expected_hash
        && !expected.eq_ignore_ascii_case(&hash)
    {
        return Err(TypedFailure::new(
            "MenuTemplateChanged",
            format!(
                "the pinned menu template {} changed after the run started",
                path.display()
            ),
            "restore the snapshot, or resume with `--menu-template <id>` to pin a new copy",
        ));
    }
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VALID_FIXTURE: &str = include_str!("../../../fixtures/menu/valid.json");
    const INVALID_FIXTURE: &str = include_str!("../../../fixtures/menu/invalid-out-of-bounds.json");

    fn slider(id: &str, x: f64) -> MenuWidget {
        MenuWidget {
            id: id.into(),
            kind: MenuWidgetKind::Slider,
            label: "Smoothing".into(),
            x,
            y: 40.0,
            w: 200.0,
            h: 32.0,
            group: None,
            z: None,
            default: Some(json!(5.0)),
            min: Some(1.0),
            max: Some(10.0),
            step: Some(0.5),
            options: None,
            key: None,
            mode: None,
            bind: None,
            action: None,
            color: None,
            align: None,
            page: None,
            visible_when: None,
            enabled_when: None,
        }
    }

    #[test]
    fn default_template_is_valid_and_seeded_first() {
        let dir = tempfile::tempdir().unwrap();
        let templates = list_templates(dir.path()).unwrap().templates;
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].id, DEFAULT_TEMPLATE_ID);
        assert!(!templates[0].widgets.is_empty());
        assert!(template_path(dir.path(), DEFAULT_TEMPLATE_ID).is_file());
        assert!(
            templates[0]
                .widgets
                .iter()
                .any(|w| w.kind == MenuWidgetKind::Checkbox),
            "the seed should show the main brick kinds"
        );
        assert!(
            templates[0]
                .widgets
                .iter()
                .any(|w| w.kind == MenuWidgetKind::Slider)
        );
    }

    #[test]
    fn fixtures_round_trip_and_invalid_out_of_bounds_is_rejected() {
        let valid: MenuTemplate = serde_json::from_str(VALID_FIXTURE).unwrap();
        valid.validate().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let saved = save_template(dir.path(), &valid).unwrap();
        assert_eq!(saved.id, valid.id);
        let loaded = load_template(dir.path(), &valid.id).unwrap();
        assert_eq!(loaded, valid);

        let invalid: MenuTemplate = serde_json::from_str(INVALID_FIXTURE).unwrap();
        let err = invalid.validate().unwrap_err();
        assert_eq!(err.code, "MenuTemplateInvalid");
        assert!(err.message.contains("outside"), "{}", err.message);
    }

    #[test]
    fn validation_rejects_duplicate_ids_and_bad_kind_fields() {
        let mut template = MenuTemplate::blank("test-menu", "Test menu");
        template.widgets = vec![slider("same", 10.0), slider("same", 30.0)];
        let err = template.validate().unwrap_err();
        assert!(
            err.message.contains("duplicate widget id"),
            "{}",
            err.message
        );

        let mut bad = MenuTemplate::blank("test-menu", "Test menu");
        bad.widgets = vec![slider("range", 10.0)];
        bad.widgets[0].default = Some(json!(50.0));
        let err = bad.validate().unwrap_err();
        assert!(err.message.contains("outside"), "{}", err.message);

        let mut combo = MenuTemplate::blank("test-menu", "Test menu");
        combo.widgets = vec![
            serde_json::from_value(json!({
                "id": "style", "kind": "combo", "label": "Style", "x": 10, "y": 10, "w": 180, "h": 30,
                "options": ["Boxes", "Skeleton"], "default": "Triangle"
            }))
            .unwrap(),
        ];
        assert!(
            combo
                .validate()
                .unwrap_err()
                .message
                .contains("not one of its options")
        );
    }

    /// Shared with the menu builder's `menu-model.test.ts`, so both sides find the same.
    const DIAGNOSTIC_CASES: &str = include_str!("../../../fixtures/menu/diagnostics.json");

    #[derive(Deserialize)]
    struct DiagnosticCase {
        name: String,
        template: MenuTemplate,
        expect: Vec<Diagnostic>,
    }

    #[test]
    fn diagnostics_match_the_cases_shared_with_the_builder() {
        let cases: Vec<DiagnosticCase> = serde_json::from_str(DIAGNOSTIC_CASES).unwrap();
        for case in cases {
            assert_eq!(case.template.diagnostics(), case.expect, "{}", case.name);
            let blocked = case.expect.iter().any(|d| d.severity == Severity::Error);
            assert_eq!(case.template.validate().is_err(), blocked, "{}", case.name);
        }
    }

    /// The rules for keys, binds and actions, for the builder to share as well.
    const KEYBIND_CASES: &str = include_str!("../../../fixtures/menu/keybind-diagnostics.json");

    #[test]
    fn keys_binds_and_actions_are_checked() {
        let cases: Vec<DiagnosticCase> = serde_json::from_str(KEYBIND_CASES).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            assert_eq!(case.template.diagnostics(), case.expect, "{}", case.name);
        }
    }

    /// Schema 2 kinds, pages and conditions, for the builder to share as well.
    const SCHEMA_2_CASES: &str = include_str!("../../../fixtures/menu/diagnostics-2.json");

    #[test]
    fn schema_2_kinds_pages_and_conditions_are_checked() {
        let cases: Vec<DiagnosticCase> = serde_json::from_str(SCHEMA_2_CASES).unwrap();
        for case in &cases {
            assert_eq!(case.template.diagnostics(), case.expect, "{}", case.name);
        }
        for kind in MenuWidgetKind::ALL {
            assert_eq!(json!(kind), kind.as_str());
        }
    }

    #[test]
    fn schema_1_templates_are_read_as_schema_2_and_rewritten_only_when_saved() {
        let dir = tempfile::tempdir().unwrap();
        ensure_store(dir.path()).unwrap();
        let path = template_path(dir.path(), "fixture-valid");
        let old: Value = serde_json::from_str(VALID_FIXTURE).unwrap();
        assert_eq!(old["schema"], 1, "the fixture stands for an older file");
        std::fs::write(&path, VALID_FIXTURE).unwrap();

        let loaded = load_template(dir.path(), "fixture-valid").unwrap();
        assert_eq!(loaded.schema, MENU_SCHEMA);
        assert_eq!(loaded.diagnostics(), []);
        assert_eq!(list_templates(dir.path()).unwrap().templates.len(), 2);
        // Nothing but the version changes. Numbers are compared as numbers, since 460 is
        // written as 460.0.
        let mut expected = old.clone();
        expected["schema"] = json!(MENU_SCHEMA);
        assert_eq!(
            serde_json::from_value::<MenuTemplate>(expected).unwrap(),
            loaded
        );

        // A run's snapshot keeps its exact bytes, so its pinned hash still holds.
        let pinned = dir.path().join("menu.json");
        let (_, hash) = snapshot_template(dir.path(), "fixture-valid", &pinned).unwrap();
        assert_eq!(std::fs::read_to_string(&pinned).unwrap(), VALID_FIXTURE);
        assert_eq!(verify_snapshot(&pinned, Some(&hash)).unwrap(), hash);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), VALID_FIXTURE);

        save_template(dir.path(), &loaded).unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["schema"], MENU_SCHEMA);
        for field in ["page", "visible_when", "enabled_when"] {
            assert!(saved["widgets"][0].get(field).is_none(), "{field}");
        }

        for schema in [0, MENU_SCHEMA + 1] {
            let text = json!({"schema": schema, "id": "other", "name": "Other"}).to_string();
            std::fs::write(template_path(dir.path(), "other"), text).unwrap();
            let message = load_template(dir.path(), "other").unwrap_err().message;
            assert!(message.contains("supports schema 2"), "{message}");
        }
    }

    #[test]
    fn schema_2_fields_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let text = include_str!("../../../fixtures/menu/widgets.json");
        let template: MenuTemplate = serde_json::from_str(text).unwrap();
        assert_eq!(template.diagnostics(), []);
        for kind in MenuWidgetKind::ALL {
            assert!(template.widgets.iter().any(|w| w.kind == kind), "{kind:?}");
        }
        assert_eq!(save_template(dir.path(), &template).unwrap(), template);
        assert_eq!(load_template(dir.path(), &template.id).unwrap(), template);
    }

    #[test]
    fn cpp_keywords_and_header_macros_cannot_be_binds() {
        let mut template = MenuTemplate::blank("test-menu", "Test menu");
        template.widgets = vec![slider("speed", 10.0)];
        for bind in ["class", "float", "xor_eq", "near", "small", "rad1", "stc32"] {
            template.widgets[0].bind = Some(bind.into());
            let message = template.validate().unwrap_err().message;
            assert!(message.contains("reserved"), "{bind}: {message}");
        }
        for bind in ["aim_speed", "classes", "near_plane", "rad", "x1"] {
            template.widgets[0].bind = Some(bind.into());
            template.validate().unwrap();
        }
    }

    #[test]
    fn the_inspector_key_wins_and_is_saved_under_its_canonical_name() {
        let dir = tempfile::tempdir().unwrap();
        let template: MenuTemplate = serde_json::from_value(json!({
            "id": "keys", "name": "Keys",
            "widgets": [{
                "id": "aim", "kind": "keybind", "x": 0, "y": 0, "w": 100, "h": 30,
                "key": "page up", "default": "F1", "mode": "toggle", "bind": "aim_key"
            }]
        }))
        .unwrap();
        assert_eq!(template.widgets[0].keybind_key().unwrap().name, "PAGEUP");
        assert_eq!(template.diagnostics()[0].severity, Severity::Warning);

        let saved = save_template(dir.path(), &template).unwrap();
        assert_eq!(saved.widgets[0].key.as_deref(), Some("PAGEUP"));
        assert_eq!(saved.widgets[0].default, None);
        assert_eq!(saved.widgets[0].mode, Some(MenuKeyMode::Toggle));
        assert!(saved.diagnostics().is_empty());
        assert_eq!(load_template(dir.path(), "keys").unwrap(), saved);
    }

    #[test]
    fn validation_reports_every_error_at_once_and_ignores_warnings() {
        let mut template = MenuTemplate::blank("test-menu", " ");
        template.style.accent = "gold".into();
        template.widgets = vec![slider("range", 10.0), slider("place", 400.0)];
        template.widgets[0].max = Some(1.0);
        let found: Vec<(Option<String>, String)> = template
            .diagnostics()
            .into_iter()
            .map(|d| (d.widget, d.field))
            .collect();
        assert_eq!(
            found,
            [
                (None, "name".to_string()),
                (None, "style.accent".to_string()),
                (Some("range".to_string()), "max".to_string()),
                (Some("place".to_string()), "x".to_string()),
            ]
        );
        let message = template.validate().unwrap_err().message;
        for part in [
            "needs a name",
            "style.accent",
            "`range` max",
            "`place` ends",
        ] {
            assert!(message.contains(part), "{part} missing from: {message}");
        }

        template.widgets = (0..9).map(|n| slider(&format!("s{n}"), f64::NAN)).collect();
        let message = template.validate().unwrap_err().message;
        assert!(message.ends_with("; and 5 more"), "{message}");

        let mut warned = MenuTemplate::blank("test-menu", "Test menu");
        warned.widgets = vec![slider("coarse", 10.0)];
        warned.widgets[0].step = Some(20.0);
        assert_eq!(warned.diagnostics()[0].severity, Severity::Warning);
        warned.validate().unwrap();
    }

    #[test]
    fn broken_files_are_listed_beside_the_good_templates_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        save_template(dir.path(), &MenuTemplate::blank("good", "Good")).unwrap();
        let cut = template_path(dir.path(), "cut-off");
        std::fs::write(&cut, "{\"schema\": 1, \"id\": \"cut-").unwrap();
        let wrong = template_path(dir.path(), "wrong");
        std::fs::write(&wrong, INVALID_FIXTURE).unwrap();

        let list = list_templates(dir.path()).unwrap();
        let ids: Vec<&str> = list.templates.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, [DEFAULT_TEMPLATE_ID, "good"]);
        let broken: Vec<(&str, &str)> = list
            .broken
            .iter()
            .map(|b| (b.id.as_str(), b.path.as_str()))
            .collect();
        let (cut_path, wrong_path) = (cut.display().to_string(), wrong.display().to_string());
        assert_eq!(
            broken,
            [
                ("cut-off", cut_path.as_str()),
                ("wrong", wrong_path.as_str())
            ]
        );
        assert!(
            list.broken[0].error.contains("not a valid menu template"),
            "{}",
            list.broken[0].error
        );
        assert!(
            list.broken[1].error.contains("outside"),
            "{}",
            list.broken[1].error
        );
        assert_eq!(std::fs::read_to_string(&wrong).unwrap(), INVALID_FIXTURE);

        // A broken default is reported too, and is not replaced by the built-in one.
        std::fs::write(template_path(dir.path(), DEFAULT_TEMPLATE_ID), "oops").unwrap();
        let list = list_templates(dir.path()).unwrap();
        assert_eq!(list.templates.len(), 1);
        assert_eq!(list.broken.len(), 3);
    }

    #[test]
    fn save_list_duplicate_and_delete_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let template = MenuTemplate {
            widgets: vec![slider("smooth", 20.0)],
            ..MenuTemplate::blank("my-menu", "My menu")
        };
        let saved = save_template(dir.path(), &template).unwrap();
        assert_eq!(saved.name, "My menu");
        let list = list_templates(dir.path()).unwrap().templates;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, DEFAULT_TEMPLATE_ID);
        assert_eq!(list[1].id, "my-menu");

        let copy = duplicate_template(dir.path(), "my-menu", Some("My menu copy")).unwrap();
        assert_eq!(copy.id, "my-menu-copy");
        assert_eq!(copy.name, "My menu copy");
        assert_eq!(copy.widgets, template.widgets);
        let copy2 = duplicate_template(dir.path(), "my-menu", None).unwrap();
        assert_eq!(copy2.id, "my-menu-copy-2");
        assert!(copy2.name.ends_with("copy"));

        delete_template(dir.path(), &copy.id).unwrap();
        assert_eq!(list_templates(dir.path()).unwrap().templates.len(), 3);
        assert_eq!(
            delete_template(dir.path(), DEFAULT_TEMPLATE_ID)
                .unwrap_err()
                .code,
            "MenuTemplateBuiltIn"
        );
        // No temporary files are left behind.
        for entry in std::fs::read_dir(store_dir(dir.path())).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(name.ends_with(".json"), "{name}");
            assert!(!name.contains(".tmp-"), "{name}");
        }
    }

    #[test]
    fn spec_resolution_snapshots_and_reports_missing_with_a_fix() {
        let dir = tempfile::tempdir().unwrap();
        let (template, _, hash) = load_template_spec(dir.path(), DEFAULT_TEMPLATE_ID).unwrap();
        assert_eq!(template.id, DEFAULT_TEMPLATE_ID);
        assert_eq!(hash.len(), 64);

        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("fixtures")
            .join("menu")
            .join("valid.json");
        let (from_path, _, _) = load_template_spec(dir.path(), &fixture.to_string_lossy()).unwrap();
        assert_eq!(from_path.id, "fixture-valid");

        let missing = load_template_spec(dir.path(), "not-here").unwrap_err();
        assert_eq!(missing.code, "MenuTemplateMissing");
        assert!(missing.fix.contains("Menus"), "{}", missing.fix);

        let dest = dir
            .path()
            .join("runs")
            .join("r1")
            .join("workbench")
            .join("menu.json");
        let (snap, snap_hash) = snapshot_template(dir.path(), DEFAULT_TEMPLATE_ID, &dest).unwrap();
        assert_eq!(snap.id, DEFAULT_TEMPLATE_ID);
        assert_eq!(snap_hash, hash);
        assert_eq!(verify_snapshot(&dest, Some(&hash)).unwrap(), hash);
        assert_eq!(
            verify_snapshot(&dest, Some("deadbeef")).unwrap_err().code,
            "MenuTemplateChanged"
        );
    }

    #[test]
    fn slugs_are_safe_and_stable() {
        assert_eq!(slug_from_name("My Cool Menu!"), "my-cool-menu");
        assert_eq!(slug_from_name("  "), "menu");
        assert_eq!(slug_from_name("A".repeat(100).as_str()).len(), MAX_SLUG);
        assert!(valid_slug("default"));
        assert!(valid_slug("menu-2"));
        assert!(!valid_slug("../escape"));
        assert!(!valid_slug("Upper"));
    }
}
