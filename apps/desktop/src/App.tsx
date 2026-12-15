import { useCallback, useEffect, useRef, useState } from "react";
import { api, events, type Item, type PanelView, type PasteMode } from "./lib/api";
import { isMac } from "./lib/format";
import { ItemRow } from "./ItemRow";
import { SettingsView } from "./SettingsView";

const LIMIT = 200;
const MOD = isMac ? "⌘" : "Ctrl+";

export function App() {
  const [view, setView] = useState<PanelView>("list");
  const [query, setQuery] = useState("");
  const [items, setItems] = useState<Item[]>([]);
  const [selected, setSelected] = useState(0);
  const [notice, setNotice] = useState<string | null>(null);
  const [axTrusted, setAxTrusted] = useState(true);
  const inputRef = useRef<HTMLInputElement>(null);
  const listRef = useRef<HTMLUListElement>(null);
  const queryRef = useRef(query);
  queryRef.current = query;

  const refresh = useCallback(async (q: string = queryRef.current) => {
    try {
      const next = await api.listItems(q, LIMIT);
      setItems(next);
      setSelected((s) => Math.min(s, Math.max(0, next.length - 1)));
    } catch (e) {
      setNotice(String(e));
    }
  }, []);

  // Re-query when the search text changes.
  useEffect(() => {
    setSelected(0);
    void refresh(query);
  }, [query, refresh]);

  // Backend events.
  useEffect(() => {
    const unsubs = [
      events.onHistoryChanged(() => void refresh()),
      events.onPanelShown((v) => {
        setView(v);
        setQuery("");
        setSelected(0);
        setNotice(null);
        void refresh("");
        void api.accessibilityTrusted(false).then(setAxTrusted).catch(() => undefined);
        requestAnimationFrame(() => inputRef.current?.focus());
      }),
    ];
    void api.accessibilityTrusted(false).then(setAxTrusted).catch(() => undefined);
    return () => unsubs.forEach((p) => void p.then((un) => un()));
  }, [refresh]);

  // Keep the selected row visible.
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${selected}"]`)?.scrollIntoView({ block: "nearest" });
  }, [selected]);

  const paste = useCallback(async (item: Item | undefined, mode: PasteMode) => {
    if (!item) return;
    try {
      const res = await api.pasteItem(item.id, mode);
      if (res.message) setNotice(res.message);
    } catch (e) {
      setNotice(String(e));
    }
  }, []);

  const onKeyDown = useCallback(
    async (e: KeyboardEvent) => {
      if (e.isComposing) return; // IME conversion in progress
      if (e.key === "Escape") {
        e.preventDefault();
        await api.hidePanel();
        return;
      }
      if (view !== "list") return;
      const mod = isMac ? e.metaKey : e.ctrlKey;
      const current = items[selected];
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setSelected((s) => Math.min(s + 1, items.length - 1));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setSelected((s) => Math.max(s - 1, 0));
      } else if (e.key === "Enter") {
        e.preventDefault();
        await paste(current, e.shiftKey ? "copy" : "paste");
      } else if (mod && e.key.toLowerCase() === "p") {
        e.preventDefault();
        if (current) {
          await api.togglePin(current.id);
          await refresh();
        }
      } else if (mod && e.key === "Backspace") {
        e.preventDefault();
        if (current) {
          await api.deleteItem(current.id);
          await refresh();
        }
      } else if (mod && /^[1-9]$/.test(e.key)) {
        e.preventDefault();
        await paste(items[Number(e.key) - 1], "paste");
      } else if (mod && e.key === ",") {
        e.preventDefault();
        setView("settings");
      }
    },
    [items, selected, view, paste, refresh],
  );

  useEffect(() => {
    const handler = (e: KeyboardEvent) => void onKeyDown(e);
    window.addEventListener("keydown", handler);
    return () => window.removeEventListener("keydown", handler);
  }, [onKeyDown]);

  if (view === "settings") {
    return <SettingsView onBack={() => setView("list")} onCleared={() => void refresh()} />;
  }

  const firstUnpinned = items.findIndex((i) => !i.pinned);
  const hasPinned = items.length > 0 && items[0]?.pinned === true;

  return (
    <div className="panel">
      <div className="search">
        <input
          ref={inputRef}
          autoFocus
          type="text"
          placeholder="検索…"
          value={query}
          spellCheck={false}
          onChange={(e) => setQuery(e.target.value)}
        />
        <button className="icon" title={`設定 (${MOD},)`} onClick={() => setView("settings")}>
          ⚙
        </button>
      </div>
      {!axTrusted && (
        <div className="banner">
          自動ペーストにはアクセシビリティ権限が必要です（現在はコピーのみ）。
          <button onClick={() => void api.accessibilityTrusted(true).then(setAxTrusted)}>許可する</button>
        </div>
      )}
      {notice && <div className="notice">{notice}</div>}
      <ul className="list" ref={listRef}>
        {items.length === 0 && <li className="empty">{query ? "一致する項目はありません" : "履歴はまだありません"}</li>}
        {items.map((item, i) => (
          <ItemRow
            key={item.id}
            item={item}
            index={i}
            selected={i === selected}
            sectionLabel={hasPinned && i === 0 ? "ピン留め" : hasPinned && i === firstUnpinned ? "履歴" : null}
            shortcut={i < 9 ? `${MOD}${i + 1}` : null}
            onHover={() => setSelected(i)}
            onClick={(shift) => void paste(item, shift ? "copy" : "paste")}
          />
        ))}
      </ul>
      <div className="footer">
        ↵ 貼り付け · ⇧↵ コピー · {MOD}P ピン · {MOD}⌫ 削除 · Esc 閉じる
      </div>
    </div>
  );
}
