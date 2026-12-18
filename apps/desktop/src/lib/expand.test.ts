import { describe, expect, it } from "vitest";
import {
  EXPANDED_MAX_CHARS,
  expandedText,
  isExpandToggle,
  looksLikeCode,
  nextExpansion,
  toggleButtonHandlers,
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

  it("collapses when the selection moves by keyboard or the query changes", () => {
    expect(nextExpansion("i1", { type: "keyMove" })).toBe(null);
    expect(nextExpansion("i1", { type: "query" })).toBe(null);
    expect(nextExpansion(null, { type: "keyMove" })).toBe(null);
  });

  it("never expands without an explicit action", () => {
    // Hovering (the selection following the mouse) neither expands nor collapses.
    expect(nextExpansion(null, { type: "hover" })).toBe(null);
    expect(nextExpansion("i1", { type: "hover" })).toBe("i1");
    // Only Space / ⌘↓ (on an item) and the row button expand.
    expect(nextExpansion(null, { type: "key", selected: "i2" })).toBe("i2");
    expect(nextExpansion(null, { type: "key", selected: null })).toBe(null);
    expect(nextExpansion(null, { type: "button", key: "i3" })).toBe("i3");
  });

  it("the row button toggles its own row, whichever is selected", () => {
    expect(nextExpansion("i3", { type: "button", key: "i3" })).toBe(null);
    expect(nextExpansion("i1", { type: "button", key: "i3" })).toBe("i3");
    // Space on another (hovered) row moves the expansion there.
    expect(nextExpansion("i3", { type: "key", selected: "i4" })).toBe("i4");
  });
});

describe("row expand button", () => {
  const event = (key?: string) => {
    const e = { key, defaultPrevented: false, propagationStopped: false };
    return Object.assign(e, {
      preventDefault: () => void (e.defaultPrevented = true),
      stopPropagation: () => void (e.propagationStopped = true),
    });
  };

  it("toggles without the click reaching the row (which pastes)", () => {
    let toggles = 0;
    const h = toggleButtonHandlers(() => toggles++);
    const click = event();
    h.onClick(click);
    expect(toggles).toBe(1);
    expect(click.propagationStopped).toBe(true);
    // Pressing it keeps the focus in the search box.
    const down = event();
    h.onMouseDown(down);
    expect(down.defaultPrevented).toBe(true);
    expect(toggles).toBe(1);
  });

  it("keeps Enter / Space on the focused button away from the panel's keys", () => {
    const h = toggleButtonHandlers(() => {});
    for (const k of ["Enter", " "]) {
      const e = event(k);
      h.onKeyDown(e);
      expect(e.propagationStopped).toBe(true);
      expect(e.defaultPrevented).toBe(false); // the button's own click still happens
    }
    const arrow = event("ArrowDown");
    h.onKeyDown(arrow);
    expect(arrow.propagationStopped).toBe(false);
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
