import { defineConfig, devices } from "@playwright/test";
import base, { E2E_HUB_URL } from "./playwright.config";

// An experiment, not part of `pnpm e2e`: runs the converted-media tests in Playwright's WebKit
// (the Linux GTK port, not Safari). It needs `playwright install webkit` and the system
// libraries `playwright install-deps webkit` lists. Run with:
//   KEEPNET_E2E_PORT=47810 pnpm exec playwright test -c playwright.webkit.config.ts
//
// With KEEPNET_E2E_EXTERNAL=1 it starts no hub of its own and talks to one that is already
// running on KEEPNET_E2E_PORT (default 47810), seeded the way `scripts/dev.sh --e2e` seeds it.
// That lets the browser run elsewhere, such as Playwright's Docker image with host networking
// (the web dir mounted, `--network host`), while the hub runs on the host:
//   KEEPNET_E2E_EXTERNAL=1 KEEPNET_E2E_PORT=47810 pnpm exec playwright test -c playwright.webkit.config.ts
const external = process.env.KEEPNET_E2E_EXTERNAL === "1";
const externalUrl = `http://127.0.0.1:${Number(process.env.KEEPNET_E2E_PORT || 47810)}`;

export default defineConfig({
  ...base,
  grep: /through hls\.js|browser's own HLS|seeking before play/,
  ...(external ? { webServer: undefined } : {}),
  use: { ...base.use, baseURL: external ? externalUrl : E2E_HUB_URL },
  projects: [{ name: "webkit", use: { ...devices["Desktop Safari"] } }],
});
