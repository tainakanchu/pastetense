import { memo, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { api, type Item } from "./lib/api";
import { entryKey, isImageItem, lineCount, urlParts } from "./lib/entries";
import { expandedText, looksLikeCode, toggleButtonHandlers, toggleLabel } from "./lib/expand";
import { formatBytes, imageLabel, isMac, previewLayout, relativeTime, thumbWidth, truncatePreview } from "./lib/format";
import { ChevronDownIcon, PinIcon } from "./icons";

interface Props {
  item: Item;
  index: number;
  domId: string;
  selected: boolean;
  /**
   * Shown expanded in place (Space / ⌘↓ on the selected row, or its ▾ button):
   * images show a larger preview, texts their full text.
   */
  expanded: boolean;
  /** Content width of the list, for sizing the preview. */
  listWidth: number;
  /** 1–9 shortcut digit, or null. */
  ordinal: number | null;
  query: string;
  now: number;
  onHover: (index: number) => void;
  onActivate: (item: Item, shift: boolean) => void;
  /** The row's ▾ / ▴ button (with the row's `entryKey`); never pastes. */
  onToggle: (key: string) => void;
  /** Right-click (Ctrl+click on macOS): the row's context menu at the pointer. */
  onMenu?: (index: number, x: number, y: number) => void;
}

/** Matches the `.row.expanded` height transition. */
const EXPAND_MS = 160;
/** Collapsed row height (`--row-h`) and the space below the expanded text. */
const ROW_H = 36;
const TEXT_PAD_B = 8;
/** `.row-text-body` line height. */
const TEXT_LINE_H = 18;

const reducedMotion = () =>
  typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;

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
      {item.rich && <FormatChip />}
    </>
  );
}

/** Marks a text kept with its formatting (Enter pastes it so; Shift+Enter as plain text). */
function FormatChip() {
  return (
    <span className="chip-fmt" aria-label="書式付き" title="書式付きで記録（⇧↵ で書式なし）">
      書式
    </span>
  );
}

/** Single line while expanded: the text itself is shown below. */
function TextSummary({ item }: { item: Item }) {
  const lines = lineCount(item);
  return (
    <span className="text text-summary">
      {item.charCount.toLocaleString()} 文字
      {lines > 1 && (
        <>
          <span className="image-sep">·</span>
          {lines.toLocaleString()} 行
        </>
      )}
      {item.rich && (
        <>
          <span className="image-sep">·</span>
          書式付き
        </>
      )}
    </span>
  );
}

/**
 * The full text of an expanded row: up to `EXPANDED_LINES` lines, scrollable,
 * with "…さらに N 行" while lines are hidden below. Fetched when opened.
 */
function ExpandedText({ item, query, onHeight }: { item: Item; query: string; onHeight: (h: number) => void }) {
  const [full, setFull] = useState<string | null>(null);
  /** Lines hidden below the visible part (shrinks as the box is scrolled). */
  const [below, setBelow] = useState(0);
  /** The text is taller than the box (the note line stays while scrolling). */
  const [overflows, setOverflows] = useState(false);
  const boxRef = useRef<HTMLDivElement>(null);
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let live = true;
    api
      .getItemText(item.id)
      .then((t) => live && setFull(t))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [item.id]);

  const source = full ?? item.preview;
  const { text, omittedChars } = expandedText(source);
  const code = looksLikeCode(source);

  const measure = () => {
    const box = boxRef.current;
    if (!box) return;
    const hidden = box.scrollHeight - box.clientHeight - box.scrollTop;
    setBelow(hidden > 2 ? Math.ceil(hidden / TEXT_LINE_H) : 0);
    setOverflows(box.scrollHeight - box.clientHeight > 2);
  };
  useLayoutEffect(() => {
    measure();
    if (wrapRef.current) onHeight(wrapRef.current.offsetHeight);
  });

  return (
    <div className="row-text" ref={wrapRef}>
      <div
        className={code ? "row-text-body code" : "row-text-body"}
        ref={boxRef}
        onScroll={measure}
        // Scrolling or selecting inside the text is not a click on the row (paste).
        onClick={(e) => e.stopPropagation()}
      >
        {highlight(text, query)}
        {omittedChars > 0 && <span className="row-text-cut">…</span>}
      </div>
      {(overflows || omittedChars > 0) && (
        <div className="row-text-more">
          {below > 0
            ? `…さらに ${below.toLocaleString()} 行`
            : omittedChars > 0
              ? `以降 ${omittedChars.toLocaleString()} 文字は省略`
              : ""}
        </div>
      )}
    </div>
  );
}

function ImageBody({ image }: { image: NonNullable<Item["image"]> }) {
  return (
    <>
      <span className="thumb" aria-hidden style={{ width: thumbWidth(image.width, image.height) }}>
        <img src={image.thumbUrl} alt="" decoding="async" loading="lazy" draggable={false} />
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

/**
 * ▾ / ▴ at the row end: shown on hover, on the selected row and while expanded.
 * Its space is always reserved, so nothing moves when it appears. One tab stop
 * (the selected row's); the keyboard otherwise uses Space / ⌘↓.
 */
function ExpandButton({ expanded, selected, onToggle }: { expanded: boolean; selected: boolean; onToggle: () => void }) {
  const label = toggleLabel(expanded);
  return (
    <button
      type="button"
      className="row-toggle"
      aria-expanded={expanded}
      aria-label={label}
      title={label}
      tabIndex={selected ? 0 : -1}
      {...toggleButtonHandlers(onToggle)}
    >
      <ChevronDownIcon />
    </button>
  );
}

export const ItemRow = memo(function ItemRow({
  item,
  index,
  domId,
  selected,
  expanded,
  listWidth,
  ordinal,
  query,
  now,
  onHover,
  onActivate,
  onToggle,
  onMenu,
}: Props) {
  const image = isImageItem(item) ? item.image : undefined;
  const open = expanded;
  const preview = image ? previewLayout(image, listWidth) : undefined;
  const ref = useRef<HTMLLIElement>(null);
  /** Measured height of the expanded text block. */
  const [textHeight, setTextHeight] = useState<number | null>(null);
  useEffect(() => {
    if (!open) setTextHeight(null);
  }, [open]);
  const rowHeight = !open
    ? undefined
    : preview
      ? preview.rowHeight
      : textHeight !== null
        ? ROW_H + textHeight + TEXT_PAD_B
        : undefined;

  // Once grown, keep the whole row (preview included) in view.
  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => ref.current?.scrollIntoView({ block: "nearest" }), reducedMotion() ? 0 : EXPAND_MS + 20);
    return () => clearTimeout(t);
  }, [open, rowHeight]);

  const title = image
    ? imageLabel(image)
    : `${item.charCount.toLocaleString()} 文字${lineCount(item) > 1 ? ` · ${lineCount(item)} 行` : ""}${item.rich ? " · 書式付き" : ""}`;

  return (
    <li
      ref={ref}
      id={domId}
      role="option"
      aria-selected={selected}
      aria-label={image ? imageLabel(image) : undefined}
      aria-expanded={open}
      data-index={index}
      className={["row", selected && "selected", image && "row-image", open && "expanded"].filter(Boolean).join(" ")}
      style={rowHeight !== undefined ? { height: rowHeight } : undefined}
      onMouseMove={() => onHover(index)}
      onClick={(e) => {
        // Ctrl+click is the context menu on macOS, never a paste.
        if (isMac && e.ctrlKey) return;
        onActivate(item, e.shiftKey);
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        onMenu?.(index, e.clientX, e.clientY);
      }}
      title={title}
    >
      <div className="row-inner">
        <div className="row-line">
          {item.pinned && (
            <span className="pin" aria-label="ピン留め">
              <PinIcon />
            </span>
          )}
          {image ? (
            <ImageBody image={image} />
          ) : open ? (
            <TextSummary item={item} />
          ) : (
            <TextBody item={item} query={query} />
          )}
          <ExpandButton expanded={open} selected={selected} onToggle={() => onToggle(entryKey(item))} />
          <span className="meta">{relativeTime(item.lastUsedAt, now)}</span>
          <span className="ordinal" aria-hidden>
            {ordinal ?? ""}
          </span>
        </div>
        {open && !image && <ExpandedText item={item} query={query} onHeight={setTextHeight} />}
        {open && image && preview && (
          <div className="row-preview" aria-hidden style={{ width: preview.box.width, height: preview.box.height }}>
            <img src={image.thumbUrl} alt="" decoding="async" draggable={false} />
          </div>
        )}
      </div>
    </li>
  );
});
