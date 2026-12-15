import { useEffect, useRef, useState } from "react";
import { api, type Settings, type UpdateInfo } from "./lib/api";
import { ChevronLeftIcon } from "./icons";
import { HotkeyField } from "./HotkeyField";
import { SyncSection } from "./SyncSection";

interface Props {
  onBack: () => void;
  onCleared: () => void;
}

export function SettingsView({ onBack, onCleared }: Props) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [hotkeyHint, setHotkeyHint] = useState<{ text: string; error: boolean } | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [busy, setBusy] = useState(false);
  // Two-step confirm: native confirm() dialogs would blur (and thus hide) the panel.
  const [confirmClear, setConfirmClear] = useState(false);
  const backRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    void api.getSettings().then((s) => {
      setSettings(s);
    });
  }, []);

  const loaded = settings !== null;
  useEffect(() => {
    if (loaded) backRef.current?.focus();
  }, [loaded]);

  const save = async (next: Settings) => {
    try {
      const saved = await api.setSettings(next);
      setSettings(saved);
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
        <button ref={backRef} className="back" onClick={onBack} aria-label="履歴に戻る">
          <ChevronLeftIcon />
          <span>戻る</span>
        </button>
        <h1>設定</h1>
        <span className="settings-header-spacer" />
      </div>

      {!settings ? (
        <div className="settings-body settings-loading">読み込み中…</div>
      ) : (
        <div className="settings-body">
          <section className="group" aria-label="基本">
            <div className="field">
              <span>
                <span id="hotkey-label">ショートカット</span>
                <span id="hotkey-hint" className={hotkeyHint?.error ? "field-hint error" : "field-hint"} role="status">
                  {hotkeyHint?.text ?? "クリックして変更"}
                </span>
              </span>
              <span className="field-control">
                <HotkeyField
                  value={settings.hotkey}
                  labelId="hotkey-label"
                  hintId="hotkey-hint"
                  onHint={setHotkeyHint}
                  onChange={(hotkey) => save({ ...settings, hotkey })}
                />
              </span>
            </div>
            <div className="field">
              <label htmlFor="max-items">
                最大件数
                <span className="field-hint">ピン留めは除く</span>
              </label>
              <span className="field-control">
                <input
                  id="max-items"
                  className="text-input number"
                  type="number"
                  min={10}
                  max={100000}
                  value={settings.maxItems}
                  onChange={(e) => setSettings({ ...settings, maxItems: Number(e.target.value) })}
                  onBlur={() => void save(settings)}
                />
              </span>
            </div>
          </section>

          <section className="group" aria-label="動作">
            <label className="field toggle">
              <span>ログイン時に起動</span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={settings.launchAtLogin}
                onChange={(e) => void save({ ...settings, launchAtLogin: e.target.checked })}
              />
            </label>
            <label className="field toggle">
              <span>
                記録を一時停止
                <span className="field-hint">停止中のコピーは何も残しません</span>
              </span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={settings.paused}
                onChange={(e) => void save({ ...settings, paused: e.target.checked })}
              />
            </label>
          </section>

          <SyncSection settings={settings} save={save} />

          <section className="group" aria-label="メンテナンス">
            <div className="field">
              <span>
                アップデート
                {update && <span className="field-hint">v{update.version} が利用可能です</span>}
              </span>
              <span className="field-control">
                {update ? (
                  <button className="button primary" disabled={busy} onClick={() => void run(() => api.installUpdate())}>
                    インストールして再起動
                  </button>
                ) : (
                  <button
                    className="button"
                    disabled={busy}
                    onClick={() =>
                      void run(async () => {
                        const info = await api.checkUpdate();
                        setUpdate(info);
                        setMessage(info ? `v${info.version} が利用可能です` : "最新版です");
                      })
                    }
                  >
                    確認する
                  </button>
                )}
              </span>
            </div>
            <div className="field">
              <span>
                履歴を消去
                <span className="field-hint">ピン留めした項目は残ります</span>
              </span>
              <span className="field-control">
                <button
                  className={confirmClear ? "button danger confirm" : "button danger"}
                  disabled={busy}
                  onBlur={() => setConfirmClear(false)}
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
                  {confirmClear ? "もう一度押して消去" : "消去…"}
                </button>
              </span>
            </div>
          </section>

          <p className="settings-message" role="status">
            {message ?? ""}
          </p>
        </div>
      )}
    </div>
  );
}
