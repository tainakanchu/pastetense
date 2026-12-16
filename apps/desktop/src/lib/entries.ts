import type { Entry, Hole, HoleReason, Item } from "./api";

export const isItem = (e: Entry | undefined): e is Item => e?.kind === "item";
/** Image items carry `image` (thumbnail, size); everything else is text. */
export const isImageItem = (e: Entry | undefined): e is Item & { image: NonNullable<Item["image"]> } =>
  e?.kind === "item" && e.contentType === "image" && e.image !== undefined;
export const isHole = (e: Entry | undefined): e is Hole => e?.kind === "hole";

/** A hole whose secret is held in memory right now ("plugged"): pasteable. */
export type PluggedHole = Hole & { heldUntil: number };
export const isPlugged = (e: Entry | undefined): e is PluggedHole =>
  e?.kind === "hole" && typeof e.heldUntil === "number";

/** What ↑/↓, Enter and the mouse can land on: items and plugged holes. */
export const isSelectable = (e: Entry | undefined): boolean => isItem(e) || isPlugged(e);

/**
 * Drops `heldUntil` from holes whose time is up, so they read as plain holes
 * before the backend's refresh arrives. Returns `entries` itself (and the same
 * objects) when nothing changed, so memoised rows do not re-render.
 */
export function unplugExpired(entries: Entry[], nowMs: number): Entry[] {
  if (!entries.some((e) => isPlugged(e) && e.heldUntil <= nowMs)) return entries;
  return entries.map((e) => {
    if (!isPlugged(e) || e.heldUntil > nowMs) return e;
    const { heldUntil: _expired, ...rest } = e;
    return rest;
  });
}

/** Stable key / DOM id fragment for an entry (item ids and hole ids live in different spaces). */
export const entryKey = (e: Entry): string => (e.kind === "item" ? `i${e.id}` : `h${e.id}`);

/** Holes and images are only shown in the unfiltered list (search is by text). */
export function visibleEntries(entries: Entry[], query: string): Entry[] {
  return query.trim() === "" ? entries : entries.filter((e) => isItem(e) && !isImageItem(e));
}

/** Index of the first selectable entry, or -1. */
export function firstSelectable(entries: Entry[]): number {
  return entries.findIndex(isSelectable);
}

/**
 * Moves the selection one selectable step in `dir`, skipping (unplugged) holes.
 * Stays put at either end. Returns -1 only when nothing is selectable.
 */
export function stepSelection(entries: Entry[], from: number, dir: 1 | -1): number {
  for (let i = from + dir; i >= 0 && i < entries.length; i += dir) {
    if (isSelectable(entries[i])) return i;
  }
  return isSelectable(entries[from]) ? from : clampSelection(entries, from);
}

/** Snaps `index` onto a selectable entry: itself, else the next one below, else above. */
export function clampSelection(entries: Entry[], index: number): number {
  if (entries.length === 0) return -1;
  const start = Math.min(Math.max(index, 0), entries.length - 1);
  for (let i = start; i < entries.length; i++) if (isSelectable(entries[i])) return i;
  for (let i = start - 1; i >= 0; i--) if (isSelectable(entries[i])) return i;
  return -1;
}

/** The n-th (1-based) item, ignoring holes (plugged ones too) — what ⌘/Ctrl+n pastes. */
export function nthItem(entries: Entry[], n: number): Item | undefined {
  let seen = 0;
  for (const e of entries) {
    if (isItem(e) && ++seen === n) return e;
  }
  return undefined;
}

export const HOLE_REASON_LABEL: Record<HoleReason, string> = {
  concealed: "秘密",
  too_large: "大きすぎ",
  blank: "空白",
  excluded: "除外アプリ",
};

const pad2 = (n: number) => String(n).padStart(2, "0");

/** "14:32" for today, "12/14 14:32" otherwise (local time). */
export function clockTime(ms: number, nowMs: number = Date.now()): string {
  const d = new Date(ms);
  const now = new Date(nowMs);
  const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  const sameDay =
    d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  return sameDay ? hm : `${d.getMonth() + 1}/${d.getDate()} ${hm}`;
}

/** Remaining hold time as "m:ss", rounded up (never shows 0:00 while still held). */
export function formatRemaining(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  return `${Math.floor(total / 60)}:${pad2(total % 60)}`;
}

/**
 * e.g. "14:32 · 記録しなかった（秘密）", or while plugged
 * "14:32 · 秘密（この端末で保持中・残り1:12）". Used for the hover chip and aria-label.
 */
export function holeLabel(hole: Pick<Hole, "at" | "reason" | "heldUntil">, nowMs: number = Date.now()): string {
  const time = clockTime(hole.at, nowMs);
  if (hole.heldUntil !== undefined && hole.heldUntil > nowMs) {
    return `${time} · ${HOLE_REASON_LABEL[hole.reason]}（この端末で保持中・残り${formatRemaining(hole.heldUntil - nowMs)}）`;
  }
  return `${time} · 記録しなかった（${HOLE_REASON_LABEL[hole.reason]}）`;
}

/** Splits a single-token http(s) URL so the host can be emphasised. */
export function urlParts(text: string): { scheme: string; host: string; rest: string } | null {
  const m = /^(https?:\/\/)([^/\s?#]+)(\S*)$/i.exec(text.trim());
  if (!m) return null;
  return { scheme: m[1] ?? "", host: m[2] ?? "", rest: m[3] ?? "" };
}

/** Line count of an item: backend value if present, else counted in the preview. */
export function lineCount(item: Pick<Item, "preview" | "lineCount">): number {
  if (item.lineCount && item.lineCount > 0) return item.lineCount;
  return item.preview.replace(/\s+$/, "").split(/\r\n|\r|\n/).length;
}
