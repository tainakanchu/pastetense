import { memo, type ReactNode } from "react";
import type { Item } from "./lib/api";
import { isImageItem, lineCount, urlParts } from "./lib/entries";
import { fitBox, formatBytes, imageLabel, relativeTime, truncatePreview } from "./lib/format";
import { PinIcon } from "./icons";

interface Props {
  item: Item;
  index: number;
  domId: string;
  selected: boolean;
  /** 1–9 shortcut digit, or null. */
  ordinal: number | null;
  query: string;
  now: number;
  onHover: (index: number) => void;
  onActivate: (item: Item, shift: boolean) => void;
}

/** Thumbnails fit this box inside the 36px row. */
export const THUMB_BOX = { width: 46, height: 28 } as const;

/** Wraps case-insensitive occurrences of `query` in <mark>. */
function highlight(text: string, query: string): ReactNode {
  const q = query.trim();
  if (!q) return text;
  const lower = text.toLowerCase();
  const needle = q.toLowerCase();
  const out: ReactNode[] = [];
  let from = 0;
  for (let at = lower.indexOf(needle); at !== -1; at = lower.indexOf(needle, from)) {
    if (at > from) out.push(text.slice(from, at));
    out.push(<mark key={at}>{text.slice(at, at + q.length)}</mark>);
    from = at + q.length;
  }
  if (from < text.length) out.push(text.slice(from));
  return out;
}

function TextBody({ item, query }: { item: Item; query: string }) {
  const text = truncatePreview(item.preview, 160);
  const url = urlParts(text);
  const lines = lineCount(item);
  return (
    <>
      <span className={url ? "text url" : "text"}>
        {url ? (
          <>
            <span className="url-scheme">{url.scheme}</span>
            <span className="url-host">{highlight(url.host, query)}</span>
            <span className="url-rest">{highlight(url.rest, query)}</span>
          </>
        ) : (
          highlight(text, query)
        )}
      </span>
      {lines > 1 && (
        <span className="lines" aria-label={`${lines} 行`}>
          ↵ {lines}
        </span>
      )}
    </>
  );
}

function ImageBody({ image }: { image: NonNullable<Item["image"]> }) {
  const box = fitBox(image.width, image.height, THUMB_BOX.width, THUMB_BOX.height);
  return (
    <>
      <span className="thumb-slot" aria-hidden>
        <span className="thumb" style={{ width: box.width, height: box.height }}>
          <img src={image.thumbUrl} alt="" decoding="async" loading="lazy" draggable={false} />
        </span>
      </span>
      <span className="text image-label">
        画像
        <span className="image-dims">
          {image.width}×{image.height}
        </span>
        <span className="image-sep">·</span>
        <span className="image-bytes">{formatBytes(image.bytes)}</span>
      </span>
    </>
  );
}

export const ItemRow = memo(function ItemRow({ item, index, domId, selected, ordinal, query, now, onHover, onActivate }: Props) {
  const image = isImageItem(item) ? item.image : undefined;
  const title = image
    ? imageLabel(image)
    : `${item.charCount.toLocaleString()} 文字${lineCount(item) > 1 ? ` · ${lineCount(item)} 行` : ""}`;

  return (
    <li
      id={domId}
      role="option"
      aria-selected={selected}
      aria-label={image ? imageLabel(image) : undefined}
      data-index={index}
      className={[selected ? "row selected" : "row", image ? "row-image" : ""].filter(Boolean).join(" ")}
      onMouseMove={() => onHover(index)}
      onClick={(e) => onActivate(item, e.shiftKey)}
      title={title}
    >
      <div className="row-inner">
        {item.pinned && (
          <span className="pin" aria-label="ピン留め">
            <PinIcon />
          </span>
        )}
        {image ? <ImageBody image={image} /> : <TextBody item={item} query={query} />}
        <span className="meta">{relativeTime(item.lastUsedAt, now)}</span>
        <span className="ordinal" aria-hidden>
          {ordinal ?? ""}
        </span>
      </div>
    </li>
  );
});
