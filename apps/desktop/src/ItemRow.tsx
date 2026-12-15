import { memo } from "react";
import type { Item } from "./lib/api";
import { relativeTime, truncatePreview } from "./lib/format";

interface Props {
  item: Item;
  index: number;
  selected: boolean;
  sectionLabel: string | null;
  shortcut: string | null;
  onHover: () => void;
  onClick: (shift: boolean) => void;
}

export const ItemRow = memo(function ItemRow({ item, index, selected, sectionLabel, shortcut, onHover, onClick }: Props) {
  return (
    <>
      {sectionLabel && <li className="section">{sectionLabel}</li>}
      <li
        data-index={index}
        className={selected ? "row selected" : "row"}
        onMouseMove={onHover}
        onClick={(e) => onClick(e.shiftKey)}
        title={`${item.charCount.toLocaleString()} 文字`}
      >
        {item.pinned && <span className="pin">📌</span>}
        <span className="text">{truncatePreview(item.preview, 160)}</span>
        <span className="meta">{relativeTime(item.lastUsedAt)}</span>
        {shortcut && <span className="kbd">{shortcut}</span>}
      </li>
    </>
  );
});
