import { useEffect, useState } from "react";
import { api, events, type Settings, type SyncMode, type SyncStatus } from "./lib/api";
import { syncStatusLine, syncStatusTone } from "./lib/format";
import { PairRequests } from "./PairRequests";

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

/** Same normalisation as the backend's `looks_like_code`. */
const looksLikeCode = (s: string) => /^ptsc/i.test(s.replace(/[\s\-‐−ー]/g, ""));
const PASSPHRASE_MIN = 10;

/** `m:ss` left until `until` (epoch ms). */
function left(until: number, now: number): string {
  const s = Math.max(0, Math.ceil((until - now) / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
}

type KeyPanel = "none" | "choose" | "start" | "passphrase" | "enter";

/** Sync settings (experimental). Same grouped-row design as the rest of settings. */
export function SyncSection({ settings, save }: Props) {
  const [status, setStatus] = useState<SyncStatus | null>(null);
  /** The key area: nothing extra, the three ways in, or one of them open. */
  const [keyPanel, setKeyPanel] = useState<KeyPanel>("none");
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
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => setRelayUrl(settings.syncRelayUrl), [settings.syncRelayUrl]);

  const refreshStatus = async () => setStatus(await api.syncStatus().catch(() => null));

  useEffect(() => {
    let alive = true;
    const refresh = () =>
      api
        .syncStatus()
        .then((s) => alive && setStatus(s))
        .catch(() => {});
    void refresh();
    void api.syncPairRefresh().catch(() => {});
    const timer = setInterval(refresh, 2000);
    const unlisten = events.onSyncPairChanged(() => void refresh());
    return () => {
      alive = false;
      clearInterval(timer);
      void unlisten.then((un) => un());
    };
  }, []);

  const join = status?.pairJoin ?? null;
  const waiting = join?.state === "waiting";
  // The countdown while waiting for approval.
  useEffect(() => {
    if (!waiting) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [waiting]);

  const run = async (what: () => Promise<string | null>) => {
    setBusy(true);
    setMessage(null);
    try {
      const done = await what();
      setEntry("");
      setKeyPanel("none");
      setMessage(done);
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
      await refreshStatus();
    }
  };

  const createCode = () =>
    run(async () => {
      const made = await api.syncCreateCode();
      setShownCode(null);
      return `新しいグループ ${made.fingerprint} を作りました。ほかの端末で「他の端末から参加」を選び、この端末で許可してください`;
    });

  const setPassphrase = () =>
    run(async () => {
      const fp = await api.syncSetPassphrase(entry);
      setShownCode(null);
      return `合言葉のグループ ${fp} で同期します。ほかの端末でも同じ合言葉を入力するか、この端末から参加を許可してください`;
    });

  const joinEntry = () =>
    run(async () => {
      const r = await api.syncJoin(entry);
      setShownCode(null);
      return `${r.kind === "code" ? "同期コード" : "合言葉"}のグループ ${r.fingerprint} に参加しました。ほかの端末と同じ表示か確認してください`;
    });

  const startPair = async () => {
    setBusy(true);
    setMessage(null);
    try {
      await api.syncPairStart();
      setKeyPanel("none");
      setNow(Date.now());
    } catch (e) {
      setMessage(String(e));
    } finally {
      setBusy(false);
      await refreshStatus();
    }
  };

  const cancelPair = async () => {
    await api.syncPairCancel().catch(() => {});
    await refreshStatus();
  };

  const dismissPair = async () => {
    await api.syncPairDismiss().catch(() => {});
    setKeyPanel("none");
    await refreshStatus();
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
  const canPair = showDrive && driveAvailable && loggedIn;
  // Not set up: the ways in are always offered (unless a join is under way).
  const panel: KeyPanel = keyKind === null && status !== null && keyPanel === "none" && !join ? "choose" : keyPanel;
  const entryTrimmed = entry.trim();
  const entryIsCode = looksLikeCode(entry);
  const entryReady = entryIsCode
    ? entry.replace(/[\s\-‐−ー]/g, "").length >= 56
    : [...entryTrimmed].length >= PASSPHRASE_MIN;
  const passphraseReady = [...entryTrimmed].length >= PASSPHRASE_MIN;
  const tone = syncStatusTone(status);
  const line = syncStatusLine(status);
  const requests = status?.pairRequests ?? [];
  const back = () => {
    setEntry("");
    setKeyPanel(keyKind === null ? "none" : "choose");
  };

  return (
    <section className="group-block" aria-labelledby="sync-title">
      <h2 id="sync-title" className="group-title">
        端末間同期
        <span className="tag">実験的</span>
      </h2>
      <div className="group">
        {requests.length > 0 && (
          <PairRequests
            variant="settings"
            requests={requests}
            onDone={(m) => {
              if (m) setMessage(m);
              void refreshStatus();
            }}
          />
        )}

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
            同期グループ
            <span className="field-hint">
              {keyKind === null ? (
                "この端末はまだ同期していません"
              ) : (
                <>
                  {keyKind === "passphrase" ? "合言葉で同期中・" : ""}
                  グループ <code className="fingerprint">{status?.fingerprint}</code>
                  {status?.keyStore === "local" && "・鍵はローカル保存"}
                </>
              )}
            </span>
          </span>
          {keyKind !== null && !join && (
            <span className="field-control">
              {keyKind === "code" && panel === "none" && (
                <button className="button" aria-expanded={shownCode !== null} onClick={() => void toggleShown()}>
                  {shownCode !== null ? "隠す" : "同期コードを表示"}
                </button>
              )}
              <button
                className="button"
                aria-expanded={panel !== "none"}
                disabled={busy}
                onClick={() => {
                  setEntry("");
                  setKeyPanel(panel === "none" ? "choose" : "none");
                }}
              >
                {panel !== "none" ? "キャンセル" : "変更…"}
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
              ほかの端末の「コードや合言葉を入力」に貼り付けても参加できます。コピーしても履歴には残りません。このコードを知っている人は同期の中身を読めます
            </span>
          </div>
        )}

        {join && (
          <div className="field stack attached pair-join" role="status" aria-live="polite">
            {join.state === "waiting" ? (
              <>
                <span className="pair-join-head">
                  <span className="spinner" aria-hidden="true" />
                  <span>
                    同期中の端末で「許可」を押してください
                    <span className="field-hint phrases">
                      同じ Google アカウントでログインしている端末に、参加リクエストが表示されます（残り{" "}
                      {left(join.expiresAt ?? now, now)}）
                    </span>
                  </span>
                </span>
                <span className="check-code-box">
                  <span className="check-code-label">確認コード</span>
                  <code className="check-code big">{join.checkCode}</code>
                  <span className="field-hint phrases">あちらの画面と同じなら許可して大丈夫です（確認は任意）</span>
                </span>
                {join.message && <span className="field-hint">{join.message}</span>}
                <span className="field-control wide">
                  <button className="button" onClick={() => void cancelPair()}>
                    キャンセル
                  </button>
                </span>
              </>
            ) : join.state === "joined" ? (
              <>
                <span className="pair-join-head">
                  <span className="pair-done" aria-hidden="true">
                    ✓
                  </span>
                  <span>
                    参加しました
                    <span className="field-hint">
                      グループ <code className="fingerprint">{join.fingerprint}</code>・履歴の同期を始めました
                    </span>
                  </span>
                </span>
                <span className="field-control wide">
                  <button className="button" onClick={() => void dismissPair()}>
                    閉じる
                  </button>
                </span>
              </>
            ) : (
              <>
                <span className="pair-join-head">
                  <span>
                    {join.state === "expired"
                      ? "時間切れになりました"
                      : join.state === "rejected"
                        ? "参加できませんでした"
                        : "参加できませんでした"}
                    <span className="field-hint phrases">{join.message}</span>
                  </span>
                </span>
                <span className="field-control wide">
                  <button className="button primary" disabled={busy} onClick={() => void startPair()}>
                    もう一度
                  </button>
                  <button className="button" disabled={busy} onClick={() => void dismissPair()}>
                    閉じる
                  </button>
                </span>
              </>
            )}
          </div>
        )}

        {!join && panel === "choose" && (
          <div className="field stack attached">
            {keyKind !== null && (
              <span className="field-hint phrases">この端末は今のグループから抜けて、選んだグループに移ります</span>
            )}
            <div className="choices" role="group" aria-label="同期の始め方">
              <button className="choice primary" disabled={busy || !canPair} onClick={() => void startPair()}>
                <span className="choice-title">他の端末から参加</span>
                <span className="choice-hint">
                  {canPair
                    ? "同期中の端末で許可するだけ。コードの入力はいりません"
                    : "Drive にログインすると使えます（両方の端末で同じ Google アカウント）"}
                </span>
              </button>
              <button className="choice" disabled={busy} onClick={() => setKeyPanel("start")}>
                <span className="choice-title">
                  {keyKind === "passphrase" ? "同期コードに切り替え" : "この端末で新しく始める"}
                </span>
                <span className="choice-hint">
                  {keyKind === "passphrase" ? "新しいグループを作ります（任意）" : "最初の 1 台のとき"}
                </span>
              </button>
              <button className="choice" disabled={busy} onClick={() => setKeyPanel("enter")}>
                <span className="choice-title">コードや合言葉を入力</span>
                <span className="choice-hint">同期コード（PTSC-…）か、決めておいた合言葉</span>
              </button>
            </div>
          </div>
        )}

        {!join && panel === "start" && (
          <div className="field stack attached">
            <span className="field-hint phrases">
              新しい同期グループを作ります。ほかの端末は「他の端末から参加」で、この端末から許可して追加できます
            </span>
            <span className="field-control wide">
              <button className="button primary" disabled={busy} onClick={() => void createCode()}>
                始める
              </button>
              <button className="button" disabled={busy} onClick={() => setKeyPanel("passphrase")}>
                自分で合言葉を決める
              </button>
              <span className="grow" />
              <button className="button" disabled={busy} onClick={back}>
                戻る
              </button>
            </span>
          </div>
        )}

        {!join && (panel === "passphrase" || panel === "enter") && (
          <div className="field stack attached">
            <span className="field-hint phrases">
              {panel === "passphrase"
                ? `${PASSPHRASE_MIN} 文字以上。ほかの端末で同じ合言葉を入力すると同じグループになります。忘れないようにしてください`
                : "ほかの端末の同期コード（PTSC-…）か、そのグループの合言葉を入力します"}
            </span>
            <span className="field-control wide">
              <input
                aria-label={panel === "passphrase" ? "合言葉" : "同期コードまたは合言葉"}
                className={panel === "enter" && entryIsCode ? "text-input mono grow" : "text-input grow"}
                value={entry}
                autoFocus
                autoComplete="off"
                spellCheck={false}
                placeholder={panel === "passphrase" ? "合言葉（10 文字以上）" : "PTSC-XXXX-… または合言葉"}
                onChange={(e) => setEntry(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key !== "Enter" || busy) return;
                  if (panel === "passphrase" && passphraseReady) void setPassphrase();
                  if (panel === "enter" && entryReady) void joinEntry();
                }}
              />
              <button
                className="button primary"
                disabled={busy || !(panel === "passphrase" ? passphraseReady : entryReady)}
                onClick={() => void (panel === "passphrase" ? setPassphrase() : joinEntry())}
              >
                {busy ? "鍵を作成中…" : panel === "passphrase" ? "決定" : "参加"}
              </button>
              <button className="button" disabled={busy} onClick={() => setKeyPanel(panel === "passphrase" ? "start" : keyKind === null ? "none" : "choose")}>
                戻る
              </button>
            </span>
            {entryTrimmed !== "" && (
              <span className="field-hint">
                {panel === "enter" && entryIsCode
                  ? "同期コードとして読みます"
                  : [...entryTrimmed].length < PASSPHRASE_MIN
                    ? `合言葉はあと ${PASSPHRASE_MIN - [...entryTrimmed].length} 文字以上`
                    : "合言葉として使います"}
              </span>
            )}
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
