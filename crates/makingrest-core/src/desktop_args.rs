//! Reads desktop tool calls in the shapes models bring from other computer use tools.
//!
//! Models learn computer use on more than one convention: a single tool with an `action`
//! field and `coordinate: [x, y]`, key names from xdotool such as `Return`, keys given as a
//! list, a scroll given as a direction and an amount, batch steps written flat. A call in
//! any of those shapes means the same as one in ours, so it is read as ours instead of
//! failing, which cost a round trip for every mistake and taught the model nothing.
//!
//! Only spellings that cannot mean anything else are taken as tool names on their own;
//! short words such as `type`, `key`, or `wait` are read only as the action of a
//! `computer` call or a batch step, where they cannot be another tool.

use crate::desktop::{
    APP_TOOL, BATCH_TOOL, BROWSER_TOOL, CLICK_TOOL, CLOSE_TOOL, DRAG_TOOL, FOCUS_TOOL, HOVER_TOOL,
    KEY_TOOL, LIST_WINDOWS_TOOL, RECORD_TOOL, SCREENSHOT_TOOL, SCROLL_TOOL, TYPE_TOOL,
    UI_TREE_TOOL, WAIT_TOOL,
};
use makingrest_control::parse_combo;
use serde_json::{Map, Value, json};

/// The one-tool convention: `computer` with an `action` field.
pub const COMPUTER_TOOLS: [&str; 3] = ["computer", "computer_use", "desktop"];

/// Most single key presses one `press_key` call makes, repeats included.
pub const MAX_PRESSES: usize = 50;

/// The desktop tool a top level tool name means, under any spelling that cannot be
/// another tool.
pub fn tool_name(name: &str) -> Option<&'static str> {
    let n = squash(name);
    let tool = match n.as_str() {
        "click" | "left_click" | "mouse_click" | "right_click" | "middle_click"
        | "double_click" | "triple_click" | "click_element" => CLICK_TOOL,
        "type_text" | "input_text" | "enter_text" | "type_into" => TYPE_TOOL,
        "press_key" | "press_keys" | "keypress" | "key_press" | "hotkey" | "send_keys" => KEY_TOOL,
        "scroll" | "mouse_scroll" | "scroll_wheel" => SCROLL_TOOL,
        "drag" | "left_click_drag" | "drag_and_drop" | "mouse_drag" => DRAG_TOOL,
        "hover" | "mouse_move" | "move_mouse" | "mouse_over" => HOVER_TOOL,
        "focus_window" | "activate_window" | "switch_window" | "switch_to_window" => FOCUS_TOOL,
        "wait_for_screen" | "wait_for" | "wait_until" | "wait_for_text" | "wait_for_element" => {
            WAIT_TOOL
        }
        "desktop_batch" | "computer_batch" => BATCH_TOOL,
        "close_window" => CLOSE_TOOL,
        "screenshot" | "take_screenshot" | "capture_screen" | "screen_capture" | "zoom" => {
            SCREENSHOT_TOOL
        }
        "record_screen" | "screen_record" | "record_window" | "screen_recording" => RECORD_TOOL,
        "ui_tree" | "accessibility_tree" | "get_ui_tree" => UI_TREE_TOOL,
        "list_windows" | "get_windows" => LIST_WINDOWS_TOOL,
        "open_app" | "launch_app" | "open_application" | "start_app" => APP_TOOL,
        "open_browser" | "open_url" => BROWSER_TOOL,
        _ => return None,
    };
    Some(tool)
}

/// The desktop tool an action name means inside a `computer` call or a batch step,
/// where the short words are safe too.
fn action_name(name: &str) -> Option<&'static str> {
    if let Some(tool) = tool_name(name) {
        return Some(tool);
    }
    let tool = match squash(name).as_str() {
        "tap" => CLICK_TOOL,
        "type" | "write" | "text" | "input" => TYPE_TOOL,
        "key" | "keys" | "press" | "shortcut" => KEY_TOOL,
        "wheel" => SCROLL_TOOL,
        "move" | "move_to" | "mouse_position" => HOVER_TOOL,
        "focus" | "bring_to_front" => FOCUS_TOOL,
        "wait" | "sleep" | "pause" => WAIT_TOOL,
        "close" => CLOSE_TOOL,
        "capture" | "look" => SCREENSHOT_TOOL,
        "record" => RECORD_TOOL,
        "inspect" | "elements" | "find_element" | "find_elements" => UI_TREE_TOOL,
        "windows" => LIST_WINDOWS_TOOL,
        "launch" | "open" => APP_TOOL,
        "navigate" | "browse" => BROWSER_TOOL,
        _ => return None,
    };
    Some(tool)
}

/// Whether a top level tool name is a desktop tool under some spelling.
pub fn is_desktop_name(name: &str) -> bool {
    tool_name(name).is_some() || COMPUTER_TOOLS.contains(&squash(name).as_str())
}

/// What a call means: the desktop tool and its arguments in the shape that tool reads.
/// An error says what was wrong when the call is a `computer` call without a usable
/// action, and None means the name is not a desktop tool at all.
pub fn read_call(name: &str, args: &Value) -> Option<Result<(&'static str, Value), String>> {
    if COMPUTER_TOOLS.contains(&squash(name).as_str()) {
        let Some(action) = args.get("action").and_then(Value::as_str) else {
            return Some(Err(format!(
                "{name} needs an action, such as left_click, type, key, scroll, or screenshot. The desktop tools can also be called by name: click, type_text, press_key, scroll, screenshot"
            )));
        };
        let Some(tool) = action_name(action) else {
            return Some(Err(format!(
                "`{action}` is not a desktop action. Use click, type_text, press_key, scroll, drag, hover, screenshot, record_screen, ui_tree, or desktop_batch"
            )));
        };
        let mut rest = args.as_object().cloned().unwrap_or_default();
        rest.remove("action");
        return Some(Ok((
            tool,
            arguments(tool, name_presets(action), Value::Object(rest)),
        )));
    }
    let tool = tool_name(name)?;
    Some(Ok((
        tool,
        arguments(tool, name_presets(name), args.clone()),
    )))
}

/// Arguments a name carries on its own: a right click is a click with the right button.
fn name_presets(name: &str) -> Map<String, Value> {
    let preset = match squash(name).as_str() {
        "right_click" => json!({"button": "right"}),
        "middle_click" => json!({"button": "middle"}),
        "double_click" => json!({"clicks": 2}),
        "triple_click" => json!({"clicks": 3}),
        _ => json!({}),
    };
    preset.as_object().cloned().unwrap_or_default()
}

/// Lower case, with dashes, spaces, and camel case humps read as underscores, so
/// `leftClick`, `Left-Click`, and `left click` are all `left_click`.
fn squash(name: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in name.trim().chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        match c {
            '-' | ' ' | '.' => out.push('_'),
            _ => out.push(c.to_ascii_lowercase()),
        }
    }
    out
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

/// A point written as `[x, y]`, `{x, y}`, or `"x, y"`.
fn pair(v: &Value) -> Option<(f64, f64)> {
    match v {
        Value::Array(a) if a.len() == 2 => Some((num(&a[0])?, num(&a[1])?)),
        Value::Object(o) => Some((num(o.get("x")?)?, num(o.get("y")?)?)),
        Value::String(s) => {
            let inner = s
                .trim()
                .trim_start_matches(['(', '['])
                .trim_end_matches([')', ']']);
            let mut parts = inner.split(',').map(|p| p.trim().parse::<f64>());
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Ok(x)), Some(Ok(y)), None) => Some((x, y)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn take(out: &mut Map<String, Value>, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .find_map(|k| out.remove(*k))
        .filter(|v| !v.is_null())
}

fn set_number(out: &mut Map<String, Value>, key: &str, value: f64) {
    out.insert(key.into(), json!(value.round() as i64));
}

/// `x` and `y` as numbers, from any of the ways a point is written.
fn point(out: &mut Map<String, Value>) {
    for key in ["x", "y"] {
        if let Some(n) = out.get(key).and_then(num) {
            set_number(out, key, n);
        }
    }
    if out.get("x").is_some_and(Value::is_number) && out.get("y").is_some_and(Value::is_number) {
        return;
    }
    let keys = [
        "coordinate",
        "coordinates",
        "coords",
        "position",
        "point",
        "pos",
        "location",
        "at",
        "xy",
    ];
    if let Some((x, y)) = take(out, &keys).as_ref().and_then(pair) {
        set_number(out, "x", x);
        set_number(out, "y", y);
    }
}

/// `element` as an id like `e7`, from a number, `"7"`, `"[e7]"`, or the other names an
/// element reference goes by.
fn element(out: &mut Map<String, Value>) {
    let keys = [
        "element",
        "element_id",
        "elementId",
        "element_ref",
        "ref",
        "id",
        "target",
    ];
    let Some(found) = take(out, &keys) else {
        return;
    };
    let text = match &found {
        Value::Number(n) => format!("e{n}"),
        Value::String(s) => {
            let s = s
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim();
            if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
                format!("e{s}")
            } else {
                s.to_string()
            }
        }
        _ => return,
    };
    if !text.is_empty() {
        out.insert("element".into(), json!(text));
    }
}

fn window(out: &mut Map<String, Value>) {
    if !out.contains_key("window")
        && let Some(title) = take(out, &["window_title", "title", "window_name"])
    {
        out.insert("window".into(), title);
    }
    // A number is an id, not a title. Written as a string it could be either, and a game
    // may well be called 2048.
    if out.get("window").is_some_and(Value::is_number)
        && let Some(id) = out.remove("window")
    {
        out.entry("window_id").or_insert(id);
    }
    if let Some(id) = take(
        out,
        &["window_id", "windowId", "window_handle", "hwnd", "handle"],
    ) {
        out.insert("window_id".into(), id);
    }
}

fn clicks(out: &mut Map<String, Value>) {
    if out.get("button").and_then(Value::as_str) == Some("double") {
        out.remove("button");
        out.insert("clicks".into(), json!(2));
    }
    if out.remove("double_click").and_then(|v| v.as_bool()) == Some(true) {
        out.insert("clicks".into(), json!(2));
    }
    if let Some(n) = take(
        out,
        &["clicks", "click_count", "num_clicks", "count", "times"],
    )
    .as_ref()
    .and_then(num)
    {
        set_number(out, "clicks", n.clamp(1.0, 3.0));
    }
}

fn text(out: &mut Map<String, Value>) {
    if !out.get("text").is_some_and(Value::is_string)
        && let Some(found) = take(
            out,
            &["text", "content", "value", "string", "input", "chars"],
        )
    {
        let found = match found {
            Value::String(s) => s,
            other => other.to_string(),
        };
        out.insert("text".into(), json!(found));
    }
}

/// `keys` as one string of presses separated by spaces, such as `ctrl+a` or
/// `tab tab enter`. A list whose parts before the last are all modifiers is one
/// combination held together (`["CTRL", "A"]`); any other list is a sequence.
fn keys(out: &mut Map<String, Value>) {
    let found = take(
        out,
        &[
            "keys",
            "key",
            "combo",
            "hotkey",
            "shortcut",
            "keys_to_press",
            "text",
            "value",
        ],
    );
    let joined = match found {
        Some(Value::String(s)) => s,
        Some(Value::Array(parts)) => {
            let parts: Vec<String> = parts
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let held = parts.len() > 1
                && parts[..parts.len() - 1].iter().all(|p| {
                    parse_combo(p).is_ok_and(|c| c.modifiers.is_empty() && c.key.is_modifier())
                });
            if held {
                parts.join("+")
            } else {
                parts.join(" ")
            }
        }
        _ => return,
    };
    out.insert("keys".into(), json!(joined));
    if let Some(n) = take(out, &["repeat", "times", "count", "presses"])
        .as_ref()
        .and_then(num)
    {
        set_number(out, "repeat", n);
    }
}

/// Notches of the wheel from a pixel distance: a page scrolls about a hundred pixels a
/// notch.
fn notches(v: f64) -> f64 {
    if v.abs() >= 100.0 {
        (v / 100.0).round()
    } else {
        v
    }
}

fn scroll(out: &mut Map<String, Value>) {
    for (ours, others) in [
        (
            "dy",
            ["scroll_y", "delta_y", "deltaY", "y_delta", "scroll_dy"],
        ),
        (
            "dx",
            ["scroll_x", "delta_x", "deltaX", "x_delta", "scroll_dx"],
        ),
    ] {
        if let Some(n) = out.get(ours).and_then(num) {
            set_number(out, ours, n);
            continue;
        }
        if let Some(n) = take(out, &others).as_ref().and_then(num) {
            set_number(out, ours, notches(n));
        }
    }
    let direction = take(out, &["direction", "scroll_direction"]);
    let Some(direction) = direction.as_ref().and_then(Value::as_str) else {
        return;
    };
    let amount = take(
        out,
        &[
            "amount",
            "scroll_amount",
            "clicks",
            "notches",
            "steps",
            "ticks",
            "distance",
        ],
    )
    .as_ref()
    .and_then(num)
    .map(|n| notches(n.abs()))
    .unwrap_or(3.0);
    let (key, sign) = match direction.trim().to_ascii_lowercase().as_str() {
        "down" => ("dy", 1.0),
        "up" => ("dy", -1.0),
        "right" => ("dx", 1.0),
        "left" => ("dx", -1.0),
        _ => return,
    };
    if !out
        .get(key)
        .is_some_and(|v| v.as_i64().is_some_and(|n| n != 0))
    {
        set_number(out, key, sign * amount.max(1.0));
    }
}

fn drag(out: &mut Map<String, Value>) {
    for key in ["from_x", "from_y", "to_x", "to_y"] {
        if let Some(n) = out.get(key).and_then(num) {
            set_number(out, key, n);
        }
    }
    if let Some(Value::Array(path)) = take(out, &["path", "points"]) {
        let points: Vec<(f64, f64)> = path.iter().filter_map(pair).collect();
        if let (Some(first), Some(last)) = (points.first(), points.last())
            && points.len() >= 2
        {
            out.insert("from".into(), json!([first.0, first.1]));
            out.insert("to".into(), json!([last.0, last.1]));
        }
    }
    let starts = [
        "from",
        "start",
        "start_coordinate",
        "start_point",
        "start_position",
        "source",
        "from_coordinate",
    ];
    let ends = [
        "to",
        "end",
        "coordinate",
        "end_coordinate",
        "end_point",
        "end_position",
        "destination",
        "target",
        "to_coordinate",
    ];
    if !out.contains_key("from_x")
        && let Some((x, y)) = take(out, &starts).as_ref().and_then(pair)
    {
        set_number(out, "from_x", x);
        set_number(out, "from_y", y);
    }
    if !out.contains_key("to_x")
        && let Some((x, y)) = take(out, &ends).as_ref().and_then(pair)
    {
        set_number(out, "to_x", x);
        set_number(out, "to_y", y);
    }
    // A drag that gives only where to end starts at x and y, where a model that moved
    // the pointer first says it is.
    if !out.contains_key("from_x")
        && let (Some(x), Some(y)) = (out.get("x").and_then(num), out.get("y").and_then(num))
    {
        out.remove("x");
        out.remove("y");
        set_number(out, "from_x", x);
        set_number(out, "from_y", y);
    }
}

/// A zoom region given as `[x0, y0, x1, y1]` or as an object, read as x, y, width, and
/// height.
fn region(out: &mut Map<String, Value>) {
    for key in ["x", "y", "width", "height"] {
        if let Some(n) = out.get(key).and_then(num) {
            set_number(out, key, n);
        }
    }
    let Some(found) = take(out, &["region", "rect", "area", "box", "bbox"]) else {
        return;
    };
    if let Some(read) = rect(&found) {
        out.extend(read);
    }
}

/// A rectangle as `x`, `y`, `width`, and `height`, from corners `[x0, y0, x1, y1]` or an
/// object with either its size or its edges.
fn rect(found: &Value) -> Option<Map<String, Value>> {
    let (x0, y0, x1, y1) = match found {
        Value::Array(a) if a.len() == 4 => {
            let n: Vec<f64> = a.iter().filter_map(num).collect();
            (n.len() == 4).then(|| (n[0], n[1], n[2], n[3]))
        }
        Value::Object(o) => {
            let get = |k: &str| o.get(k).and_then(num);
            match (get("x"), get("y"), get("width"), get("height")) {
                (Some(x), Some(y), Some(w), Some(h)) => Some((x, y, x + w, y + h)),
                _ => match (get("left"), get("top"), get("right"), get("bottom")) {
                    (Some(l), Some(t), Some(r), Some(b)) => Some((l, t, r, b)),
                    _ => None,
                },
            }
        }
        _ => None,
    }?;
    let mut out = Map::new();
    set_number(&mut out, "x", x0.min(x1));
    set_number(&mut out, "y", y0.min(y1));
    set_number(&mut out, "width", (x1 - x0).abs());
    set_number(&mut out, "height", (y1 - y0).abs());
    Some(out)
}

/// Whether a rectangle was only filled in because the schema names it: nothing in it, or
/// all zeros.
fn blank(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.iter().all(|n| num(n) == Some(0.0)),
        Value::Object(o) => o.values().all(|n| num(n) == Some(0.0)),
        _ => false,
    }
}

/// The rectangle under one of `keys`, put under the first of them as an object. One that
/// cannot be read is left there as it was, so the tool can say what is wrong with it.
fn named_rect(out: &mut Map<String, Value>, keys: &[&str]) {
    if let Some(found) = take(out, keys).filter(|v| !blank(v)) {
        let read = rect(&found).map_or(found, Value::Object);
        out.insert(keys[0].into(), read);
    }
}

/// What an action shows afterwards: `look` given as a rectangle is a `zoom`.
fn look(out: &mut Map<String, Value>) {
    if out
        .get("look")
        .is_some_and(|v| v.is_array() || v.is_object())
        && let Some(part) = out.remove("look")
    {
        out.entry("zoom").or_insert(part);
    }
    named_rect(out, &["zoom", "zoom_region", "look_region"]);
}

/// Where a wait or a tree read looks, and how long a wait may take.
fn place(out: &mut Map<String, Value>) {
    if let Some(ms) = out.get("timeout_ms").and_then(num) {
        set_number(out, "timeout_ms", ms);
    }
    named_rect(
        out,
        &["region", "region_change", "rect", "area", "box", "bbox"],
    );
}

fn app(out: &mut Map<String, Value>) {
    if !out.contains_key("path")
        && let Some(path) = take(
            out,
            &[
                "app",
                "program",
                "exe",
                "executable",
                "application",
                "app_path",
                "file",
                "command",
                "name",
            ],
        )
    {
        out.insert("path".into(), path);
    }
    if let Some(Value::String(line)) = out.get("args").cloned() {
        let parts: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        out.insert("args".into(), json!(parts));
    }
}

fn url(out: &mut Map<String, Value>) {
    if !out.contains_key("url")
        && let Some(found) = take(out, &["href", "link", "address", "page", "path", "file"])
    {
        out.insert("url".into(), found);
    }
}

/// Each step as `{tool, arguments}` in our names, from `{action: ..., ...}`,
/// `{tool: ..., ...}` written flat, `{name, input}`, and so on.
fn steps(out: &mut Map<String, Value>) {
    let Some(Value::Array(list)) = take(
        out,
        &["actions", "steps", "commands", "sequence", "calls", "batch"],
    ) else {
        return;
    };
    let read: Vec<Value> = list.into_iter().map(step).collect();
    out.insert("actions".into(), Value::Array(read));
}

fn step(raw: Value) -> Value {
    let Value::Object(mut fields) = raw else {
        return raw;
    };
    let name = ["tool", "action", "name", "type", "kind", "command"]
        .iter()
        .find_map(|k| match fields.get(*k) {
            Some(Value::String(s)) => Some((k.to_string(), s.clone())),
            _ => None,
        });
    let Some((name_key, name)) = name else {
        return Value::Object(fields);
    };
    fields.remove(&name_key);
    let given = ["arguments", "args", "input", "params", "parameters"]
        .iter()
        .find_map(|k| match fields.get(*k) {
            Some(Value::Object(o)) => Some(o.clone()),
            _ => None,
        });
    let args = Value::Object(given.unwrap_or(fields));
    match action_name(&name) {
        Some(tool) => {
            json!({"tool": tool, "arguments": arguments(tool, name_presets(&name), args)})
        }
        // Left as it was, so the batch can say which step names a tool it cannot run.
        None => json!({"tool": name, "arguments": args}),
    }
}

/// The arguments of a call to `tool`, read into the names that tool takes.
fn arguments(tool: &str, presets: Map<String, Value>, args: Value) -> Value {
    let mut out = match args {
        Value::Object(o) => o,
        // A batch given as a bare list of steps.
        Value::Array(list) if tool == BATCH_TOOL => {
            let mut o = Map::new();
            o.insert("actions".into(), Value::Array(list));
            o
        }
        _ => Map::new(),
    };
    for (k, v) in presets {
        out.entry(k).or_insert(v);
    }
    if tool != APP_TOOL && tool != BROWSER_TOOL {
        window(&mut out);
        if tool != SCREENSHOT_TOOL && tool != RECORD_TOOL {
            look(&mut out);
        }
    }
    match tool {
        CLICK_TOOL => {
            element(&mut out);
            point(&mut out);
            clicks(&mut out);
        }
        HOVER_TOOL => {
            element(&mut out);
            point(&mut out);
        }
        TYPE_TOOL => {
            text(&mut out);
            element(&mut out);
        }
        KEY_TOOL => keys(&mut out),
        SCROLL_TOOL => {
            element(&mut out);
            point(&mut out);
            scroll(&mut out);
        }
        DRAG_TOOL => drag(&mut out),
        SCREENSHOT_TOOL => region(&mut out),
        APP_TOOL => app(&mut out),
        BROWSER_TOOL => url(&mut out),
        BATCH_TOOL => steps(&mut out),
        WAIT_TOOL | UI_TREE_TOOL => place(&mut out),
        _ => {}
    }
    Value::Object(out)
}

/// The presses a `keys` string asks for, in order: `ctrl+s` is one, `tab tab enter`
/// is three. `ctrl + s` and `Page Down` are read as one. Every press is checked before
/// any is made, so a typo does not leave half a sequence done.
pub fn key_presses(text: &str) -> Result<Vec<String>, String> {
    let mut t = text.trim().to_string();
    while t.contains(" +") || t.contains("+ ") {
        t = t.replace(" +", "+").replace("+ ", "+");
    }
    let tokens: Vec<String> = t
        .split_whitespace()
        .map(|s| {
            if s.len() > 1 {
                s.trim_end_matches(',').to_string()
            } else {
                s.to_string()
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.len() > 1 {
        // Two words that name one key, such as `Page Down` or `arrow up`.
        let one = tokens.join("_");
        if parse_combo(&one).is_ok() {
            return Ok(vec![one]);
        }
    }
    if tokens.is_empty() {
        parse_combo(text)?;
    }
    for token in &tokens {
        parse_combo(token)?;
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(name: &str, args: Value) -> (&'static str, Value) {
        read_call(name, &args)
            .expect("a desktop call")
            .expect("readable")
    }

    #[test]
    fn the_one_tool_convention_is_read_as_ours() {
        let (tool, args) = read(
            "computer",
            json!({"action": "left_click", "coordinate": [120, 340]}),
        );
        assert_eq!(tool, "click");
        assert_eq!(args, json!({"x": 120, "y": 340}));
        let (tool, args) = read(
            "computer",
            json!({"action": "double_click", "coordinate": "(5, 6)"}),
        );
        assert_eq!(tool, "click");
        assert_eq!(args, json!({"x": 5, "y": 6, "clicks": 2}));
        let (tool, args) = read("computer", json!({"action": "type", "text": "hello"}));
        assert_eq!((tool, args), ("type_text", json!({"text": "hello"})));
        let (tool, args) = read("computer", json!({"action": "key", "text": "ctrl+s"}));
        assert_eq!((tool, args), ("press_key", json!({"keys": "ctrl+s"})));
        let (tool, args) = read(
            "computer",
            json!({"action": "scroll", "coordinate": [10, 20], "scroll_direction": "up", "scroll_amount": 5}),
        );
        assert_eq!(
            (tool, args),
            ("scroll", json!({"x": 10, "y": 20, "dy": -5}))
        );
        let (tool, args) = read(
            "computer",
            json!({"action": "left_click_drag", "start_coordinate": [1, 2], "coordinate": [30, 40]}),
        );
        assert_eq!(
            (tool, args),
            (
                "drag",
                json!({"from_x": 1, "from_y": 2, "to_x": 30, "to_y": 40})
            )
        );
        let (tool, args) = read(
            "computer",
            json!({"action": "zoom", "region": [100, 50, 300, 250]}),
        );
        assert_eq!(
            (tool, args),
            (
                "screenshot",
                json!({"x": 100, "y": 50, "width": 200, "height": 200})
            )
        );
        let (tool, _) = read(
            "computer",
            json!({"action": "mouse_move", "coordinate": [1, 1]}),
        );
        assert_eq!(tool, "hover");
        assert!(read_call("computer", &json!({})).unwrap().is_err());
        assert!(
            read_call("computer", &json!({"action": "dance"}))
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn other_names_and_argument_shapes_are_read_as_ours() {
        assert_eq!(
            read("rightClick", json!({"x": "5", "y": 6.4})),
            ("click", json!({"button": "right", "x": 5, "y": 6}))
        );
        assert_eq!(
            read("click", json!({"element_id": 7})),
            ("click", json!({"element": "e7"}))
        );
        assert_eq!(
            read("click", json!({"element": "[e12]"})),
            ("click", json!({"element": "e12"}))
        );
        assert_eq!(
            read("click", json!({"id": "3", "button": "double"})),
            ("click", json!({"element": "e3", "clicks": 2}))
        );
        assert_eq!(
            read("type_text", json!({"content": "hi", "title": "Notepad"})),
            ("type_text", json!({"text": "hi", "window": "Notepad"}))
        );
        // A list of keys is one combination when it is modifiers then a key, and a
        // sequence otherwise.
        assert_eq!(
            read("keypress", json!({"keys": ["CTRL", "A"]})),
            ("press_key", json!({"keys": "CTRL+A"}))
        );
        assert_eq!(
            read("press_key", json!({"keys": ["tab", "tab", "enter"]})),
            ("press_key", json!({"keys": "tab tab enter"}))
        );
        assert_eq!(
            read("press_key", json!({"key": "Down", "times": 4})),
            ("press_key", json!({"keys": "Down", "repeat": 4}))
        );
        // Pixels are read as notches.
        assert_eq!(
            read("scroll", json!({"x": 1, "y": 1, "scroll_y": 300})),
            ("scroll", json!({"x": 1, "y": 1, "dy": 3}))
        );
        assert_eq!(
            read("scroll", json!({"direction": "down"})),
            ("scroll", json!({"dy": 3}))
        );
        assert_eq!(
            read("drag", json!({"path": [[1, 2], [5, 5], [9, 9]]})),
            (
                "drag",
                json!({"from_x": 1, "from_y": 2, "to_x": 9, "to_y": 9})
            )
        );
        assert_eq!(
            read(
                "launch_app",
                json!({"app": "build/game.exe", "args": "--windowed --fps 30"})
            ),
            (
                "open_app",
                json!({"path": "build/game.exe", "args": ["--windowed", "--fps", "30"]})
            )
        );
        for name in ["recordScreen", "screen_record", "record_window"] {
            assert_eq!(
                read(name, json!({"title": "Game"})),
                ("record_screen", json!({"window": "Game"}))
            );
        }
        assert_eq!(
            read("computer", json!({"action": "record", "hwnd": 7})),
            ("record_screen", json!({"window_id": 7}))
        );
        assert!(read_call("record", &json!({})).is_none());
        // Short words are only read inside a computer call or a batch step.
        assert!(read_call("type", &json!({"text": "x"})).is_none());
        assert!(read_call("wait", &json!({})).is_none());
        assert!(read_call("write_file", &json!({})).is_none());
        assert!(
            is_desktop_name("computer")
                && is_desktop_name("double_click")
                && !is_desktop_name("key")
        );
    }

    #[test]
    fn batch_steps_are_read_in_any_shape() {
        let (tool, args) = read(
            "desktop_batch",
            json!({"steps": [
                {"action": "left_click", "coordinate": [10, 20]},
                {"tool": "type", "text": "hello\n"},
                {"name": "key", "input": {"text": "Return"}},
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "fly", "arguments": {}},
            ]}),
        );
        assert_eq!(tool, "desktop_batch");
        assert_eq!(
            args["actions"],
            json!([
                {"tool": "click", "arguments": {"x": 10, "y": 20}},
                {"tool": "type_text", "arguments": {"text": "hello\n"}},
                {"tool": "press_key", "arguments": {"keys": "Return"}},
                {"tool": "press_key", "arguments": {"keys": "tab"}},
                {"tool": "fly", "arguments": {}},
            ])
        );
        let (_, bare) = read("desktop_batch", json!([{"action": "wait"}]));
        assert_eq!(
            bare["actions"],
            json!([{"tool": "wait_for_screen", "arguments": {}}])
        );
    }

    #[test]
    fn windows_by_id_zooms_and_wait_conditions_are_read() {
        assert_eq!(
            read("press_key", json!({"keys": "tab", "window": 41})),
            ("press_key", json!({"keys": "tab", "window_id": 41}))
        );
        assert_eq!(
            read("click", json!({"element": "e2", "hwnd": 41})),
            ("click", json!({"element": "e2", "window_id": 41}))
        );
        // A title of digits stays a title.
        assert_eq!(
            read("screenshot", json!({"window": "2048"})),
            ("screenshot", json!({"window": "2048"}))
        );
        let part = json!({"x": 10, "y": 20, "width": 200, "height": 100});
        for given in [
            json!({"keys": "tab", "zoom": [10, 20, 210, 120]}),
            json!({"keys": "tab", "look": [10, 20, 210, 120]}),
            json!({"keys": "tab", "look": part}),
        ] {
            assert_eq!(
                read("press_key", given),
                ("press_key", json!({"keys": "tab", "zoom": part}))
            );
        }
        assert_eq!(
            read(
                "ui_tree",
                json!({"find": "Quit", "region": [10, 20, 210, 120]})
            ),
            ("ui_tree", json!({"find": "Quit", "region": part}))
        );
        // One that cannot be read stays, so the call can say so. A blank one goes.
        assert_eq!(
            read("press_key", json!({"keys": "tab", "zoom": [1, 2]})).1["zoom"],
            json!([1, 2])
        );
        assert_eq!(
            read(
                "press_key",
                json!({"keys": "tab", "zoom": [0, 0, 0, 0], "look": false})
            )
            .1,
            json!({"keys": "tab", "look": false})
        );
        assert_eq!(
            read("wait_for_text", json!({"text": "Ready"})),
            ("wait_for_screen", json!({"text": "Ready"}))
        );
        let (_, batch) = read(
            "desktop_batch",
            json!({"actions": [{"action": "wait", "region": [10, 20, 210, 120], "timeout_ms": "500"}]}),
        );
        assert_eq!(
            batch["actions"],
            json!([{"tool": "wait_for_screen", "arguments": {"region": part, "timeout_ms": 500}}])
        );
    }

    #[test]
    fn key_sequences_are_split_and_checked_first() {
        assert_eq!(key_presses("ctrl+s").unwrap(), vec!["ctrl+s"]);
        assert_eq!(
            key_presses("ctrl + shift + s").unwrap(),
            vec!["ctrl+shift+s"]
        );
        assert_eq!(
            key_presses("Tab Tab Return").unwrap(),
            vec!["Tab", "Tab", "Return"]
        );
        assert_eq!(
            key_presses("ctrl+a, ctrl+c").unwrap(),
            vec!["ctrl+a", "ctrl+c"]
        );
        assert_eq!(key_presses("Page Down").unwrap(), vec!["Page_Down"]);
        assert!(key_presses("tab banana enter").is_err());
        assert!(key_presses("").is_err());
    }
}
