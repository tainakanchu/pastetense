/*
 * Text fields and their edit menu (切り取り / コピー / 貼り付け / すべて選択).
 * The webview's own menu is never shown, so the fields get this one.
 */
import { api } from "./lib/api";
import type { EditAction, FieldState } from "./lib/contextMenu";

export type TextField = HTMLInputElement | HTMLTextAreaElement;

/** Input types that hold editable text (not checkboxes, buttons, ranges…). */
const TEXT_TYPES = new Set(["text", "search", "password", "url", "email", "tel", "number", ""]);

/** The text field `target` is (or is inside a label of), if any. */
export function textFieldOf(target: EventTarget | null): TextField | null {
  if (target instanceof HTMLTextAreaElement) return target;
  if (target instanceof HTMLInputElement && TEXT_TYPES.has(target.type)) return target;
  return null;
}

/** Selection of a field (some input types have none: they report 0–0). */
export function selectionOf(field: TextField): [number, number] {
  try {
    return [field.selectionStart ?? 0, field.selectionEnd ?? 0];
  } catch {
    return [0, 0];
  }
}

export function fieldState(field: TextField, selection: [number, number]): FieldState {
  return {
    hasSelection: selection[1] > selection[0],
    editable: !field.readOnly && !field.disabled,
    copyable: !(field instanceof HTMLInputElement && field.type === "password"),
    hasText: field.value !== "",
  };
}

/**
 * Runs an edit command on `field` with `selection` restored first. Cut / copy
 * go through the webview's own commands (they need the click's user gesture,
 * so this must run synchronously in the handler); paste reads the clipboard
 * through the backend and inserts as typing would (undo, input events).
 */
export function runEdit(action: EditAction, field: TextField, selection: [number, number]): void {
  field.focus({ preventScroll: true });
  try {
    field.setSelectionRange(selection[0], selection[1]);
  } catch {
    // number / email inputs have no selection API.
  }
  switch (action) {
    case "cut":
      document.execCommand("cut");
      break;
    case "copyText":
      document.execCommand("copy");
      break;
    case "selectAll":
      field.select();
      break;
    case "pasteText":
      void api
        .clipboardText()
        .then((text) => {
          if (!text) return;
          field.focus({ preventScroll: true });
          // Single-line fields drop line breaks themselves; keep them as spaces instead.
          const insert = field instanceof HTMLInputElement ? text.replace(/\r\n|\r|\n/g, " ") : text;
          if (!document.execCommand("insertText", false, insert)) field.setRangeText(insert, field.selectionStart ?? 0, field.selectionEnd ?? 0, "end");
        })
        .catch(() => undefined);
      break;
  }
}
