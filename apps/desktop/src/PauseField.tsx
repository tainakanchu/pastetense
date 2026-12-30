import { useEffect, useLayoutEffect, useReducer, useRef } from "react";
import { api } from "./lib/api";
import { pauseEnd } from "./lib/format";

const CHOICES: { minutes: number | null; label: string; name: string }[] = [
  { minutes: 30, label: "30分", name: "30分間 記録を停止" },
  { minutes: 120, label: "2時間", name: "2時間 記録を停止" },
  { minutes: 1440, label: "1日", name: "1日間 記録を停止" },
  { minutes: null, label: "再開するまで", name: "再開するまで 記録を停止" },
];

interface Props {
  paused: boolean;
  /** Epoch ms; null when not paused or paused until resumed. */
  pausedUntil: number | null;
  onError: (message: string) => void;
}

/** Pause recording for a while, or resume. These act at once; nothing is saved with the settings. */
export function PauseField({ paused, pausedUntil, onError }: Props) {
  const groupRef = useRef<HTMLDivElement>(null);
  const firstRef = useRef<HTMLButtonElement>(null);
  const resumeRef = useRef<HTMLButtonElement>(null);
  /** A button here asked for the change (not the tray nor the timer). */
  const pressed = useRef(false);
  const before = useRef(paused);

  // The pressed button is gone: its counterpart takes the focus. A change from
  // outside takes none; the group only catches focus that would be lost.
  useLayoutEffect(() => {
    if (before.current === paused) return;
    before.current = paused;
    const target = pressed.current
      ? (paused ? resumeRef : firstRef).current
      : document.activeElement === document.body
        ? groupRef.current
        : null;
    pressed.current = false;
    target?.focus({ preventScroll: true });
  }, [paused]);

  // "明日" turns into today at midnight.
  const [, tick] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (pausedUntil === null) return;
    const timer = setInterval(tick, 30_000);
    return () => clearInterval(timer);
  }, [pausedUntil]);

  const act = (change: Promise<void>) => {
    pressed.current = true;
    change.catch((e) => {
      pressed.current = false;
      onError(String(e));
    });
  };

  return (
    <div ref={groupRef} className="field pause-field" role="group" aria-labelledby="pause-label" tabIndex={-1}>
      <div className="pause-row">
        <span>
          <span id="pause-label">{paused ? "記録を停止中" : "記録を一時停止"}</span>
          <span className="field-hint phrases">
            {!paused
              ? "停止中のコピーは何も残しません"
              : pausedUntil === null
                ? "再開するまで、コピーは何も残しません"
                : `${pauseEnd(pausedUntil, Date.now())} まで。停止中のコピーは何も残しません`}
          </span>
        </span>
        {paused && (
          <span className="field-control">
            <button ref={resumeRef} type="button" className="button primary" onClick={() => act(api.resumeRecording())}>
              再開
            </button>
          </span>
        )}
      </div>
      {!paused && (
        <div className="segmented pause-choices">
          {CHOICES.map((c, i) => (
            <button
              key={c.label}
              ref={i === 0 ? firstRef : undefined}
              type="button"
              className="segment"
              aria-label={c.name}
              onClick={() => act(api.pauseRecording(c.minutes))}
            >
              {c.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
