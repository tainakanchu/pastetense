import { useEffect, useState } from "react";
import { api, type Settings, type SyncMode, type SyncStatus } from "./lib/api";
import { syncStatusLine } from "./lib/format";

interface Props {
  settings: Settings;
  save: (next: Settings) => Promise<void>;
}

const MODES: { value: SyncMode; label: string }[] = [
  { value: "off", label: "オフ" },
  { value: "folder", label: "共有フォルダ" },
  { value: "relay", label: "リレー（即時）" },
  { value: "both", label: "両方" },
];

/** Minimal sync settings (experimental). */
export function SyncSection({ settings, save }: Props) {
  const [status, setStatus] = useState<SyncStatus | null>(null);
  const [passphrase, setPassphrase] = useState("");
  const [folder, setFolder] = useState(settings.syncFolder);
  const [relayUrl, setRelayUrl] = useState(settings.syncRelayUrl);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);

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
      setMessage(`設定しました。グループ ${fp}（他の端末でも同じ表示になるか確認）`);
      setStatus(await api.syncStatus());
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
    }
  };

  const showFolder = settings.syncMode === "folder" || settings.syncMode === "both";
  const showRelay = settings.syncMode === "relay" || settings.syncMode === "both";

  return (
    <fieldset className="sync">
      <legend>端末間同期（実験的）</legend>

      <label>
        方式
        <select
          value={settings.syncMode}
          onChange={(e) => void save({ ...settings, syncMode: e.target.value as SyncMode })}
        >
          {MODES.map((m) => (
            <option key={m.value} value={m.value}>
              {m.label}
            </option>
          ))}
        </select>
      </label>

      <label>
        パスフレーズ（全端末で同じものを入力）
        <span className="row-inline">
          <input
            type="password"
            value={passphrase}
            autoComplete="off"
            onChange={(e) => setPassphrase(e.target.value)}
            placeholder={status?.fingerprint ? "変更する場合のみ入力" : "10 文字以上"}
          />
          <button disabled={busy || passphrase.trim().length < 10} onClick={() => void setPass()}>
            {status?.fingerprint ? "変更" : "設定"}
          </button>
        </span>
      </label>
      {status?.fingerprint && (
        <div className="hint">
          グループ: <code>{status.fingerprint}</code>
          {status.keyStore === "local" && "（鍵はローカル DB に平文保存）"}
        </div>
      )}

      {showFolder && (
        <label>
          共有フォルダのパス（Dropbox / iCloud Drive など）
          <span className="row-inline">
            <input value={folder} onChange={(e) => setFolder(e.target.value)} placeholder="/Users/me/Dropbox" />
            <button
              disabled={folder === settings.syncFolder}
              onClick={() => void save({ ...settings, syncFolder: folder })}
            >
              適用
            </button>
          </span>
        </label>
      )}

      {showRelay && (
        <label>
          リレー URL
          <span className="row-inline">
            <input
              value={relayUrl}
              onChange={(e) => setRelayUrl(e.target.value)}
              placeholder="wss://clipkeep-relay.example.workers.dev"
            />
            <button
              disabled={relayUrl === settings.syncRelayUrl}
              onClick={() => void save({ ...settings, syncRelayUrl: relayUrl })}
            >
              適用
            </button>
          </span>
        </label>
      )}

      <div className="hint">{syncStatusLine(status)}</div>
      {message && <div className="hint">{message}</div>}
    </fieldset>
  );
}
