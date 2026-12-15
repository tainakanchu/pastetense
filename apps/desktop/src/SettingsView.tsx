import { useEffect, useState } from "react";
import { api, type Settings, type UpdateInfo } from "./lib/api";
import { SyncSection } from "./SyncSection";

interface Props {
  onBack: () => void;
  onCleared: () => void;
}

export function SettingsView({ onBack, onCleared }: Props) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [hotkey, setHotkey] = useState("");
  const [message, setMessage] = useState<string | null>(null);
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [busy, setBusy] = useState(false);
  // Two-step confirm: native confirm() dialogs would blur (and thus hide) the panel.
  const [confirmClear, setConfirmClear] = useState(false);

  useEffect(() => {
    void api.getSettings().then((s) => {
      setSettings(s);
      setHotkey(s.hotkey);
    });
  }, []);

  if (!settings) return <div className="panel settings">読み込み中…</div>;

  const save = async (next: Settings) => {
    try {
      const saved = await api.setSettings(next);
      setSettings(saved);
      setHotkey(saved.hotkey);
      setMessage("保存しました");
    } catch (e) {
      setMessage(String(e));
    }
  };

  const run = async (fn: () => Promise<void>) => {
    setBusy(true);
    try {
      await fn();
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="panel settings">
      <div className="settings-header">
        <button onClick={onBack}>← 戻る</button>
        <strong>設定</strong>
      </div>

      <label>
        ショートカット
        <span className="row-inline">
          <input value={hotkey} onChange={(e) => setHotkey(e.target.value)} placeholder="CmdOrCtrl+Shift+V" />
          <button disabled={hotkey === settings.hotkey} onClick={() => void save({ ...settings, hotkey })}>
            適用
          </button>
        </span>
      </label>

      <label>
        最大件数（ピン留めは除く）
        <input
          type="number"
          min={10}
          max={100000}
          value={settings.maxItems}
          onChange={(e) => setSettings({ ...settings, maxItems: Number(e.target.value) })}
          onBlur={() => void save(settings)}
        />
      </label>

      <label className="check">
        <input
          type="checkbox"
          checked={settings.launchAtLogin}
          onChange={(e) => void save({ ...settings, launchAtLogin: e.target.checked })}
        />
        ログイン時に起動
      </label>

      <label className="check">
        <input
          type="checkbox"
          checked={settings.paused}
          onChange={(e) => void save({ ...settings, paused: e.target.checked })}
        />
        記録を一時停止
      </label>

      <SyncSection settings={settings} save={save} />

      <div className="actions">
        <button
          disabled={busy}
          onClick={() =>
            void run(async () => {
              if (!confirmClear) {
                setConfirmClear(true);
                return;
              }
              setConfirmClear(false);
              const n = await api.clearUnpinned();
              setMessage(`${n} 件削除しました`);
              onCleared();
            })
          }
        >
          {confirmClear ? "本当に消去する（もう一度クリック）" : "履歴を消去（ピン留め以外）"}
        </button>
        <button
          disabled={busy}
          onClick={() =>
            void run(async () => {
              const info = await api.checkUpdate();
              setUpdate(info);
              setMessage(info ? `v${info.version} が利用可能です` : "最新版です");
            })
          }
        >
          アップデートを確認
        </button>
        {update && (
          <button disabled={busy} onClick={() => void run(() => api.installUpdate())}>
            v{update.version} をインストールして再起動
          </button>
        )}
      </div>

      {message && <div className="notice">{message}</div>}
    </div>
  );
}
