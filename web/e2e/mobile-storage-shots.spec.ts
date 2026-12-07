import { test } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { patchPrefs } from "./folder-helpers";
import { resetPrefs, signedIn } from "./helpers";
import { RANDOM_BIN, row, waitForIndexed } from "./storage-helpers";

const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";
test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`storage screens on a phone, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    mkdirSync(SHOTS_DIR, { recursive: true });
    await signedIn(page);
    await waitForIndexed(page.request, "node-a", RANDOM_BIN);
    await patchPrefs(page.request, { theme });
    const shot = async (name: string, full = false) => {
      await page.waitForTimeout(500);
      await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-storage-${name}.png`), fullPage: full });
    };
    try {
      await page.goto("/storage");
      await page.getByTestId("storage-row").first().waitFor();
      await shot("top");
      await page.getByTestId("storage-largest").scrollIntoViewIfNeeded();
      await shot("list");
      await page.getByTestId("storage-node-filter").selectOption("node-a");
      await row(page, RANDOM_BIN).getByRole("button", { name: /Actions for/ }).tap();
      await shot("menu");
    } finally {
      await resetPrefs(page.request);
    }
  });
}
