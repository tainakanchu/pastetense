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

const render = (expanded: boolean, selected = false) =>
  renderToStaticMarkup(
    createElement(ItemRow, {
      item,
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
