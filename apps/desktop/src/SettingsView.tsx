import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, events, type Settings, type UpdateInfo } from "./lib/api";
import { ChevronLeftIcon } from "./icons";
import { isMac, isWindows } from "./lib/format";
import { HotkeyField } from "./HotkeyField";
import { ExcludedAppsSection } from "./ExcludedAppsSection";
import { SyncSection } from "./SyncSection";
import { LicensesView } from "./LicensesView";

const HOLD_CHOICES: { secs: number; label: string }[] = [
  { secs: 30, label: "30秒" },
  { secs: 60, label: "1分" },
  { secs: 120, label: "2分" },
  { secs: 300, label: "5分" },
];

interface Props {
  onBack: () => void;
  onCleared: () => void;
}

export function SettingsView({ onBack, onCleared }: Props) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [hotkeyHint, setHotkeyHint] = useState<{ text: string; error: boolean } | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  /** Shown in the update field itself: the bottom message is off screen from there. */
  const [installError, setInstallError] = useState<string | null>(null);
  const bodyRef = useRef<HTMLDivElement>(null);
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    void api.appVersion().then(setVersion).catch(() => undefined);
  }, []);
  const [busy, setBusy] = useState(false);
  // Two-step confirm: native confirm() dialogs would blur (and thus hide) the panel.
  const [confirmClear, setConfirmClear] = useState(false);
  const titleRef = useRef<HTMLHeadingElement>(null);

  useEffect(() => {
    void api.getSettings().then((s) => {
      setSettings(s);
    });
  }, []);

  // The licences view covers the settings, which stay mounted (hidden) behind it.
  const [licenses, setLicenses] = useState(false);
  const licensesButtonRef = useRef<HTMLButtonElement>(null);
  /** Runs when the settings are visible again: hidden, they cannot scroll or take focus. */
  const afterLicenses = useRef<(() => void) | null>(null);
  useLayoutEffect(() => {
    if (licenses) return;
    afterLicenses.current?.();
    afterLicenses.current = null;
  }, [licenses]);
  const openLicenses = () => {
    const top = bodyRef.current?.scrollTop ?? 0;
    afterLicenses.current = () => {
      bodyRef.current?.scrollTo({ top });
      licensesButtonRef.current?.focus({ preventScroll: true });
    };
    setLicenses(true);
  };

  useEffect(() => {
    const load = () => void api.availableUpdate().then(setUpdate).catch(() => undefined);
    load();
    const unsubs = [
      events.onUpdateChanged(load),
      // Reopened while still on this view (tray): start at the top, where a known update is.
      events.onPanelShown(() => {
        const toTop = () => {
          bodyRef.current?.scrollTo({ top: 0 });
          titleRef.current?.focus({ preventScroll: true });
        };
        toTop();
        afterLicenses.current = toTop;
        setLicenses(false);
      }),
    ];
    return () => unsubs.forEach((p) => void p.then((un) => un()));
  }, []);

  const loaded = settings !== null;
  // Move focus into the view without lighting up a control: the title takes it
  // (no ring), and the first Tab lands on "戻る" with the normal keyboard ring.
  useEffect(() => {
    if (loaded) titleRef.current?.focus({ preventScroll: true });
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

  const updateField = (
    <div className="field">
      <span>
        アップデート
        {update ? (
          <span className="field-hint">
            {version ? `v${version} → ` : ""}v{update.version} が利用可能です
          </span>
        ) : (
          version && <span className="field-hint">現在 v{version}</span>
        )}
        {update && installError && (
          <span className="field-hint error" role="alert">
            {installError}
          </span>
        )}
      </span>
      <span className="field-control">
        {update ? (
          <button
            className="button primary"
            disabled={busy}
            onClick={() =>
              void run(async () => {
                setInstallError(null);
                await api.installUpdate().catch((e) => setInstallError(String(e)));
              })
            }
          >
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
                // The field moves to the top: follow it.
                if (info) bodyRef.current?.scrollTo({ top: 0 });
              })
            }
          >
            確認する
          </button>
        )}
      </span>
    </div>
  );

  return (
    <div className={licenses ? "panel settings licenses-open" : "panel settings"}>
      {licenses && <LicensesView version={version} onBack={() => setLicenses(false)} />}
      <div className="settings-header">
        <button className="back" onClick={onBack} aria-label="履歴に戻る">
          <ChevronLeftIcon />
          <span>戻る</span>
        </button>
        <h1 ref={titleRef} tabIndex={-1}>
          設定
        </h1>
        <span className="settings-header-spacer" />
      </div>

      {!settings ? (
        <div className="settings-body settings-loading">読み込み中…</div>
      ) : (
        <div className="settings-body" ref={bodyRef}>
          {update && (
            <section className="group" aria-label="アップデート">
              {updateField}
            </section>
          )}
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
              <span>
                ログイン時に起動
                {isWindows && <span className="field-hint">スタートアップに登録します</span>}
              </span>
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
            <label className="field toggle">
              <span>
                画像も記録する
                <span className="field-hint">
                  {settings.syncImages && settings.syncMode.startsWith("gdrive")
                    ? "端末間同期でも送ります（10 MB まで）"
                    : "この端末だけに保存します"}
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={settings.recordImages}
                onChange={(e) => void save({ ...settings, recordImages: e.target.checked })}
              />
            </label>
            <label className="field toggle">
              <span>
                貼り付け後にクリップボードを元に戻す
                <span className="field-hint phrases">
                  履歴から貼り付けても、直前にコピーしていた内容を残します。遅いアプリでは、戻した内容が貼られることがあります。
                </span>
              </span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={settings.restoreClipboard}
                onChange={(e) => void save({ ...settings, restoreClipboard: e.target.checked })}
              />
            </label>
          </section>

          <section className="group-block" aria-labelledby="hold-title">
            <h2 id="hold-title" className="group-title">
              秘密のコピー
            </h2>
            <div className="group">
              <label className="field toggle">
                <span>
                  少しの間だけ貼り付けられるようにする
                  <span className="field-hint">記録はせず、時間が来たら消えます</span>
                </span>
                <input
                  type="checkbox"
                  role="switch"
                  className="switch"
                  aria-describedby="hold-note"
                  checked={settings.secretHold}
                  onChange={(e) => void save({ ...settings, secretHold: e.target.checked })}
                />
              </label>
              {settings.secretHold && (
                <div className="field">
                  <span id="hold-secs-label">保持する時間</span>
                  <span className="segmented" role="radiogroup" aria-labelledby="hold-secs-label">
                    {HOLD_CHOICES.map((c) => (
                      <button
                        key={c.secs}
                        type="button"
                        role="radio"
                        aria-checked={settings.secretHoldSecs === c.secs}
                        className={settings.secretHoldSecs === c.secs ? "segment on" : "segment"}
                        onClick={() =>
                          settings.secretHoldSecs !== c.secs && void save({ ...settings, secretHoldSecs: c.secs })
                        }
                      >
                        {c.label}
                      </button>
                    ))}
                  </span>
                </div>
              )}
            </div>
            <p id="hold-note" className="group-note">
              パスワード管理アプリは意図的に消去します。保持はメモリ上・この端末だけ。
            </p>
          </section>

          <ExcludedAppsSection settings={settings} save={save} />

          <SyncSection settings={settings} save={save} />

          <section className="group" aria-label="メンテナンス">
            {isMac && settings.axHintDismissed && (
              <div className="field">
                <span>
                  自動貼り付けの許可
                  <span className="field-hint">閉じた案内をパネル上部に戻します</span>
                </span>
                <span className="field-control">
                  <button className="button" onClick={() => void save({ ...settings, axHintDismissed: false })}>
                    権限の案内を表示
                  </button>
                </span>
              </div>
            )}
            {!update && updateField}
            <label className="field toggle">
              <span>
                アップデートを自動で確認する
                <span className="field-hint">起動後と1日1回、GitHub に確認します</span>
              </span>
              <input
                type="checkbox"
                role="switch"
                className="switch"
                checked={settings.checkUpdates}
                onChange={(e) => void save({ ...settings, checkUpdates: e.target.checked })}
              />
            </label>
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
            <div className="field">
              <span>
                オープンソースライセンス
                <span className="field-hint">このアプリに含まれるソフトウェア</span>
              </span>
              <span className="field-control">
                <button
                  ref={licensesButtonRef}
                  className="button"
                  onClick={openLicenses}
                >
                  表示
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
