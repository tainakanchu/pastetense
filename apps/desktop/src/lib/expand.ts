/*
 * Expanding the selected row in place (Space / ⌘↓ / Ctrl+↓): key rules,
 * expansion state and how a text is shown when expanded.
 */

/** The parts of a KeyboardEvent the rules look at. */
export interface KeyLike {
  key: string;
  isComposing?: boolean;
  keyCode?: number;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
}

/**
 * Does this keydown toggle the selected row's expansion?
 * - Space, only while the search box is empty (otherwise it types a space);
 * - ⌘↓ (macOS) / Ctrl+↓ (elsewhere), always;
 * - never while an IME is composing.
 */
export function isExpandToggle(e: KeyLike, query: string, mac: boolean): boolean {
  if (e.isComposing || e.keyCode === 229) return false;
  if (e.key === "ArrowDown") {
    const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
    return mod && !e.altKey && !e.shiftKey;
  }
  const bare = !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey;
  return (e.key === " " || e.key === "Spacebar") && bare && query === "";
}

/** Toggle for the selected row (`null` when nothing is selected). */
export function toggleExpansion(current: string | null, selected: string | null): string | null {
  if (selected === null) return null;
  return current === selected ? null : selected;
}

/** Moving the selection (or the selected entry changing) collapses the row. */
export function expansionAfterSelect(current: string | null, selected: string | null): string | null {
  return current !== null && current === selected ? current : null;
}

/** Lines visible at once in an expanded text row (the rest scrolls). */
export const EXPANDED_LINES = 8;
/** At most this much of a text is rendered (the backend allows 1 MB). */
export const EXPANDED_MAX_CHARS = 20_000;

/** What an expanded row renders: the text (capped) and how much was left out. */
export function expandedText(text: string): { text: string; omittedChars: number } {
  if (text.length <= EXPANDED_MAX_CHARS) return { text, omittedChars: 0 };
  // Do not cut a surrogate pair in half.
  let end = EXPANDED_MAX_CHARS;
  const code = text.charCodeAt(end - 1);
  if (code >= 0xd800 && code <= 0xdbff) end -= 1;
  const shown = text.slice(0, end);
  return { text: shown, omittedChars: Array.from(text).length - Array.from(shown).length };
}

const CODE_START = /^\s*(\/\/|#|\/\*|\*|<\/?[A-Za-z]|[})\]]|(import|export|const|let|var|function|def|fn|pub|class|return|if|for|while|SELECT|FROM|WHERE)\b)/;
const CODE_END = /[{}[\]();,>]\s*$|=>\s*$/;

/**
 * Rough "is this source code / markup / JSON?" check, for a monospace face.
 * Multi-line only, and most non-empty lines must be indented or look like code.
 */
export function looksLikeCode(text: string): boolean {
  const lines = text.split(/\r\n|\r|\n/).filter((l) => l.trim() !== "");
  if (lines.length < 2) return false;
  const codeish = lines.filter((l) => /^(\t| {2,})\S/.test(l) || CODE_START.test(l) || CODE_END.test(l)).length;
  return codeish / lines.length >= 0.6;
}
