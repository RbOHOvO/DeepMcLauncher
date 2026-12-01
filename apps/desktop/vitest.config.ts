//! Run desktop unit tests with browser APIs and the application's source alias.
import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

export default defineConfig({
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  test: { environment: "jsdom", include: ["src/__tests__/**/*.test.{ts,tsx}"] },
});
