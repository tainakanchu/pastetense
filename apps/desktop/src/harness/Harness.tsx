/*
 * Browser-only dev harness: a fake desktop behind the transparent panel, so the
 * holes can be checked (and screenshotted) as real see-through cut-outs.
 * Loaded only outside Tauri; excluded from `tauri build` (see main.tsx).
 *
 *   ?scenario=default|empty|search|settings|noax|live   (&q=… for search)
 *   ?scenario=images  default history plus image copies (thumbnails drawn on a canvas)
 *   settings variants: settings-relay (Drive+relay), settings-login (signed out), settings-nodrive,
 *                      settings-excluded (two excluded apps; "＋ 追加" lists recent apps),
 *                      settings-images (image sync on)
 *                      settings-nosync (not set up yet), settings-legacy (on a passphrase)
 *                      settings-pair-request (another device asks to join; Settings rows)
 *                      settings-paused (recording paused, 25 minutes left),
 *                      settings-paused-open (paused until resumed).
 *                    window.__pastetenseMock.pause(minutes | null) / .resume() as from the tray
 *   ?scenario=pair-request  the same request as the panel's top banner
 *   &approve=ms / &expire=ms  "他の端末から参加" here is approved / runs out after that long
 *   ?scenario=update  a newer version is known (dot on the gear); `settings-update`: in Settings.
 *                    window.__pastetenseMock.setUpdate(version | null) simulates a check
 *   ?scenario=excluded  one hole from an excluded app near the top
 *   ?scenario=flood  punches a concealed hole shortly after load (core flood)
 *   ?scenario=plug   secret hold on, one plugged hole (1:12 left); window.__pastetenseMock
 *                    .addHeldHole(secs) / .clearHeld() for more plugs, expiry, lock
 *   ?bg=desk|wallpaper|none
 *   ?core=#c6ff00     try another core colour
 */
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../App";
import { mockControls, scenario } from "./mockBackend";
import "./harness.css";

const params = new URLSearchParams(location.search);
const bg = params.get("bg") ?? "desk";

const CODE: [string, string][][] = [
  [["k", "import"], ["p", " { "], ["v", "holeShape"], ["p", ", "], ["v", "holeMask"], ["p", " } "], ["k", "from"], ["s", ' "./lib/holeShape"'], ["p", ";"]],
  [],
  [["c", "// a copy we chose not to keep is still worth showing"]],
  [["k", "export function"], ["f", " HoleRow"], ["p", "({ "], ["v", "hole"], ["p", ", "], ["v", "width"], ["p", " }: "], ["t", "Props"], ["p", ") {"]],
  [["p", "  "], ["k", "const"], ["v", " shape"], ["p", " = "], ["f", "holeShape"], ["p", "("], ["v", "hole"], ["p", ".reason, "], ["v", "hole"], ["p", ".id, "], ["v", "width"], ["p", ");"]],
  [["p", "  "], ["k", "const"], ["v", " mask"], ["p", " = "], ["f", "holeMask"], ["p", "("], ["v", "shape"], ["p", ", "], ["v", "width"], ["p", ");"]],
  [["p", "  "], ["k", "return"], ["p", " ("]],
  [["p", "    <"], ["t", "li"], ["a", " role"], ["p", "="], ["s", '"option"'], ["a", " aria-disabled"], ["p", ">"]],
  [["p", "      <"], ["t", "div"], ["a", " className"], ["p", "="], ["s", '"hole-surface"'], ["a", " style"], ["p", "={{ "], ["v", "maskImage"], ["p", ": mask }} />"]],
  [["p", "    </"], ["t", "li"], ["p", ">"]],
  [["p", "  );"]],
  [["p", "}"]],
  [],
  [["k", "const"], ["v", " REASONS"], ["p", " = ["], ["s", '"concealed"'], ["p", ", "], ["s", '"too_large"'], ["p", ", "], ["s", '"blank"'], ["p", "];"]],
  [["k", "for"], ["p", " ("], ["k", "const"], ["v", " r"], ["k", " of"], ["v", " REASONS"], ["p", ") "], ["f", "punch"], ["p", "("], ["v", "r"], ["p", ");"]],
  [],
  [["c", "// TODO: torn edges for > 1 MB"]],
  [["k", "export const"], ["v", " LIMIT"], ["p", " = "], ["n", "200"], ["p", ";"]],
  [["k", "export const"], ["v", " ROW_H"], ["p", " = "], ["n", "36"], ["p", ";"]],
  [],
  [["k", "function"], ["f", " seededRandom"], ["p", "("], ["v", "seed"], ["p", ": "], ["t", "string"], ["p", ") {"]],
  [["p", "  "], ["k", "let"], ["v", " h"], ["p", " = "], ["n", "0x811c9dc5"], ["p", ";"]],
  [["p", "  "], ["k", "for"], ["p", " ("], ["k", "let"], ["v", " i"], ["p", " = "], ["n", "0"], ["p", "; i < seed.length; i++) {"]],
  [["p", "    h ^= seed."], ["f", "charCodeAt"], ["p", "(i);"]],
  [["p", "  }"]],
];

function Desktop() {
  if (bg === "none") return null;
  return (
    <div className="hx-desktop" aria-hidden>
      <div className="hx-wallpaper" />
      <div className="hx-menubar">
        <span className="hx-apple" />
        <b>Code</b>
        <span>File</span>
        <span>Edit</span>
        <span>Selection</span>
        <span>View</span>
        <span className="hx-spacer" />
        <span>12月15日(火) 14:32</span>
      </div>
      {bg === "desk" && (
        <div className="hx-editor">
          <div className="hx-titlebar">
            <span className="hx-dot r" />
            <span className="hx-dot y" />
            <span className="hx-dot g" />
            <span className="hx-title">HoleRow.tsx — pastetense</span>
          </div>
          <div className="hx-code">
            {CODE.map((line, i) => (
              <div className="hx-line" key={i}>
                <span className="hx-ln">{i + 1}</span>
                {line.map(([cls, text], j) => (
                  <span className={`hx-${cls}`} key={j}>
                    {text}
                  </span>
                ))}
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

function Harness() {
  const initialView = scenario.startsWith("settings") ? "settings" : "list";
  const initialQuery = scenario === "search" ? (params.get("q") ?? "co") : "";
  return (
    <>
      <Desktop />
      <div className={bg === "none" ? "hx-window hx-window-fill" : "hx-window"} data-testid="panel-window">
        <App initialView={initialView} initialQuery={initialQuery} />
      </div>
    </>
  );
}

export function mountHarness(root: HTMLElement) {
  document.documentElement.classList.add("hx");
  (window as unknown as { __pastetenseMock: typeof mockControls }).__pastetenseMock = mockControls;
  const core = params.get("core");
  if (core) document.documentElement.style.setProperty("--core", core);
  if (scenario === "flood") setTimeout(() => mockControls.addHole("concealed"), 700);
  if (scenario === "live") {
    const reasons = ["concealed", "too_large", "blank"] as const;
    let n = 0;
    setInterval(() => mockControls.addHole(reasons[n++ % 3]), 3000);
  }
  createRoot(root).render(
    <StrictMode>
      <Harness />
    </StrictMode>,
  );
}
