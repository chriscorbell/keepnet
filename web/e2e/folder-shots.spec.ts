import { test } from "@playwright/test";
import { SHOTS_DIR, shootFolderScreens } from "./folder-shots";
import { signedIn } from "./helpers";

test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`folder view screens, ${theme}`, async ({ page }, testInfo) => {
    await signedIn(page);
    await page.setViewportSize({ width: 1280, height: 800 });
    await shootFolderScreens(page, testInfo, theme, false);
  });
}
