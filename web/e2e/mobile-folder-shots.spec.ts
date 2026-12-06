import { test } from "@playwright/test";
import { SHOTS_DIR, shootFolderScreens } from "./folder-shots";
import { signedIn } from "./helpers";

test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`folder view screens on a phone, ${theme}`, async ({ page }, testInfo) => {
    await signedIn(page);
    await shootFolderScreens(page, testInfo, theme, true);
  });
}
