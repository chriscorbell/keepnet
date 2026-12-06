import { defineConfig, devices } from "@playwright/test";
import { fileURLToPath } from "node:url";

// Performance measurements against the production build served by a real hub and agents on
// loopback (scripts/bench-web.sh runs them). Kept apart from the end-to-end suite: nothing in
// `web/e2e/` is picked up here and `pnpm e2e` never runs these.
//
// KEEPNET_E2E_PORT moves the hub (default 47440); KEEPNET_PERF_REUSE=1 uses a hub that is
// already running on that port instead of starting one.
const webDir = fileURLToPath(new URL(".", import.meta.url));

export const E2E_PORT = Number(process.env.KEEPNET_E2E_PORT || 47440);
export const E2E_HUB_URL = `http://127.0.0.1:${E2E_PORT}`;

export default defineConfig({
  testDir: "./e2e-perf",
  outputDir: "./test-results/perf",
  timeout: 300_000,
  expect: { timeout: 30_000 },
  fullyParallel: false,
  workers: 1,
  reporter: [["list"]],
  use: { baseURL: E2E_HUB_URL },
  webServer: {
    command: `bash ../scripts/dev.sh --e2e --port ${E2E_PORT}`,
    cwd: webDir,
    url: `${E2E_HUB_URL}/api/v1/session`,
    timeout: 600_000,
    reuseExistingServer: process.env.KEEPNET_PERF_REUSE === "1",
    stdout: "ignore",
    stderr: "pipe",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
