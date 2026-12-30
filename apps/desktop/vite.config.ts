/// <reference types="vitest/config" />
import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { licensesModule } from "./scripts/licenses.ts";

const host = process.env.TAURI_DEV_HOST;

/** `virtual:licenses`: collected only when something loads it (the licences view). */
function licenses(): Plugin {
  const id = "virtual:licenses";
  return {
    name: "pastetense:licenses",
    resolveId: (source) => (source === id ? `\0${id}` : undefined),
    load(source) {
      if (source !== `\0${id}`) return;
      return licensesModule({
        appBuild: !!process.env.TAURI_ENV_PLATFORM,
        warn: (message) => this.warn(message),
      });
    },
  };
}

export default defineConfig({
  plugins: [react(), licenses()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host ? { protocol: "ws", host, port: 1421 } : undefined,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  envPrefix: ["VITE_", "TAURI_ENV_"],
  build: {
    target: "es2022",
    minify: "oxc",
    sourcemap: false,
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts", "scripts/**/*.test.ts"],
  },
});
