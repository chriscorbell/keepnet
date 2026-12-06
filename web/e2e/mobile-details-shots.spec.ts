// Screenshots of the phone Details sheet in both themes. Skipped unless KEEPNET_SHOTS_DIR is set.
import { expect, test } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { patchPrefs } from "./folder-helpers";

const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";
test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to take screenshots");

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

for (const theme of ["dark", "light"] as const) {
  test(`sheet screenshots, ${theme}`, async ({ page }, testInfo) => {
    mkdirSync(SHOTS_DIR, { recursive: true });
    const shot = async (name: string) => {
      await page.waitForTimeout(600);
      await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-${name}.png`) });
    };
    await patchPrefs(page.request, { theme });
    const scratch = path.join(NODE_A_DIR, `e2e-mdetails-shot-${randomBytes(3).toString("hex")}`);
    mkdirSync(path.join(scratch, "sub"), { recursive: true });
    writeFileSync(path.join(scratch, "notes.txt"), "hello");
    writeFileSync(path.join(scratch, "sub", "a.txt"), "a");
    try {
      const photos = path.join(NODE_A_DIR, "photos");
      await page.goto(browseUrl("node-a", photos));
      await page.getByRole("button", { name: "Actions for harbor.png", exact: true }).tap();
      await page.getByTestId("action-details").tap();
      await expect(page.getByTestId("details-thumb")).toBeVisible();
      await shot("sheet-file");
      await page.getByRole("tab", { name: "Activity" }).tap();
      await shot("sheet-activity");
      await page.getByRole("button", { name: "Close details" }).tap();

      await page.goto(browseUrl("node-a", scratch));
      await page.getByRole("button", { name: "Actions for sub", exact: true }).tap();
      await page.getByTestId("action-details").tap();
      await expect(page.getByTestId("details-sheet")).toContainText("1 item");
      await shot("sheet-folder");
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });
}
