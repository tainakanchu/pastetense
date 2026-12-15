import { describe, expect, it } from "vitest";
import { acceleratorKeys, captureKey, formatAccelerator, heldModifiers, keyName, type KeyInput } from "./hotkey";

const ev = (code: string, key: string, mods: Partial<KeyInput> = {}): KeyInput => ({
  code,
  key,
  metaKey: false,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
});

describe("captureKey", () => {
  it("maps ⌘ on macOS and Ctrl elsewhere to CmdOrCtrl", () => {
    expect(captureKey(ev("KeyV", "v", { metaKey: true, shiftKey: true }), true)).toEqual({
      kind: "done",
      accelerator: "CmdOrCtrl+Shift+V",
    });
    expect(captureKey(ev("KeyV", "V", { ctrlKey: true, shiftKey: true }), false)).toEqual({
      kind: "done",
      accelerator: "CmdOrCtrl+Shift+V",
    });
  });

  it("keeps the other modifiers explicit", () => {
    expect(captureKey(ev("Space", " ", { ctrlKey: true, altKey: true }), true)).toEqual({
      kind: "done",
      accelerator: "Ctrl+Alt+Space",
    });
    expect(captureKey(ev("KeyK", "k", { metaKey: true, altKey: true }), false)).toEqual({
      kind: "done",
      accelerator: "Alt+Super+K",
    });
  });

  it("uses the physical key, not the produced character", () => {
    // ⌥V on a Mac produces "√".
    expect(captureKey(ev("KeyV", "√", { altKey: true }), true)).toEqual({ kind: "done", accelerator: "Alt+V" });
    expect(captureKey(ev("Digit2", "@", { ctrlKey: true, shiftKey: true }), false)).toEqual({
      kind: "done",
      accelerator: "CmdOrCtrl+Shift+2",
    });
  });

  it("waits while only modifiers are held", () => {
    expect(captureKey(ev("ShiftLeft", "Shift", { shiftKey: true }), true)).toEqual({ kind: "pending" });
    expect(captureKey(ev("MetaLeft", "Meta", { metaKey: true }), true)).toEqual({ kind: "pending" });
  });

  it("cancels on a bare Escape", () => {
    expect(captureKey(ev("Escape", "Escape"), true)).toEqual({ kind: "cancel" });
  });

  it("requires a non-Shift modifier except for function keys", () => {
    expect(captureKey(ev("KeyV", "v"), true).kind).toBe("error");
    expect(captureKey(ev("KeyV", "V", { shiftKey: true }), false).kind).toBe("error");
    expect(captureKey(ev("F8", "F8"), false)).toEqual({ kind: "done", accelerator: "F8" });
    expect(captureKey(ev("F13", "F13", { shiftKey: true }), true)).toEqual({ kind: "done", accelerator: "Shift+F13" });
  });

  it("rejects keys the shortcut plugin cannot register", () => {
    expect(captureKey(ev("IntlYen", "¥", { metaKey: true }), true).kind).toBe("error");
  });
});

describe("keyName", () => {
  it("covers letters, digits, arrows and punctuation", () => {
    expect(keyName("KeyA")).toBe("A");
    expect(keyName("Digit0")).toBe("0");
    expect(keyName("ArrowUp")).toBe("Up");
    expect(keyName("Comma")).toBe("Comma");
    expect(keyName("Numpad7")).toBe("Numpad7");
    expect(keyName("F12")).toBe("F12");
    expect(keyName("F25")).toBeNull();
  });
});

describe("formatAccelerator", () => {
  it("uses symbols in Apple's order on macOS", () => {
    expect(formatAccelerator("CmdOrCtrl+Shift+V", true)).toBe("⇧⌘V");
    expect(formatAccelerator("Ctrl+Alt+Space", true)).toBe("⌃⌥Space");
    expect(formatAccelerator("Shift+CommandOrControl+Up", true)).toBe("⇧⌘↑");
  });
  it("uses words elsewhere", () => {
    expect(formatAccelerator("CmdOrCtrl+Shift+V", false)).toBe("Ctrl+Shift+V");
    expect(formatAccelerator("Alt+Super+KeyK", false)).toBe("Alt+Win+K");
    expect(formatAccelerator("CmdOrCtrl+Comma", false)).toBe("Ctrl+,");
  });
  it("splits into keycaps and shows held modifiers", () => {
    expect(acceleratorKeys("CmdOrCtrl+Shift+V", true)).toEqual(["⇧", "⌘", "V"]);
    expect(heldModifiers({ metaKey: true, ctrlKey: false, altKey: false, shiftKey: true }, true)).toEqual([
      "CmdOrCtrl",
      "Shift",
    ]);
  });
});
