// Screenshots of the Details pane for a person to look at: a file with a thumbnail, a video, a
// folder, several items, the folder itself, and the Activity tab, in both themes. Skipped unless
// KEEPNET_SHOTS_DIR is set (PNGs land there, one per screen and theme).
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { patchPrefs } from "./folder-helpers";

const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";
test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to take screenshots");

const PHOTOS = path.join(NODE_A_DIR, "photos");
const MEDIA = path.join(NODE_A_DIR, "media");

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"], [data-testid="file-tile"][data-path="${p}"]`);

for (const theme of ["dark", "light"] as const) {
  test(`pane screenshots, ${theme}`, async ({ page }, testInfo) => {
    mkdirSync(SHOTS_DIR, { recursive: true });
    const shot = async (name: string) => {
      await page.waitForTimeout(600);
      await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-${name}.png`) });
    };
    const select = async (p: string, add = false) => {
      const row = rowFor(page, p).first();
      await expect(row).toBeVisible();
      await row.click({ modifiers: add ? ["Control"] : [] });
    };
    await patchPrefs(page.request, { theme, details_open: true });
    const scratch = path.join(NODE_A_DIR, `e2e-details-shot-${randomBytes(3).toString("hex")}`);
    mkdirSync(path.join(scratch, "sub"), { recursive: true });
    writeFileSync(path.join(scratch, "notes.txt"), "hello");
    writeFileSync(path.join(scratch, "sub", "a.txt"), "a");
    try {
      await page.goto(browseUrl("node-a", PHOTOS));
      await expect(page.getByTestId("details-pane")).toBeVisible();
      await shot("folder-itself");
      await select(path.join(PHOTOS, "harbor.png"));
      await expect(page.getByTestId("details-name")).toHaveText("harbor.png");
      await expect(page.getByTestId("details-thumb")).toBeVisible();
      await shot("file");
      await select(path.join(PHOTOS, "lantern.png"), true);
      await expect(page.getByTestId("details-name")).toHaveText("2 items selected");
      await shot("several");

      await page.goto(browseUrl("node-a", MEDIA));
      await select(path.join(MEDIA, "test-video.mp4"));
      await expect(page.getByTestId("details-pane").getByText("Duration")).toBeVisible();
      await shot("video");

      await page.goto(browseUrl("node-a", scratch));
      await select(path.join(scratch, "sub"));
      await expect(page.getByTestId("details-pane").getByText("1 item", { exact: true })).toBeVisible();
      await shot("folder");

      await select(path.join(scratch, "notes.txt"));
      await page.keyboard.press("F2");
      await page.getByRole("textbox", { name: /New name for/ }).fill("renamed notes.txt");
      await page.keyboard.press("Enter");
      await page.getByTestId("details-pane").getByRole("tab", { name: "Activity" }).click();
      await expect(page.getByTestId("details-activity-row").first()).toBeVisible();
      await shot("activity");
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
  });
}
