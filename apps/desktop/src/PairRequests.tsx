import { useState } from "react";
import { api, type PairRequest } from "./lib/api";
import { LinkIcon } from "./icons";

interface Props {
  requests: PairRequest[];
  /** After 許可 / 拒否 (the caller refetches the status and may say what happened). */
  onDone: (message: string | null) => void;
  /** "banner": the panel's top strip; "settings": rows inside the sync group. */
  variant: "banner" | "settings";
}

/**
 * Another device asks to join this device's sync group (device linking).
 * Never approved automatically; the check code is the same on both screens.
 */
export function PairRequests({ requests, onDone, variant }: Props) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const act = async (req: PairRequest, approve: boolean) => {
    setBusy(req.reqId);
    setError(null);
    try {
      if (approve) await api.syncPairApprove(req.reqId);
      else await api.syncPairReject(req.reqId);
      onDone(
        approve
          ? `${req.deviceLabel} の参加を許可しました。数秒で同期が始まります`
          : `${req.deviceLabel} の参加を拒否しました`,
      );
    } catch (e) {
      setError(String(e));
      onDone(null);
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      {requests.map((req) => (
        <div
          key={req.reqId}
          className={variant === "banner" ? "banner pair-banner" : "field pair-field"}
          role="alert"
          aria-label="同期への参加リクエスト"
        >
          {variant === "banner" && (
            <span className="banner-icon pair-icon">
              <LinkIcon />
            </span>
          )}
          <span className={variant === "banner" ? "banner-text" : "pair-text"}>
            <span className="pair-title">新しい端末が同期に参加しようとしています</span>
            <span className="pair-sub">
              <b className="pair-device">{req.deviceLabel}</b>
              <span>
                確認コード <code className="check-code">{req.checkCode}</code>
              </span>
            </span>
            <span className="pair-sub-hint">心当たりがなければ拒否してください</span>
          </span>
          <span className="pair-actions">
            <button
              className={variant === "banner" ? "pill" : "button primary"}
              disabled={busy !== null}
              onClick={() => void act(req, true)}
            >
              許可
            </button>
            <button className="button" disabled={busy !== null} onClick={() => void act(req, false)}>
              拒否
            </button>
          </span>
        </div>
      ))}
      {error && variant === "banner" && (
        <div className="notice" role="status">
          {error}
        </div>
      )}
      {error && variant === "settings" && (
        <div className="field">
          <span className="field-hint error">{error}</span>
        </div>
      )}
    </>
  );
}
