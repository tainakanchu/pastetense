import { memo, useMemo } from "react";
import type { Hole } from "./lib/api";
import { holeLabel } from "./lib/entries";
import { HOLE_ROW_HEIGHT, holeMask, holeShape } from "./lib/holeShape";

interface Props {
  hole: Hole;
  domId: string;
  /** Row width in CSS px (list client width). 0 = not measured yet. */
  width: number;
  now: number;
  /** Just arrived while the panel is open → play the punch animation. */
  fresh: boolean;
}

/**
 * A copy that was not recorded. The row paints the panel surface everywhere
 * except the cut, which is masked out — so whatever is behind the (transparent)
 * window shows through. It is not selectable and holds no content.
 */
export const HoleRow = memo(function HoleRow({ hole, domId, width, now, fresh }: Props) {
  const shape = useMemo(() => (width > 0 ? holeShape(hole.reason, hole.id, width) : null), [hole.reason, hole.id, width]);
  const mask = useMemo(() => (shape ? holeMask(shape, width) : undefined), [shape, width]);
  const label = holeLabel(hole, now);
  const height = HOLE_ROW_HEIGHT[hole.reason];
  const clipId = `${domId}-clip`;
  const outsideId = `${domId}-out`;

  return (
    <li
      id={domId}
      role="option"
      aria-disabled="true"
      aria-selected="false"
      aria-label={label}
      className={`hole hole-${hole.reason}${fresh ? " punch" : ""}`}
      style={{ height, ["--hole-h" as string]: `${height}px` }}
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
      <span className="hole-label" aria-hidden>
        {label}
      </span>
    </li>
  );
});
