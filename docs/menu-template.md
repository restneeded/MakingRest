# Menu template file

The app's Menus page writes these for you: drag bricks onto the canvas, set them up in the Inspector, then Check build and Save.

<img src="assets/app-menu.png" alt="Menus: bricks on the left, the menu on the canvas, and the Inspector on the right" width="640">

| On the page | In the file |
| --- | --- |
| A brick on the canvas | One entry in `widgets` |
| Its type | `kind`. Whole number is `int_slider` and Colour is `color_picker` |
| Its place and size | `x`, `y`, `w`, `h` |
| Width and Height in the Inspector | `canvas` |

## Write one by hand

Save it as `%LOCALAPPDATA%\MakingRest\menu-templates\<id>.json`.

```json
{
  "schema": 2,
  "id": "demo",
  "name": "Demo",
  "widgets": [
    {"id": "pages", "kind": "tabs", "x": 20, "y": 20, "w": 420, "h": 30, "options": ["Aim", "Visuals"]},
    {"id": "aim-key", "kind": "keybind", "label": "Aim key", "x": 32, "y": 70, "w": 220, "h": 32, "key": "MOUSE4", "mode": "hold", "bind": "aim_key", "page": {"tabs": "pages", "name": "Aim"}},
    {"id": "loot", "kind": "multi_select", "label": "Loot", "x": 32, "y": 70, "w": 200, "h": 30, "options": ["Weapons", "Ammo"], "default": ["Ammo"], "bind": "loot", "page": {"tabs": "pages", "name": "Visuals"}},
    {"id": "ammo-color", "kind": "color_picker", "label": "Ammo", "x": 32, "y": 110, "w": 200, "h": 30, "default": "#FF404080", "page": {"tabs": "pages", "name": "Visuals"}, "visible_when": {"control": "loot", "is": "Ammo"}},
    {"id": "save", "kind": "button", "label": "Save", "x": 20, "y": 460, "w": 120, "h": 32, "action": "save"}
  ]
}
```

| Field | Value |
| --- | --- |
| `kind` | `panel`, `group`, `label`, `separator`, `checkbox`, `slider`, `int_slider`, `keybind`, `combo`, `multi_select`, `color_picker`, `button`, `tabs`, `status` |
| `x`, `y`, `w`, `h` | Pixels on the canvas, 460 by 560 unless `canvas` sets `width` and `height` |
| `min`, `max`, `step` | For sliders |
| `options` | Required for `combo`, `multi_select`, and `tabs` |
| `key`, `mode` | For a keybind. `mode` is `hold`, `toggle`, or `always` |
| `action` | For a button: `close`, `reset`, `save`, or `load` |
| `bind` | Name in the C++ `State`: lowercase letters, digits, and single `_` |
| `page` | The tab it is on. Without one it is on every tab |
| `visible_when`, `enabled_when` | `{"control": "<id>", "is": <value>}` or `{"attached": true}` |

Check it, or build it without a game:

```
makingrest-wb menu check --template <id|file>
makingrest-wb menu generate --template <id|file> --out <folder>
```

The [overlay README](../payload/templates/overlay-d3d11/README.md) shows how a cheat reads the values.
