import type { HoleReason } from "./api";

/**
 * Geometry of a hole row. Everything is in CSS pixels of the row box
 * (`width` × `height`); `cut` is an SVG path of the region that is removed
 * from the panel surface. Deterministic for a given (reason, id, width).
 */
export interface HoleShape {
  height: number;
  cut: string;
  /** Bounding box of the cut (used for the hover chip and the punch plug). */
  box: { x: number; y: number; w: number; h: number };
}

export const HOLE_ROW_HEIGHT: Record<HoleReason, number> = {
  concealed: 36,
  too_large: 64,
  blank: 16,
  excluded: 36,
};

/** Same inset as the selected-row highlight, so a concealed hole is exactly "a row". */
const ROW_INSET_X = 6;
const ROW_INSET_Y = 2;
const ROW_RADIUS = 7;

const r1 = (n: number) => Math.round(n * 2) / 2;

export function roundedRect(x: number, y: number, w: number, h: number, r: number): string {
  const rr = Math.min(r, w / 2, h / 2);
  return (
    `M${x + rr} ${y}H${x + w - rr}A${rr} ${rr} 0 0 1 ${x + w} ${y + rr}` +
    `V${y + h - rr}A${rr} ${rr} 0 0 1 ${x + w - rr} ${y + h}` +
    `H${x + rr}A${rr} ${rr} 0 0 1 ${x} ${y + h - rr}` +
    `V${y + rr}A${rr} ${rr} 0 0 1 ${x + rr} ${y}Z`
  );
}

function circle(cx: number, cy: number, r: number): string {
  return `M${cx - r} ${cy}A${r} ${r} 0 1 0 ${cx + r} ${cy}A${r} ${r} 0 1 0 ${cx - r} ${cy}Z`;
}

/** FNV-1a → mulberry32: a tiny deterministic PRNG seeded by the hole id. */
export function seededRandom(seed: string): () => number {
  let h = 0x811c9dc5;
  for (let i = 0; i < seed.length; i++) {
    h ^= seed.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  let a = h >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** An irregular, torn-paper outline inside (x0,y0)-(x1,y1). */
function tornPath(id: string, x0: number, y0: number, x1: number, y1: number): string {
  const rnd = seededRandom(id);
  const pts: [number, number][] = [];
  const jag = (depth: number) => {
    const v = rnd();
    // Mostly shallow teeth with the occasional deeper bite.
    return v > 0.86 ? depth * (1.4 + rnd()) : depth * v;
  };
  // top edge, left → right
  for (let x = x0; x < x1; x += 6 + rnd() * 12) pts.push([x, y0 + jag(4)]);
  // right edge, top → bottom
  for (let y = y0 + 8; y < y1 - 6; y += 7 + rnd() * 9) pts.push([x1 - jag(4), y]);
  // bottom edge, right → left
  for (let x = x1; x > x0; x -= 6 + rnd() * 12) pts.push([x, y1 - jag(4)]);
  // left edge, bottom → top
  for (let y = y1 - 8; y > y0 + 6; y -= 7 + rnd() * 9) pts.push([x0 + jag(4), y]);
  return "M" + pts.map(([x, y]) => `${r1(x)} ${r1(y)}`).join("L") + "Z";
}

export function holeShape(reason: HoleReason, id: string, width: number): HoleShape {
  const height = HOLE_ROW_HEIGHT[reason];
  switch (reason) {
    // An excluded app's copy is cut the same clean way as a concealed one.
    case "concealed":
    case "excluded": {
      const box = { x: ROW_INSET_X, y: ROW_INSET_Y, w: width - ROW_INSET_X * 2, h: height - ROW_INSET_Y * 2 };
      return { height, box, cut: roundedRect(box.x, box.y, box.w, box.h, ROW_RADIUS) };
    }
    case "too_large": {
      const box = { x: 8, y: 6, w: width - 16, h: height - 12 };
      return { height, box, cut: tornPath(id, box.x, box.y, box.x + box.w, box.y + box.h) };
    }
    case "blank": {
      const r = 3;
      const cx = 22;
      const cy = height / 2;
      return { height, box: { x: cx - r, y: cy - r, w: r * 2, h: r * 2 }, cut: circle(cx, cy, r) };
    }
  }
}

/**
 * A CSS mask image (alpha) that keeps the whole row except the cut.
 * Used as `mask-image` / `-webkit-mask-image` with `mask-size: 100% 100%`.
 */
export function holeMask(shape: HoleShape, width: number): string {
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${shape.height}" ` +
    `viewBox="0 0 ${width} ${shape.height}"><path fill="#000" fill-rule="evenodd" ` +
    `d="M0 0H${width}V${shape.height}H0Z${shape.cut}"/></svg>`;
  return `url("data:image/svg+xml,${encodeURIComponent(svg)}")`;
}
