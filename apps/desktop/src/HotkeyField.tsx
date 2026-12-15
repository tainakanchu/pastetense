import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "./lib/api";
import { isMac } from "./lib/format";
import { acceleratorKeys, captureKey, heldModifiers } from "./lib/hotkey";

interface Props {
  value: string;
  /** Called with a validated accelerator; the caller applies (registers) it. */
  onChange: (accelerator: string) => Promise<void> | void;
  labelId: string;
  hintId: string;
  onHint: (hint: { text: string; error: boolean } | null) => void;
}

/**
 * Press-to-record shortcut field. While recording, the global hotkey is
 * suspended (so pressing the current one doesn't toggle the panel) and every
 * key is swallowed, so list shortcuts never fire. Esc cancels.
 */
export function HotkeyField({ value, onChange, labelId, hintId, onHint }: Props) {
  const [recording, setRecording] = useState(false);
  const [held, setHeld] = useState<string[]>([]);
  const [shaking, setShaking] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const suspended = useRef(false);

  const setSuspended = useCallback((on: boolean) => {
    if (suspended.current === on) return;
    suspended.current = on;
    void api.suspendHotkey(on).catch(() => {});
  }, []);

  const stop = useCallback(() => {
    setRecording(false);
    setHeld([]);
    setSuspended(false);
    onHint(null);
  }, [setSuspended, onHint]);

  const start = () => {
    setRecording(true);
    setHeld([]);
    onHint({ text: "新しい組み合わせを押す · esc で取消", error: false });
    setSuspended(true);
    ref.current?.focus();
  };

  // Never leave the global hotkey suspended: panel hidden, view left, unmount.
  useEffect(() => {
    if (!recording) return;
    const cancel = () => stop();
    window.addEventListener("blur", cancel);
    return () => window.removeEventListener("blur", cancel);
  }, [recording, stop]);
  useEffect(() => () => setSuspended(false), [setSuspended]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (!recording) {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        e.stopPropagation();
        start();
      }
      return;
    }
    if (e.nativeEvent.isComposing) return;
    // Bare Tab keeps keyboard navigation working (blur cancels the recording).
    if (e.key === "Tab" && !e.metaKey && !e.ctrlKey && !e.altKey) {
      stop();
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    const result = captureKey(e, isMac);
    switch (result.kind) {
      case "pending":
        setHeld(heldModifiers(e, isMac));
        break;
      case "cancel":
        stop();
        break;
      case "error":
        setHeld([]);
        setShaking(false);
        requestAnimationFrame(() => setShaking(true));
        onHint({ text: result.message, error: true });
        break;
      case "done":
        stop();
        if (result.accelerator !== value) void onChange(result.accelerator);
        break;
    }
  };

  const onKeyUp = (e: React.KeyboardEvent) => {
    if (!recording) return;
    e.preventDefault();
    e.stopPropagation();
    setHeld(heldModifiers(e, isMac));
  };

  const caps = recording ? acceleratorKeys(held.join("+"), isMac) : acceleratorKeys(value, isMac);

  return (
    <div
      ref={ref}
      role="button"
      tabIndex={0}
      data-key-capture=""
      aria-labelledby={labelId}
      aria-describedby={hintId}
      aria-pressed={recording}
      className={`hotkey-field${recording ? " recording" : ""}${shaking ? " shake" : ""}`}
      onAnimationEnd={() => setShaking(false)}
      onClick={() => (recording ? stop() : start())}
      onKeyDown={onKeyDown}
      onKeyUp={onKeyUp}
      onBlur={() => recording && stop()}
    >
      {caps.length > 0 ? (
        <span className="keycaps" aria-label={recording ? undefined : caps.join(" ")}>
          {caps.map((k, i) => (
            <kbd key={i}>{k}</kbd>
          ))}
          {recording && <span className="keycap-ghost" aria-hidden="true" />}
        </span>
      ) : (
        <span className="hotkey-prompt">{recording ? "キーを押す…" : "未設定"}</span>
      )}
    </div>
  );
}
