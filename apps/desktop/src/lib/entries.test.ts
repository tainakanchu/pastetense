import { describe, expect, it } from "vitest";
import type { Entry, Hole, Item } from "./api";
import {
  clampSelection,
  clockTime,
  firstSelectable,
  formatRemaining,
  holeLabel,
  isImageItem,
  isPlugged,
  isSelectable,
  lineCount,
  nthItem,
  stepSelection,
  unplugExpired,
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

describe("plugged holes (secret hold)", () => {
  const plugged = (id: string, heldUntil: number): Hole => ({ ...hole(id), heldUntil });
  // I P H I H(P) I
  const mixed: Entry[] = [item(1), plugged("p", 5_000), hole("x"), item(2), plugged("q", 9_000), item(3)];

  it("is selectable only while plugged", () => {
    expect(isSelectable(mixed[1])).toBe(true);
    expect(isSelectable(mixed[2])).toBe(false);
    expect(isPlugged(mixed[1])).toBe(true);
    expect(isPlugged(item(9))).toBe(false);
  });
  it("lands on plugged holes and skips plain ones", () => {
    expect(stepSelection(mixed, 0, 1)).toBe(1);
    expect(stepSelection(mixed, 1, 1)).toBe(3);
    expect(stepSelection(mixed, 3, 1)).toBe(4);
    expect(stepSelection(mixed, 4, -1)).toBe(3);
    expect(stepSelection(mixed, 3, -1)).toBe(1);
    expect(firstSelectable([hole("a"), plugged("b", 1), item(1)])).toBe(1);
    expect(clampSelection(mixed, 2)).toBe(3);
  });
  it("never numbers plugged holes for ⌘/Ctrl+1–9", () => {
    expect(nthItem(mixed, 2)?.id).toBe(2);
    expect(nthItem(mixed, 3)?.id).toBe(3);
  });
  it("never shows them while searching", () => {
    expect(visibleEntries(mixed, "item").some((e) => e.kind === "hole")).toBe(false);
  });
  it("unplugs locally once the time is up, keeping identity otherwise", () => {
    expect(unplugExpired(mixed, 4_999)).toBe(mixed);
    const after = unplugExpired(mixed, 5_000);
    expect(after).not.toBe(mixed);
    expect(isPlugged(after[1])).toBe(false);
    expect(after[1]).not.toHaveProperty("heldUntil");
    expect(after[4]).toBe(mixed[4]);
    expect(after[0]).toBe(mixed[0]);
    // The selection moves off a lid that just popped out.
    expect(clampSelection(after, 1)).toBe(3);
  });
  it("formats the time left as m:ss, rounding up", () => {
    expect(formatRemaining(72_000)).toBe("1:12");
    expect(formatRemaining(71_001)).toBe("1:12");
    expect(formatRemaining(500)).toBe("0:01");
    expect(formatRemaining(300_000)).toBe("5:00");
    expect(formatRemaining(-5)).toBe("0:00");
  });
  it("labels a plugged hole with the time left", () => {
    const now = new Date(2026, 11, 15, 14, 33).getTime();
    const at = new Date(2026, 11, 15, 14, 32).getTime();
    expect(holeLabel({ at, reason: "concealed", heldUntil: now + 72_000 }, now)).toBe(
      "14:32 · 秘密（この端末で保持中・残り1:12）",
    );
    // Expired (before the refresh arrives): a plain hole again.
    expect(holeLabel({ at, reason: "concealed", heldUntil: now }, now)).toBe("14:32 · 記録しなかった（秘密）");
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
    expect(holeLabel({ at, reason: "excluded" }, now)).toBe("14:32 · 記録しなかった（除外アプリ）");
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
  it("cuts an excluded hole like a concealed one", () => {
    const s = holeShape("excluded", "h1", 428);
    expect(s).toEqual(holeShape("concealed", "h1", 428));
  });
  it("produces an svg data-url mask", () => {
    const s = holeShape("blank", "h1", 428);
    expect(holeMask(s, 428)).toMatch(/^url\("data:image\/svg\+xml,/);
  });
});

describe("image items", () => {
  const image = (id: number): Item => ({
    ...item(id),
    preview: "",
    charCount: 0,
    contentType: "image",
    image: { width: 1280, height: 720, bytes: 250_880, thumbUrl: `pastetense-img://localhost/${id}.thumb.png` },
  });
  // H Img I H Img I
  const mixed: Entry[] = [hole("a"), image(1), item(2), hole("b"), image(3), item(4)];

  it("are told apart from text items", () => {
    expect(isImageItem(mixed[1])).toBe(true);
    expect(isImageItem(mixed[2])).toBe(false);
    expect(isImageItem(mixed[0])).toBe(false);
    expect(isImageItem({ ...item(9), contentType: "text" })).toBe(false);
  });
  it("are selectable and stepped through like text", () => {
    expect(firstSelectable(mixed)).toBe(1);
    expect(stepSelection(mixed, 1, 1)).toBe(2);
    expect(stepSelection(mixed, 2, 1)).toBe(4);
    expect(stepSelection(mixed, 4, -1)).toBe(2);
    expect(clampSelection(mixed, 3)).toBe(4);
  });
  it("count for ⌘/Ctrl+1–9", () => {
    expect(nthItem(mixed, 1)?.id).toBe(1);
    expect(nthItem(mixed, 3)?.id).toBe(3);
    expect(nthItem(mixed, 4)?.id).toBe(4);
  });
  it("are hidden while searching", () => {
    expect(visibleEntries(mixed, "")).toHaveLength(6);
    expect(visibleEntries(mixed, "item").map((e) => e.id)).toEqual([2, 4]);
  });
});
