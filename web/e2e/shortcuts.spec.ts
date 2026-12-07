// The keyboard shortcuts dialog: ? or Ctrl+/ opens it from anywhere that isn't a text field, it
// lists every group, Escape closes it, and the account menu has an item that opens it too.
import { expect, test, type Page } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const SHOTS = path.resolve(fileURLToPath(new URL(".", import.meta.url)), "../../.dev/shots");
const dialog = (page: Page) => page.getByTestId("shortcuts-dialog");

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("? opens the dialog with every group, and Escape closes it", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(page.getByTestId("file-list")).toBeVisible();
  await page.getByTestId("file-list").click({ position: { x: 4, y: 4 } });
  await page.keyboard.press("?");
  await expect(dialog(page)).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible();
  for (const title of ["Navigation", "Selection", "File actions", "Viewer", "Search"]) {
    await expect(dialog(page).getByRole("heading", { name: title })).toBeVisible();
  }
  // Rows come from the table the handlers use: spot-check a few, with their keys as chips.
  const star = dialog(page).locator('[data-shortcut="star"]');
  await expect(star).toContainText("Star or unstar");
  await expect(star.locator("kbd")).toHaveText(["S"]);
  const rename = dialog(page).locator('[data-shortcut="rename"] kbd');
  await expect(rename).toHaveText(["F2"]);
  const copy = dialog(page).locator('[data-shortcut="copy"] kbd');
  await expect(copy).toHaveText(["Ctrl", "C"]);
  await expect(dialog(page).locator('[data-shortcut="search"] kbd')).toHaveText(["Ctrl", "K"]);

  await page.keyboard.press("Escape");
  await expect(dialog(page)).toHaveCount(0);
});

test("Ctrl+/ opens it too, but a ? typed into a field stays a ?", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(page.getByTestId("file-list")).toBeVisible();
  const field = page.getByTestId("header-search-input");
  await field.click();
  await page.keyboard.type("what?");
  await expect(field).toHaveValue("what?");
  await expect(dialog(page)).toHaveCount(0);
  await page.keyboard.press("Control+/");
  await expect(dialog(page)).toHaveCount(0);

  await page.keyboard.press("Escape");
  await page.getByTestId("file-list").click({ position: { x: 4, y: 4 } });
  await page.keyboard.press("Control+/");
  await expect(dialog(page)).toBeVisible();
});

test("it opens over the viewer, which keeps its own keys listed", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(page.getByTestId("file-list")).toBeVisible();
  await page.getByTestId("file-row").filter({ hasNot: page.locator('[data-kind="dir"]') }).first().click();
  await page.keyboard.press("Space");
  const viewer = page.getByTestId("quicklook");
  if (await viewer.isVisible()) {
    await page.keyboard.press("?");
    await expect(dialog(page)).toBeVisible();
    await expect(dialog(page).locator('[data-shortcut="viewerNext"]')).toContainText("Next file");
    await page.keyboard.press("Escape");
    await expect(dialog(page)).toHaveCount(0);
    await expect(viewer).toBeVisible();
  }
});

test("the account menu has a Keyboard shortcuts item", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(page.getByTestId("file-list")).toBeVisible();
  await page.getByRole("button", { name: "Account menu" }).click();
  await page.getByRole("menuitem", { name: "Keyboard shortcuts" }).click();
  await expect(dialog(page)).toBeVisible();
  await page.getByRole("dialog", { name: "Keyboard shortcuts" }).press("Escape");
  await expect(dialog(page)).toHaveCount(0);
});

test("screenshots of the dialog in both themes", async ({ page }) => {
  mkdirSync(SHOTS, { recursive: true });
  for (const theme of ["dark", "light"] as const) {
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.getByTestId("file-list")).toBeVisible();
    await page.evaluate((t) => document.documentElement.setAttribute("data-theme", t), theme);
    await page.getByRole("button", { name: "Account menu" }).click();
    await page.getByRole("menuitem", { name: "Keyboard shortcuts" }).click();
    await expect(dialog(page)).toBeVisible();
    await page.waitForTimeout(400); // the dialog fades in
    await page.screenshot({ path: path.join(SHOTS, `shortcuts-${theme}.png`) });
  }
});
