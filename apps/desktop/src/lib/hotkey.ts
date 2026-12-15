/*
 * Global-hotkey capture ⇄ accelerator strings as parsed by
 * tauri-plugin-global-shortcut (global-hotkey): "CmdOrCtrl+Shift+V", "Alt+Space", "F8".
 *
 * Keys come from `KeyboardEvent.code` (the physical key), like the OS-level
 * shortcut itself, so Option/Alt combinations and keyboard layouts do not
 * change the result.
 */

export interface KeyInput {
  key: string;
  code: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}

export type Capture =
  /** Only modifiers so far: keep listening. */
  | { kind: "pending" }
  | { kind: "cancel" }
  | { kind: "error"; message: string }
  | { kind: "done"; accelerator: string };

const MODIFIER_KEYS = new Set(["Meta", "Control", "Alt", "Shift", "OS", "AltGraph", "Hyper", "Super", "Fn", "CapsLock"]);

const NAMED: Record<string, string> = {
  Space: "Space",
  Enter: "Enter",
  Tab: "Tab",
  Backspace: "Backspace",
  Delete: "Delete",
  Insert: "Insert",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowUp: "Up",
  ArrowDown: "Down",
  ArrowLeft: "Left",
  ArrowRight: "Right",
  Comma: "Comma",
  Period: "Period",
  Slash: "Slash",
  Semicolon: "Semicolon",
  Quote: "Quote",
  BracketLeft: "BracketLeft",
  BracketRight: "BracketRight",
  Backslash: "Backslash",
  Backquote: "Backquote",
  Minus: "Minus",
  Equal: "Equal",
  NumpadAdd: "NumpadAdd",
  NumpadSubtract: "NumpadSubtract",
  NumpadMultiply: "NumpadMultiply",
  NumpadDivide: "NumpadDivide",
  NumpadDecimal: "NumpadDecimal",
  NumpadEnter: "NumpadEnter",
  NumpadEqual: "NumpadEqual",
};

/** Accelerator name of the main (non-modifier) key, or null if unsupported. */
export function keyName(code: string): string | null {
  let m: RegExpExecArray | null;
  if ((m = /^Key([A-Z])$/.exec(code))) return m[1] ?? null;
  if ((m = /^Digit([0-9])$/.exec(code))) return m[1] ?? null;
  if ((m = /^Numpad([0-9])$/.exec(code))) return `Numpad${m[1]}`;
  if ((m = /^F([1-9]|1[0-9]|2[0-4])$/.exec(code))) return `F${m[1]}`;
  return NAMED[code] ?? null;
}

const isFunctionKey = (name: string) => /^F\d+$/.test(name);

/**
 * Interpret one keydown while capturing. On macOS ⌘ and on other platforms
 * Ctrl become "CmdOrCtrl", so the default "CmdOrCtrl+Shift+V" round-trips.
 */
export function captureKey(e: KeyInput, mac: boolean): Capture {
  const anyModifier = e.metaKey || e.ctrlKey || e.altKey || e.shiftKey;
  if (e.key === "Escape" && !anyModifier) return { kind: "cancel" };
  if (MODIFIER_KEYS.has(e.key)) return { kind: "pending" };

  const main = keyName(e.code);
  if (!main) return { kind: "error", message: "このキーはショートカットに使えません" };

  const mods: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey) mods.push("CmdOrCtrl");
  if (mac && e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (!mac && e.metaKey) mods.push("Super");

  // Without ⌘/Ctrl/Alt the shortcut would swallow ordinary typing (Shift alone types capitals).
  const strong = mods.some((m) => m !== "Shift");
  if (!strong && !isFunctionKey(main)) {
    return { kind: "error", message: mac ? "⌘・⌃・⌥ のいずれかと組み合わせてください" : "Ctrl か Alt と組み合わせてください" };
  }
  return { kind: "done", accelerator: [...mods, main].join("+") };
}

/** Modifier names currently held, in display order (for the live preview). */
export function heldModifiers(e: Pick<KeyInput, "metaKey" | "ctrlKey" | "altKey" | "shiftKey">, mac: boolean): string[] {
  const mods: string[] = [];
  if (mac ? e.metaKey : e.ctrlKey) mods.push("CmdOrCtrl");
  if (mac && e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (!mac && e.metaKey) mods.push("Super");
  return mods;
}

const MAC_MOD: Record<string, string> = {
  CMDORCTRL: "⌘",
  COMMANDORCONTROL: "⌘",
  COMMANDORCTRL: "⌘",
  CMDORCONTROL: "⌘",
  CMD: "⌘",
  COMMAND: "⌘",
  SUPER: "⌘",
  META: "⌘",
  CTRL: "⌃",
  CONTROL: "⌃",
  ALT: "⌥",
  OPTION: "⌥",
  SHIFT: "⇧",
};
const PC_MOD: Record<string, string> = {
  CMDORCTRL: "Ctrl",
  COMMANDORCONTROL: "Ctrl",
  COMMANDORCTRL: "Ctrl",
  CMDORCONTROL: "Ctrl",
  CTRL: "Ctrl",
  CONTROL: "Ctrl",
  ALT: "Alt",
  OPTION: "Alt",
  SHIFT: "Shift",
  SUPER: "Win",
  CMD: "Win",
  COMMAND: "Win",
  META: "Win",
};
/** Apple's order: ⌃ ⌥ ⇧ ⌘; elsewhere Ctrl, Alt, Shift, Win. */
const MAC_ORDER = ["⌃", "⌥", "⇧", "⌘"];
const PC_ORDER = ["Ctrl", "Alt", "Shift", "Win"];

const KEY_LABEL: Record<string, [mac: string, pc: string]> = {
  UP: ["↑", "↑"],
  ARROWUP: ["↑", "↑"],
  DOWN: ["↓", "↓"],
  ARROWDOWN: ["↓", "↓"],
  LEFT: ["←", "←"],
  ARROWLEFT: ["←", "←"],
  RIGHT: ["→", "→"],
  ARROWRIGHT: ["→", "→"],
  ENTER: ["↩", "Enter"],
  TAB: ["⇥", "Tab"],
  BACKSPACE: ["⌫", "Backspace"],
  DELETE: ["⌦", "Del"],
  ESCAPE: ["⎋", "Esc"],
  ESC: ["⎋", "Esc"],
  SPACE: ["Space", "Space"],
  PAGEUP: ["⇞", "PgUp"],
  PAGEDOWN: ["⇟", "PgDn"],
  HOME: ["↖", "Home"],
  END: ["↘", "End"],
  COMMA: [",", ","],
  PERIOD: [".", "."],
  SLASH: ["/", "/"],
  SEMICOLON: [";", ";"],
  QUOTE: ["'", "'"],
  BRACKETLEFT: ["[", "["],
  BRACKETRIGHT: ["]", "]"],
  BACKSLASH: ["\\", "\\"],
  BACKQUOTE: ["`", "`"],
  MINUS: ["-", "-"],
  EQUAL: ["=", "="],
};

/** Accelerator → keycap labels, e.g. ["⇧", "⌘", "V"] or ["Ctrl", "Shift", "V"]. */
export function acceleratorKeys(accelerator: string, mac: boolean): string[] {
  const parts = accelerator
    .split("+")
    .map((p) => p.trim())
    .filter(Boolean);
  const modTable = mac ? MAC_MOD : PC_MOD;
  const order = mac ? MAC_ORDER : PC_ORDER;
  const mods: string[] = [];
  const keys: string[] = [];
  for (const p of parts) {
    const up = p.toUpperCase();
    const mod = modTable[up];
    if (mod) {
      if (!mods.includes(mod)) mods.push(mod);
      continue;
    }
    const named = KEY_LABEL[up];
    let m: RegExpExecArray | null;
    if (named) keys.push(named[mac ? 0 : 1]);
    else if ((m = /^KEY([A-Z])$/.exec(up))) keys.push(m[1] ?? p);
    else if ((m = /^DIGIT([0-9])$/.exec(up))) keys.push(m[1] ?? p);
    else if ((m = /^(?:NUMPAD|NUM)([0-9])$/.exec(up))) keys.push(`Num${m[1]}`);
    else keys.push(p.length === 1 ? p.toUpperCase() : p);
  }
  mods.sort((a, b) => order.indexOf(a) - order.indexOf(b));
  return [...mods, ...keys];
}

/** Human-readable accelerator: "⇧⌘V" on macOS, "Ctrl+Shift+V" elsewhere. */
export function formatAccelerator(accelerator: string, mac: boolean): string {
  return acceleratorKeys(accelerator, mac).join(mac ? "" : "+");
}
