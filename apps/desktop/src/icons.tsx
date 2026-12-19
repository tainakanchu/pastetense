/* Small inline SVG glyphs (no icon library). All decorative: aria-hidden. */

const base = {
  "aria-hidden": true,
  focusable: false,
  fill: "none",
  stroke: "currentColor",
  strokeLinecap: "round",
  strokeLinejoin: "round",
} as const;

export function PinIcon({ size = 12 }: { size?: number }) {
  return (
    <svg {...base} width={size} height={size} viewBox="0 0 16 16" strokeWidth={1.5}>
      <path d="M10.2 1.8 14.2 5.8 11.6 7.2 9.4 10.9 9.7 13.1 2.9 6.3 5.1 6.6 8.8 4.4Z" fill="currentColor" fillOpacity={0.18} />
      <path d="M6.1 9.9 2 14" />
    </svg>
  );
}

export function SearchIcon() {
  return (
    <svg {...base} width={15} height={15} viewBox="0 0 16 16" strokeWidth={1.6}>
      <circle cx="7" cy="7" r="4.75" />
      <path d="m10.6 10.6 3.4 3.4" />
    </svg>
  );
}

export function GearIcon() {
  return (
    <svg {...base} width={16} height={16} viewBox="0 0 20 20" strokeWidth={1.5}>
      <path d="M8.6 2.5h2.8l.4 2.1 1.5.9 2-.8 1.4 2.4-1.6 1.4v1.8l1.6 1.4-1.4 2.4-2-.8-1.5.9-.4 2.1H8.6l-.4-2.1-1.5-.9-2 .8-1.4-2.4 1.6-1.4V9.1L3.3 7.7l1.4-2.4 2 .8 1.5-.9Z" />
      <circle cx="10" cy="10" r="2.4" />
    </svg>
  );
}

export function ChevronLeftIcon() {
  return (
    <svg {...base} width={14} height={14} viewBox="0 0 16 16" strokeWidth={1.8}>
      <path d="M10 3 5 8l5 5" />
    </svg>
  );
}

export function ClipboardIcon() {
  return (
    <svg {...base} width={40} height={40} viewBox="0 0 40 40" strokeWidth={1.4}>
      <rect x="8.5" y="7.5" width="23" height="28" rx="4" />
      <rect x="14.5" y="4.5" width="11" height="6" rx="2" fill="currentColor" fillOpacity={0.08} />
      <path d="M14 19h12M14 24h8" opacity={0.55} />
    </svg>
  );
}

export function NoResultIcon() {
  return (
    <svg {...base} width={36} height={36} viewBox="0 0 40 40" strokeWidth={1.4}>
      <circle cx="17.5" cy="17.5" r="9.5" />
      <path d="m24.5 24.5 7 7" />
      <path d="M14 17.5h7" opacity={0.55} />
    </svg>
  );
}

export function CloseIcon() {
  return (
    <svg {...base} width={12} height={12} viewBox="0 0 12 12" strokeWidth={1.5}>
      <path d="m3 3 6 6M9 3 3 9" />
    </svg>
  );
}

export function ShieldIcon() {
  return (
    <svg {...base} width={15} height={15} viewBox="0 0 16 16" strokeWidth={1.5}>
      <path d="M8 1.75 13.25 3.6v4.1c0 3.1-2.2 5.4-5.25 6.55C4.95 13.1 2.75 10.8 2.75 7.7V3.6Z" />
      <path d="M8 5.25v3.25M8 10.6v.15" />
    </svg>
  );
}

/** ▾ (rotated to ▴ by CSS while expanded). */
export function ChevronDownIcon() {
  return (
    <svg {...base} width={12} height={12} viewBox="0 0 12 12" strokeWidth={1.6}>
      <path d="M3 4.75 6 7.75 9 4.75" />
    </svg>
  );
}

/** Two devices (a laptop and a phone-sized one): device linking. */
export function LinkIcon() {
  return (
    <svg {...base} width={15} height={15} viewBox="0 0 16 16" strokeWidth={1.4}>
      <rect x="1.5" y="3" width="9" height="6.5" rx="1.2" />
      <path d="M0.8 11.5h10.4" />
      <rect x="11.2" y="6" width="3.8" height="6.5" rx="0.9" />
    </svg>
  );
}
