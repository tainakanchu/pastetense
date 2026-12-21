/*
 * The panel's own context menus (the browser's is never shown): one for list
 * rows, and a small edit menu for text fields. Pure rules here — which items,
 * which keys, where the menu goes — the component is `ContextMenu.tsx`.
 */
import type { Entry } from "./api";
import { isImageItem, isItem, isPlugged, urlParts } from "./entries";
import type { KeyLike } from "./expand";
import { toggleLabel } from "./expand";

export type RowAction = "paste" | "plain" | "copy" | "toggleExpand" | "togglePin" | "openUrl" | "delete";
export type EditAction = "cut" | "copyText" | "pasteText" | "selectAll";
export type MenuAction = RowAction | EditAction;

/** A shortcut: `key` as `KeyboardEvent.key` (letters case-insensitive); `mod` is ⌘ on macOS, Ctrl elsewhere. */
export interface Shortcut {
  key: string;
  mod?: boolean;
  shift?: boolean;
}

export interface MenuItem {
  kind: "item";
  action: MenuAction;
  label: string;
  /** Access key (A–Z): pressing it while the menu is open runs the item. Shown as "(X)" on Windows only. */
  mnemonic: string;
  shortcut?: Shortcut;
  disabled?: boolean;
  destructive?: boolean;
}
export type MenuEntry = MenuItem | { kind: "separator" };

const SEP: MenuEntry = { kind: "separator" };

/* ── Shortcuts ─────────────────────────────────────────────────────────── */

const KEY_NAMES: Record<string, { mac: string; other: string; aria: string }> = {
  Enter: { mac: "↩", other: "Enter", aria: "Enter" },
  " ": { mac: "Space", other: "Space", aria: "Space" },
  Backspace: { mac: "⌫", other: "Backspace", aria: "Backspace" },
  ArrowDown: { mac: "↓", other: "↓", aria: "ArrowDown" },
};

/** "⌘P" / "⇧↩" on macOS, "Ctrl+P" / "Shift+Enter" elsewhere (as in native menus). */
export function shortcutLabel(s: Shortcut, mac: boolean): string {
  const name = KEY_NAMES[s.key];
  const key = name ? (mac ? name.mac : name.other) : s.key.toUpperCase();
  if (mac) return `${s.shift ? "⇧" : ""}${s.mod ? "⌘" : ""}${key}`;
  return `${s.mod ? "Ctrl+" : ""}${s.shift ? "Shift+" : ""}${key}`;
}

/** `aria-keyshortcuts` value, e.g. "Meta+P", "Control+Backspace", "Shift+Enter". */
export function ariaShortcut(s: Shortcut, mac: boolean): string {
  const key = KEY_NAMES[s.key]?.aria ?? s.key.toUpperCase();
  return [s.mod && (mac ? "Meta" : "Control"), s.shift && "Shift", key].filter(Boolean).join("+");
}

export function matchesShortcut(e: KeyLike, s: Shortcut, mac: boolean): boolean {
  const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  const noMod = !e.metaKey && !e.ctrlKey;
  if ((s.mod ? !mod : !noMod) || e.altKey || !!s.shift !== e.shiftKey) return false;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  return key === (s.key.length === 1 ? s.key.toLowerCase() : s.key);
}

/* ── Menus ─────────────────────────────────────────────────────────────── */

export interface RowMenuContext {
  /** The row is shown expanded (the item reads "折りたたむ"). */
  expanded: boolean;
  /** Search text: with text typed, Space types, so expand is ⌘↓ / Ctrl+↓. */
  query: string;
}

/**
 * Items of a row's menu, in groups: paste / plain paste / copy | expand / pin
 * | open | delete. "書式なしで貼り付け" (T, as Office's "テキストのみ保持") is
 * shown but disabled for images, which have no formatting (Shift+Enter
 * pastes an image as is). Plugged holes (plain text anyway): paste / copy
 * only. Plain holes have no menu (empty list).
 */
export function rowMenu(entry: Entry | undefined, ctx: RowMenuContext): MenuEntry[] {
  const paste: MenuItem = { kind: "item", action: "paste", label: "貼り付け", mnemonic: "P", shortcut: { key: "Enter" } };
  const copy: MenuItem = {
    kind: "item",
    action: "copy",
    label: "コピーのみ",
    mnemonic: "C",
    shortcut: { key: "c", mod: true },
  };
  if (isPlugged(entry)) return [paste, copy];
  if (!isItem(entry)) return [];
  const plain: MenuItem = {
    kind: "item",
    action: "plain",
    label: "書式なしで貼り付け",
    mnemonic: "T",
    shortcut: { key: "Enter", shift: true },
    disabled: isImageItem(entry),
  };
  const menu: MenuEntry[] = [
    paste,
    plain,
    copy,
    SEP,
    {
      kind: "item",
      action: "toggleExpand",
      label: toggleLabel(ctx.expanded),
      mnemonic: "E",
      shortcut: ctx.query === "" ? { key: " " } : { key: "ArrowDown", mod: true },
    },
    {
      kind: "item",
      action: "togglePin",
      label: entry.pinned ? "ピンを外す" : "ピン留め",
      mnemonic: "I",
      shortcut: { key: "p", mod: true },
    },
  ];
  if (!isImageItem(entry) && openableUrl(entry.preview)) {
    menu.push(SEP, { kind: "item", action: "openUrl", label: "ブラウザで開く", mnemonic: "O", shortcut: { key: "o", mod: true } });
  }
  menu.push(SEP, {
    kind: "item",
    action: "delete",
    label: "削除",
    mnemonic: "D",
    shortcut: { key: "Backspace", mod: true },
    destructive: true,
  });
  return menu;
}

/** What the edit menu needs to know about the text field. */
export interface FieldState {
  /** Some text is selected. */
  hasSelection: boolean;
  /** The field accepts typing (not read-only / disabled). */
  editable: boolean;
  /** Its text may be copied (not a password field). */
  copyable: boolean;
  /** It holds any text (for "すべて選択"). */
  hasText: boolean;
}

/** A text field's menu (Windows mnemonics as in Notepad / Explorer). */
export function editMenu(f: FieldState): MenuEntry[] {
  return [
    {
      kind: "item",
      action: "cut",
      label: "切り取り",
      mnemonic: "T",
      shortcut: { key: "x", mod: true },
      disabled: !(f.hasSelection && f.editable && f.copyable),
    },
    {
      kind: "item",
      action: "copyText",
      label: "コピー",
      mnemonic: "C",
      shortcut: { key: "c", mod: true },
      disabled: !(f.hasSelection && f.copyable),
    },
    {
      kind: "item",
      action: "pasteText",
      label: "貼り付け",
      mnemonic: "P",
      shortcut: { key: "v", mod: true },
      disabled: !f.editable,
    },
    SEP,
    {
      kind: "item",
      action: "selectAll",
      label: "すべて選択",
      mnemonic: "A",
      shortcut: { key: "a", mod: true },
      disabled: !f.hasText,
    },
  ];
}

/* ── Keys ──────────────────────────────────────────────────────────────── */

/** Opens the context menu from the keyboard: the Application (Menu) key, or Shift+F10. */
export function isMenuKey(e: KeyLike): boolean {
  if (e.isComposing) return false;
  if (e.key === "ContextMenu") return true;
  return e.key === "F10" && e.shiftKey && !e.ctrlKey && !e.metaKey && !e.altKey;
}

/** The letter a key names, also while a Japanese IME turns it into "Process" (via `code`). */
function letterOf(e: KeyLike & { code?: string }): string | null {
  if (/^[a-z]$/i.test(e.key)) return e.key.toUpperCase();
  const m = /^Key([A-Z])$/.exec(e.code ?? "");
  return m ? (m[1] ?? null) : null;
}

export type MenuKeyResult =
  /** Highlight (focus) the item at `index`. */
  | { type: "focus"; index: number }
  /** Run the item at `index` (closes the menu). */
  | { type: "run"; index: number }
  /** Close without running anything. */
  | { type: "close" }
  /** Swallow the key: list shortcuts are suspended while the menu is open. */
  | { type: "ignore" };

const enabledIndexes = (entries: MenuEntry[]) =>
  entries.flatMap((m, i) => (m.kind === "item" && !m.disabled ? [i] : []));

/**
 * A keydown while the menu is open. `focus` is the highlighted entry (-1: none,
 * as after opening with the mouse). ↑ / ↓ wrap and skip separators and disabled
 * items; Home / End; Enter / Space run the highlighted item; a mnemonic letter
 * or an item's own shortcut (⌘P, Ctrl+Backspace, Shift+Enter…) runs that item;
 * Esc and Tab close.
 */
export function menuKey(e: KeyLike & { code?: string }, entries: MenuEntry[], focus: number, mac: boolean): MenuKeyResult {
  if (e.isComposing && e.key !== "Escape") return { type: "ignore" };
  const enabled = enabledIndexes(entries);
  const plain = !e.metaKey && !e.ctrlKey && !e.altKey;
  switch (e.key) {
    case "Escape":
      return { type: "close" };
    case "Tab":
      return { type: "close" };
    case "ArrowDown":
    case "ArrowUp": {
      if (!plain || e.shiftKey) break;
      if (enabled.length === 0) return { type: "ignore" };
      const at = enabled.indexOf(focus);
      const down = e.key === "ArrowDown";
      const next =
        at === -1
          ? down
            ? enabled[0]
            : enabled[enabled.length - 1]
          : enabled[(at + (down ? 1 : -1) + enabled.length) % enabled.length];
      return { type: "focus", index: next ?? -1 };
    }
    case "Home":
    case "End":
      if (enabled.length === 0) return { type: "ignore" };
      return { type: "focus", index: (e.key === "Home" ? enabled[0] : enabled[enabled.length - 1]) ?? -1 };
    case "Enter":
    case " ":
    case "Spacebar":
      if (plain && !e.shiftKey) return enabled.includes(focus) ? { type: "run", index: focus } : { type: "ignore" };
      break;
  }
  // The items' own shortcuts.
  const byShortcut = entries.findIndex(
    (m) => m.kind === "item" && !m.disabled && m.shortcut !== undefined && matchesShortcut(e, m.shortcut, mac),
  );
  if (byShortcut !== -1) return { type: "run", index: byShortcut };
  // Access keys (no ⌘ / Ctrl; Alt+letter too, as Windows allows).
  const letter = !e.metaKey && !e.ctrlKey ? letterOf(e) : null;
  if (letter) {
    const byMnemonic = entries.findIndex((m) => m.kind === "item" && !m.disabled && m.mnemonic === letter);
    if (byMnemonic !== -1) return { type: "run", index: byMnemonic };
  }
  return { type: "ignore" };
}

/* ── Placement ─────────────────────────────────────────────────────────── */

export interface Anchor {
  x: number;
  y: number;
  /** Where the menu's bottom goes when it does not fit below `y` (it opens upwards). */
  flipY: number;
}
export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Gap kept between the menu and the panel's edges. */
export const MENU_MARGIN = 6;

/** At the pointer (mouse / Ctrl+click). */
export const pointerAnchor = (x: number, y: number): Anchor => ({ x, y, flipY: y });

/** Opened from the keyboard: under the row (or field), near its left edge; above it if it does not fit. */
export function elementAnchor(rect: Box, inset = 12): Anchor {
  return { x: rect.left + inset, y: rect.bottom + 2, flipY: rect.top - 2 };
}

/** Top-left of a `w`×`h` menu at `anchor`, kept inside `bounds` (the panel). */
export function placeMenu(anchor: Anchor, w: number, h: number, bounds: Box, margin = MENU_MARGIN): { left: number; top: number } {
  let top = anchor.y;
  if (top + h > bounds.bottom - margin) top = anchor.flipY - h;
  top = Math.max(bounds.top + margin, Math.min(top, bounds.bottom - margin - h));
  let left = anchor.x;
  if (left + w > bounds.right - margin) left = bounds.right - margin - w;
  left = Math.max(bounds.left + margin, left);
  return { left: Math.round(left), top: Math.round(top) };
}

/* ── "ブラウザで開く" ─────────────────────────────────────────────────── */

/**
 * The text as an http(s) URL that may be opened in the browser, else null:
 * one token, a host, no user:password. The backend checks the full text again
 * (`safe_http_url`) before opening anything.
 */
export function openableUrl(text: string): string | null {
  const t = text.trim();
  if (t === "" || t.length > 2048 || /[\s\p{Cc}]/u.test(t) || !urlParts(t)) return null;
  // The host right after "//" (a URL parser reads "https:///x" or "https://\\x" as host "x").
  if (!/^https?:\/\/[^/\\]/i.test(t)) return null;
  let url: URL;
  try {
    url = new URL(t);
  } catch {
    return null;
  }
  if ((url.protocol !== "http:" && url.protocol !== "https:") || url.hostname === "") return null;
  if (url.username !== "" || url.password !== "") return null;
  return url.href;
}
