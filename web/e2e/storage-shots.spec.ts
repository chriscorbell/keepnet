// Screenshots of the Storage page for a person to look at. Skipped unless KEEPNET_SHOTS_DIR is set
// (PNGs per project and theme; the phone projects run `mobile*` specs, so this one is desktop only).
import { test } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { patchPrefs } from "./folder-helpers";
import { resetPrefs, signedIn } from "./helpers";
import { RANDOM_BIN, row, waitForIndexed } from "./storage-helpers";

const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";
test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

for (const theme of ["dark", "light"] as const) {
  test(`storage screens, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    mkdirSync(SHOTS_DIR, { recursive: true });
    await signedIn(page);
    await waitForIndexed(page.request, "node-a", RANDOM_BIN);
    await patchPrefs(page.request, { theme });
    await page.setViewportSize({ width: 1280, height: 900 });
    const shot = async (name: string) => {
      await page.waitForTimeout(500);
      await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-storage-${name}.png`) });
    };
    try {
      await page.goto("/storage");
      await page.getByTestId("storage-row").first().waitFor();
      await shot("top");
      await page.getByTestId("storage-node-filter").selectOption("node-a");
      await row(page, RANDOM_BIN).waitFor();
      await row(page, RANDOM_BIN).locator(".st-open").click();
      await row(page, RANDOM_BIN).getByRole("button", { name: /Actions for/ }).click();
      await shot("menu");
      await page.keyboard.press("Escape");
      await row(page, RANDOM_BIN).locator(".st-open").dblclick();
      await page.getByTestId("quicklook").waitFor();
      await shot("viewer");
    } finally {
      await resetPrefs(page.request);
    }
  });
}

// Windows between the phone layout and a wide desktop (the sidebar takes 264 px from 768 px up):
// the rows must keep room for the name.
for (const theme of ["dark", "light"] as const) {
  test(`storage rows at middling widths, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    mkdirSync(SHOTS_DIR, { recursive: true });
    await signedIn(page);
    await waitForIndexed(page.request, "node-a", RANDOM_BIN);
    await patchPrefs(page.request, { theme });
    try {
      for (const width of [800, 900, 1024]) {
        await page.setViewportSize({ width, height: 800 });
        await page.goto("/storage");
        await page.getByTestId("storage-row").first().waitFor();
        await page.getByTestId("storage-largest-section").scrollIntoViewIfNeeded();
        await page.waitForTimeout(400);
        await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-storage-w${width}.png`) });
      }
    } finally {
      await resetPrefs(page.request);
    }
  });
}
