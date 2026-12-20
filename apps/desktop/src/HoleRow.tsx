import { memo, useMemo } from "react";
import type { Hole } from "./lib/api";
import { formatRemaining, holeLabel } from "./lib/entries";
import { isMac } from "./lib/format";
import { HOLE_ROW_HEIGHT, holeMask, holeShape } from "./lib/holeShape";

interface Props {
  hole: Hole;
  index: number;
  domId: string;
  /** Row width in CSS px (list client width). 0 = not measured yet. */
  width: number;
  now: number;
  /** Just arrived while the panel is open → play the punch animation. */
  fresh: boolean;
  /** Only plugged holes can be selected. */
  selected: boolean;
  /** The plug just ran out → the lid pops out once. */
  popping: boolean;
  onHover: (index: number) => void;
  onActivate: (hole: Hole, shift: boolean) => void;
  /** Right-click on a plugged hole: its menu (paste / copy) at the pointer. Plain holes have none. */
  onMenu?: (index: number, x: number, y: number) => void;
}

/** Gap between the cut and the lid, so the cut and its core edge stay readable. */
const LID_INSET = 2.5;
const RING_R = 5;
const RING_C = 2 * Math.PI * RING_R;

/**
 * A copy that was not recorded. The row paints the panel surface everywhere
 * except the cut, which is masked out — so whatever is behind the (transparent)
 * window shows through. It holds no content.
 *
 * While its secret is held in memory (`heldUntil`), a lid in the core colour
 * sits in the cut: masked text and the time left. Only then is it selectable.
 */
export const HoleRow = memo(function HoleRow({
  hole,
  index,
  domId,
  width,
  now,
  fresh,
  selected,
  popping,
  onHover,
  onActivate,
  onMenu,
}: Props) {
  const shape = useMemo(() => (width > 0 ? holeShape(hole.reason, hole.id, width) : null), [hole.reason, hole.id, width]);
  const mask = useMemo(() => (shape ? holeMask(shape, width) : undefined), [shape, width]);
  const label = holeLabel(hole, now);
  const height = HOLE_ROW_HEIGHT[hole.reason];
  const clipId = `${domId}-clip`;
  const outsideId = `${domId}-out`;
  const plugged = hole.heldUntil !== undefined && hole.heldUntil > now;
  // Selected: the lid seats fully into the cut (the gap closes).
  const inset = plugged && selected ? 0 : LID_INSET;
  const lidBox = shape && {
    left: shape.box.x + inset,
    top: shape.box.y + inset,
    width: shape.box.w - inset * 2,
    height: shape.box.h - inset * 2,
  };

  let lid = null;
  if (plugged && lidBox && hole.heldUntil !== undefined) {
    const left = hole.heldUntil - now;
    // The hold started when the hole was recorded.
    const total = Math.max(1, hole.heldUntil - hole.at);
    const frac = Math.min(1, Math.max(0, left / total));
    lid = (
      <div className="lid" style={lidBox} aria-hidden>
        <span className="lid-mask">••••••</span>
        <span className="lid-note">この端末で保持中</span>
        {selected && (
          <span className="lid-hint">
            <kbd>↵</kbd>貼り付け
          </span>
        )}
        <span className="lid-time">{formatRemaining(left)}</span>
        <svg className="lid-ring" width="14" height="14" viewBox="0 0 14 14">
          <circle className="lid-ring-track" cx="7" cy="7" r={RING_R} />
          <circle
            className="lid-ring-left"
            cx="7"
            cy="7"
            r={RING_R}
            strokeDasharray={RING_C}
            strokeDashoffset={RING_C * (1 - frac)}
            transform="rotate(-90 7 7)"
          />
        </svg>
      </div>
    );
  }

  const classes = ["hole", `hole-${hole.reason}`];
  if (fresh) classes.push("punch");
  if (plugged) classes.push("plugged");
  if (plugged && selected) classes.push("selected");

  return (
    <li
      id={domId}
      role="option"
      data-index={index}
      aria-disabled={!plugged}
      aria-selected={plugged && selected}
      aria-label={label}
      className={classes.join(" ")}
      style={{ height, ["--hole-h" as string]: `${height}px` }}
      onMouseMove={plugged ? () => onHover(index) : undefined}
      onClick={plugged ? (e) => !(isMac && e.ctrlKey) && onActivate(hole, e.shiftKey) : undefined}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        if (plugged) onMenu?.(index, e.clientX, e.clientY);
      }}
    >
      <div
        className="hole-surface"
        style={mask ? { WebkitMaskImage: mask, maskImage: mask } : undefined}
        aria-hidden
      />
      {shape && (
        <svg className="hole-edge" width={width} height={height} viewBox={`0 0 ${width} ${height}`} aria-hidden>
          <defs>
            <clipPath id={clipId}>
              <path d={shape.cut} />
            </clipPath>
            <clipPath id={outsideId}>
              <path clipRule="evenodd" d={`M0 0H${width}V${height}H0Z${shape.cut}`} />
            </clipPath>
          </defs>
          {/* the hidden core material, visible only as the cross-section of the cut */}
          <path className="hole-core" d={shape.cut} clipPath={`url(#${outsideId})`} />
          {/* inner shade: the panel has a thickness, so the upper rim casts a little shadow into the cut */}
          <path className="hole-shade" d={shape.cut} clipPath={`url(#${clipId})`} transform="translate(0 1.25)" />
          <path className="hole-rim" d={shape.cut} />
        </svg>
      )}
      {shape && fresh && (
        <span
          className="hole-plug"
          aria-hidden
          style={{ left: shape.box.x, top: shape.box.y, width: shape.box.w, height: shape.box.h }}
        />
      )}
      {lid}
      {!plugged && popping && lidBox && <div className="lid lid-pop" style={lidBox} aria-hidden />}
      {!plugged && (
        <span className="hole-label" aria-hidden>
          {label}
        </span>
      )}
    </li>
  );
});
