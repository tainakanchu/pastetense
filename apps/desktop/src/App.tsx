import { Fragment, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  api,
  events,
  type Entry,
  type Hole,
  type Item,
  type PairRequest,
  type PanelView,
  type PasteMode,
  type UpdateInfo,
} from "./lib/api";
import {
  clampSelection,
  entryKey,
  isImageItem,
  isItem,
  isPlugged,
  isSelectable,
  stepSelection,
  unplugExpired,
  visibleEntries,
} from "./lib/entries";
import { isMac, isWindows } from "./lib/format";
import { isExpandToggle, nextExpansion, type ExpandAction } from "./lib/expand";
import {
  editMenu,
  elementAnchor,
  isMenuKey,
  openableUrl,
  pointerAnchor,
  rowMenu,
  type Anchor,
  type MenuEntry,
  type MenuItem,
  type RowAction,
  type EditAction,
} from "./lib/contextMenu";
import { isBrowserKey } from "./lib/browserKeys";
import { pasteKey } from "./lib/listKeys";
import { fieldState, runEdit, selectionOf, textFieldOf, type TextField } from "./textField";
import { ContextMenu } from "./ContextMenu";
import { ItemRow } from "./ItemRow";
import { HoleRow } from "./HoleRow";
import { SettingsView } from "./SettingsView";
import { PairRequests } from "./PairRequests";
import { ClipboardIcon, CloseIcon, GearIcon, NoResultIcon, PinIcon, SearchIcon, ShieldIcon } from "./icons";

const LIMIT = 200;
const MOD = isMac ? "⌘" : "Ctrl+";
const LIST_ID = "cliplist";
const FRESH_MS = 400;
/** How long the core colour floods the surface. */
const FLOOD_MS = 320;
/** Never flash more often than this (photosensitivity). */
const FLOOD_COOLDOWN_MS = 2000;
/** How long an expired lid takes to pop out (CSS `lid-pop`). */
const POP_MS = 180;
/** Re-check Accessibility trust this often while the banner is up. */
const AX_POLL_MS = 2000;
/** After the menu key opened a menu, ignore the webview's own keyboard `contextmenu` for this long. */
const KEY_MENU_GRACE_MS = 600;

/** An open context menu: for a list row, or a text field's edit menu. */
type OpenMenu = {
  /** Each opening is a fresh menu (highlight, placement). */
  id: number;
  entries: MenuEntry[];
  anchor: Anchor;
  viaKeyboard: boolean;
} & (
  | { kind: "row"; entry: Item | Hole }
  | { kind: "edit"; field: TextField; selection: [number, number] }
);

/** The panel's box (list or settings), which a menu must stay inside. */
const panelBounds = () => (document.querySelector(".panel") ?? document.body).getBoundingClientRect();

const reducedMotion = () =>
  typeof matchMedia !== "undefined" && matchMedia("(prefers-reduced-motion: reduce)").matches;

/** 120ms fade when the panel (re)appears; nothing under reduced motion. */
function fadeIn(el: HTMLElement | null) {
  if (!el || reducedMotion() || typeof el.animate !== "function") return;
  el.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 120, easing: "ease-out" });
}

interface AppProps {
  initialView?: PanelView;
  initialQuery?: string;
}

export function App({ initialView = "list", initialQuery = "" }: AppProps) {
  const [view, setView] = useState<PanelView>(initialView);
  const [query, setQuery] = useState(initialQuery);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState(0);
  const [notice, setNotice] = useState<string | null>(null);
  /** Other devices asking to join this device's sync group (device linking). */
  const [pairRequests, setPairRequests] = useState<PairRequest[]>([]);
  const loadPairRequests = useCallback(() => {
    void api
      .syncStatus()
      .then((s) => setPairRequests(s.pairRequests ?? []))
      .catch(() => undefined);
  }, []);
  /** A newer version the backend knows of (dot on the gear). */
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const loadUpdate = useCallback(() => {
    void api.availableUpdate().then(setUpdate).catch(() => undefined);
  }, []);
  const [axTrusted, setAxTrusted] = useState(true);
  const [panelOpen, setPanelOpen] = useState(true);
  /** The permission banner was closed by the user (persisted in settings). */
  const [axHintDismissed, setAxHintDismissed] = useState(true);
  /**
   * `entryKey` of the row shown expanded in place, if any. Only explicit
   * actions change it (see `nextExpansion`): never hover or a resting selection.
   */
  const [expanded, setExpanded] = useState<string | null>(null);
  const expand = useCallback((action: ExpandAction) => setExpanded((cur) => nextExpansion(cur, action)), []);
  const [now, setNow] = useState(() => Date.now());
  const [width, setWidth] = useState(0);
  const [fresh, setFresh] = useState<ReadonlySet<string>>(() => new Set());
  const [flooding, setFlooding] = useState(false);
  /** Per-second clock, only ticking while something is plugged (countdowns). */
  const [tick, setTick] = useState(() => Date.now());
  const [popping, setPopping] = useState<ReadonlySet<string>>(() => new Set());
  const pluggedRef = useRef<ReadonlySet<string>>(new Set());
  const lastFloodRef = useRef(0);
  /** When the panel was last shown; concealed holes newer than this flood on the next open. */
  const lastShownRef = useRef(Date.now());
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const queryRef = useRef(query);
  queryRef.current = query;
  const [menu, setMenu] = useState<OpenMenu | null>(null);
  const menuRef = useRef(menu);
  menuRef.current = menu;
  const menuSeq = useRef(0);
  const keyMenuAtRef = useRef(-Infinity);

  const listed = useMemo(() => visibleEntries(entries, query), [entries, query]);
  const visible = useMemo(() => unplugExpired(listed, tick), [listed, tick]);
  const anyPlugged = visible.some(isPlugged);

  const refresh = useCallback(async (q: string = queryRef.current): Promise<Entry[]> => {
    try {
      const next = await api.listItems(q, LIMIT);
      setEntries(next);
      setNow(Date.now());
      setLoaded(true);
      return next;
    } catch (e) {
      setNotice(String(e));
      return [];
    }
  }, []);

  /** One-time message from the backend (e.g. the history was started over). */
  const loadNotice = useCallback(() => {
    void api
      .takeNotice()
      .then((n) => n && setNotice(n))
      .catch(() => undefined);
  }, []);

  const loadAxHint = useCallback(() => {
    void api
      .getSettings()
      .then((s) => setAxHintDismissed(s.axHintDismissed))
      .catch(() => undefined);
  }, []);

  /** One abrupt flash of the core colour. Rate-limited; never under reduced motion. */
  const flood = useCallback(() => {
    const t = Date.now();
    if (reducedMotion() || t - lastFloodRef.current < FLOOD_COOLDOWN_MS) return;
    lastFloodRef.current = t;
    setFlooding(true);
    setTimeout(() => setFlooding(false), FLOOD_MS);
  }, []);

  // Keep the selection on a selectable row whenever the list changes.
  useEffect(() => {
    setSelected((s) => clampSelection(visible, s));
  }, [visible]);

  // Re-query when the search text changes.
  useEffect(() => {
    setSelected(0);
    expand({ type: "query" });
    void refresh(query);
  }, [query, refresh, expand]);

  // Backend events.
  useEffect(() => {
    const unsubs = [
      events.onHistoryChanged(() => void refresh()),
      events.onHoleAdded((hole) => {
        // Only an open (focused) panel sees the punch; otherwise the next open floods.
        if (!document.hasFocus()) return void refresh();
        lastShownRef.current = Date.now();
        flood();
        setFresh((prev) => new Set(prev).add(hole.id));
        setTimeout(() => {
          setFresh((prev) => {
            const next = new Set(prev);
            next.delete(hole.id);
            return next;
          });
        }, FRESH_MS);
        void refresh();
      }),
      events.onPanelShown((v) => {
        setPanelOpen(true);
        setMenu(null);
        setView(v);
        setQuery("");
        setSelected(0);
        setNotice(null);
        setFresh(new Set());
        const since = lastShownRef.current;
        lastShownRef.current = Date.now();
        void refresh("").then((list) => {
          if (list.some((e) => e.kind === "hole" && e.reason === "concealed" && e.at > since)) flood();
        });
        void api.accessibilityTrusted(false).then(setAxTrusted).catch(() => undefined);
        loadAxHint();
        loadNotice();
        loadPairRequests();
        loadUpdate();
        void api.syncPairRefresh().catch(() => undefined);
        fadeIn(panelRef.current);
        requestAnimationFrame(() => inputRef.current?.focus());
      }),
      events.onPanelHidden(() => {
        setPanelOpen(false);
        setMenu(null);
      }),
      events.onSyncPairChanged(loadPairRequests),
      events.onUpdateChanged(loadUpdate),
    ];
    void api.accessibilityTrusted(false).then(setAxTrusted).catch(() => undefined);
    loadAxHint();
    loadNotice();
    loadPairRequests();
    loadUpdate();
    return () => unsubs.forEach((p) => void p.then((un) => un()));
  }, [refresh, flood, loadAxHint, loadNotice, loadPairRequests, loadUpdate]);

  // While the permission banner is up (and the panel open), notice the grant
  // made in System Settings without the panel having to be reopened.
  useEffect(() => {
    if (axTrusted || axHintDismissed || !panelOpen) return;
    const t = setInterval(() => {
      void api.accessibilityTrusted(false).then(setAxTrusted).catch(() => undefined);
    }, AX_POLL_MS);
    return () => clearInterval(t);
  }, [axTrusted, axHintDismissed, panelOpen]);

  const requestAccessibility = useCallback(() => {
    void api.requestAccessibility().then(setAxTrusted).catch((e) => setNotice(String(e)));
  }, []);

  const dismissAxHint = useCallback(() => {
    setAxHintDismissed(true);
    void api
      .getSettings()
      .then((s) => api.setSettings({ ...s, axHintDismissed: true }))
      .catch((e) => setNotice(String(e)));
  }, []);

  // Countdowns on plugged holes.
  useEffect(() => {
    if (!anyPlugged) return;
    setTick(Date.now());
    const t = setInterval(() => setTick(Date.now()), 1000);
    return () => clearInterval(t);
  }, [anyPlugged]);

  // A plug that just ran out pops its lid once (not under reduced motion).
  useEffect(() => {
    const still = new Set(visible.filter(isPlugged).map((h) => h.id));
    const gone = [...pluggedRef.current].filter(
      (id) => !still.has(id) && visible.some((e) => e.kind === "hole" && e.id === id),
    );
    pluggedRef.current = still;
    if (gone.length === 0 || reducedMotion()) return;
    setPopping((prev) => new Set([...prev, ...gone]));
    setTimeout(() => {
      setPopping((prev) => new Set([...prev].filter((id) => !gone.includes(id))));
    }, POP_MS);
  }, [visible]);

  // Relative times stay roughly current while the panel is open.
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, []);

  useEffect(() => fadeIn(panelRef.current), []);

  // Hole masks are drawn in pixels, so track the list's content width.
  useLayoutEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const measure = () => setWidth(el.clientWidth);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [view]);

  // Keep the selected row visible.
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${selected}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selected]);

  // Space / ⌘↓ toggle the selected row (items only); ↑ / ↓ collapse whatever
  // is expanded. Nothing expands by itself, and hovering never collapses.
  const selectedEntry = visible[selected];
  const toggleExpanded = useCallback(() => {
    expand({ type: "key", selected: isItem(selectedEntry) ? entryKey(selectedEntry) : null });
  }, [selectedEntry, expand]);
  const onToggle = useCallback((key: string) => expand({ type: "button", key }), [expand]);

  const paste = useCallback(async (entry: Entry | undefined, mode: PasteMode) => {
    if (!isSelectable(entry) || !entry) return;
    try {
      const res = entry.kind === "item" ? await api.pasteItem(entry.id, mode) : await api.pasteHeld(entry.id, mode);
      if (res.message) setNotice(res.message);
    } catch (e) {
      setNotice(String(e));
    }
  }, []);

  const openUrl = useCallback((item: Item) => {
    if (isImageItem(item) || !openableUrl(item.preview)) return;
    api.openItemUrl(item.id).catch((e) => setNotice(String(e)));
  }, []);

  /** What a row menu item (or its shortcut) does. */
  const runRowAction = useCallback(
    async (action: RowAction, entry: Item | Hole) => {
      switch (action) {
        case "paste":
        case "plain":
        case "copy":
          return paste(entry, action);
        case "toggleExpand":
          return expand({ type: "button", key: entryKey(entry) });
        case "togglePin":
          if (!isItem(entry)) return;
          await api.togglePin(entry.id).catch((e) => setNotice(String(e)));
          return void refresh();
        case "delete":
          if (!isItem(entry)) return;
          await api.deleteItem(entry.id).catch((e) => setNotice(String(e)));
          return void refresh();
        case "openUrl":
          if (isItem(entry)) openUrl(entry);
          return;
      }
    },
    [paste, expand, refresh, openUrl],
  );

  const openRowMenu = useCallback(
    (index: number, anchor: Anchor | null) => {
      const entry = visible[index];
      if (!entry || !isSelectable(entry)) return;
      const entries = rowMenu(entry, { expanded: entryKey(entry) === expanded, query: queryRef.current });
      if (entries.length === 0) return;
      setSelected(index);
      let at = anchor;
      if (!at) {
        const row = listRef.current?.querySelector<HTMLElement>(`[data-index="${index}"]`);
        if (!row) return;
        row.scrollIntoView({ block: "nearest" });
        at = elementAnchor(row.getBoundingClientRect());
      }
      setMenu({ id: ++menuSeq.current, kind: "row", entry, entries, anchor: at, viaKeyboard: anchor === null });
    },
    [visible, expanded],
  );

  const openEditMenu = useCallback((field: TextField, anchor: Anchor | null) => {
    const selection = selectionOf(field);
    setMenu({
      id: ++menuSeq.current,
      kind: "edit",
      field,
      selection,
      entries: editMenu(fieldState(field, selection)),
      anchor: anchor ?? elementAnchor(field.getBoundingClientRect(), 8),
      viaKeyboard: anchor === null,
    });
  }, []);

  /** Closes the menu; the keyboard goes back to the search box (or the text field). */
  const closeMenu = useCallback(() => {
    const m = menuRef.current;
    setMenu(null);
    if (m?.kind === "edit") m.field.focus({ preventScroll: true });
    else inputRef.current?.focus({ preventScroll: true });
  }, []);

  const runMenuItem = useCallback(
    (item: MenuItem) => {
      const m = menuRef.current;
      setMenu(null);
      if (!m) return;
      if (m.kind === "edit") {
        // Synchronously: cut / copy need this click's (or key's) user gesture.
        runEdit(item.action as EditAction, m.field, m.selection);
      } else {
        inputRef.current?.focus({ preventScroll: true });
        void runRowAction(item.action as RowAction, m.entry);
      }
    },
    [runRowAction],
  );

  // The webview's own menu never shows: text fields get the edit menu, the
  // rows theirs (ItemRow / HoleRow), everything else none. Also no browser
  // keys (reload, print, find, zoom…) and no Ctrl+wheel zoom.
  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      e.preventDefault();
      if (performance.now() - keyMenuAtRef.current < KEY_MENU_GRACE_MS) return;
      if (e.target instanceof Element && e.target.closest(".menu")) return;
      const field = textFieldOf(e.target);
      if (!field) return;
      const fromKeyboard = e.clientX === 0 && e.clientY === 0;
      openEditMenu(field, fromKeyboard ? null : pointerAnchor(e.clientX, e.clientY));
    };
    const onKey = (e: KeyboardEvent) => {
      if (isBrowserKey(e, { mac: isMac, dev: import.meta.env.DEV, editable: textFieldOf(e.target) !== null })) {
        e.preventDefault();
      }
    };
    const onWheel = (e: WheelEvent) => {
      if (e.ctrlKey) e.preventDefault();
    };
    // A mouse button pressed: the next `contextmenu` is the mouse's, not the menu key's.
    const onPointerDown = () => {
      keyMenuAtRef.current = -Infinity;
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("contextmenu", onContextMenu);
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("wheel", onWheel, { passive: false });
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("contextmenu", onContextMenu);
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("wheel", onWheel);
    };
  }, [openEditMenu]);

  // Shortcut digits 1–9 go to items only; holes (plugged or not) are never numbered.
  const ordinals = useMemo(() => {
    const map = new Map<number, number>();
    let n = 0;
    visible.forEach((e, i) => {
      if (isItem(e) && n < 9) map.set(i, ++n);
    });
    return map;
  }, [visible]);

  const onKeyDown = useCallback(
    async (e: KeyboardEvent) => {
      if (e.isComposing) return; // IME conversion in progress
      // A shortcut is being recorded: every key belongs to the recorder.
      if (e.target instanceof Element && e.target.closest("[data-key-capture]")) return;
      // Application (Menu) key / Shift+F10: the selected row's menu, else the field's.
      if (isMenuKey(e)) {
        e.preventDefault();
        keyMenuAtRef.current = performance.now();
        const field = textFieldOf(e.target);
        if (view === "list" && isSelectable(visible[selected]) && (!field || field === inputRef.current)) {
          openRowMenu(selected, null);
        } else if (field) {
          openEditMenu(field, null);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        await api.hidePanel();
        return;
      }
      if (view !== "list") return;
      const mod = isMac ? e.metaKey : e.ctrlKey;
      const current = visible[selected];
      const currentItem = isItem(current) ? current : undefined;
      const field = textFieldOf(e.target);
      const [from, to] = field ? selectionOf(field) : [0, 0];
      const pasteMode = pasteKey(e, { mac: isMac, textSelected: from !== to });
      if (pasteMode) {
        e.preventDefault();
        await paste(current, pasteMode);
      } else if (isExpandToggle(e, queryRef.current, isMac)) {
        // Space with an empty search box is never typed, even on a hole.
        e.preventDefault();
        toggleExpanded();
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        expand({ type: "keyMove" });
        setSelected((s) => stepSelection(visible, s, 1));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        expand({ type: "keyMove" });
        setSelected((s) => stepSelection(visible, s, -1));
      } else if (mod && e.key.toLowerCase() === "p") {
        e.preventDefault();
        if (currentItem) {
          await api.togglePin(currentItem.id);
          await refresh();
        }
      } else if (mod && e.key === "Backspace") {
        e.preventDefault();
        if (currentItem) {
          await api.deleteItem(currentItem.id);
          await refresh();
        }
      } else if (mod && /^[1-9]$/.test(e.key)) {
        e.preventDefault();
        const n = Number(e.key);
        const index = [...ordinals].find(([, o]) => o === n)?.[0];
        const target = index === undefined ? undefined : visible[index];
        await paste(isItem(target) ? target : undefined, "paste");
      } else if (mod && e.key.toLowerCase() === "o" && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        if (currentItem) openUrl(currentItem);
      } else if (mod && e.key === ",") {
        e.preventDefault();
        setView("settings");
      }
    },
    [visible, selected, view, paste, refresh, ordinals, toggleExpanded, expand, openRowMenu, openEditMenu, openUrl],
  );

  useEffect(() => {
    const handler = (e: KeyboardEvent) => void onKeyDown(e);
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [onKeyDown]);

  // The selection stays on the menu's row while a menu is open.
  const onHover = useCallback((i: number) => {
    if (!menuRef.current) setSelected(i);
  }, []);
  const onRowMenu = useCallback((i: number, x: number, y: number) => openRowMenu(i, pointerAnchor(x, y)), [openRowMenu]);

  const menuEl = menu && (
    <ContextMenu
      key={menu.id}
      entries={menu.entries}
      anchor={menu.anchor}
      label={menu.kind === "edit" ? "編集" : "項目の操作"}
      viaKeyboard={menu.viaKeyboard}
      mac={isMac}
      showMnemonics={isWindows}
      bounds={panelBounds}
      onRun={runMenuItem}
      onClose={closeMenu}
    />
  );
  const onActivate = useCallback(
    (entry: Item | Hole, shift: boolean) => void paste(entry, shift ? "plain" : "paste"),
    [paste],
  );

  if (view === "settings") {
    return (
      <>
        <SettingsView
          onBack={() => {
            setView("list");
            loadAxHint();
            requestAnimationFrame(() => inputRef.current?.focus());
          }}
          onCleared={() => void refresh()}
        />
        {menuEl}
      </>
    );
  }

  const hasPinned = isItem(visible[0]) && visible[0].pinned;
  const firstUnpinned = visible.findIndex((e) => !(isItem(e) && e.pinned));
  const active = visible[selected];
  const activeId = isSelectable(active) && active ? `opt-${entryKey(active)}` : undefined;
  const searching = query.trim() !== "";
  const settingsLabel = update ? `設定（v${update.version} に更新できます）` : "設定";

  return (
    <div className={flooding ? "panel flooding" : "panel"} ref={panelRef}>
      <div className="search">
        <span className="search-icon">
          <SearchIcon />
        </span>
        <input
          ref={inputRef}
          autoFocus
          type="text"
          role="combobox"
          aria-label="履歴を検索"
          aria-expanded="true"
          aria-controls={LIST_ID}
          aria-autocomplete="list"
          aria-activedescendant={activeId}
          placeholder="検索"
          value={query}
          spellCheck={false}
          autoComplete="off"
          onChange={(e) => setQuery(e.target.value)}
        />
        <button
          className="icon-button"
          aria-label={settingsLabel}
          title={`${settingsLabel} (${MOD},)`}
          onClick={() => setView("settings")}
        >
          <GearIcon />
          {update && <span className="update-dot" aria-hidden />}
        </button>
      </div>

      {pairRequests.length > 0 && (
        <PairRequests
          variant="banner"
          requests={pairRequests}
          onDone={(m) => {
            if (m) setNotice(m);
            loadPairRequests();
          }}
        />
      )}
      {!axTrusted && !axHintDismissed && (
        <div className="banner" role="status">
          <span className="banner-icon">
            <ShieldIcon />
          </span>
          <span className="banner-text">
            自動貼り付けが効かない場合は、プライバシーとセキュリティで pastetense を許可してください
          </span>
          <button className="pill" onClick={requestAccessibility}>
            設定を開く
          </button>
          <button className="icon-button banner-close" aria-label="案内を閉じる" title="案内を閉じる" onClick={dismissAxHint}>
            <CloseIcon />
          </button>
        </div>
      )}
      {notice && (
        <div className="notice" role="status">
          {notice}
        </div>
      )}

      <ul className="list" id={LIST_ID} role="listbox" aria-label="クリップボード履歴" ref={listRef}>
        {visible.map((entry, i) => {
          const key = entryKey(entry);
          const section =
            hasPinned && i === 0 ? (
              <li className="section" role="presentation">
                <PinIcon size={11} />
                ピン留め
              </li>
            ) : hasPinned && i === firstUnpinned ? (
              <li className="section" role="presentation">
                履歴
              </li>
            ) : null;
          return (
            <Fragment key={key}>
              {section}
              {isItem(entry) ? (
                <ItemRow
                  item={entry}
                  index={i}
                  domId={`opt-${key}`}
                  selected={i === selected}
                  expanded={key === expanded}
                  listWidth={width}
                  ordinal={ordinals.get(i) ?? null}
                  query={query}
                  now={now}
                  onHover={onHover}
                  onActivate={onActivate}
                  onToggle={onToggle}
                  onMenu={onRowMenu}
                />
              ) : (
                <HoleRow
                  hole={entry}
                  index={i}
                  domId={`opt-${key}`}
                  width={width}
                  now={isPlugged(entry) ? tick : now}
                  fresh={fresh.has(entry.id)}
                  selected={i === selected}
                  popping={popping.has(entry.id)}
                  onHover={onHover}
                  onActivate={onActivate}
                  onMenu={onRowMenu}
                />
              )}
            </Fragment>
          );
        })}
        {loaded && visible.length === 0 && (
          <li className="empty" role="presentation">
            {searching ? (
              <>
                <span className="empty-icon">
                  <NoResultIcon />
                </span>
                <span className="empty-title">一致する項目はありません</span>
                <span className="empty-sub">「{query.trim()}」を含むコピーは見つかりませんでした</span>
              </>
            ) : (
              <>
                <span className="empty-icon">
                  <ClipboardIcon />
                </span>
                <span className="empty-title">まだ何もコピーしていません</span>
                <span className="empty-sub">テキストや画像をコピーすると、ここに残ります</span>
              </>
            )}
          </li>
        )}
        <li className="list-fill" role="presentation" aria-hidden />
      </ul>

      {/* Fits 440 px with Windows' "Ctrl+" labels; delete (⌘⌫ / Ctrl+Backspace) is in the row menu. */}
      <div className="footer" aria-hidden>
        <span>
          <kbd>↵</kbd>貼り付け
        </span>
        <span>
          <kbd>⇧↵</kbd>書式なし
        </span>
        <span>
          <kbd>{MOD}C</kbd>コピー
        </span>
        <span>
          {query === "" ? (
            <kbd className="kbd-space" title="Space">
              ␣
            </kbd>
          ) : (
            <kbd>{MOD}↓</kbd>
          )}
          展開
        </span>
        <span>
          <kbd>{MOD}P</kbd>ピン
        </span>
        <span>
          <kbd>esc</kbd>閉じる
        </span>
      </div>
      {menuEl}
    </div>
  );
}
