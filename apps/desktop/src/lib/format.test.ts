import { describe, expect, it } from "vitest";
import type { SyncStatus } from "./api";
import { relativeTime, syncAgo, syncStatusLine, syncStatusTone, truncatePreview } from "./format";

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

describe("syncStatusLine", () => {
  const now = Date.UTC(2026, 0, 31, 12, 0, 0);
  const base: SyncStatus = {
    mode: "gdrive+relay",
    fingerprint: "abcd-1234",
    keyStore: "keychain",
    pending: 0,
    transports: [],
    error: null,
    driveAvailable: true,
    driveLoggedIn: true,
  };
  it("handles off / missing status", () => {
    expect(syncStatusLine(null)).toBe("");
    expect(syncStatusLine({ ...base, mode: "off" })).toBe("同期オフ");
  });
  it("shows a global error first", () => {
    expect(syncStatusLine({ ...base, error: "同期パスフレーズが未設定です" }, now)).toBe(
      "エラー: 同期パスフレーズが未設定です",
    );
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
    pending: 0,
    transports: [],
    error: null,
    driveAvailable: true,
    driveLoggedIn: true,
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
