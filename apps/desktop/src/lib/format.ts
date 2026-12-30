import type { ImageInfo, SyncStatus } from "./api";

/** Collapse whitespace into single spaces and cut to `max` characters (code points). */
export function truncatePreview(text: string, max = 120): string {
  const oneLine = text.replace(/\s+/g, " ").trim();
  const chars = Array.from(oneLine);
  if (chars.length <= max) return oneLine;
  return chars.slice(0, Math.max(0, max - 1)).join("") + "…";
}

/** Short Japanese relative time, e.g. "たった今", "5分前", "3時間前", "2日前", or a date. */
export function relativeTime(thenMs: number, nowMs: number = Date.now()): string {
  const diff = Math.max(0, nowMs - thenMs);
  const sec = Math.floor(diff / 1000);
  if (sec < 45) return "たった今";
  const min = Math.floor(sec / 60);
  if (min < 60) return `${Math.max(1, min)}分前`;
  const hour = Math.floor(min / 60);
  if (hour < 24) return `${hour}時間前`;
  const day = Math.floor(hour / 24);
  if (day < 30) return `${day}日前`;
  const d = new Date(thenMs);
  return `${d.getFullYear()}/${d.getMonth() + 1}/${d.getDate()}`;
}

/** When a pause ends, in local time: "15:04", "明日 15:04" or "1月2日 15:04". */
export function pauseEnd(until: number, now: number): string {
  const end = new Date(until);
  const today = new Date(now);
  const tomorrow = new Date(today.getFullYear(), today.getMonth(), today.getDate() + 1);
  const time = `${String(end.getHours()).padStart(2, "0")}:${String(end.getMinutes()).padStart(2, "0")}`;
  if (end.toDateString() === today.toDateString()) return time;
  if (end.toDateString() === tomorrow.toDateString()) return `明日 ${time}`;
  return `${end.getMonth() + 1}月${end.getDate()}日 ${time}`;
}

export const isMac: boolean =
  typeof navigator !== "undefined" && /Mac/i.test(navigator.platform || navigator.userAgent);

export const isWindows: boolean =
  typeof navigator !== "undefined" && /Win/i.test(navigator.platform || navigator.userAgent);

const TRANSPORT_LABEL = { gdrive: "Drive", relay: "リレー" } as const;

/** Like `relativeTime`, but with seconds for the first minute ("12秒前"). */
export function syncAgo(thenMs: number, nowMs: number = Date.now()): string {
  const sec = Math.floor(Math.max(0, nowMs - thenMs) / 1000);
  if (sec < 5) return "たった今";
  if (sec < 60) return `${sec}秒前`;
  return relativeTime(thenMs, nowMs);
}

/** One-line summary of the sync state for the settings screen. */
export function syncStatusLine(s: SyncStatus | null, nowMs: number = Date.now()): string {
  if (!s) return "";
  if (s.mode === "off") return "同期オフ";
  if (s.error === NOT_SET_UP) return "同期グループを選ぶと始まります";
  if (s.error) return `エラー: ${s.error}`;
  const parts = s.transports.map((t) => {
    const label = TRANSPORT_LABEL[t.name];
    if (t.error) return `${label}: ${t.error}`;
    const last = t.lastSyncAt ? `（最終 ${syncAgo(t.lastSyncAt, nowMs)}）` : "";
    if (t.name === "gdrive") return `${label}: ${t.connected ? "同期済み" : "接続中…"}${last}`;
    return `${label}: ${t.connected ? "接続中" : "未接続"}${last}`;
  });
  if (s.pending > 0) parts.push(`未送信 ${s.pending} 件`);
  return parts.join(" / ");
}

/** Engine error of a device that has no sync key yet (an expected state, not a failure). */
export const NOT_SET_UP = "同期が未設定です";

/** Transport error meaning "not signed in yet" (an expected state, not a failure). */
export const LOGIN_REQUIRED = "ログインが必要です";

export type SyncTone = "off" | "ok" | "idle" | "error";

/** Colour of the status dot next to `syncStatusLine`. */
export function syncStatusTone(s: SyncStatus | null): SyncTone {
  if (!s || s.mode === "off") return "off";
  if (s.error === NOT_SET_UP) return "idle";
  if (s.error || s.transports.some((t) => t.error && t.error !== LOGIN_REQUIRED)) return "error";
  if (s.transports.length > 0 && s.transports.every((t) => t.connected)) return "ok";
  return "idle";
}

/** "820 B", "245 KB", "1.2 MB" (1 KB = 1024 B; one decimal below 10). */
export function formatBytes(n: number): string {
  if (!(n >= 0)) return "";
  if (n < 1024) return `${Math.round(n)} B`;
  const units = ["KB", "MB", "GB"];
  let v = n / 1024;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u++;
  }
  const digits = v < 10 && u > 0 ? 1 : 0;
  // Never show "1024 KB": round first, then step up if it reached the next unit.
  let shown = Number(v.toFixed(digits));
  if (shown >= 1024 && u < units.length - 1) {
    shown = Number((shown / 1024).toFixed(1));
    u++;
  }
  return `${shown} ${units[u]}`;
}

/** e.g. "画像 1280×720 · 245 KB". */
export function imageLabel(image: Pick<ImageInfo, "width" | "height" | "bytes">): string {
  return `画像 ${image.width}×${image.height} · ${formatBytes(image.bytes)}`;
}

/**
 * Display size of an image scaled to fit `maxW` × `maxH` (keeps the aspect,
 * never upscales, at least 4 px a side), rounded to whole CSS pixels.
 */
export function fitBox(width: number, height: number, maxW: number, maxH: number): { width: number; height: number } {
  if (!(width > 0 && height > 0)) return { width: maxH, height: maxH };
  const scale = Math.min(maxW / width, maxH / height, 1);
  return {
    width: Math.max(4, Math.round(width * scale)),
    height: Math.max(4, Math.round(height * scale)),
  };
}

/** Row thumbnails: always 28px tall, as wide as the image's shape allows up to 44px (cropped to fill). */
export const THUMB = { height: 28, minWidth: 28, maxWidth: 44 } as const;
/** The inline preview of a selected image row is at most this tall. */
export const PREVIEW_MAX_H = 160;
const ROW_H = 36;
/** Row padding (6+6) plus row-inner padding (10+10). */
const ROW_INSET_X = 32;
/** Space below the preview, inside the selection. */
const PREVIEW_PAD_B = 8;

export function thumbWidth(width: number, height: number): number {
  if (!(width > 0 && height > 0)) return THUMB.minWidth;
  const w = Math.round((THUMB.height * width) / height);
  return Math.min(THUMB.maxWidth, Math.max(THUMB.minWidth, w));
}

/** Size of the inline preview, and the height the row grows to while it shows. */
export function previewLayout(image: { width: number; height: number }, listWidth: number) {
  const maxW = Math.max(80, (listWidth || 400) - ROW_INSET_X);
  const box = fitBox(image.width, image.height, maxW, PREVIEW_MAX_H);
  return { box, rowHeight: ROW_H + box.height + PREVIEW_PAD_B };
}
