import { describe, expect, it } from "vitest";
import { pasteKey } from "./listKeys";

const key = (k: string, mods: Partial<{ meta: boolean; ctrl: boolean; alt: boolean; shift: boolean; code: string; composing: boolean }> = {}) => ({
  key: k,
  code: mods.code,
  metaKey: !!mods.meta,
  ctrlKey: !!mods.ctrl,
  altKey: !!mods.alt,
  shiftKey: !!mods.shift,
  isComposing: !!mods.composing,
});

const mac = { mac: true, textSelected: false };
const win = { mac: false, textSelected: false };

describe("paste keys on the list", () => {
  it("Enter pastes with formatting, Shift+Enter as plain text", () => {
    for (const o of [mac, win]) {
      expect(pasteKey(key("Enter"), o)).toBe("paste");
      expect(pasteKey(key("Enter", { shift: true }), o)).toBe("plain");
      // Still a paste with text selected in the search box.
      expect(pasteKey(key("Enter", { shift: true }), { ...o, textSelected: true })).toBe("plain");
    }
    expect(pasteKey(key("Enter", { composing: true }), win)).toBeNull();
  });

  it("⌘C / Ctrl+C copy only, unless text is selected in the search box", () => {
    expect(pasteKey(key("c", { meta: true }), mac)).toBe("copy");
    expect(pasteKey(key("c", { ctrl: true }), win)).toBe("copy");
    expect(pasteKey(key("C", { ctrl: true }), win)).toBe("copy");
    // A Japanese IME may report the letter by its code only.
    expect(pasteKey(key("Process", { ctrl: true, code: "KeyC" }), win)).toBe("copy");
    expect(pasteKey(key("c", { meta: true }), { ...mac, textSelected: true })).toBeNull();
    expect(pasteKey(key("c", { ctrl: true }), { ...win, textSelected: true })).toBeNull();
  });

  it("other combinations are not copy", () => {
    expect(pasteKey(key("c", { ctrl: true }), mac)).toBeNull(); // Ctrl+C on macOS
    expect(pasteKey(key("c", { meta: true }), win)).toBeNull();
    expect(pasteKey(key("c", { ctrl: true, shift: true }), win)).toBeNull(); // DevTools-ish
    expect(pasteKey(key("c", { meta: true, alt: true }), mac)).toBeNull();
    expect(pasteKey(key("c"), win)).toBeNull(); // typing "c"
    expect(pasteKey(key("v", { ctrl: true }), win)).toBeNull();
  });
});
