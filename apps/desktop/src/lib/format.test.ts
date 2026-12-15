import { describe, expect, it } from "vitest";
import { relativeTime, truncatePreview } from "./format";

describe("truncatePreview", () => {
  it("collapses newlines and whitespace into one line", () => {
    expect(truncatePreview("  a\n\tb   c \r\n")).toBe("a b c");
  });
  it("keeps short text as-is", () => {
    expect(truncatePreview("hello", 10)).toBe("hello");
  });
  it("truncates by code points with an ellipsis", () => {
    expect(truncatePreview("あいうえおかきくけこ", 5)).toBe("あいうえ…");
    expect(truncatePreview("😀😀😀😀", 3)).toBe("😀😀…");
  });
});

describe("relativeTime", () => {
  const now = Date.UTC(2026, 0, 31, 12, 0, 0);
  it("formats recent times", () => {
    expect(relativeTime(now - 10_000, now)).toBe("たった今");
    expect(relativeTime(now - 5 * 60_000, now)).toBe("5分前");
    expect(relativeTime(now - 3 * 3_600_000, now)).toBe("3時間前");
    expect(relativeTime(now - 2 * 86_400_000, now)).toBe("2日前");
  });
  it("clamps future timestamps to now", () => {
    expect(relativeTime(now + 60_000, now)).toBe("たった今");
  });
  it("falls back to a date for old items", () => {
    expect(relativeTime(now - 60 * 86_400_000, now)).toMatch(/^\d{4}\/\d{1,2}\/\d{1,2}$/);
  });
});
