import { describe, expect, it } from "vitest";
import {
  EXPANDED_MAX_CHARS,
  expandedText,
  expansionAfterSelect,
  isExpandToggle,
  looksLikeCode,
  toggleExpansion,
  type KeyLike,
} from "./expand";

const key = (k: string, mods: Partial<KeyLike> = {}): KeyLike => ({
  key: k,
  metaKey: false,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  ...mods,
});

describe("isExpandToggle", () => {
  it("Space toggles only while the search box is empty", () => {
    expect(isExpandToggle(key(" "), "", true)).toBe(true);
    expect(isExpandToggle(key(" "), "", false)).toBe(true);
    // Typing a query: Space is a space.
    expect(isExpandToggle(key(" "), "foo", true)).toBe(false);
    expect(isExpandToggle(key(" "), " ", false)).toBe(false);
    // Modified Space is left alone.
    expect(isExpandToggle(key(" ", { shiftKey: true }), "", true)).toBe(false);
    expect(isExpandToggle(key(" ", { ctrlKey: true }), "", false)).toBe(false);
    expect(isExpandToggle(key(" ", { metaKey: true }), "", true)).toBe(false);
  });

  it("⌘↓ / Ctrl+↓ toggle always, by platform", () => {
    expect(isExpandToggle(key("ArrowDown", { metaKey: true }), "query", true)).toBe(true);
    expect(isExpandToggle(key("ArrowDown", { metaKey: true }), "", true)).toBe(true);
    expect(isExpandToggle(key("ArrowDown", { ctrlKey: true }), "query", false)).toBe(true);
    expect(isExpandToggle(key("ArrowDown", { ctrlKey: true }), "", true)).toBe(false);
    expect(isExpandToggle(key("ArrowDown", { metaKey: true }), "", false)).toBe(false);
    expect(isExpandToggle(key("ArrowDown"), "", true)).toBe(false);
    expect(isExpandToggle(key("ArrowDown", { metaKey: true, shiftKey: true }), "", true)).toBe(false);
    expect(isExpandToggle(key("ArrowUp", { metaKey: true }), "", true)).toBe(false);
  });

  it("ignores keys while an IME is composing", () => {
    expect(isExpandToggle(key(" ", { isComposing: true }), "", true)).toBe(false);
    expect(isExpandToggle(key(" ", { keyCode: 229 }), "", false)).toBe(false);
    expect(isExpandToggle(key("ArrowDown", { metaKey: true, isComposing: true }), "", true)).toBe(false);
  });
});

describe("expansion state", () => {
  it("toggles the selected row", () => {
    expect(toggleExpansion(null, "i1")).toBe("i1");
    expect(toggleExpansion("i1", "i1")).toBe(null);
    expect(toggleExpansion("i1", "i2")).toBe("i2");
    expect(toggleExpansion("i1", null)).toBe(null);
  });

  it("collapses when the selection moves", () => {
    expect(expansionAfterSelect("i1", "i1")).toBe("i1");
    expect(expansionAfterSelect("i1", "i2")).toBe(null);
    expect(expansionAfterSelect("i1", null)).toBe(null);
    expect(expansionAfterSelect(null, "i2")).toBe(null);
  });
});

describe("expanded text", () => {
  it("caps very long texts without splitting a character", () => {
    expect(expandedText("short")).toEqual({ text: "short", omittedChars: 0 });
    const long = "a".repeat(EXPANDED_MAX_CHARS - 1) + "😀" + "b".repeat(10);
    const { text, omittedChars } = expandedText(long);
    expect(text).toBe("a".repeat(EXPANDED_MAX_CHARS - 1));
    expect(omittedChars).toBe(11);
  });

  it("spots code, not prose", () => {
    expect(looksLikeCode('{\n  "hotkey": "CmdOrCtrl+Shift+V",\n  "maxItems": 1000\n}')).toBe(true);
    expect(looksLikeCode("const a = 1;\nfunction f() {\n  return a;\n}")).toBe(true);
    expect(looksLikeCode("<div>\n  <span>hi</span>\n</div>")).toBe(true);
    expect(looksLikeCode("const x = 1;")).toBe(false);
    expect(looksLikeCode("来週の定例について。\n開始時刻を変更します。\nよろしくお願いします。")).toBe(false);
    expect(looksLikeCode("- [x] 設計レビュー\n- [ ] 穴のアニメーション")).toBe(false);
    expect(looksLikeCode("Thanks — I'll take a look.\nBest,\nTaro")).toBe(false);
  });
});
