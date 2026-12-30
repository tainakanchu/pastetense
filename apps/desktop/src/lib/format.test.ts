import { describe, expect, it } from "vitest";
import type { SyncStatus } from "./api";
import { fitBox, formatBytes, imageLabel, pauseEnd, previewLayout, relativeTime, syncAgo, syncStatusLine, syncStatusTone, thumbWidth, truncatePreview } from "./format";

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

describe("pauseEnd", () => {
  // Built from local fields, so the machine's time zone does not matter.
  const at = (month: number, day: number, hour: number, minute: number, year = 2026) =>
    new Date(year, month - 1, day, hour, minute).getTime();
  it("shows the time alone today", () => {
    expect(pauseEnd(at(3, 10, 15, 4), at(3, 10, 13, 4))).toBe("15:04");
    expect(pauseEnd(at(3, 10, 23, 59), at(3, 10, 0, 0))).toBe("23:59");
    expect(pauseEnd(at(3, 10, 9, 5), at(3, 10, 8, 35))).toBe("09:05");
  });
  it("says tomorrow past midnight, also over a month or a year", () => {
    expect(pauseEnd(at(3, 11, 0, 0), at(3, 10, 23, 30))).toBe("明日 00:00");
    expect(pauseEnd(at(3, 11, 15, 4), at(3, 10, 15, 4))).toBe("明日 15:04");
    expect(pauseEnd(at(4, 1, 1, 0), at(3, 31, 23, 0))).toBe("明日 01:00");
    expect(pauseEnd(at(1, 1, 0, 15, 2027), at(12, 31, 23, 45))).toBe("明日 00:15");
  });
  it("gives the date after that", () => {
    expect(pauseEnd(at(3, 12, 15, 4), at(3, 10, 15, 4))).toBe("3月12日 15:04");
    expect(pauseEnd(at(1, 2, 15, 4, 2027), at(12, 31, 15, 4))).toBe("1月2日 15:04");
  });
});

describe("syncStatusLine", () => {
  const now = Date.UTC(2026, 0, 31, 12, 0, 0);
  const base: SyncStatus = {
    mode: "gdrive+relay",
    fingerprint: "abcd-1234",
    keyStore: "keychain",
    keyKind: "code",
    pending: 0,
    transports: [],
    error: null,
    driveAvailable: true,
    driveLoggedIn: true,
    pairJoin: null,
    pairRequests: [],
  };
  it("handles off / missing status", () => {
    expect(syncStatusLine(null)).toBe("");
    expect(syncStatusLine({ ...base, mode: "off" })).toBe("同期オフ");
  });
  it("shows a global error first", () => {
    expect(syncStatusLine({ ...base, error: "鍵を読めません" }, now)).toBe("エラー: 鍵を読めません");
    expect(syncStatusTone({ ...base, error: "鍵を読めません" })).toBe("error");
  });
  it("treats a device without a key as not set up, not failed", () => {
    expect(syncStatusLine({ ...base, error: "同期が未設定です" }, now)).toBe("同期グループを選ぶと始まります");
    expect(syncStatusTone({ ...base, error: "同期が未設定です" })).toBe("idle");
  });
  it("summarizes each transport", () => {
    const s: SyncStatus = {
      ...base,
      pending: 3,
      transports: [
        { name: "gdrive", connected: true, lastSyncAt: now - 12_000, error: null },
        { name: "relay", connected: false, lastSyncAt: null, error: "relay: disconnected" },
      ],
    };
    expect(syncStatusLine(s, now)).toBe(
      "Drive: 同期済み（最終 12秒前） / リレー: relay: disconnected / 未送信 3 件",
    );
    expect(
      syncStatusLine(
        { ...base, transports: [{ name: "gdrive", connected: false, lastSyncAt: null, error: "ログインが必要です" }] },
        now,
      ),
    ).toBe("Drive: ログインが必要です");
    expect(
      syncStatusLine({ ...base, transports: [{ name: "gdrive", connected: false, lastSyncAt: null, error: null }] }, now),
    ).toBe("Drive: 接続中…");
    expect(
      syncStatusLine({ ...base, transports: [{ name: "relay", connected: true, lastSyncAt: null, error: null }] }, now),
    ).toBe("リレー: 接続中");
  });
});

describe("syncStatusTone", () => {
  const base: SyncStatus = {
    mode: "gdrive+relay",
    fingerprint: "x",
    keyStore: "keychain",
    keyKind: "code",
    pending: 0,
    transports: [],
    error: null,
    driveAvailable: true,
    driveLoggedIn: true,
    pairJoin: null,
    pairRequests: [],
  };
  it("maps states to tones", () => {
    expect(syncStatusTone(null)).toBe("off");
    expect(syncStatusTone({ ...base, mode: "off" })).toBe("off");
    expect(syncStatusTone({ ...base, error: "e" })).toBe("error");
    expect(syncStatusTone({ ...base, transports: [{ name: "relay", connected: true, lastSyncAt: null, error: null }] })).toBe("ok");
    expect(syncStatusTone({ ...base, transports: [{ name: "relay", connected: false, lastSyncAt: null, error: null }] })).toBe("idle");
    expect(syncStatusTone({ ...base, transports: [{ name: "gdrive", connected: false, lastSyncAt: null, error: null }] })).toBe("idle");
    const signedOut = { name: "gdrive", connected: false, lastSyncAt: null, error: "ログインが必要です" } as const;
    expect(syncStatusTone({ ...base, transports: [signedOut] })).toBe("idle");
  });
});

describe("syncAgo", () => {
  const now = Date.UTC(2026, 0, 31, 12, 0, 0);
  it("uses seconds in the first minute", () => {
    expect(syncAgo(now - 2_000, now)).toBe("たった今");
    expect(syncAgo(now - 12_000, now)).toBe("12秒前");
    expect(syncAgo(now - 5 * 60_000, now)).toBe("5分前");
  });
});

describe("image size labels", () => {
  it("formats bytes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(820)).toBe("820 B");
    expect(formatBytes(1023)).toBe("1023 B");
    expect(formatBytes(1024)).toBe("1 KB");
    expect(formatBytes(250_880)).toBe("245 KB");
    expect(formatBytes(1024 * 1024 - 1)).toBe("1 MB");
    expect(formatBytes(1.25 * 1024 * 1024)).toBe("1.3 MB");
    expect(formatBytes(12.4 * 1024 * 1024)).toBe("12 MB");
    expect(formatBytes(-1)).toBe("");
  });
  it("labels an image", () => {
    expect(imageLabel({ width: 1280, height: 720, bytes: 250_880 })).toBe("画像 1280×720 · 245 KB");
  });
});

describe("fitBox", () => {
  it("fits wide, tall and small images without upscaling", () => {
    expect(fitBox(1280, 720, 52, 28)).toEqual({ width: 50, height: 28 });
    expect(fitBox(4000, 500, 52, 28)).toEqual({ width: 52, height: 7 });
    expect(fitBox(300, 1200, 52, 28)).toEqual({ width: 7, height: 28 });
    expect(fitBox(16, 16, 52, 28)).toEqual({ width: 16, height: 16 });
    expect(fitBox(8000, 1, 52, 28)).toEqual({ width: 52, height: 4 });
    expect(fitBox(0, 0, 52, 28)).toEqual({ width: 28, height: 28 });
  });
});

describe("thumbWidth", () => {
  it("keeps the shape between square and 44px wide", () => {
    expect(thumbWidth(1280, 720)).toBe(44);
    expect(thumbWidth(1000, 800)).toBe(35);
    expect(thumbWidth(2784, 3044)).toBe(28);
    expect(thumbWidth(16, 16)).toBe(28);
    expect(thumbWidth(0, 0)).toBe(28);
  });
});

describe("previewLayout", () => {
  it("caps the preview at 160px tall and the row's inner width", () => {
    expect(previewLayout({ width: 2784, height: 3044 }, 600)).toEqual({ box: { width: 146, height: 160 }, rowHeight: 204 });
    expect(previewLayout({ width: 4000, height: 500 }, 432)).toEqual({ box: { width: 400, height: 50 }, rowHeight: 94 });
    expect(previewLayout({ width: 40, height: 20 }, 600).box).toEqual({ width: 40, height: 20 });
  });
});
