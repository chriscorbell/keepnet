// The folder view's New menu, hidden-files switch, view options and Go to folder on a phone:
// everything with taps, in sheets with 44 px rows, and the page never scrolls sideways.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const HIDDEN_NOTE = path.join(NODE_A_DIR, ".hidden-note.txt");
const DOCS = path.join(NODE_A_DIR, "docs");
const created: string[] = [];

function newScratch(): string {
  const dir = path.join(NODE_A_DIR, `e2e-mfux-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

async function expectNoOverflow(page: Page): Promise<void> {
  const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth }));
  expect(widths.scroll, "document scrollWidth").toBeLessThanOrEqual(widths.client);
}

/** Every row of an open menu sheet is at least 44 px tall and inside the window. */
async function expectSheetRows(page: Page): Promise<void> {
  const sheet = page.locator(".entry-menu.is-sheet");
  await expect(sheet).toBeVisible();
  const vp = page.viewportSize()!;
  for (const item of await sheet.locator('[role^="menuitem"]').all()) {
    const box = (await item.boundingBox())!;
    // Sub-pixel layout can report 43.99.
    expect(box.height, await item.innerText()).toBeGreaterThanOrEqual(43.9);
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(vp.width);
  }
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("the New menu is a sheet with big rows, and New folder works with a tap", async ({ page }) => {
  const dir = newScratch();
  await openFolder(page, dir);
  await page.getByTestId("new-button-toolbar").tap();
  await expect(page.getByRole("menu", { name: "New" }).getByRole("menuitem")).toHaveText(["New folder", "New file", "Upload files…", "Upload folder…"]);
  await expectSheetRows(page);
  await expectNoOverflow(page);
  await page.getByTestId("new-folder").tap();
  await expect(page.getByRole("textbox", { name: /New name for/ })).toHaveValue("New folder");
  await expect(row(page, path.join(dir, "New folder"))).toBeVisible();
  await expectNoOverflow(page);
});

test("New file on a phone: a name sheet, then the editor opens full screen and saves", async ({ page }) => {
  const dir = newScratch();
  await openFolder(page, dir);
  await page.getByTestId("new-button-toolbar").tap();
  await page.getByTestId("new-file").tap();
  const dialog = page.getByRole("dialog", { name: "New file" });
  await expect(dialog.getByRole("textbox", { name: "Name" })).toHaveValue("Untitled.txt");
  await expectNoOverflow(page);
  await dialog.getByRole("button", { name: "Create" }).tap();

  const file = path.join(dir, "Untitled.txt");
  await expect(page.getByTestId("quicklook-name")).toHaveText("Untitled.txt");
  await expect(page.locator(".cm-content")).toBeFocused();
  await page.keyboard.type("typed on a phone");
  await page.getByRole("button", { name: "Save", exact: true }).tap();
  await expect(page.getByText("No changes")).toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("typed on a phone");
  await expectNoOverflow(page);
});

test("the hidden-files switch is in the view options sheet", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await expect(row(page, path.join(NODE_A_DIR, "docs"))).toBeVisible();
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);

  await page.getByTestId("view-options").tap();
  await expectSheetRows(page);
  await expect(page.getByRole("menuitemcheckbox", { name: "Show hidden files" })).toHaveAttribute("aria-checked", "false");
  await page.getByRole("menuitemcheckbox", { name: "Show hidden files" }).tap();
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  await expectNoOverflow(page);

  await page.getByTestId("view-options").tap();
  await expect(page.getByRole("menuitemcheckbox", { name: "Show hidden files" })).toHaveAttribute("aria-checked", "true");
  await page.getByRole("menuitemcheckbox", { name: "Show hidden files" }).tap();
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);
});

test("Go to folder from the view options: suggestions work with a tap", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await page.getByTestId("view-options").tap();
  await page.getByRole("menuitem", { name: "Go to folder…" }).tap();
  const dialog = page.getByRole("dialog", { name: "Go to folder" });
  const input = dialog.getByRole("combobox");
  await input.fill(`${NODE_A_DIR}/do`);
  const option = dialog.getByRole("option", { name: "docs" });
  await expect(option).toBeVisible();
  expect((await option.boundingBox())!.height).toBeGreaterThanOrEqual(44);
  await option.tap();
  await expect(input).toHaveValue(`${DOCS}/`);
  await expectNoOverflow(page);
  await dialog.getByRole("button", { name: "Go", exact: true }).tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
});

test("the folder menu has no right-click on a phone, so the start folder is in the view options", async ({ page }) => {
  await openFolder(page, DOCS);
  await page.getByTestId("view-options").tap();
  await page.getByRole("menuitem", { name: "Set as start folder" }).tap();
  await expect(page.getByText("node-a now opens at docs")).toBeVisible();
  await page.getByTestId("view-options").tap();
  await expect(page.getByRole("menuitem", { name: "Reset start folder" })).toBeVisible();
  await page.getByRole("menuitem", { name: "Reset start folder" }).tap();
  await expect(page.getByText("node-a opens at its default folder again")).toBeVisible();
});
