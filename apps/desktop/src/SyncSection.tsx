import { useEffect, useState } from "react";
import { api, type Settings, type SyncMode, type SyncStatus } from "./lib/api";
import { syncStatusLine, syncStatusTone } from "./lib/format";

interface Props {
  settings: Settings;
  save: (next: Settings) => Promise<void>;
}

const MODES: { value: SyncMode; label: string; drive: boolean }[] = [
  { value: "off", label: "オフ", drive: false },
  { value: "gdrive", label: "Drive", drive: true },
  { value: "relay", label: "リレー", drive: false },
  { value: "gdrive+relay", label: "Drive+リレー", drive: true },
];

/** Sync settings (experimental). Same grouped-row design as the rest of settings. */
export function SyncSection({ settings, save }: Props) {
  const [status, setStatus] = useState<SyncStatus | null>(null);
  /** The key area: nothing extra, choosing "new / enter", or entering a code. */
  const [keyPanel, setKeyPanel] = useState<"none" | "choose" | "enter">("none");
  const [entry, setEntry] = useState("");
  /** The sync code while shown (hidden by default; dropped with the view). */
  const [shownCode, setShownCode] = useState<string | null>(null);
  const [relayUrl, setRelayUrl] = useState(settings.syncRelayUrl);
  const [busy, setBusy] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  // Two-step confirm (as "clear history"): native confirm() would hide the panel.
  const [confirmWipe, setConfirmWipe] = useState(false);
  const [wiping, setWiping] = useState(false);

  useEffect(() => setRelayUrl(settings.syncRelayUrl), [settings.syncRelayUrl]);

  useEffect(() => {
    let alive = true;
    const refresh = () =>
      api
        .syncStatus()
        .then((s) => alive && setStatus(s))
        .catch(() => {});
    void refresh();
    const timer = setInterval(refresh, 2000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, []);

  const refreshStatus = async () => setStatus(await api.syncStatus().catch(() => null));

  const createCode = async () => {
    setBusy(true);
    setMessage(null);
    try {
      const made = await api.syncCreateCode();
      setShownCode(made.code);
      setKeyPanel("none");
      setMessage(
        `新しい同期コードを作りました（グループ ${made.fingerprint}）。ほかの端末の「同期コードを入力」に貼り付けてください`,
      );
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
      await refreshStatus();
    }
  };

  const joinCode = async () => {
    setBusy(true);
    setMessage(null);
    try {
      const fp = await api.syncJoinCode(entry);
      setEntry("");
      setShownCode(null);
      setKeyPanel("none");
      setMessage(`グループ ${fp} に参加しました。ほかの端末と同じ表示か確認してください`);
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
      await refreshStatus();
    }
  };

  const toggleShown = async () => {
    if (shownCode !== null) return setShownCode(null);
    try {
      setShownCode(await api.syncRevealCode());
    } catch (e) {
      setMessage(String(e));
    }
  };

  const copyCode = async () => {
    try {
      await api.syncCopyCode();
      setMessage("同期コードをコピーしました（この端末の履歴には残りません）");
    } catch (e) {
      setMessage(String(e));
    }
  };

  const login = async () => {
    setSigningIn(true);
    setMessage(null);
    try {
      await api.gdriveLogin();
      setMessage("Google にログインしました");
    } catch (e) {
      setMessage(String(e));
    } finally {
      setSigningIn(false);
      setStatus(await api.syncStatus().catch(() => null));
    }
  };

  const logout = async () => {
    setMessage(null);
    try {
      await api.gdriveLogout();
    } catch (e) {
      setMessage(String(e));
    }
    setStatus(await api.syncStatus().catch(() => null));
  };

  const wipe = async () => {
    if (!confirmWipe) {
      setConfirmWipe(true);
      return;
    }
    setConfirmWipe(false);
    setWiping(true);
    setMessage("Drive 上の同期データを削除中…");
    try {
      const n = await api.gdriveWipe();
      setMessage(`Drive 上の ${n.toLocaleString()} 件を削除しました`);
    } catch (e) {
      setMessage(`削除できませんでした: ${String(e)}`);
    } finally {
      setWiping(false);
      setStatus(await api.syncStatus().catch(() => null));
    }
  };

  const mode = settings.syncMode;
  const showDrive = mode === "gdrive" || mode === "gdrive+relay";
  const showRelay = mode === "relay" || mode === "gdrive+relay";
  // Unknown until the first status arrives: don't flash the "unavailable" state.
  const driveAvailable = status?.driveAvailable ?? true;
  const loggedIn = Boolean(status?.driveLoggedIn);
  const keyKind = status?.fingerprint ? status.keyKind : null;
  // Not set up: the two choices are always offered.
  const panel = keyKind === null && status !== null && keyPanel === "none" ? "choose" : keyPanel;
  const entryChars = entry.replace(/[\s\-‐−ー]/g, "").length;
  const tone = syncStatusTone(status);
  const line = syncStatusLine(status);

  return (
    <section className="group-block" aria-labelledby="sync-title">
      <h2 id="sync-title" className="group-title">
        端末間同期
        <span className="tag">実験的</span>
      </h2>
      <div className="group">
        <div className="field">
          <span id="sync-mode-label">
            方式
            {!driveAvailable && <span className="field-hint">Drive 非対応のビルド</span>}
          </span>
          <span className="segmented" role="radiogroup" aria-labelledby="sync-mode-label">
            {MODES.map((m) => (
              <button
                key={m.value}
                type="button"
                role="radio"
                aria-checked={mode === m.value}
                disabled={m.drive && !driveAvailable && mode !== m.value}
                className={mode === m.value ? "segment on" : "segment"}
                onClick={() => mode !== m.value && void save({ ...settings, syncMode: m.value })}
              >
                {m.label}
              </button>
            ))}
          </span>
        </div>

        {showDrive && (
          <div className="field">
            <span>
              Google ドライブ
              <span className="field-hint">
                {!driveAvailable
                  ? "Google のクライアント ID なしでビルドされています"
                  : signingIn
                    ? "ブラウザでログインを続けてください…"
                    : loggedIn
                      ? "ログイン済み・アプリ専用領域に暗号文だけを保存"
                      : "アプリ専用の領域だけを使います"}
              </span>
            </span>
            <span className="field-control">
              {signingIn ? (
                <button className="button" onClick={() => void api.gdriveCancelLogin()}>
                  キャンセル
                </button>
              ) : loggedIn ? (
                <button className="button" onClick={() => void logout()}>
                  ログアウト
                </button>
              ) : (
                <button className="button primary" disabled={!driveAvailable} onClick={() => void login()}>
                  Google でログイン
                </button>
              )}
            </span>
          </div>
        )}

        {showDrive && (
          <label className="field toggle">
            <span>
              画像も同期
              <span className="field-hint">Drive の容量を使います（10 MB までの画像）</span>
            </span>
            <input
              type="checkbox"
              role="switch"
              className="switch"
              checked={settings.syncImages}
              onChange={(e) => void save({ ...settings, syncImages: e.target.checked })}
            />
          </label>
        )}

        <div className="field">
          <span>
            同期コード
            <span className="field-hint">
              {keyKind === null ? (
                "最初の端末で作り、ほかの端末には同じコードを入力します"
              ) : (
                <>
                  {keyKind === "passphrase" && "旧方式（パスフレーズ）で同期中・"}
                  グループ <code className="fingerprint">{status?.fingerprint}</code>
                  {status?.keyStore === "local" && "・鍵はローカル保存"}
                </>
              )}
            </span>
          </span>
          {keyKind !== null && (
            <span className="field-control">
              {keyKind === "code" && (
                <button className="button" aria-expanded={shownCode !== null} onClick={() => void toggleShown()}>
                  {shownCode !== null ? "隠す" : "同期コードを表示"}
                </button>
              )}
              <button
                className="button"
                aria-expanded={panel !== "none"}
                disabled={busy}
                onClick={() => setKeyPanel(panel === "none" ? "choose" : "none")}
              >
                {panel !== "none" ? "キャンセル" : keyKind === "passphrase" ? "同期コードに切り替え" : "別のコードに変更"}
              </button>
            </span>
          )}
        </div>

        {shownCode !== null && keyKind === "code" && panel === "none" && (
          <div className="field stack attached">
            <span className="sync-code-row">
              <code className="sync-code" aria-label="同期コード">
                {shownCode}
              </code>
              <button className="button" onClick={() => void copyCode()}>
                コピー
              </button>
            </span>
            <span className="field-hint phrases">
              ほかの端末の「同期コードを入力」に貼り付けます。コピーしても履歴には残りません。このコードを知っている人は同期の中身を読めます
            </span>
          </div>
        )}

        {panel === "choose" && (
          <div className="field stack attached">
            {keyKind !== null && (
              <span className="field-hint phrases">
                {keyKind === "passphrase"
                  ? "新しいコードを作ると新しいグループになり、ほかの端末にもそのコードの入力が必要です。ほかの端末で切り替え済みなら、そのコードを入力してください"
                  : "この端末は今のグループから抜けます。ほかの端末にも同じコードを入力してください"}
              </span>
            )}
            <span className="field-control wide">
              <button className="button primary" disabled={busy} onClick={() => void createCode()}>
                新しい同期コードを作る
              </button>
              <button className="button" disabled={busy} onClick={() => setKeyPanel("enter")}>
                同期コードを入力
              </button>
            </span>
          </div>
        )}

        {panel === "enter" && (
          <div className="field stack attached">
            <span className="field-hint phrases">ほかの端末で「同期コードを表示」したコードを貼り付けます</span>
            <span className="field-control wide">
              <input
                aria-label="同期コード"
                className="text-input mono grow"
                value={entry}
                autoFocus
                autoComplete="off"
                spellCheck={false}
                placeholder="PTSC-XXXX-XXXX-…"
                onChange={(e) => setEntry(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !busy && entryChars >= 56) void joinCode();
                }}
              />
              <button className="button primary" disabled={busy || entryChars < 56} onClick={() => void joinCode()}>
                参加
              </button>
              <button
                className="button"
                disabled={busy}
                onClick={() => {
                  setEntry("");
                  setKeyPanel(keyKind === null ? "none" : "choose");
                }}
              >
                戻る
              </button>
            </span>
          </div>
        )}

        {showRelay && (
          <div className="field stack">
            <label htmlFor="sync-relay">
              リレー URL
              <span className="field-hint">即時同期（任意）。中身は端末側で暗号化されます</span>
            </label>
            <span className="field-control wide">
              <input
                id="sync-relay"
                className="text-input mono grow"
                value={relayUrl}
                spellCheck={false}
                onChange={(e) => setRelayUrl(e.target.value)}
                placeholder="wss://pastetense-relay.example.workers.dev"
              />
              <button
                className="button"
                disabled={relayUrl === settings.syncRelayUrl}
                onClick={() => void save({ ...settings, syncRelayUrl: relayUrl })}
              >
                適用
              </button>
            </span>
          </div>
        )}

        {showDrive && driveAvailable && loggedIn && (
          <div className="field">
            <span>
              Drive 上のデータを削除
              <span className="field-hint phrases">全端末の同期データが消えます。各端末の履歴は残ります</span>
            </span>
            <span className="field-control">
              <button
                className={confirmWipe ? "button danger confirm" : "button danger"}
                disabled={wiping}
                onBlur={() => setConfirmWipe(false)}
                onClick={() => void wipe()}
              >
                {wiping ? "削除中…" : confirmWipe ? "もう一度押して削除" : "削除…"}
              </button>
            </span>
          </div>
        )}

        {line && (
          <div className="field status-field" role="status">
            <span className={`status-dot ${tone}`} aria-hidden="true" />
            <span className="status-line">{line}</span>
          </div>
        )}
      </div>
      {message && <p className="group-note">{message}</p>}
    </section>
  );
}
