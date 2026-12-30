/*
 * In-memory backend for the browser dev harness (never bundled into the Tauri
 * app: see `backend()` in lib/api.ts). Scenario comes from `?scenario=`.
 */
import type {
  Backend,
  Entry,
  Hole,
  HoleReason,
  Item,
  PairJoin,
  PairRequest,
  PanelView,
  PasteMode,
  Settings,
  SourceApp,
  SyncStatus,
  UpdateInfo,
} from "../lib/api";
import { sampleImage, type SampleName } from "./sampleImages";

type Listener<T> = (payload: T) => void;

const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

const params = new URLSearchParams(typeof location !== "undefined" ? location.search : "");
export const scenario = params.get("scenario") ?? "default";

type Seed = [ago: number, text: string] | [ago: number, hole: HoleReason];
const REASONS: HoleReason[] = ["concealed", "too_large", "blank", "excluded"];

const PINNED: [number, string][] = [
  [9 * DAY, "〒150-0002 東京都渋谷区渋谷2-21-1 渋谷ヒカリエ 11F"],
  [12 * DAY, "git log --oneline --graph --decorate -20"],
];

/** Seeds copied with formatting (a browser, a chat app, an editor, a mailer): the "書式" chip. */
const RICH_AGES = new Set([6 * MIN, 9 * MIN, 64 * MIN, 90 * MIN, 6 * HOUR]);

const SEEDS: Seed[] = [
  [2 * MIN, "https://github.com/tauri-apps/tauri/issues/9287"],
  [3 * MIN, "concealed"],
  [6 * MIN, "明日の打ち合わせ、15時からに変更になりました。資料は共有フォルダに置いてあります。"],
  [9 * MIN, "const unlisten = await listen<Hole>('hole-added', (e) => {\n  punch(e.payload);\n});"],
  [11 * MIN, "blank"],
  [14 * MIN, "pnpm --filter desktop tauri build --target universal-apple-darwin"],
  [18 * MIN, "too_large"],
  [25 * MIN, "https://developer.mozilla.org/en-US/docs/Web/CSS/mask-image"],
  [31 * MIN, "了解です！では木曜の午後でお願いします🙏"],
  [40 * MIN, "concealed"],
  [52 * MIN, "SELECT id, preview, last_used_at FROM items WHERE pinned = 0 ORDER BY last_used_at DESC LIMIT 200;"],
  [64 * MIN, "Thanks — I'll take a look this afternoon and get back to you."],
  [70 * MIN, "blank"],
  [90 * MIN, "- [x] 設計レビュー\n- [ ] 穴のアニメーション\n- [ ] Windows の透過を確認"],
  [2 * HOUR, "#0a66ff"],
  [2.5 * HOUR, "too_large"],
  [3 * HOUR, "https://www.figma.com/file/k2Jx9/pastetense?node-id=12-34"],
  [4 * HOUR, "ssh -i ~/.ssh/id_ed25519 deploy@203.0.113.42"],
  [5 * HOUR, "concealed"],
  [6 * HOUR, "お世話になっております。株式会社サンプルの田中です。"],
  [8 * HOUR, '{\n  "hotkey": "CmdOrCtrl+Shift+V",\n  "maxItems": 1000,\n  "paused": false\n}'],
  [9 * HOUR, "blank"],
  [DAY + 2 * HOUR, "rgba(250, 250, 252, 0.94)"],
  [DAY + 5 * HOUR, "https://ja.wikipedia.org/wiki/パンチカード"],
  [DAY + 7 * HOUR, "too_large"],
  [2 * DAY, "Q1 roadmap: LAN sync, snippets, encrypted history"],
  [2 * DAY + HOUR, "brew install --cask pastetense"],
  [3 * DAY, "concealed"],
  [3 * DAY + 2 * HOUR, "blank"],
  [4 * DAY, "too_large"],
  [5 * DAY, 'export PATH="$HOME/.cargo/bin:$PATH"'],
];

const isReason = (v: string): v is HoleReason => (REASONS as string[]).includes(v);

let pastes = 0;
/** The mode of the last paste (harness checks of the paste keys). */
let lastMode: PasteMode | null = null;
let nextItemId = 1;
let nextHoleId = 1;
let items: Item[] = [];
let holes: Hole[] = [];
/** Full texts (items only carry a preview, like the real backend). */
const fullText = new Map<number, string>();

function makeItem(text: string, at: number, pinned = false, rich = false): Item {
  fullText.set(nextItemId, text);
  return {
    kind: "item",
    id: nextItemId++,
    preview: Array.from(text).slice(0, 300).join(""),
    createdAt: at,
    lastUsedAt: at,
    pinned,
    charCount: Array.from(text).length,
    lineCount: text.split("\n").length,
    ...(rich ? { rich: true } : {}),
  };
}

function makeImage(name: SampleName, at: number, pinned = false): Item {
  return {
    kind: "item",
    id: nextItemId++,
    preview: "",
    createdAt: at,
    lastUsedAt: at,
    pinned,
    charCount: 0,
    contentType: "image",
    image: sampleImage(name),
  };
}

/** `?scenario=expand`: long texts on top (Space expands the selected row). */
const LONG_CODE = `import { memo, useEffect, useRef } from "react";
import type { Item } from "./lib/api";

/** Rows grow in place to show the full text. */
export function expandedHeight(lines: number, lineHeight = 18): number {
  const visible = Math.min(lines, MAX_LINES);
  if (visible <= 0) return ROW_H;
  return ROW_H + visible * lineHeight + PAD_B;
}

export const ItemRow = memo(function ItemRow({ item, expanded }: Props) {
  const ref = useRef<HTMLLIElement>(null);
  useEffect(() => {
    if (!expanded) return;
    ref.current?.scrollIntoView({ block: "nearest" });
  }, [expanded]);
  return <li ref={ref} aria-expanded={expanded}>{item.preview}</li>;
});`;
const LONG_JA =
  "来週の定例について共有します。開始時刻を 15 時から 16 時に変更し、会場は 3 階の大会議室に移ります。\n" +
  "議題は (1) 新しい履歴の暗号化の進捗、(2) Space キーでの展開表示の操作感、(3) Windows 版の配布手順の見直し、の三つです。" +
  "資料は前日までに共有フォルダへ置いてください。オンラインで参加する方は、いつもの会議リンクをお使いください。\n" +
  "欠席の場合は、前日の 18 時までにご連絡をお願いします。";

/** `?scenario=images`: image copies mixed into the default history. */
const IMAGES: [number, SampleName][] = [
  [1 * MIN, "screenshot"],
  [20 * MIN, "logo"],
  [45 * MIN, "photo"],
  [2.2 * HOUR, "chart"],
];

/** Secret hold: hole id → held until (epoch ms). The mock never has a secret at all. */
const held = new Map<string, number>();
const HOLD_SECS = 120;

function hold(id: string, until: number) {
  held.set(id, until);
  setTimeout(() => {
    if (held.get(id) === until) {
      held.delete(id);
      emitHistory();
    }
  }, until - Date.now());
}

function seed() {
  const now = Date.now();
  if (scenario === "empty") return;
  for (const [ago, text] of PINNED) items.push(makeItem(text, now - ago, true));
  for (const [ago, v] of SEEDS) {
    if (isReason(v)) holes.push({ kind: "hole", id: `h${nextHoleId++}`, at: now - ago, reason: v });
    else items.push(makeItem(v, now - ago, false, RICH_AGES.has(ago)));
  }
  if (scenario === "images") {
    for (const [ago, name] of IMAGES) items.push(makeImage(name, now - ago));
  }
  if (scenario === "expand") {
    items.push(makeItem(LONG_CODE, now - 20_000));
    items.push(makeItem(LONG_JA, now - 40_000));
    items.push(makeImage("screenshot", now - 50_000));
  }
  if (scenario === "excluded") {
    // Copied in an excluded app (a terminal) a minute ago.
    holes.push({ kind: "hole", id: `h${nextHoleId++}`, at: now - 70_000, reason: "excluded" });
  }
  if (scenario === "plug") {
    // Copied from a password manager 48 s ago: 1:12 left of 2:00.
    const at = now - 48_000;
    const id = `h${nextHoleId++}`;
    holes.push({ kind: "hole", id, at, reason: "concealed" });
    hold(id, at + HOLD_SECS * 1000);
  }
}

let settings: Settings = {
  hotkey: "CmdOrCtrl+Shift+V",
  maxItems: 1000,
  paused: false,
  pausedUntil: null,
  launchAtLogin: true,
  syncMode: scenario === "settings-relay" ? "gdrive+relay" : scenario === "settings-nodrive" ? "relay" : "gdrive",
  syncRelayUrl: "wss://pastetense-relay.example.workers.dev",
  secretHold: scenario === "plug",
  secretHoldSecs: HOLD_SECS,
  recordImages: true,
  axHintDismissed: false,
  restoreClipboard: scenario === "settings-restore",
  syncImages: scenario === "settings-images",
  checkUpdates: true,
  excludedApps:
    scenario === "settings-excluded"
      ? [
          { id: "com.1password.1password", name: "1Password" },
          { id: "com.apple.Terminal", name: "ターミナル" },
        ]
      : [],
};

/** Apps seen copying since launch (`?scenario=settings-excluded` picker). */
const RECENT_APPS: SourceApp[] = [
  { id: "com.apple.Safari", name: "Safari" },
  { id: "com.apple.Terminal", name: "ターミナル" },
  { id: "com.microsoft.VSCode", name: "Visual Studio Code" },
  { id: "com.tinyspeck.slackmacgap", name: "Slack" },
  { id: "com.1password.1password", name: "1Password" },
];
// `?scenario=settings-nosync`: not set up yet; `settings-legacy`: on a passphrase.
// `pair-request` / `settings-pair-request`: another device asks to join.
// `&approve=ms`: a request made here is approved after that long; `&expire=ms`: it runs out.
let fingerprint: string | null = scenario === "settings-nosync" ? null : "7f3a-c21e";
let keyKind: SyncStatus["keyKind"] = fingerprint ? (scenario === "settings-legacy" ? "passphrase" : "code") : null;
let syncCode: string | null = keyKind === "code" ? mockCode() : null;

/** A code shaped like the real one (`PTSC-` + 14 groups of 4 Crockford characters). */
function mockCode(): string {
  const abc = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";
  const bytes = crypto.getRandomValues(new Uint8Array(56));
  const body = Array.from(bytes, (b) => abc[b % 32]).join("");
  return `PTSC-${body.match(/.{4}/g)!.join("-")}`;
}

function fingerprintOf(code: string): string {
  let h = 0;
  for (const c of code.replace(/[\s-]/g, "").toUpperCase()) h = (h * 31 + (c.codePointAt(0) ?? 0)) >>> 0;
  const hex = h.toString(16).padStart(8, "0");
  return `${hex.slice(0, 4)}-${hex.slice(4, 8)}`;
}
// `?scenario=settings-nodrive`: a build without a Google client id; `settings-login`: signed out.
const driveAvailable = scenario !== "settings-nodrive";
let driveLoggedIn = driveAvailable && scenario !== "settings-login";
let cancelLogin: (() => void) | null = null;

const pairListeners = new Set<Listener<void>>();
const emitPair = () => pairListeners.forEach((cb) => cb());
let pairJoin: PairJoin | null = null;
let pairTimer: ReturnType<typeof setTimeout> | null = null;
let pairRequests: PairRequest[] = scenario.endsWith("pair-request")
  ? [
      {
        reqId: "5f0c8a7e2b9d4c1e8f3a6b0d7c2e9f14",
        deviceLabel: "MacBook-Pro",
        checkCode: "7KQ-M3D",
        createdAt: Date.now() - 40_000,
        expiresAt: Date.now() + 9 * MIN + 20_000,
      },
    ]
  : [];

function finishJoin(next: PairJoin) {
  pairJoin = next;
  if (next.state === "joined") {
    fingerprint = next.fingerprint;
    keyKind = "code";
    syncCode = mockCode();
  }
  emitPair();
}

function syncStatus(): SyncStatus {
  const mode = settings.syncMode;
  const transports: SyncStatus["transports"] = [];
  const now = Date.now();
  if (mode === "gdrive" || mode === "gdrive+relay")
    transports.push(
      driveLoggedIn
        ? { name: "gdrive", connected: true, lastSyncAt: now - 12_000, error: null }
        : {
            name: "gdrive",
            connected: false,
            lastSyncAt: null,
            error: driveAvailable ? "ログインが必要です" : "このビルドでは Google Drive を使えません",
          },
    );
  if (mode === "relay" || mode === "gdrive+relay")
    transports.push({ name: "relay", connected: true, lastSyncAt: now - 4_000, error: null });
  return {
    mode,
    fingerprint,
    keyStore: fingerprint ? "keychain" : null,
    keyKind,
    pending: 0,
    transports,
    error: mode !== "off" && !fingerprint ? "同期が未設定です" : null,
    driveAvailable,
    driveLoggedIn,
    pairJoin,
    pairRequests: pairRequests.filter((r) => r.expiresAt > now),
  };
}
let axTrusted = scenario !== "noax";

/** `?scenario=update` / `settings-update`: a newer version is already known. */
let update: UpdateInfo | null =
  scenario === "update" || scenario === "settings-update" ? { version: "0.1.9", notes: null } : null;
const updateListeners = new Set<Listener<void>>();

const pauseListeners = new Set<Listener<void>>();
let pauseTimer: ReturnType<typeof setTimeout> | null = null;

/** Like the backend: a timed pause ends by itself. */
function setPause(paused: boolean, pausedUntil: number | null) {
  if (pauseTimer) clearTimeout(pauseTimer);
  pauseTimer = pausedUntil === null ? null : setTimeout(() => setPause(false, null), pausedUntil - Date.now());
  settings = { ...settings, paused, pausedUntil };
  pauseListeners.forEach((cb) => cb());
}

function pause(minutes: number | null) {
  setPause(true, minutes === null ? null : Date.now() + minutes * MIN);
}

// `?scenario=settings-paused`: 25 minutes left; `settings-paused-open`: until resumed.
if (scenario === "settings-paused") pause(25);
if (scenario === "settings-paused-open") pause(null);

const listeners = {
  history: new Set<Listener<void>>(),
  shown: new Set<Listener<PanelView>>(),
  hidden: new Set<Listener<void>>(),
  hole: new Set<Listener<Hole>>(),
};

function on<T>(set: Set<Listener<T>>, cb: Listener<T>) {
  set.add(cb);
  return Promise.resolve(() => void set.delete(cb));
}
const emitHistory = () => listeners.history.forEach((cb) => cb());
seed();

function annotate(h: Hole): Hole {
  const until = held.get(h.id);
  return until === undefined ? h : { ...h, heldUntil: until };
}

function list(query: string, limit: number): Entry[] {
  const q = query.trim().toLowerCase();
  const pinned = items.filter((i) => i.pinned).sort((a, b) => b.lastUsedAt - a.lastUsedAt);
  const rest = items.filter((i) => !i.pinned);
  if (q) {
    return [...pinned, ...rest.sort((a, b) => b.lastUsedAt - a.lastUsedAt)]
      .filter((i) => (fullText.get(i.id) ?? i.preview).toLowerCase().includes(q))
      .slice(0, limit);
  }
  const timeOf = (e: Item | Hole) => (e.kind === "item" ? e.lastUsedAt : e.at);
  const merged = [...rest, ...holes.map(annotate)].sort((a, b) => timeOf(b) - timeOf(a));
  return [...pinned, ...merged].slice(0, limit);
}

/** What the edit menu's "貼り付け" inserts in the harness. */
const mockClipboard = "コピーした文字";
const delay = <T>(v: T, ms = 0) => new Promise<T>((r) => setTimeout(() => r(v), ms));

/** `?scenario=keyreset`: the backend started a new history (its key was gone). */
let notice: string | null =
  scenario === "keyreset" ? "履歴の鍵が見つからないため、新しい履歴を始めました" : null;

export const mockBackend: Backend = {
  listItems: (query, limit) => delay(list(query, limit)),
  getItemText: (id) => delay(fullText.get(id) ?? null, 30),
  takeNotice: () => {
    const n = notice;
    notice = null;
    return delay(n);
  },
  openItemUrl: (id) => {
    const text = fullText.get(id) ?? "";
    console.info("mock: open", text);
    return delay(undefined);
  },
  clipboardText: () => delay(mockClipboard, 10),
  pasteItem: (id, mode) => {
    pastes++;
    lastMode = mode;
    const it = items.find((i) => i.id === id);
    if (it) it.lastUsedAt = Date.now();
    emitHistory();
    return delay({
      pasted: mode !== "copy" && axTrusted,
      message: mode !== "copy" && !axTrusted ? "コピーしました（自動ペーストには権限が必要です）" : null,
    });
  },
  pasteHeld: (holeId, mode) => {
    if (!held.has(holeId)) return Promise.reject(new Error("保持期間が終わりました"));
    return delay({ pasted: mode !== "copy" && axTrusted, message: null });
  },
  togglePin: (id) => {
    const it = items.find((i) => i.id === id);
    if (it) it.pinned = !it.pinned;
    return delay(it?.pinned ?? false);
  },
  deleteItem: (id) => {
    items = items.filter((i) => i.id !== id);
    return delay(undefined);
  },
  clearUnpinned: () => {
    const n = items.filter((i) => !i.pinned).length;
    items = items.filter((i) => i.pinned);
    holes = [];
    held.clear();
    emitHistory();
    return delay(n);
  },
  getSettings: () => delay({ ...settings }),
  setSettings: (next) => {
    if (!next.secretHold && held.size > 0) {
      held.clear();
      emitHistory();
    }
    settings = { ...next, paused: settings.paused, pausedUntil: settings.pausedUntil };
    return delay({ ...settings });
  },
  pauseRecording: (minutes) => {
    if (minutes !== null && !(minutes >= 1 && minutes <= 10_080))
      return Promise.reject("一時停止の時間は1分から7日までで指定してください");
    pause(minutes);
    return delay(undefined);
  },
  resumeRecording: () => {
    setPause(false, null);
    return delay(undefined);
  },
  hidePanel: () => delay(undefined),
  accessibilityTrusted: (prompt) => {
    if (prompt) axTrusted = true;
    return delay(axTrusted);
  },
  // Like macOS: nothing is granted yet; the user flips the switch in System Settings
  // a moment later, which the panel notices by polling.
  requestAccessibility: () => {
    if (!axTrusted) setTimeout(() => (axTrusted = true), 3000);
    return delay(axTrusted);
  },
  appVersion: () => Promise.resolve("0.1.8"),
  checkUpdate: () => delay(update, 400),
  availableUpdate: () => delay(update),
  installUpdate: () => delay(undefined),
  onHistoryChanged: (cb) => on(listeners.history, cb as Listener<void>),
  onPanelShown: (cb) => on(listeners.shown, cb),
  onPanelHidden: (cb) => on(listeners.hidden, cb as Listener<void>),
  onHoleAdded: (cb) => on(listeners.hole, cb),
  onSyncPairChanged: (cb) => on(pairListeners, cb as Listener<void>),
  // A fresh function each time: StrictMode subscribes the same callback twice.
  onUpdateChanged: (cb) => on<void>(updateListeners, () => cb()),
  onPauseChanged: (cb) => on<void>(pauseListeners, () => cb()),
  suspendHotkey: () => delay(undefined),
  recentSourceApps: () => delay(RECENT_APPS.map((a) => ({ ...a }))),
  syncStatus: () => delay(syncStatus()),
  syncCreateCode: () => {
    syncCode = mockCode();
    keyKind = "code";
    fingerprint = fingerprintOf(syncCode);
    return delay({ fingerprint, code: syncCode }, 150);
  },
  syncJoin: (input) => {
    const compact = input.replace(/[\s\-‐−ー]/g, "").toUpperCase();
    if (compact.startsWith("PTSC")) {
      const body = compact.slice(4);
      if (body.length !== 56 || !/^[0-9A-HJKMNP-TV-Z]+$/.test(body))
        return Promise.reject("同期コードが正しくありません。打ち間違いがないか確認してください");
      syncCode = `PTSC-${body.match(/.{4}/g)!.join("-")}`;
      keyKind = "code";
      fingerprint = fingerprintOf(syncCode);
      return delay({ fingerprint, kind: "code" as const }, 150);
    }
    if ([...input.trim()].length < 10) return Promise.reject("合言葉は 10 文字以上にしてください");
    syncCode = null;
    keyKind = "passphrase";
    fingerprint = fingerprintOf(input.trim());
    return delay({ fingerprint, kind: "passphrase" as const }, 900);
  },
  syncSetPassphrase: (passphrase) => {
    if ([...passphrase.trim()].length < 10) return Promise.reject("合言葉は 10 文字以上にしてください");
    syncCode = null;
    keyKind = "passphrase";
    fingerprint = fingerprintOf(passphrase.trim());
    return delay(fingerprint, 900);
  },
  syncPairStart: () => {
    if (!driveLoggedIn) return Promise.reject("ログインが必要です");
    if (pairTimer) clearTimeout(pairTimer);
    const now = Date.now();
    pairJoin = { state: "waiting", checkCode: "7KQ-M3D", expiresAt: now + 10 * MIN, fingerprint: null, message: null };
    const approve = params.get("approve");
    const expire = params.get("expire");
    if (approve)
      pairTimer = setTimeout(
        () => finishJoin({ state: "joined", checkCode: null, expiresAt: null, fingerprint: "7f3a-c21e", message: null }),
        Number(approve),
      );
    else if (expire)
      pairTimer = setTimeout(
        () =>
          finishJoin({
            state: "expired",
            checkCode: null,
            expiresAt: null,
            fingerprint: null,
            message: "10 分以内に許可されなかったため、取り消しました",
          }),
        Number(expire),
      );
    emitPair();
    return delay(pairJoin, 300);
  },
  syncPairCancel: () => {
    if (pairTimer) clearTimeout(pairTimer);
    pairJoin = null;
    emitPair();
    return delay(undefined);
  },
  syncPairDismiss: () => {
    if (pairJoin?.state !== "waiting") pairJoin = null;
    return delay(undefined);
  },
  syncPairApprove: (reqId) => {
    pairRequests = pairRequests.filter((r) => r.reqId !== reqId);
    emitPair();
    return delay(undefined, 300);
  },
  syncPairReject: (reqId) => {
    pairRequests = pairRequests.filter((r) => r.reqId !== reqId);
    emitPair();
    return delay(undefined, 200);
  },
  syncPairRefresh: () => delay(undefined),
  syncRevealCode: () => (syncCode ? delay(syncCode) : Promise.reject("同期コードが設定されていません")),
  syncCopyCode: () => (syncCode ? delay(undefined) : Promise.reject("同期コードが設定されていません")),
  gdriveLogin: () =>
    new Promise<void>((resolve, reject) => {
      // Simulates the browser round trip.
      const timer = setTimeout(() => {
        driveLoggedIn = true;
        cancelLogin = null;
        resolve();
      }, 2500);
      cancelLogin = () => {
        clearTimeout(timer);
        reject("ログインを中止しました");
      };
    }),
  gdriveCancelLogin: () => {
    cancelLogin?.();
    cancelLogin = null;
    return delay(undefined);
  },
  gdriveLogout: () => {
    driveLoggedIn = false;
    return delay(undefined);
  },
  gdriveWipe: () => (driveLoggedIn ? delay(37, 900) : Promise.reject("ログインが必要です")),
};

/** Test hooks for the harness / screenshots: `window.__pastetenseMock`. */
export const mockControls = {
  /** How many times an item was pasted / copied (checks that a click did not paste). */
  get pastes() {
    return pastes;
  },
  get lastMode() {
    return lastMode;
  },
  addHole(reason: HoleReason = "concealed") {
    const hole: Hole = { kind: "hole", id: `h${nextHoleId++}`, at: Date.now(), reason };
    holes.push(hole);
    listeners.hole.forEach((cb) => cb(hole));
    return hole.id;
  },
  /** A concealed copy whose secret is held for `secs` (plugged hole). */
  addHeldHole(secs: number = settings.secretHoldSecs) {
    const now = Date.now();
    const hole: Hole = { kind: "hole", id: `h${nextHoleId++}`, at: now, reason: "concealed" };
    holes.push(hole);
    hold(hole.id, now + secs * 1000);
    listeners.hole.forEach((cb) => cb(annotate(hole)));
    return hole.id;
  },
  /** Screen lock / sleep: every plug is dropped at once. */
  clearHeld() {
    held.clear();
    emitHistory();
  },
  addImage(name: SampleName = "screenshot") {
    items.push(makeImage(name, Date.now()));
    emitHistory();
  },
  /** A notice the next `takeNotice` returns. */
  setNotice(text: string) {
    notice = text;
  },
  addItem(text: string) {
    items.push(makeItem(text, Date.now()));
    emitHistory();
  },
  /** Another device asks to join (banner, Settings). */
  addPairRequest(deviceLabel = "Surface-Laptop", checkCode = "H2P-9XW") {
    const now = Date.now();
    pairRequests.unshift({ reqId: `r${now}`, deviceLabel, checkCode, createdAt: now, expiresAt: now + 10 * MIN });
    emitPair();
  },
  /** A check found this version (null: up to date). */
  setUpdate(version: string | null = "0.1.9") {
    update = version === null ? null : { version, notes: null };
    updateListeners.forEach((cb) => cb());
  },
  /** Paused from the tray (null: until resumed; fractions of a minute are fine here). */
  pause,
  /** Resumed from the tray. */
  resume() {
    setPause(false, null);
  },
  showPanel(view: PanelView = "list") {
    listeners.shown.forEach((cb) => cb(view));
  },
  hidePanel() {
    listeners.hidden.forEach((cb) => cb());
  },
};
