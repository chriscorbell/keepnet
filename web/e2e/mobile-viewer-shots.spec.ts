import { test } from "@playwright/test";
import { SHOTS_DIR, shootViewerScreens } from "./viewer-shots";
import { resetPrefs, signedIn } from "./helpers";

test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`viewer screens on a phone, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    await signedIn(page);
    try {
      await shootViewerScreens(page, testInfo, theme, true);
    } finally {
      await resetPrefs(page.request);
    }
  });
}
