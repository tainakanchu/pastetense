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
