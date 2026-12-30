import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { LicenseData, LicensePackage } from "../scripts/licenses";
import { ChevronLeftIcon } from "./icons";

interface Props {
  version: string | null;
  onBack: () => void;
}

export function LicensesView({ version, onBack }: Props) {
  const [data, setData] = useState<LicenseData | null>(null);
  const [error, setError] = useState<string | null>(null);
  const titleRef = useRef<HTMLHeadingElement>(null);

  useEffect(() => {
    titleRef.current?.focus({ preventScroll: true });
    // Its own chunk, loaded only when the view opens.
    import("virtual:licenses").then(
      (m) => setData(m.default),
      (e) => setError(String(e)),
    );
  }, []);

  return (
    <div className="licenses">
      <div className="settings-header">
        <button className="back" onClick={onBack} aria-label="設定に戻る">
          <ChevronLeftIcon />
          <span>戻る</span>
        </button>
        <h1 ref={titleRef} tabIndex={-1}>
          オープンソースライセンス
        </h1>
        <span className="settings-header-spacer" />
      </div>

      <div className="settings-body">
        <p className="licenses-app">pastetense{version ? ` v${version}` : ""} — MIT License</p>
        {error ? (
          <p className="group-note" role="alert">
            一覧を読み込めませんでした: {error}
          </p>
        ) : !data ? (
          <p className="group-note" role="status">
            読み込み中…
          </p>
        ) : data.packages.length === 0 ? (
          <p className="group-note">このビルドには一覧が含まれていません。</p>
        ) : (
          <div className="group">
            <ul className="licenses-list" aria-label="含まれるソフトウェア">
              {data.packages.map((pkg, i) => (
                <Entry key={i} id={`license-${i}`} pkg={pkg} texts={data.texts} />
              ))}
            </ul>
          </div>
        )}
      </div>
    </div>
  );
}

function Entry({ id, pkg, texts }: { id: string; pkg: LicensePackage; texts: string[] }) {
  const [open, setOpen] = useState(false);
  const rowRef = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(false);
  // Closing a long entry from its stuck row would leave the list far below it.
  useLayoutEffect(() => {
    if (wasOpen.current && !open) rowRef.current?.scrollIntoView({ block: "nearest" });
    wasOpen.current = open;
  }, [open]);
  return (
    <li>
      <button
        ref={rowRef}
        type="button"
        className="license-row"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen(!open)}
      >
        <span className="license-chevron" aria-hidden="true">
          {open ? "▾" : "▸"}
        </span>
        <span className="license-name">
          {pkg.name}
          {pkg.version && <span className="license-version">{pkg.version}</span>}
        </span>
        <span className="license-id">{pkg.license}</span>
      </button>
      {open && (
        <div id={id} className="license-detail">
          <p className="license-url">{pkg.url}</p>
          {pkg.texts.map((t) => (
            <pre key={t} className="license-text">
              {texts[t]}
            </pre>
          ))}
        </div>
      )}
    </li>
  );
}
