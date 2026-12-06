import { defineConfig, devices } from "@playwright/test";
import { fileURLToPath } from "node:url";

// End-to-end proofs against a real hub and two real agents on loopback.
// `scripts/dev.sh --e2e` builds nothing web-side: run `pnpm build` first
// (scripts/check.sh does).
const webDir = fileURLToPath(new URL(".", import.meta.url));

export const E2E_HUB_URL = "http://127.0.0.1:47440";

export default defineConfig({
  testDir: "./e2e",
  timeout: 60_000,
  expect: { timeout: 15_000 },
  fullyParallel: false,
  workers: 1,
  reporter: [["list"]],
  use: {
    baseURL: E2E_HUB_URL,
    trace: "retain-on-failure",
  },
  webServer: {
    command: "bash ../scripts/dev.sh --e2e",
    cwd: webDir,
    url: `${E2E_HUB_URL}/api/v1/session`,
    timeout: 240_000,
    reuseExistingServer: false,
    stdout: "ignore",
    stderr: "pipe",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
});
