//! The AI helper inside the overlay menu builder. It turns a short conversation into a
//! reply and a complete schema 2 `MenuTemplate`, using the default model from Settings.

use crate::backend;
use makingrest_models::config::Config;
use makingrest_models::keys;
use makingrest_models::registry::{self, Overrides};
use makingrest_models::{Message, ModelProvider, ModelRequest};
use makingrest_wbcore::menu::{self, MENU_KEYS, MENU_SCHEMA, MenuTemplate};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

/// Most chat messages sent with one request. Older turns are dropped.
pub const MAX_HISTORY: usize = 12;
/// Longest one chat message kept. Longer text is truncated.
pub const MAX_MESSAGE_CHARS: usize = 4000;

const SYSTEM_PROMPT: &str = r##"You are the AI helper inside the MakingRest overlay menu builder.
Design an ImGui-style game-cheat overlay menu from the user's description, or edit the
current template when one is given.

Reply with ONE strict JSON object and nothing else, in this exact shape:
{"reply":"short message to the user","template":{...}}

The template must use schema 2:
{
  "schema": 2,
  "id": "lowercase-slug",
  "name": "Display name",
  "canvas": {"width": 460, "height": 560},
  "style": {
    "background": "#0E0E10",
    "panel": "#17171A",
    "text": "#F2F2F0",
    "accent": "#D7C7A3",
    "radius": 6,
    "opacity": 0.94
  },
  "widgets": [
    {"id": "unique-slug", "kind": "label", "label": "Aimbot", "x": 24, "y": 24, "w": 220, "h": 28}
  ]
}

Rules:
- canvas.width and canvas.height are between 160 and 2000 logical pixels.
- Widget x and y are >= 0. Every widget must fit inside the canvas: x + w <= width and y + h <= height.
- Widget w and h must be greater than 0. z is optional and between -100 and 100.
- Widget ids and template ids are lowercase letters, digits, '-' or '_' (1 to 64 characters).
- Colours are #RRGGBB or #RRGGBBAA. radius is 0 to 64 and opacity is 0 to 1.
- "label" is static text. "checkbox" has optional boolean "default".
- "slider" has numeric "min", "max" (max > min), "step" (> 0), and optional numeric "default" within min..max.
- "keybind" requires "key", one of the key names listed at the end. Do not give it a "default": "key" is the starting key.
- "keybind" has an optional "mode": "hold" (on while the key is down, used when left out), "toggle" (each press switches it), or "always" (always on; "key" is still required).
- "combo" requires a non-empty "options" array of non-empty strings; "default" is optional and must be one of the options.
- "int_slider" is a slider whose value is a whole number, for counts and distances; its "min", "max", "step", and "default" must be whole numbers.
- "multi_select" is a list in which any number of options can be on, such as an item filter. It requires "options" without repeats; "default" is an optional array of the options that start on.
- "color_picker" lets the user choose a colour, such as an ESP colour; "default" is an optional #RRGGBB or #RRGGBBAA.
- "status" is one line of live text that the cheat's code changes while it runs, such as a player count, with its "label" beside it; "default" is optional starting text. Without any text it shows whether the game is attached.
- "tabs" is a row of page names. It requires "options", the names without repeats; "default" is the page open at first. It has no label.
- "page" puts a widget of any kind on a page: {"tabs": "<id of the tabs>", "name": "<one of its options>"}. It is shown only while that page is open. Widgets on different pages may use the same place. Give every widget of a page its own "page", also those in front of a panel or group; a widget without one is on every page.
- "visible_when" on any widget shows it only while something holds, and "enabled_when" on a control dims and locks it otherwise. Each is one object: {"attached": true} or {"attached": false} for whether a game is attached, or {"control": "<widget id>", "is": <value>}. "is" is true or false for a checkbox or keybind (true when left out), one of the options for a combo or tabs, and an option that has to be on for a multi_select (any option when left out). Other kinds cannot be used as the control.
- "page", "visible_when", and "enabled_when" name widgets by "id", not by "bind". The widget must exist, and two widgets must not depend on each other, directly or through others.
- "button" has "label", optional "align" ("left", "center", or "right"), and optional "action": "close" hides the menu, "reset" restores every default, "save" writes the settings to a file, and "load" reads them back. There are no other actions; leave "action" out for a button the cheat's own code handles.
- "bind" is an optional, readable name for the widget in the cheat's code, such as "aim_key" or "esp_enabled". Give one to every checkbox, slider, int_slider, keybind, combo, multi_select, color_picker, status, and button you add; labels, separators, groups, and panels cannot have one.
- A bind is 1 to 64 lowercase letters, digits, or single '_', starting with a letter and not ending with '_'. Every bind in the template must be different. C++ keywords ("class", "float", "default") and Windows header names ("near", "far", "small", "interface") are rejected, and so is a bind that starts with "w_" or "consume_" or ends with "_pressed".
- The code reads a keybind with aim_key.is_active() and a button with consume_refresh(), which is true once for each click. So bind a button to what it does ("refresh"), and do not add a checkbox to remember that it was clicked.
- "label", "button", "separator", "group", and "panel" do not use "default".
- Optional fields on any widget: "group", "z", "color", "align". Only "slider" and "int_slider" use "min", "max", and "step"; only "combo", "multi_select", and "tabs" use "options"; only keybinds use "key" and "mode"; only buttons use "action".
- Keep the menu readable and comfortably spaced inside the canvas. Place a panel or group behind controls when it suits the design.
- When a current template is given, preserve its existing bricks, binds, and style unless the user asks to change or replace them. A copied brick needs its own id and its own bind.

Examples of valid widgets that can be used together:
{"id": "aim-key", "kind": "keybind", "label": "Aim key", "x": 24, "y": 64, "w": 220, "h": 32, "key": "MOUSE4", "mode": "hold", "bind": "aim_key"}
{"id": "esp-key", "kind": "keybind", "label": "ESP key", "x": 24, "y": 104, "w": 220, "h": 32, "key": "F2", "mode": "toggle", "bind": "esp_key"}
{"id": "radar-key", "kind": "keybind", "label": "Radar", "x": 24, "y": 144, "w": 220, "h": 32, "key": "F3", "mode": "always", "bind": "radar"}
{"id": "refresh", "kind": "button", "label": "Refresh players", "x": 24, "y": 184, "w": 160, "h": 32, "bind": "refresh"}
{"id": "save", "kind": "button", "label": "Save", "x": 24, "y": 224, "w": 96, "h": 32, "action": "save", "bind": "save_settings"}
{"id": "load", "kind": "button", "label": "Load", "x": 128, "y": 224, "w": 96, "h": 32, "action": "load", "bind": "load_settings"}
{"id": "reset", "kind": "button", "label": "Reset", "x": 232, "y": 224, "w": 96, "h": 32, "action": "reset", "bind": "reset_settings"}
{"id": "close", "kind": "button", "label": "Close", "x": 336, "y": 224, "w": 96, "h": 32, "action": "close", "bind": "close_menu"}
{"id": "pages", "kind": "tabs", "x": 24, "y": 272, "w": 408, "h": 30, "options": ["ESP", "Info"]}
{"id": "esp-on", "kind": "checkbox", "label": "Enable ESP", "x": 24, "y": 312, "w": 200, "h": 28, "bind": "esp_enabled", "page": {"tabs": "pages", "name": "ESP"}}
{"id": "box-color", "kind": "color_picker", "label": "Box colour", "x": 24, "y": 348, "w": 200, "h": 30, "default": "#FF4040", "bind": "box_color", "page": {"tabs": "pages", "name": "ESP"}, "enabled_when": {"control": "esp-on"}}
{"id": "loot", "kind": "multi_select", "label": "Loot", "x": 24, "y": 386, "w": 200, "h": 30, "options": ["Weapons", "Ammo", "Armor"], "default": ["Weapons"], "bind": "loot_filter", "page": {"tabs": "pages", "name": "ESP"}}
{"id": "ammo-range", "kind": "int_slider", "label": "Ammo range", "x": 24, "y": 424, "w": 200, "h": 34, "min": 0, "max": 500, "step": 10, "default": 100, "bind": "ammo_range", "page": {"tabs": "pages", "name": "ESP"}, "visible_when": {"control": "loot", "is": "Ammo"}}
{"id": "players", "kind": "status", "label": "Players", "x": 24, "y": 312, "w": 200, "h": 24, "default": "none", "bind": "players", "page": {"tabs": "pages", "name": "Info"}, "visible_when": {"attached": true}}

The template field must always be a complete, valid template, even for a small edit.
Keep "reply" to one or two short sentences."##;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuAiMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuAiRequest {
    pub messages: Vec<MenuAiMessage>,
    pub template: Option<MenuTemplate>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MenuAiResult {
    pub reply: String,
    pub template: Option<MenuTemplate>,
    pub model: String,
}

/// Runs one chat turn against the configured default model (or `request.model`).
pub fn chat(state_dir: &Path, request: &MenuAiRequest) -> Result<MenuAiResult, String> {
    let config = backend::load_config(state_dir)?;
    let spec = select_spec(&config, request.model.as_deref())?;
    let store = keys::system_store();
    let env = keys::lookup(&config, store.as_ref(), &crate::keys::env_var);
    let overrides = Overrides {
        effort: config.roles.planner_effort,
        ..Overrides::default()
    };
    let resolved =
        registry::resolve(&spec, &config, &env, &overrides).map_err(|e| e.to_string())?;
    let model = format!("{}:{}", resolved.settings.provider, resolved.model);
    let mut provider = resolved.build();
    chat_with_provider(&mut *provider, &model, request)
}

/// Resolves the model spec for the helper. An explicit request model wins, then the
/// config's `default_model`.
fn select_spec(config: &Config, requested: Option<&str>) -> Result<String, String> {
    if let Some(spec) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(spec.to_string());
    }
    if let Some(spec) = config
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(spec.to_string());
    }
    Err("No default model is set for the AI menu helper. Open Settings \u{2192} Defaults and choose a Default model (and add its key under Settings \u{2192} Keys), then try again.".into())
}

/// Runs the conversation through any provider. Kept separate so tests can use a fake.
fn chat_with_provider(
    provider: &mut dyn ModelProvider,
    model: &str,
    request: &MenuAiRequest,
) -> Result<MenuAiResult, String> {
    let mut messages = vec![Message::system(prompt_with_context(
        request.template.as_ref(),
    ))];
    for message in recent_messages(&request.messages) {
        if message.role == "assistant" {
            messages.push(Message::assistant(Some(message.content), Vec::new()));
        } else {
            messages.push(Message::user(message.content));
        }
    }

    let first = provider
        .complete(&ModelRequest {
            messages: messages.clone(),
            tools: Vec::new(),
        })
        .map_err(|e| e.to_string())?;
    let raw = first.message.text();
    match parse_reply(&raw) {
        Ok((reply, template)) => Ok(MenuAiResult {
            reply,
            template: Some(template),
            model: model.to_string(),
        }),
        Err(first_error) => {
            messages.push(Message::assistant(Some(raw), Vec::new()));
            messages.push(Message::user(format!(
                "That reply could not be used: {first_error}. Reply again with only one strict JSON object in the form {{\"reply\":\"...\",\"template\":{{...}}}}. Make every widget fit inside the canvas and satisfy the schema rules."
            )));
            let second = provider
                .complete(&ModelRequest {
                    messages,
                    tools: Vec::new(),
                })
                .map_err(|e| e.to_string())?;
            let raw = second.message.text();
            parse_reply(&raw)
                .map(|(reply, template)| MenuAiResult {
                    reply,
                    template: Some(template),
                    model: model.to_string(),
                })
                .map_err(|second_error| {
                    format!(
                        "The AI helper could not produce a valid menu template: {second_error}. Try asking again, or add the bricks by hand."
                    )
                })
        }
    }
}

fn recent_messages(messages: &[MenuAiMessage]) -> Vec<MenuAiMessage> {
    let start = messages.len().saturating_sub(MAX_HISTORY);
    messages[start..]
        .iter()
        .map(|message| {
            let role = if message.role.eq_ignore_ascii_case("assistant") {
                "assistant"
            } else {
                "user"
            };
            let content: String = message
                .content
                .trim()
                .chars()
                .take(MAX_MESSAGE_CHARS)
                .collect();
            MenuAiMessage {
                role: role.to_string(),
                content,
            }
        })
        .filter(|message| !message.content.is_empty())
        .collect()
}

fn prompt_with_context(template: Option<&MenuTemplate>) -> String {
    let mut prompt = String::from(SYSTEM_PROMPT);
    let keys: Vec<&str> = MENU_KEYS.iter().map(|key| key.name).collect();
    prompt.push_str(&format!("\n\nKey names: {}.", keys.join(", ")));
    match template {
        Some(template) => {
            let json = serde_json::to_string(template).unwrap_or_else(|_| "{}".into());
            prompt.push_str(
                "\n\nCurrent template JSON (edit this one unless the user asks for a different menu):\n",
            );
            prompt.push_str(&json);
        }
        None => prompt.push_str(
            "\n\nCurrent template JSON: none yet. Create a complete template from the description.",
        ),
    }
    prompt
}

/// Parses the model's reply text into a short reply and a validated template.
fn parse_reply(text: &str) -> Result<(String, MenuTemplate), String> {
    let json = extract_json_object(text)
        .ok_or_else(|| "the reply did not contain a JSON object".to_string())?;
    let value: Value =
        serde_json::from_str(json).map_err(|e| format!("the reply was not valid JSON: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "the reply was not a JSON object".to_string())?;
    let template_value = object
        .get("template")
        .ok_or_else(|| "the reply has no `template` object".to_string())?;
    let mut template: MenuTemplate = serde_json::from_value(template_value.clone())
        .map_err(|e| format!("the `template` was not a valid menu template: {e}"))?;

    // Generated ids and names are normalised so small model slips in casing or spacing do
    // not make an otherwise good menu fail validation.
    template.schema = MENU_SCHEMA;
    let name = template.name.trim();
    template.name = if name.is_empty() {
        "AI menu".to_string()
    } else {
        name.chars().take(120).collect()
    };
    let raw_id = template.id.trim();
    let lowered = raw_id.to_ascii_lowercase();
    template.id = if menu::valid_slug(&lowered) {
        lowered
    } else if raw_id.is_empty() {
        menu::slug_from_name(&template.name)
    } else {
        menu::slug_from_name(raw_id)
    };
    template.validate().map_err(|e| e.message)?;

    let reply = object
        .get("reply")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reply| !reply.is_empty())
        .unwrap_or("Updated the menu.")
        .chars()
        .take(1000)
        .collect::<String>();
    Ok((reply, template))
}

/// Returns the first balanced `{...}` object in `text`, ignoring braces inside JSON
/// strings and ignoring code fences or prose around it.
pub fn extract_json_object(text: &str) -> Option<&str> {
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, ch) in text.char_indices() {
        if start.is_none() {
            if ch == '{' {
                start = Some(i);
                depth = 1;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    let start = start?;
                    return Some(&text[start..i + ch.len_utf8()]);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_models::{FakeModel, FakeStep};
    use serde_json::json;

    fn fake(texts: &[&str]) -> FakeModel {
        let steps: Vec<FakeStep> = texts
            .iter()
            .map(|text| serde_json::from_value(json!({ "text": text })).unwrap())
            .collect();
        FakeModel::new(steps)
    }

    fn valid_template() -> Value {
        json!({
            "schema": 1,
            "id": "aimbot-esp",
            "name": "Aimbot + ESP",
            "canvas": { "width": 460, "height": 560 },
            "style": {
                "background": "#0E0E10",
                "panel": "#17171A",
                "text": "#F2F2F0",
                "accent": "#D7C7A3",
                "radius": 6,
                "opacity": 0.94
            },
            "widgets": [
                { "id": "title", "kind": "label", "label": "Aimbot + ESP", "x": 20, "y": 20, "w": 220, "h": 28 },
                { "id": "enable-aimbot", "kind": "checkbox", "label": "Enable Aimbot", "x": 20, "y": 60, "w": 220, "h": 28, "default": true },
                { "id": "smoothing", "kind": "slider", "label": "Smoothing", "x": 20, "y": 100, "w": 240, "h": 36, "min": 1, "max": 10, "step": 1, "default": 5 }
            ]
        })
    }

    fn user(text: &str) -> MenuAiMessage {
        MenuAiMessage {
            role: "user".into(),
            content: text.into(),
        }
    }

    #[test]
    fn extracts_a_fenced_json_object_with_braces_and_quotes_in_strings() {
        let text = "Here is the menu:\n```json\n{\"reply\":\"Added a {brace} and \\\"quote\\\"\",\"template\":{\"schema\":1,\"name\":\"x\"}}\n```\nHope it helps.";
        let extracted = extract_json_object(text).unwrap();
        let value: Value = serde_json::from_str(extracted).unwrap();
        assert_eq!(value["reply"], "Added a {brace} and \"quote\"");
        assert_eq!(value["template"]["name"], "x");
        assert!(extract_json_object("no object here").is_none());
        assert!(extract_json_object("{\"unterminated\": true").is_none());
    }

    #[test]
    fn valid_template_passes_and_returns_the_model_spec() {
        let reply = json!({ "reply": "Built the menu.", "template": valid_template() }).to_string();
        let mut model = fake(&[&reply]);
        let request = MenuAiRequest {
            messages: vec![user("aimbot + ESP menu")],
            template: None,
            model: None,
        };
        let result = chat_with_provider(&mut model, "test:helper", &request).unwrap();
        assert_eq!(result.reply, "Built the menu.");
        assert_eq!(result.model, "test:helper");
        let template = result.template.unwrap();
        assert_eq!(template.id, "aimbot-esp");
        assert_eq!(template.widgets.len(), 3);
        assert_eq!(model.requests().len(), 1);
        assert!(!model.requests()[0].messages.is_empty());
    }

    #[test]
    fn normalizes_schema_id_name_and_strips_surrounding_prose() {
        let mut raw = valid_template();
        raw["schema"] = json!(99);
        raw["id"] = json!("Aimbot Menu");
        raw["name"] = json!("  Aimbot + ESP  ");
        let reply = format!(
            "Sure! Here is the template:\n```json\n{}\n```",
            json!({ "reply": "  Here you go.  ", "template": raw })
        );
        let mut model = fake(&[&reply]);
        let request = MenuAiRequest {
            messages: vec![user("make a menu")],
            template: None,
            model: None,
        };
        let result = chat_with_provider(&mut model, "test:helper", &request).unwrap();
        assert_eq!(result.reply, "Here you go.");
        let template = result.template.unwrap();
        assert_eq!(template.schema, MENU_SCHEMA);
        assert_eq!(template.id, "aimbot-menu");
        assert_eq!(template.name, "Aimbot + ESP");
    }

    #[test]
    fn invalid_template_triggers_one_repair_turn() {
        let mut bad = valid_template();
        bad["widgets"][2]["x"] = json!(400); // slider ends at 640, outside the 460 px canvas
        let bad = json!({ "reply": "Built it.", "template": bad }).to_string();
        let good =
            json!({ "reply": "Fixed the layout.", "template": valid_template() }).to_string();
        let mut model = fake(&[&bad, &good]);
        let request = MenuAiRequest {
            messages: vec![user("aimbot + ESP menu")],
            template: None,
            model: None,
        };
        let result = chat_with_provider(&mut model, "test:helper", &request).unwrap();
        assert_eq!(result.reply, "Fixed the layout.");
        assert_eq!(model.requests().len(), 2);
        let repair = model.requests()[1]
            .messages
            .iter()
            .map(Message::text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(repair.contains("could not be used"), "{repair}");
        assert!(repair.contains("outside"), "{repair}");
        assert!(repair.contains("only one strict JSON object"), "{repair}");
    }

    #[test]
    fn the_prompt_examples_are_valid_together_and_show_every_mode_and_action() {
        let prompt = prompt_with_context(None);
        let mut template = MenuTemplate::blank("examples", "Examples");
        template.widgets = prompt
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("{\"id\""))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(template.diagnostics(), []);
        let used = serde_json::to_string(&template).unwrap();
        for part in ["hold", "toggle", "always"] {
            assert!(used.contains(&format!("\"mode\":\"{part}\"")), "{part}");
        }
        for part in ["close", "reset", "save", "load"] {
            assert!(used.contains(&format!("\"action\":\"{part}\"")), "{part}");
        }
        for part in ["page", "visible_when", "enabled_when", "attached"] {
            assert!(used.contains(&format!("\"{part}\":")), "{part}");
        }
        for kind in menu::MenuWidgetKind::ALL {
            let name = format!("\"{}\"", kind.as_str());
            assert!(prompt.contains(&name), "{name}");
        }
        assert!(prompt.contains(&format!("must use schema {MENU_SCHEMA}:")));
        assert!(prompt.contains(&format!("\"schema\": {MENU_SCHEMA},")));
        assert!(prompt.contains("Key names: MOUSE1, "), "{prompt}");
    }

    #[test]
    fn a_reply_with_keybinds_binds_and_actions_keeps_them() {
        let mut raw = valid_template();
        raw["widgets"] = json!([
            { "id": "aim", "kind": "keybind", "x": 20, "y": 20, "w": 200, "h": 32, "key": "Mouse 4", "mode": "toggle", "bind": "aim_key" },
            { "id": "save", "kind": "button", "x": 20, "y": 60, "w": 120, "h": 32, "action": "save", "bind": "save_settings" }
        ]);
        let reply = json!({ "reply": "Done.", "template": raw }).to_string();
        let (_, template) = parse_reply(&reply).unwrap();
        let [aim, save] = &template.widgets[..] else {
            panic!("{template:?}");
        };
        assert_eq!(aim.keybind_key().unwrap().name, "MOUSE4");
        assert_eq!(aim.mode, Some(menu::MenuKeyMode::Toggle));
        assert_eq!(aim.bind.as_deref(), Some("aim_key"));
        assert_eq!(save.action, Some(menu::MenuAction::Save));
    }

    #[test]
    fn a_schema_1_template_reaches_the_model_and_comes_back_as_schema_2() {
        let request: MenuAiRequest =
            serde_json::from_value(json!({ "template": valid_template() })).unwrap();
        let prompt = prompt_with_context(request.template.as_ref());
        let (_, current) = prompt.split_once("Current template JSON").unwrap();
        assert!(current.contains("\"schema\":2"), "{current}");
        let reply = json!({ "reply": "Done.", "template": valid_template() }).to_string();
        assert_eq!(parse_reply(&reply).unwrap().1.schema, MENU_SCHEMA);
    }

    #[test]
    fn bad_keys_binds_and_actions_are_sent_back_with_the_reason() {
        let good = json!({ "reply": "Fixed.", "template": valid_template() }).to_string();
        for (change, reason) in [
            // Checkbox and slider with the same bind.
            (
                json!([{ "bind": "aim" }, { "bind": "aim" }]),
                "duplicate bind name `aim`",
            ),
            (json!([{ "bind": "class" }, {}]), "reserved"),
            (json!([{ "bind": "Aim Key" }, {}]), "lowercase letters"),
            (
                json!([{ "kind": "keybind", "default": null, "key": "F99" }, {}]),
                "not a known key",
            ),
            (
                json!([{ "kind": "button", "default": null, "action": "quit" }, {}]),
                "`close`, `reset`, `save`, `load`",
            ),
            (json!([{ "mode": "toggle" }, {}]), "does not use a key mode"),
            (
                json!([{ "visible_when": { "control": "gone" } }, {}]),
                "which is not in this menu",
            ),
            (
                json!([{ "enabled_when": { "control": "enable-aimbot" } }, {}]),
                "is circular",
            ),
        ] {
            let mut bad = valid_template();
            for (index, fields) in change.as_array().unwrap().iter().enumerate() {
                for (field, value) in fields.as_object().unwrap() {
                    bad["widgets"][index + 1][field] = value.clone();
                }
            }
            let bad = json!({ "reply": "Built it.", "template": bad }).to_string();
            let mut model = fake(&[&bad, &good]);
            let request = MenuAiRequest {
                messages: vec![user("make a menu")],
                template: None,
                model: None,
            };
            let result = chat_with_provider(&mut model, "test:helper", &request).unwrap();
            assert_eq!(result.reply, "Fixed.");
            let repair = model.requests()[1].messages.last().unwrap().text();
            assert!(repair.contains(reason), "{reason}: {repair}");
        }
    }

    #[test]
    fn two_invalid_replies_fail_with_a_clear_error() {
        let bad = json!({
            "reply": "Built it.",
            "template": { "id": "broken", "name": "Broken", "widgets": [{ "id": "w", "kind": "label", "x": 900, "y": 0, "w": 40, "h": 20 }] }
        })
        .to_string();
        let mut model = fake(&[&bad, &bad]);
        let request = MenuAiRequest {
            messages: vec![user("make a menu")],
            template: None,
            model: None,
        };
        let err = chat_with_provider(&mut model, "test:helper", &request).unwrap_err();
        assert!(
            err.contains("could not produce a valid menu template"),
            "{err}"
        );
        assert_eq!(model.requests().len(), 2);
    }

    #[test]
    fn current_template_is_included_in_the_prompt() {
        let current = MenuTemplate::blank("hud-template", "Current HUD");
        let reply = json!({ "reply": "Updated.", "template": valid_template() }).to_string();
        let mut model = fake(&[&reply]);
        let request = MenuAiRequest {
            messages: vec![user("add a checkbox")],
            template: Some(current),
            model: None,
        };
        chat_with_provider(&mut model, "test:helper", &request).unwrap();
        let prompt = model.requests()[0].messages[0].text();
        assert!(prompt.contains("Current template JSON"));
        assert!(prompt.contains("hud-template"));
        assert!(prompt.contains("Current HUD"));
    }

    #[test]
    fn missing_default_model_explains_where_to_set_it() {
        let err = select_spec(&Config::default(), None).unwrap_err();
        assert!(err.contains("Settings \u{2192} Defaults"), "{err}");
        assert!(err.contains("Default model"), "{err}");
        let config = Config::parse("default_model = \"openrouter:minimax/minimax-m4\"\n").unwrap();
        assert_eq!(
            select_spec(&config, None).unwrap(),
            "openrouter:minimax/minimax-m4"
        );
        assert_eq!(
            select_spec(&config, Some(" venice:qwen-4-max ")).unwrap(),
            "venice:qwen-4-max"
        );
    }

    #[test]
    fn history_keeps_the_last_twelve_messages_and_caps_length() {
        let mut messages: Vec<MenuAiMessage> = (0..15)
            .map(|i| MenuAiMessage {
                role: if i % 2 == 0 {
                    "user".into()
                } else {
                    "assistant".into()
                },
                content: format!("message {i}"),
            })
            .collect();
        messages[14].content = "x".repeat(MAX_MESSAGE_CHARS + 50);
        let kept = recent_messages(&messages);
        assert_eq!(kept.len(), MAX_HISTORY);
        assert_eq!(kept[0].content, "message 3");
        assert_eq!(
            kept.last().unwrap().content.chars().count(),
            MAX_MESSAGE_CHARS
        );
        assert_eq!(kept[0].role, "assistant");
        assert_eq!(kept[1].role, "user");
    }
}
