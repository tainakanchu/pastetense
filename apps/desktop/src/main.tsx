import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { inTauri } from "./lib/api";
import "./styles.css";

const root = document.getElementById("root");
if (root) {
  // Outside Tauri (plain browser) mount the dev harness with a mock backend.
  // `TAURI_ENV_PLATFORM` is a build-time constant under `tauri build/dev`,
  // so this branch and the harness chunk are dropped from the app bundle.
  if (!import.meta.env.TAURI_ENV_PLATFORM && !inTauri) {
    void import("./harness/Harness").then(({ mountHarness }) => mountHarness(root));
  } else {
    createRoot(root).render(
      <StrictMode>
        <App />
      </StrictMode>,
    );
  }
}
