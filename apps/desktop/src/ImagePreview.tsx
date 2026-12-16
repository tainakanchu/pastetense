import { useEffect, useLayoutEffect, useState, type RefObject } from "react";
import type { ImageInfo } from "./lib/api";
import { fitBox } from "./lib/format";

/** Thumbnails are at most 192 px; the preview never shows them larger. */
const MAX = { width: 192, height: 150 } as const;
/** Shown only once the selection rests, so arrowing through the list stays calm. */
const DELAY_MS = 380;
const GAP = 4;
const EDGE = 14;

interface Props {
  image: ImageInfo;
  /** `data-index` of the selected row. */
  index: number;
  panelRef: RefObject<HTMLDivElement | null>;
  listRef: RefObject<HTMLUListElement | null>;
}

/**
 * A larger look at the selected image, floating at the right edge just below
 * (or above) its row. Purely visual: no focus, no pointer events, hidden from
 * assistive tech (the row's label says what it is).
 */
export function ImagePreview({ image, index, panelRef, listRef }: Props) {
  const box = fitBox(image.width, image.height, MAX.width, MAX.height);
  const [top, setTop] = useState<number | null>(null);
  const [ready, setReady] = useState(false);

  useEffect(() => {
    setReady(false);
    const t = setTimeout(() => setReady(true), DELAY_MS);
    return () => clearTimeout(t);
  }, [image.thumbUrl, index]);

  useLayoutEffect(() => {
    const list = listRef.current;
    const panel = panelRef.current;
    if (!list || !panel) return;
    const place = () => {
      const row = list.querySelector<HTMLElement>(`[data-index="${index}"]`);
      if (!row) return setTop(null);
      const p = panel.getBoundingClientRect();
      const r = row.getBoundingClientRect();
      const l = list.getBoundingClientRect();
      // Row scrolled out of view: nothing to point at.
      if (r.bottom <= l.top || r.top >= l.bottom) return setTop(null);
      const below = r.bottom - p.top + GAP;
      const above = r.top - p.top - GAP - box.height;
      const fitsBelow = r.bottom + GAP + box.height <= l.bottom;
      setTop(fitsBelow || above < l.top - p.top ? below : above);
    };
    place();
    list.addEventListener("scroll", place, { passive: true });
    return () => list.removeEventListener("scroll", place);
  }, [index, box.height, listRef, panelRef]);

  if (!ready || top === null) return null;
  return (
    <div className="image-preview" aria-hidden style={{ top, right: EDGE, width: box.width, height: box.height }}>
      <img src={image.thumbUrl} alt="" decoding="async" draggable={false} />
    </div>
  );
}
