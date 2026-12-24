// The keys a keybind can hold, by the names menu templates store. The same table as
// `MENU_KEYS` in makingrest-wbcore; both are tested against fixtures/menu/names.json.

/** `vk` is the Windows virtual key code. */
export interface MenuKey { name: string; vk: number; aliases: string[]; }

export const MAX_KEY_NAME = 32;

const key = (name: string, vk: number, ...aliases: string[]): MenuKey => ({ name, vk, aliases });
/** Keys with codes in a row, such as F1 to F24. */
const row = (names: string[], vk: number, alias?: (n: number) => string) =>
  names.map((name, n) => key(name, vk + n, ...(alias ? [alias(n)] : [])));
const numbered = (prefix: string, from: number, to: number) =>
  Array.from({ length: to - from + 1 }, (_, n) => `${prefix}${from + n}`);

export const MENU_KEYS: MenuKey[] = [
  key("MOUSE1", 1, "LBUTTON", "LMB"), key("MOUSE2", 2, "RBUTTON", "RMB"), key("MOUSE3", 4, "MBUTTON", "MMB"),
  key("MOUSE4", 5, "XBUTTON1"), key("MOUSE5", 6, "XBUTTON2"),
  ...row(numbered("F", 1, 24), 112),
  ...row([..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"], 65),
  ...row([..."0123456789"], 48),
  key("INSERT", 45, "INS"), key("DELETE", 46, "DEL"), key("HOME", 36), key("END", 35),
  key("PAGEUP", 33, "PGUP", "PRIOR"), key("PAGEDOWN", 34, "PGDN", "NEXT"),
  key("UP", 38, "ARROWUP"), key("DOWN", 40, "ARROWDOWN"), key("LEFT", 37, "ARROWLEFT"), key("RIGHT", 39, "ARROWRIGHT"),
  key("LSHIFT", 160, "LEFTSHIFT", "SHIFTLEFT"), key("RSHIFT", 161, "RIGHTSHIFT", "SHIFTRIGHT"),
  key("LCTRL", 162, "LEFTCTRL", "LCONTROL", "CONTROLLEFT"), key("RCTRL", 163, "RIGHTCTRL", "RCONTROL", "CONTROLRIGHT"),
  key("LALT", 164, "LEFTALT", "LMENU", "ALTLEFT"), key("RALT", 165, "RIGHTALT", "RMENU", "ALTRIGHT"),
  key("SHIFT", 16), key("CTRL", 17, "CONTROL"), key("ALT", 18),
  key("SPACE", 32, "SPACEBAR"), key("TAB", 9), key("ENTER", 13, "RETURN"), key("BACKSPACE", 8, "BACK"),
  key("ESCAPE", 27, "ESC"), key("CAPSLOCK", 20, "CAPS", "CAPITAL"), key("NUMLOCK", 144), key("SCROLLLOCK", 145, "SCROLL"),
  key("PAUSE", 19, "BREAK"), key("PRINTSCREEN", 44, "PRTSC", "SNAPSHOT"),
  ...row(numbered("NUMPAD", 0, 9), 96, (n) => `NUM${n}`),
  key("MULTIPLY", 106, "NUMPADMULTIPLY"), key("ADD", 107, "NUMPADADD"), key("SUBTRACT", 109, "NUMPADSUBTRACT"),
  key("DECIMAL", 110, "NUMPADDECIMAL"), key("DIVIDE", 111, "NUMPADDIVIDE"),
  key("SEMICOLON", 186, ";"), key("EQUALS", 187, "=", "EQUAL"), key("COMMA", 188, ","), key("MINUS", 189, "-"),
  key("PERIOD", 190, "."), key("SLASH", 191, "/"), key("GRAVE", 192, "`", "TILDE", "BACKQUOTE"),
  key("LBRACKET", 219, "[", "BRACKETLEFT"), key("BACKSLASH", 220, "\\"), key("RBRACKET", 221, "]", "BRACKETRIGHT"),
  key("QUOTE", 222, "'", "APOSTROPHE"),
];

const byName = new Map(MENU_KEYS.flatMap(({ name, aliases }) => [name, ...aliases].map((text) => [text, name])));
const byVk = new Map(MENU_KEYS.map(({ vk, name }) => [vk, name]));

/** The stored name for a key's name or alias, in any case and with any spaces, '-' or '_'
 *  between its words, or null for a key the menu does not know. */
export function canonicalKey(text: string): string | null {
  let wanted = text.trim().toUpperCase();
  if (wanted.length > 1) wanted = wanted.replace(/[ _-]/g, "");
  return byName.get(wanted) ?? null;
}

export type KeyPress = Pick<KeyboardEvent, "code" | "key"> & { keyCode?: number; repeat?: boolean };

export type Captured =
  | { kind: "bound"; key: string }
  | { kind: "cancelled" }
  /** Still waiting: `message` says why the key was not taken, if that is worth saying. */
  | { kind: "waiting"; message: string };

/** What a key pressed while a keybind waits for one means. Escape gives up. */
export function captureKey(press: KeyPress): Captured {
  // The key that began the wait may still be held.
  if (press.repeat) return { kind: "waiting", message: "" };
  if (press.code === "Escape" || press.key === "Escape") return { kind: "cancelled" };
  // On Windows `keyCode` is the virtual key, which follows the keyboard layout as the menu
  // will. It does not tell the left Shift, Ctrl, or Alt from the right one; `code` does.
  const oneOfTwo = /^(Shift|Control|Alt)(Left|Right)$/.test(press.code);
  const key = (oneOfTwo ? undefined : byVk.get(press.keyCode ?? 0)) ?? canonicalKey(press.code.replace(/^(Key|Digit)/, ""));
  if (key) return { kind: "bound", key };
  return { kind: "waiting", message: `${press.key || press.code || "That key"} cannot be used. Press another key.` };
}
