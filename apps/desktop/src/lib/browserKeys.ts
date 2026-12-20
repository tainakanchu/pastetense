/*
 * The panel is an app, not a web page: keys that would make the webview act
 * like a browser (reload, print, find, save, view source, back / forward, zoom,
 * caret browsing, DevTools in release builds) are swallowed. On Windows the
 * same is also switched off in WebView2 itself (panel.rs); this covers macOS
 * (WKWebView) and is a second line on Windows.
 *
 * Text editing keys (⌘/Ctrl + A C V X Z Y, word moves and deletes) are never
 * touched, and neither are the panel's own shortcuts: only the browser's
 * default action is prevented, the panel's handlers still see the key.
 */
import type { KeyLike } from "./expand";

export interface GuardOptions {
  mac: boolean;
  /** Development build: DevTools keys stay. */
  dev: boolean;
  /** Focus is in a text field (Backspace edits there). */
  editable: boolean;
}

/** ⌘/Ctrl + these letters are browser commands, never text editing. */
const BROWSER_LETTERS = new Set(["r", "p", "f", "g", "s", "u", "o", "j", "h", "d", "n", "t", "w", "e", "k", "l"]);
/** Zoom: ⌘/Ctrl with + = - 0 (and ; / ^, the JIS keys that type + and =). */
const ZOOM_KEYS = new Set(["+", "=", "-", "_", "0", ";", "^"]);
const DEVTOOLS_LETTERS = new Set(["i", "j", "c"]);

/** Should the browser's default action for this keydown be prevented? */
export function isBrowserKey(e: KeyLike & { code?: string }, o: GuardOptions): boolean {
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  const mod = o.mac ? e.metaKey : e.ctrlKey;

  // DevTools: F12, Ctrl+Shift+I/J/C, ⌘⌥I/J/C.
  const devtools =
    key === "F12" ||
    (o.mac ? e.metaKey && e.altKey && DEVTOOLS_LETTERS.has(key) : e.ctrlKey && e.shiftKey && DEVTOOLS_LETTERS.has(key));
  if (devtools) return !o.dev;

  // Reload, find again, caret browsing, full screen, address bar.
  if (key === "F5" || key === "F3" || key === "F7" || key === "F11" || key === "F6") return true;
  if (key === "BrowserBack" || key === "BrowserForward" || key === "BrowserRefresh" || key === "BrowserSearch") return true;
  if (key === "BrowserHome" || key === "BrowserFavorites" || key === "BrowserStop") return true;

  // Back / forward: Alt+← / Alt+→, ⌘[ / ⌘], ⌘← / ⌘→ outside text.
  if (e.altKey && !e.ctrlKey && !e.metaKey && (key === "ArrowLeft" || key === "ArrowRight")) return true;
  if (o.mac && e.metaKey && (key === "[" || key === "]")) return true;
  if (key === "Backspace" && !o.editable && !e.ctrlKey && !e.metaKey && !e.altKey) return true;

  if (mod && !e.altKey) {
    if (ZOOM_KEYS.has(key)) return true;
    if (BROWSER_LETTERS.has(key)) return true;
    // Ctrl+Shift+Delete (clear browsing data), Ctrl+Shift+B / O (favorites).
    if (e.shiftKey && (key === "Delete" || key === "b")) return true;
  }
  return false;
}
