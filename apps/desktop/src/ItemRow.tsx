import { memo, type ReactNode } from "react";
import type { Item } from "./lib/api";
import { lineCount, urlParts } from "./lib/entries";
import { relativeTime, truncatePreview } from "./lib/format";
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

export const ItemRow = memo(function ItemRow({ item, index, domId, selected, ordinal, query, now, onHover, onActivate }: Props) {
  const text = truncatePreview(item.preview, 160);
  const url = urlParts(text);
  const lines = lineCount(item);

  return (
    <li
      id={domId}
      role="option"
      aria-selected={selected}
      data-index={index}
      className={selected ? "row selected" : "row"}
      onMouseMove={() => onHover(index)}
      onClick={(e) => onActivate(item, e.shiftKey)}
      title={`${item.charCount.toLocaleString()} 文字${lines > 1 ? ` · ${lines} 行` : ""}`}
    >
      <div className="row-inner">
        {item.pinned && (
          <span className="pin" aria-label="ピン留め">
            <PinIcon />
          </span>
        )}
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
        <span className="meta">{relativeTime(item.lastUsedAt, now)}</span>
        <span className="ordinal" aria-hidden>
          {ordinal ?? ""}
        </span>
      </div>
    </li>
  );
});
