/*
 * The list's paste keys: Enter pastes (with formatting), Shift+Enter pastes
 * the text only, ⌘C / Ctrl+C copies the selected entry without pasting —
 * unless text is selected in the search box, where it copies that text as
 * usual.
 */
import type { PasteMode } from "./api";
import type { KeyLike } from "./expand";

export interface PasteKeyContext {
  mac: boolean;
  /** Text is selected in the focused text field (the search box). */
  textSelected: boolean;
}

/** What a keydown on the list does with the selected entry, or null (not a paste key). */
export function pasteKey(e: KeyLike & { code?: string }, o: PasteKeyContext): PasteMode | null {
  if (e.isComposing) return null;
  if (e.key === "Enter") return e.shiftKey ? "plain" : "paste";
  const mod = o.mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  const isC = e.key.toLowerCase() === "c" || e.code === "KeyC";
  if (mod && isC && !e.shiftKey && !e.altKey) return o.textSelected ? null : "copy";
  return null;
}
