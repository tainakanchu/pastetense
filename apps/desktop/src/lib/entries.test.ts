import { describe, expect, it } from "vitest";
import type { Entry, Hole, Item } from "./api";
import {
  clampSelection,
  clockTime,
  firstSelectable,
  holeLabel,
  lineCount,
  nthItem,
  stepSelection,
  urlParts,
  visibleEntries,
} from "./entries";
import { holeMask, holeShape } from "./holeShape";

const item = (id: number, pinned = false): Item => ({
  kind: "item",
  id,
  preview: `item ${id}`,
  createdAt: 0,
  lastUsedAt: 0,
  pinned,
  charCount: 6,
});
const hole = (id: string, reason: Hole["reason"] = "concealed"): Hole => ({ kind: "hole", id, at: 0, reason });

// H I H H I I H
const list: Entry[] = [hole("a"), item(1), hole("b"), hole("c"), item(2), item(3), hole("d")];

describe("hole-skipping navigation", () => {
  it("finds the first selectable entry", () => {
    expect(firstSelectable(list)).toBe(1);
    expect(firstSelectable([hole("x")])).toBe(-1);
  });
  it("skips holes going down", () => {
    expect(stepSelection(list, 1, 1)).toBe(4);
    expect(stepSelection(list, 4, 1)).toBe(5);
  });
  it("skips holes going up", () => {
    expect(stepSelection(list, 4, -1)).toBe(1);
  });
  it("stays at the ends instead of landing on a hole", () => {
    expect(stepSelection(list, 1, -1)).toBe(1);
    expect(stepSelection(list, 5, 1)).toBe(5);
  });
  it("returns -1 when nothing is selectable", () => {
    expect(stepSelection([hole("x"), hole("y")], 0, 1)).toBe(-1);
    expect(clampSelection([], 0)).toBe(-1);
  });
  it("clamps an index that points at a hole to the next item, else the previous", () => {
    expect(clampSelection(list, 0)).toBe(1);
    expect(clampSelection(list, 2)).toBe(4);
    expect(clampSelection(list, 6)).toBe(5);
    expect(clampSelection(list, 99)).toBe(5);
    expect(clampSelection(list, -3)).toBe(1);
    expect(clampSelection(list, 5)).toBe(5);
  });
  it("numbers shortcuts by items only", () => {
    expect(nthItem(list, 1)?.id).toBe(1);
    expect(nthItem(list, 3)?.id).toBe(3);
    expect(nthItem(list, 4)).toBeUndefined();
  });
  it("hides holes while searching", () => {
    expect(visibleEntries(list, "")).toHaveLength(7);
    expect(visibleEntries(list, "  ")).toHaveLength(7);
    expect(visibleEntries(list, "item").every((e) => e.kind === "item")).toBe(true);
  });
});

describe("hole labels", () => {
  const now = new Date(2026, 11, 15, 18, 0).getTime();
  it("uses HH:MM for today", () => {
    expect(clockTime(new Date(2026, 11, 15, 9, 5).getTime(), now)).toBe("09:05");
  });
  it("adds the date for other days", () => {
    expect(clockTime(new Date(2026, 11, 14, 23, 59).getTime(), now)).toBe("12/14 23:59");
  });
  it("formats each reason", () => {
    const at = new Date(2026, 11, 15, 14, 32).getTime();
    expect(holeLabel({ at, reason: "concealed" }, now)).toBe("14:32 · 記録しなかった（秘密）");
    expect(holeLabel({ at, reason: "too_large" }, now)).toBe("14:32 · 記録しなかった（大きすぎ）");
    expect(holeLabel({ at, reason: "blank" }, now)).toBe("14:32 · 記録しなかった（空白）");
  });
});

describe("row helpers", () => {
  it("splits URLs", () => {
    expect(urlParts("https://example.com/a?b=1")).toEqual({ scheme: "https://", host: "example.com", rest: "/a?b=1" });
    expect(urlParts("see https://example.com")).toBeNull();
  });
  it("counts lines", () => {
    expect(lineCount({ preview: "a\nb\nc\n" })).toBe(3);
    expect(lineCount({ preview: "one" })).toBe(1);
    expect(lineCount({ preview: "a\nb", lineCount: 40 })).toBe(40);
  });
});

describe("hole shapes", () => {
  it("is deterministic per id", () => {
    expect(holeShape("too_large", "h7", 428).cut).toBe(holeShape("too_large", "h7", 428).cut);
    expect(holeShape("too_large", "h7", 428).cut).not.toBe(holeShape("too_large", "h8", 428).cut);
  });
  it("keeps the concealed cut row-sized and inside the row", () => {
    const s = holeShape("concealed", "h1", 428);
    expect(s.box).toEqual({ x: 6, y: 2, w: 416, h: 32 });
    expect(s.height).toBe(36);
  });
  it("produces an svg data-url mask", () => {
    const s = holeShape("blank", "h1", 428);
    expect(holeMask(s, 428)).toMatch(/^url\("data:image\/svg\+xml,/);
  });
});
