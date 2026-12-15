import type { SyncStatus } from "./api";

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

export const isMac: boolean =
  typeof navigator !== "undefined" && /Mac/i.test(navigator.platform || navigator.userAgent);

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

/** Transport error meaning "not signed in yet" (an expected state, not a failure). */
export const LOGIN_REQUIRED = "ログインが必要です";

export type SyncTone = "off" | "ok" | "idle" | "error";

/** Colour of the status dot next to `syncStatusLine`. */
export function syncStatusTone(s: SyncStatus | null): SyncTone {
  if (!s || s.mode === "off") return "off";
  if (s.error || s.transports.some((t) => t.error && t.error !== LOGIN_REQUIRED)) return "error";
  if (s.transports.length > 0 && s.transports.every((t) => t.connected)) return "ok";
  return "idle";
}
