import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { ItemRow } from "./ItemRow";
import type { Item } from "./lib/api";

const item: Item = {
  kind: "item",
  id: 7,
  preview: "hello",
  createdAt: 0,
  lastUsedAt: 0,
  pinned: false,
  charCount: 5,
};

const render = (expanded: boolean, selected = false, it: Item = item) =>
  renderToStaticMarkup(
    createElement(ItemRow, {
      item: it,
      index: 0,
      domId: "opt-i7",
      selected,
      expanded,
      listWidth: 400,
      ordinal: 1,
      query: "",
      now: 0,
      onHover: () => {},
      onActivate: () => {},
      onToggle: () => {},
    }),
  );

describe("ItemRow expand button", () => {
  it("is always rendered (its space is reserved) and labelled by state", () => {
    const closed = render(false);
    expect(closed).toContain('class="row-toggle"');
    expect(closed).toContain('aria-expanded="false"');
    expect(closed).toContain('aria-label="展開"');
    expect(closed).toContain('tabindex="-1"');
    const open = render(true, true);
    expect(open).toContain('aria-label="折りたたむ"');
    expect(open).toContain('tabindex="0"');
  });

  it("a collapsed row has no fixed height (nothing grows by itself)", () => {
    expect(render(false, true)).not.toContain("height:");
  });
});

describe("ItemRow formatting chip", () => {
  it("only on texts kept with formatting", () => {
    expect(render(false)).not.toContain("chip-fmt");
    const rich = render(false, false, { ...item, rich: true });
    expect(rich).toContain('class="chip-fmt"');
    expect(rich).toContain('aria-label="書式付き"');
    expect(rich).toContain(">書式</span>");
    expect(rich).toContain("5 文字 · 書式付き");
  });
  it("expanded: in the summary instead", () => {
    const open = render(true, true, { ...item, rich: true });
    expect(open).not.toContain("chip-fmt");
    expect(open).toContain("書式付き");
  });
});
