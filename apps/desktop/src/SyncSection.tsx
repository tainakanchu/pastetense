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
  const [passphrase, setPassphrase] = useState("");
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

  const setPass = async () => {
    setBusy(true);
    setMessage("鍵を生成中…");
    try {
      const fp = await api.syncSetPassphrase(passphrase);
      setPassphrase("");
      setMessage(`グループ ${fp} を設定しました。他の端末でも同じ表示か確認してください`);
      setStatus(await api.syncStatus());
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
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
  const hasKey = Boolean(status?.fingerprint);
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
          <label htmlFor="sync-pass">
            パスフレーズ
            <span className="field-hint">
              {hasKey ? (
                <>
                  グループ <code className="fingerprint">{status?.fingerprint}</code>
                  {status?.keyStore === "local" && "・鍵はローカル保存"}
                </>
              ) : (
                "全端末で同じものを入力"
              )}
            </span>
          </label>
          <span className="field-control">
            <input
              id="sync-pass"
              className="text-input pass"
              type="password"
              value={passphrase}
              autoComplete="off"
              onChange={(e) => setPassphrase(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !busy && passphrase.trim().length >= 10) void setPass();
              }}
              placeholder={hasKey ? "変更時のみ" : "10 文字以上"}
            />
            <button
              className="button"
              disabled={busy || passphrase.trim().length < 10}
              onClick={() => void setPass()}
            >
              {hasKey ? "変更" : "設定"}
            </button>
          </span>
        </div>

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
