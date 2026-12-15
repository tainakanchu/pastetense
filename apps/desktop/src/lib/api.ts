import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/** A history entry. `preview` is cut on the Rust side to keep IPC payloads small. */
export interface Item {
  id: number;
  preview: string;
  createdAt: number;
  lastUsedAt: number;
  pinned: boolean;
  charCount: number;
}

export interface Settings {
  hotkey: string;
  maxItems: number;
  paused: boolean;
  launchAtLogin: boolean;
}

export type PasteMode = "paste" | "copy";

export interface PasteResult {
  /** true when the paste keystroke was sent; false = copied only. */
  pasted: boolean;
  message: string | null;
}

export interface UpdateInfo {
  version: string;
  notes: string | null;
}

export type PanelView = "list" | "settings";

export const api = {
  listItems: (query: string, limit = 200) => invoke<Item[]>("list_items", { query, limit }),
  pasteItem: (id: number, mode: PasteMode) => invoke<PasteResult>("paste_item", { id, mode }),
  togglePin: (id: number) => invoke<boolean>("toggle_pin", { id }),
  deleteItem: (id: number) => invoke<void>("delete_item", { id }),
  clearUnpinned: () => invoke<number>("clear_unpinned"),
  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<Settings>("set_settings", { settings }),
  hidePanel: () => invoke<void>("hide_panel"),
  accessibilityTrusted: (prompt: boolean) => invoke<boolean>("accessibility_trusted", { prompt }),
  checkUpdate: () => invoke<UpdateInfo | null>("check_update"),
  installUpdate: () => invoke<void>("install_update"),
};

export const events = {
  /** Fired by Rust when history changed (new capture, settings prune, etc.). */
  onHistoryChanged: (cb: () => void): Promise<UnlistenFn> => listen("history-changed", () => cb()),
  /** Fired by Rust right after the panel is shown. */
  onPanelShown: (cb: (view: PanelView) => void): Promise<UnlistenFn> =>
    listen<PanelView>("panel-shown", (e) => cb(e.payload)),
};
