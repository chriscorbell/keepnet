import { test } from "@playwright/test";
import { SHOTS_DIR, shootViewerScreens } from "./viewer-shots";
import { resetPrefs, signedIn } from "./helpers";

test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`viewer screens, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    await signedIn(page);
    await page.setViewportSize({ width: 1280, height: 800 });
    try {
      await shootViewerScreens(page, testInfo, theme, false);
    } finally {
      await resetPrefs(page.request);
    }
  });
}
