import { describe, expect, it } from "vitest";
import { isBrowserKey } from "./browserKeys";

const k = (key: string, m: Partial<{ meta: boolean; ctrl: boolean; alt: boolean; shift: boolean }> = {}) => ({
  key,
  metaKey: !!m.meta,
  ctrlKey: !!m.ctrl,
  altKey: !!m.alt,
  shiftKey: !!m.shift,
});
const win = { mac: false, dev: false, editable: true };
const mac = { mac: true, dev: false, editable: true };

describe("browser keys", () => {
  it("reload, print, find, save, source, zoom are blocked", () => {
    for (const e of [
      k("F5"),
      k("r", { ctrl: true }),
      k("R", { ctrl: true, shift: true }),
      k("p", { ctrl: true }),
      k("f", { ctrl: true }),
      k("s", { ctrl: true }),
      k("u", { ctrl: true }),
      k("o", { ctrl: true }),
      k("+", { ctrl: true, shift: true }),
      k("-", { ctrl: true }),
      k("0", { ctrl: true }),
      k("F7"),
      k("ArrowLeft", { alt: true }),
      k("ArrowRight", { alt: true }),
      k("BrowserBack"),
    ]) {
      expect(isBrowserKey(e, win), JSON.stringify(e)).toBe(true);
    }
    expect(isBrowserKey(k("r", { meta: true }), mac)).toBe(true);
    expect(isBrowserKey(k("[", { meta: true }), mac)).toBe(true);
  });
  it("text editing keys are never touched", () => {
    for (const l of ["a", "c", "v", "x", "z", "y"]) {
      expect(isBrowserKey(k(l, { ctrl: true }), win)).toBe(false);
      expect(isBrowserKey(k(l, { meta: true }), mac)).toBe(false);
    }
    expect(isBrowserKey(k("Backspace", { ctrl: true }), win)).toBe(false);
    expect(isBrowserKey(k("ArrowLeft", { ctrl: true }), win)).toBe(false);
    expect(isBrowserKey(k("ArrowLeft", { alt: true }), mac)).toBe(true);
    expect(isBrowserKey(k("Backspace"), win)).toBe(false);
    // Backspace outside a text field could navigate back.
    expect(isBrowserKey(k("Backspace"), { ...win, editable: false })).toBe(true);
    // ⌘ is not the modifier on Windows, Ctrl not on macOS.
    expect(isBrowserKey(k("r", { meta: true }), win)).toBe(false);
    expect(isBrowserKey(k("h", { ctrl: true }), mac)).toBe(false);
  });
  it("DevTools only in development builds", () => {
    for (const e of [k("F12"), k("I", { ctrl: true, shift: true }), k("J", { ctrl: true, shift: true })]) {
      expect(isBrowserKey(e, win)).toBe(true);
      expect(isBrowserKey(e, { ...win, dev: true })).toBe(false);
    }
    expect(isBrowserKey(k("i", { meta: true, alt: true }), mac)).toBe(true);
    expect(isBrowserKey(k("i", { meta: true, alt: true }), { ...mac, dev: true })).toBe(false);
  });
});
