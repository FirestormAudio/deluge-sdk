import { defineConfig, devices } from "@playwright/test";

// The command serves the page: the global setup starts one per fixture, so there is no web server here.
export default defineConfig({
  testDir: "./tests",
  testMatch: "*.spec.ts",
  globalSetup: "./tests/global-setup.ts",
  workers: 1,
  timeout: 30_000,
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
