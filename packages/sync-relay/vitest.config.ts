import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: "./wrangler.jsonc" },
      // Only for the test runner itself (vitest imports node:* modules); the
      // deployed Worker does not need Node.js compatibility.
      miniflare: { compatibilityFlags: ["nodejs_compat"] },
    }),
  ],
});
