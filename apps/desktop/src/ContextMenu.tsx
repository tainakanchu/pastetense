import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  ariaShortcut,
  menuKey,
  placeMenu,
  shortcutLabel,
  type Anchor,
  type Box,
  type MenuEntry,
  type MenuItem,
} from "./lib/contextMenu";

interface Props {
  entries: MenuEntry[];
  anchor: Anchor;
  /** Accessible name of the menu. */
  label: string;
  /** Opened from the keyboard: the first item is highlighted at once. */
  viaKeyboard: boolean;
  mac: boolean;
  /** Render access keys as "(X)" after the label (Windows). They work everywhere. */
  showMnemonics: boolean;
  /** The area the menu must stay inside (the panel). */
  bounds: () => Box;
  onRun: (item: MenuItem) => void;
  /** Closed without running anything (Esc, Tab, a click outside, scroll, blur). */
  onClose: () => void;
}

const reducedMotion = () =>
  typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;

function Label({ item, showMnemonic }: { item: MenuItem; showMnemonic: boolean }) {
  if (!showMnemonic) return <span className="menu-label">{item.label}</span>;
  return (
    <span className="menu-label">
      {item.label}
      <span className="menu-mnemonic" aria-hidden>
        (<u>{item.mnemonic}</u>)
      </span>
    </span>
  );
}

/**
 * The panel's own context menu (the webview's is never shown). Keyboard:
 * ↑ / ↓ (wrap), Home / End, Enter / Space, access letters, the items' own
 * shortcuts, Esc / Tab. While open it owns the keyboard: the list's shortcuts
 * are suspended (keys are taken in the capture phase).
 */
export function ContextMenu({ entries, anchor, label, viaKeyboard, mac, showMnemonics, bounds, onRun, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const firstEnabled = entries.findIndex((m) => m.kind === "item" && !m.disabled);
  const [focus, setFocus] = useState(viaKeyboard ? firstEnabled : -1);
  const focusRef = useRef(focus);
  focusRef.current = focus;
  const live = useRef({ entries, onRun, onClose, mac });
  live.current = { entries, onRun, onClose, mac };

  // Measure, then place inside the panel.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    setPos(placeMenu(anchor, el.offsetWidth, el.offsetHeight, bounds()));
  }, [anchor, bounds]);

  // Fade in (80ms); nothing under reduced motion.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el || !pos || reducedMotion() || typeof el.animate !== "function") return;
    el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 80, easing: "ease-out" });
  }, [pos !== null]);

  // Keyboard focus follows the highlight (the menu itself while nothing is highlighted).
  useEffect(() => {
    if (!pos) return;
    const el = ref.current;
    const target = focus >= 0 ? el?.querySelector<HTMLElement>(`[data-menu-index="${focus}"]`) : el;
    target?.focus({ preventScroll: true });
  }, [focus, pos]);

  useEffect(() => {
    const inside = (t: EventTarget | null) => t instanceof Node && !!ref.current?.contains(t);
    const run = (index: number) => {
      const item = live.current.entries[index];
      if (item?.kind === "item" && !item.disabled) live.current.onRun(item);
    };
    const onKey = (e: KeyboardEvent) => {
      // Everything goes to the menu: nothing reaches the list's handlers.
      e.stopPropagation();
      if (e.key === "Tab" || e.key === "Escape" || !(e.key === "Shift" || e.key === "Control" || e.key === "Meta" || e.key === "Alt")) {
        e.preventDefault();
      }
      const r = menuKey(e, live.current.entries, focusRef.current, live.current.mac);
      if (r.type === "focus") setFocus(r.index);
      else if (r.type === "run") run(r.index);
      else if (r.type === "close") live.current.onClose();
    };
    // A click outside closes the menu and does nothing else (no accidental paste);
    // a right-click elsewhere goes on to open the menu there.
    let swallowClick = false;
    const onPointerDown = (e: PointerEvent) => {
      if (inside(e.target)) return;
      // Right-click (or Ctrl+click on macOS) elsewhere goes on to open a menu there.
      if (e.button !== 2 && !(live.current.mac && e.ctrlKey)) {
        e.preventDefault();
        e.stopPropagation();
        swallowClick = true;
      }
      live.current.onClose();
    };
    const onClick = (e: MouseEvent) => {
      if (!swallowClick) return;
      swallowClick = false;
      e.preventDefault();
      e.stopPropagation();
    };
    const onScroll = (e: Event) => {
      if (!inside(e.target)) live.current.onClose();
    };
    const onBlur = () => live.current.onClose();
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("click", onClick, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onBlur);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("click", onClick, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onBlur);
      window.removeEventListener("blur", onBlur);
    };
  }, []);

  return createPortal(
    <div
      ref={ref}
      className="menu"
      role="menu"
      aria-label={label}
      tabIndex={-1}
      style={pos ? { left: pos.left, top: pos.top } : { left: 0, top: 0, visibility: "hidden" }}
      // Never the browser's menu on top of ours.
      onContextMenu={(e) => e.preventDefault()}
      onMouseDown={(e) => e.preventDefault()}
    >
      {entries.map((m, i) =>
        m.kind === "separator" ? (
          <div key={`sep${i}`} className="menu-sep" role="separator" />
        ) : (
          <div
            key={m.action}
            role="menuitem"
            data-menu-index={i}
            tabIndex={-1}
            aria-disabled={m.disabled || undefined}
            aria-keyshortcuts={m.shortcut ? ariaShortcut(m.shortcut, mac) : undefined}
            className={["menu-item", i === focus && "active", m.destructive && "destructive"].filter(Boolean).join(" ")}
            onMouseMove={() => !m.disabled && focusRef.current !== i && setFocus(i)}
            onMouseLeave={() => focusRef.current === i && setFocus(-1)}
            onClick={(e) => {
              e.stopPropagation();
              if (!m.disabled) onRun(m);
            }}
          >
            <Label item={m} showMnemonic={showMnemonics} />
            {m.shortcut && (
              <span className="menu-shortcut" aria-hidden>
                {shortcutLabel(m.shortcut, mac)}
              </span>
            )}
          </div>
        ),
      )}
    </div>,
    document.body,
  );
}
