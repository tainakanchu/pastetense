import { describe, expect, it } from "vitest";
import type { Hole, Item } from "./api";
import {
  ariaShortcut,
  editMenu,
  elementAnchor,
  isMenuKey,
  menuKey,
  openableUrl,
  placeMenu,
  pointerAnchor,
  rowMenu,
  shortcutLabel,
  type MenuEntry,
  type MenuItem,
} from "./contextMenu";

const key = (k: string, mods: Partial<{ meta: boolean; ctrl: boolean; alt: boolean; shift: boolean; code: string }> = {}) => ({
  key: k,
  code: mods.code,
  metaKey: !!mods.meta,
  ctrlKey: !!mods.ctrl,
  altKey: !!mods.alt,
  shiftKey: !!mods.shift,
});

const text: Item = { kind: "item", id: 1, preview: "hello", createdAt: 0, lastUsedAt: 0, pinned: false, charCount: 5 };
const url: Item = { ...text, id: 2, preview: "https://example.com/a?b=1" };
const image: Item = {
  ...text,
  id: 3,
  preview: "",
  charCount: 0,
  contentType: "image",
  image: { width: 10, height: 10, bytes: 100, thumbUrl: "x" },
};
const plain: Hole = { kind: "hole", id: "h1", at: 0, reason: "concealed" };
const plugged: Hole = { ...plain, id: "h2", heldUntil: Date.now() + 60_000 };

const ctx = { expanded: false, query: "" };
const actions = (m: MenuEntry[]) => m.map((e) => (e.kind === "item" ? e.action : "|"));
const items = (m: MenuEntry[]) => m.filter((e): e is MenuItem => e.kind === "item");

describe("row menu items per entry kind", () => {
  it("text: paste / plain / copy | expand / pin | delete", () => {
    expect(actions(rowMenu(text, ctx))).toEqual(["paste", "plain", "copy", "|", "toggleExpand", "togglePin", "|", "delete"]);
    expect(items(rowMenu(text, ctx)).find((i) => i.action === "plain")?.disabled).toBeFalsy();
    expect(items(rowMenu({ ...text, rich: true }, ctx)).find((i) => i.action === "plain")?.disabled).toBeFalsy();
  });
  it("url: adds ブラウザで開く before delete", () => {
    const m = rowMenu(url, ctx);
    expect(actions(m)).toEqual(["paste", "plain", "copy", "|", "toggleExpand", "togglePin", "|", "openUrl", "|", "delete"]);
    expect(items(m).find((i) => i.action === "openUrl")?.label).toBe("ブラウザで開く");
  });
  it("image: no open, expand stays (the preview); no formatting to drop", () => {
    expect(actions(rowMenu(image, ctx))).toEqual(["paste", "plain", "copy", "|", "toggleExpand", "togglePin", "|", "delete"]);
    expect(items(rowMenu(image, ctx)).find((i) => i.action === "plain")?.disabled).toBe(true);
  });
  it("plugged hole: paste / copy only; plain hole: no menu", () => {
    expect(actions(rowMenu(plugged, ctx))).toEqual(["paste", "copy"]);
    expect(rowMenu(plain, ctx)).toEqual([]);
    expect(rowMenu(undefined, ctx)).toEqual([]);
  });
  it("labels follow state", () => {
    const pinned = items(rowMenu({ ...text, pinned: true }, { expanded: true, query: "" }));
    expect(pinned.map((i) => i.label)).toContain("ピンを外す");
    expect(pinned.map((i) => i.label)).toContain("折りたたむ");
    expect(items(rowMenu(text, ctx)).map((i) => i.label)).toEqual(["貼り付け", "書式なしで貼り付け", "コピーのみ", "展開", "ピン留め", "削除"]);
  });
  it("delete is destructive; mnemonics are unique per menu", () => {
    for (const e of [text, url, image, plugged]) {
      const m = items(rowMenu(e, ctx));
      expect(new Set(m.map((i) => i.mnemonic)).size).toBe(m.length);
    }
    expect(items(rowMenu(text, ctx)).find((i) => i.action === "delete")?.destructive).toBe(true);
    expect(items(rowMenu(text, ctx)).map((i) => i.mnemonic)).toEqual(["P", "T", "C", "E", "I", "D"]);
    expect(items(rowMenu(plugged, ctx)).map((i) => i.mnemonic)).toEqual(["P", "C"]);
  });
  it("expand shows Space with an empty search, ⌘↓ / Ctrl+↓ while searching", () => {
    const exp = (q: string) => items(rowMenu(text, { expanded: false, query: q })).find((i) => i.action === "toggleExpand")!;
    expect(shortcutLabel(exp("").shortcut!, false)).toBe("Space");
    expect(shortcutLabel(exp("he").shortcut!, true)).toBe("⌘↓");
    expect(shortcutLabel(exp("he").shortcut!, false)).toBe("Ctrl+↓");
  });
});

describe("shortcut labels", () => {
  it("platform-aware, like native menus", () => {
    const m = items(rowMenu(url, ctx));
    expect(m.map((i) => shortcutLabel(i.shortcut!, true))).toEqual(["↩", "⇧↩", "⌘C", "Space", "⌘P", "⌘O", "⌘⌫"]);
    expect(m.map((i) => shortcutLabel(i.shortcut!, false))).toEqual([
      "Enter",
      "Shift+Enter",
      "Ctrl+C",
      "Space",
      "Ctrl+P",
      "Ctrl+O",
      "Ctrl+Backspace",
    ]);
    expect(m.map((i) => ariaShortcut(i.shortcut!, false))).toEqual([
      "Enter",
      "Shift+Enter",
      "Control+C",
      "Space",
      "Control+P",
      "Control+O",
      "Control+Backspace",
    ]);
    expect(ariaShortcut({ key: "p", mod: true }, true)).toBe("Meta+P");
  });
});

describe("edit menu", () => {
  const f = { hasSelection: true, editable: true, copyable: true, hasText: true };
  const enabled = (m: MenuEntry[]) => items(m).filter((i) => !i.disabled).map((i) => i.action);
  it("everything with a selection", () => {
    expect(enabled(editMenu(f))).toEqual(["cut", "copyText", "pasteText", "selectAll"]);
    expect(items(editMenu(f)).map((i) => `${i.label}(${i.mnemonic})`)).toEqual([
      "切り取り(T)",
      "コピー(C)",
      "貼り付け(P)",
      "すべて選択(A)",
    ]);
  });
  it("no selection: no cut / copy; read-only: no cut / paste; password: never copied", () => {
    expect(enabled(editMenu({ ...f, hasSelection: false }))).toEqual(["pasteText", "selectAll"]);
    expect(enabled(editMenu({ ...f, editable: false }))).toEqual(["copyText", "selectAll"]);
    expect(enabled(editMenu({ ...f, copyable: false }))).toEqual(["pasteText", "selectAll"]);
    expect(enabled(editMenu({ ...f, hasSelection: false, hasText: false }))).toEqual(["pasteText"]);
  });
});

describe("opening from the keyboard", () => {
  it("Application key and Shift+F10", () => {
    expect(isMenuKey(key("ContextMenu"))).toBe(true);
    expect(isMenuKey(key("F10", { shift: true }))).toBe(true);
    expect(isMenuKey(key("F10"))).toBe(false);
    expect(isMenuKey(key("F10", { shift: true, ctrl: true }))).toBe(false);
    expect(isMenuKey({ ...key("ContextMenu"), isComposing: true })).toBe(false);
  });
});

describe("keys while the menu is open", () => {
  const m = rowMenu(url, ctx); // 0 paste, 1 plain, 2 copy, 3 |, 4 expand, 5 pin, 6 |, 7 open, 8 |, 9 delete
  it("↑ / ↓ wrap and skip separators; nothing highlighted yet → first / last", () => {
    expect(menuKey(key("ArrowDown"), m, -1, false)).toEqual({ type: "focus", index: 0 });
    expect(menuKey(key("ArrowUp"), m, -1, false)).toEqual({ type: "focus", index: 9 });
    expect(menuKey(key("ArrowDown"), m, 2, false)).toEqual({ type: "focus", index: 4 });
    expect(menuKey(key("ArrowDown"), m, 9, false)).toEqual({ type: "focus", index: 0 });
    expect(menuKey(key("ArrowUp"), m, 0, false)).toEqual({ type: "focus", index: 9 });
    expect(menuKey(key("Home"), m, 7, false)).toEqual({ type: "focus", index: 0 });
    expect(menuKey(key("End"), m, 0, false)).toEqual({ type: "focus", index: 9 });
  });
  it("disabled items are skipped and never run", () => {
    const e = editMenu({ hasSelection: false, editable: true, copyable: true, hasText: true });
    expect(menuKey(key("ArrowDown"), e, -1, false)).toEqual({ type: "focus", index: 2 });
    expect(menuKey(key("ArrowUp"), e, 2, false)).toEqual({ type: "focus", index: 4 });
    expect(menuKey(key("t"), e, -1, false)).toEqual({ type: "ignore" });
    expect(menuKey(key("x", { ctrl: true }), e, -1, false)).toEqual({ type: "ignore" });
    // An image's "書式なしで貼り付け": skipped by ↓, not run by T or Shift+Enter.
    const im = rowMenu(image, ctx);
    expect(menuKey(key("ArrowDown"), im, 0, false)).toEqual({ type: "focus", index: 2 });
    expect(menuKey(key("t"), im, -1, false)).toEqual({ type: "ignore" });
    expect(menuKey(key("Enter", { shift: true }), im, 0, false)).toEqual({ type: "ignore" });
  });
  it("Enter / Space run the highlighted item", () => {
    expect(menuKey(key("Enter"), m, 5, false)).toEqual({ type: "run", index: 5 });
    expect(menuKey(key(" "), m, 7, false)).toEqual({ type: "run", index: 7 });
    expect(menuKey(key("Enter"), m, -1, false)).toEqual({ type: "ignore" });
  });
  it("Esc / Tab close", () => {
    expect(menuKey(key("Escape"), m, 0, false)).toEqual({ type: "close" });
    expect(menuKey(key("Tab"), m, 0, false)).toEqual({ type: "close" });
  });
  it("mnemonics, also while an IME turns letters into Process", () => {
    expect(menuKey(key("p"), m, -1, false)).toEqual({ type: "run", index: 0 });
    expect(menuKey(key("t"), m, -1, false)).toEqual({ type: "run", index: 1 });
    expect(menuKey(key("C", { shift: true }), m, -1, false)).toEqual({ type: "run", index: 2 });
    expect(menuKey(key("i"), m, -1, true)).toEqual({ type: "run", index: 5 });
    expect(menuKey(key("o", { alt: true }), m, -1, false)).toEqual({ type: "run", index: 7 });
    expect(menuKey(key("Process", { code: "KeyD" }), m, -1, false)).toEqual({ type: "run", index: 9 });
    expect(menuKey(key("Process", { code: "KeyT" }), m, -1, false)).toEqual({ type: "run", index: 1 });
    expect(menuKey(key("z"), m, -1, false)).toEqual({ type: "ignore" });
  });
  it("the items' own shortcuts work inside the menu", () => {
    expect(menuKey(key("p", { ctrl: true }), m, 0, false)).toEqual({ type: "run", index: 5 });
    expect(menuKey(key("p", { meta: true }), m, 0, true)).toEqual({ type: "run", index: 5 });
    // ⌘P is not Ctrl+P on macOS (and vice versa)
    expect(menuKey(key("p", { ctrl: true }), m, 0, true)).toEqual({ type: "ignore" });
    expect(menuKey(key("Backspace", { ctrl: true }), m, 0, false)).toEqual({ type: "run", index: 9 });
    expect(menuKey(key("o", { ctrl: true }), m, 0, false)).toEqual({ type: "run", index: 7 });
    expect(menuKey(key("Enter", { shift: true }), m, 5, false)).toEqual({ type: "run", index: 1 });
    expect(menuKey(key("c", { ctrl: true }), m, 0, false)).toEqual({ type: "run", index: 2 });
    expect(menuKey(key("c", { meta: true }), m, 0, true)).toEqual({ type: "run", index: 2 });
    const searching = rowMenu(url, { expanded: false, query: "ex" });
    expect(menuKey(key("ArrowDown", { ctrl: true }), searching, 0, false)).toEqual({ type: "run", index: 4 });
  });
  it("other keys are swallowed (list shortcuts are suspended)", () => {
    expect(menuKey(key("1", { ctrl: true }), m, 0, false)).toEqual({ type: "ignore" });
    expect(menuKey(key(",", { ctrl: true }), m, 0, false)).toEqual({ type: "ignore" });
  });
});

describe("placement", () => {
  const panel = { left: 20, top: 12, right: 460, bottom: 572 };
  it("at the pointer when it fits", () => {
    expect(placeMenu(pointerAnchor(100, 100), 200, 150, panel)).toEqual({ left: 100, top: 100 });
  });
  it("shifts left at the right edge, opens upwards at the bottom", () => {
    expect(placeMenu(pointerAnchor(400, 500), 200, 150, panel)).toEqual({ left: 254, top: 350 });
  });
  it("never leaves the panel, even when taller than the room above", () => {
    expect(placeMenu(pointerAnchor(0, 100), 200, 150, panel)).toEqual({ left: 26, top: 100 });
    expect(placeMenu(pointerAnchor(100, 80), 200, 600, panel)).toEqual({ left: 100, top: 18 });
  });
  it("keyboard: under the row near its left, above it when there is no room", () => {
    const row = { left: 26, top: 200, right: 454, bottom: 236 };
    expect(placeMenu(elementAnchor(row), 200, 150, panel)).toEqual({ left: 38, top: 238 });
    const low = { left: 26, top: 500, right: 454, bottom: 536 };
    expect(placeMenu(elementAnchor(low), 200, 150, panel)).toEqual({ left: 38, top: 348 });
  });
});

describe("ブラウザで開く: URL check", () => {
  it("plain http(s) URLs only", () => {
    expect(openableUrl("https://example.com/a?b=1#c")).toBe("https://example.com/a?b=1#c");
    expect(openableUrl("  http://example.com  ")).toBe("http://example.com/");
    for (const bad of [
      "",
      "example.com",
      "file:///etc/passwd",
      "javascript:alert(1)",
      "ftp://example.com",
      "https:///path",
      "https://\\\\evil.example",
      "https://user:pw@example.com",
      "https://example.com/a b",
      "see https://example.com",
      "https://example.com\nhttps://evil.example",
      "https://example.com/\u0007",
      `https://example.com/${"a".repeat(2100)}`,
    ]) {
      expect(openableUrl(bad), bad).toBeNull();
    }
  });
});
