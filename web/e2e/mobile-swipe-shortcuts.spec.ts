// On a phone the keyboard shortcuts dialog is a full-width sheet from the bottom edge, and the
// account menu leaves its item out (a phone has no keyboard). Also takes screenshots of the sheet
// and of the viewer mid-swipe into `.dev/shots/`. Runs in `mobile-iphone` and `mobile-pixel`.
import { expect, test } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const SHOTS = path.resolve(fileURLToPath(new URL(".", import.meta.url)), "../../.dev/shots");

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("the shortcuts dialog is a full-width sheet that fits the screen, in both themes", async ({ page }, testInfo) => {
  mkdirSync(SHOTS, { recursive: true });
  for (const theme of ["dark", "light"] as const) {
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.getByTestId("file-list").or(page.getByTestId("file-grid"))).toBeVisible();
    await page.evaluate((t) => document.documentElement.setAttribute("data-theme", t), theme);
    // No keyboard to press ? on: the sheet opens through the same event the account menu uses.
    await page.evaluate(() => window.dispatchEvent(new Event("keepnet:shortcuts-help")));
    const sheet = page.getByRole("dialog", { name: "Keyboard shortcuts" });
    await expect(sheet).toBeVisible();
    await page.waitForTimeout(400); // the sheet rises into place
    const vp = page.viewportSize()!;
    const box = (await sheet.boundingBox())!;
    expect(Math.round(box.width)).toBe(vp.width);
    expect(box.y + box.height).toBeLessThanOrEqual(vp.height + 1);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    expect(overflow).toBeLessThanOrEqual(0);
    await expect(sheet.getByRole("heading", { name: "File actions" })).toBeAttached();
    await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-${theme}-shortcuts.png`) });
    await page.keyboard.press("Escape");
    await expect(sheet).toHaveCount(0);
  }
});

test("the account menu has no Keyboard shortcuts item on a phone", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await page.getByRole("button", { name: "Open menu" }).tap();
  await page.getByRole("button", { name: "Account menu" }).tap();
  await expect(page.getByRole("menuitem", { name: "Sign out", exact: true })).toBeVisible();
  await expect(page.getByRole("menuitem", { name: "Keyboard shortcuts" })).toHaveCount(0);
});
