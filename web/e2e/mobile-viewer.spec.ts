// The pop-over viewer on a phone: a tap opens it full screen with the same top bar as on a desktop
// (close on the left, the file's name and place, "⋯" for Download, Details and the row's actions),
// the arrows step through the folder's files (folders are skipped), and Details is a sheet opened
// from the menu, never a pane. Runs in the `mobile-iphone` and `mobile-pixel` projects.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const created: string[] = [];
const MIN = 44;

function newScratch(): { dir: string; a: string; b: string; c: string } {
  const dir = path.join(NODE_A_DIR, `e2e-mviewer-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  for (const name of ["a-first.txt", "b-second.txt", "c-third.txt"]) writeFileSync(path.join(dir, name), `contents of ${name}\n`);
  mkdirSync(path.join(dir, "zz-folder"));
  return { dir, a: path.join(dir, "a-first.txt"), b: path.join(dir, "b-second.txt"), c: path.join(dir, "c-third.txt") };
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const viewer = (page: Page) => page.getByTestId("quicklook");
const quickName = (page: Page) => page.getByTestId("quicklook-name");

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByTestId("file-list")).toBeVisible();
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("a tap opens the viewer full screen, with the close button first and 44 px controls", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-size").tap();
  await expect(viewer(page)).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Quick look: a-first.txt" })).toHaveAttribute("aria-modal", "true");
  const vp = page.viewportSize()!;
  const box = (await viewer(page).boundingBox())!;
  expect(Math.round(box.width)).toBe(vp.width);
  expect(Math.round(box.height)).toBe(vp.height);

  // Close on the left, then the name, then the controls.
  const close = (await page.getByTestId("quicklook-close").boundingBox())!;
  const name = (await quickName(page).boundingBox())!;
  const menu = (await page.getByTestId("quicklook-menu").boundingBox())!;
  expect(close.x).toBeLessThan(name.x);
  expect(name.x).toBeLessThan(menu.x);

  const small = await viewer(page)
    .locator("button:visible, a[href]:visible")
    .evaluateAll((els, min) => {
      return els
        .map((el) => ({ label: el.getAttribute("aria-label") ?? el.textContent?.trim() ?? el.tagName, r: el.getBoundingClientRect(), inEditor: el.closest(".text-viewer") !== null }))
        .filter((e) => e.r.width > 0 && e.r.height > 0 && (e.r.width < min - 0.5 || e.r.height < min - 0.5))
        // The text viewer's own bars are checked by the preview spec.
        .filter((e) => !e.inEditor)
        .map((e) => `${e.label} ${Math.round(e.r.width)}x${Math.round(e.r.height)}`);
    }, MIN);
  expect(small, "controls under 44px").toEqual([]);
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);

  await page.getByTestId("quicklook-close").tap();
  await expect(viewer(page)).toHaveCount(0);
});

test("the arrows in the top bar step through the files and skip the folder", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-size").tap();
  await expect(quickName(page)).toHaveText("a-first.txt");
  await expect(page.getByTestId("quicklook-prev")).toBeDisabled();
  await page.getByTestId("quicklook-next").tap();
  await expect(quickName(page)).toHaveText("b-second.txt");
  await page.getByTestId("quicklook-next").tap();
  await expect(quickName(page)).toHaveText("c-third.txt");
  await expect(page.getByTestId("quicklook-next")).toBeDisabled();
  await page.getByTestId("quicklook-prev").tap();
  await expect(quickName(page)).toHaveText("b-second.txt");
  await page.getByTestId("quicklook-close").tap();
  await expect(row(page, s.b)).toHaveAttribute("aria-selected", "true");
});

test("the ⋯ menu has Download and Details; Details opens the sheet over the viewer", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  // No pane toggle on a phone.
  await expect(page.getByTestId("details-toggle")).toHaveCount(0);
  await row(page, s.b).locator(".cell-size").tap();
  await expect(quickName(page)).toHaveText("b-second.txt");
  await expect(page.getByTestId("viewer-details-toggle")).toHaveCount(0);
  await page.getByTestId("quicklook-menu").tap();
  const menu = page.getByRole("menu", { name: "Actions for b-second.txt" });
  await expect(menu).toBeVisible();
  const labels = (await menu.getByRole("menuitem").allTextContents()).map((t) => t.trim());
  expect(labels.slice(0, 2)).toEqual(["Download", "Details"]);
  await expect(menu.getByRole("menuitem", { name: "Quick look" })).toHaveCount(0);
  await page.getByTestId("action-details").tap();
  const sheet = page.getByTestId("details-sheet");
  await expect(sheet).toBeVisible();
  await expect(sheet).toContainText("b-second.txt");
});

test("a row's actions menu has Details too, and it opens the sheet", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await page.getByRole("button", { name: "Actions for b-second.txt", exact: true }).tap();
  const menu = page.getByRole("menu", { name: "Actions for b-second.txt" });
  await expect(menu.getByTestId("action-details")).toBeVisible();
  await menu.getByTestId("action-details").tap();
  await expect(page.getByTestId("details-sheet")).toBeVisible();
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
});

test("the editor in the viewer keeps the discard guard when closing", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-size").tap();
  const editor = page.locator(".cm-content");
  await expect(editor).toBeVisible();
  await editor.tap();
  await page.keyboard.type("typed ");
  await expect(page.getByText("Unsaved changes")).toBeVisible();
  await page.getByTestId("quicklook-close").tap();
  const dialog = page.getByRole("dialog", { name: "Discard unsaved changes?" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).tap();
  await expect(viewer(page)).toBeVisible();
  await page.getByTestId("quicklook-next").tap();
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Discard changes" }).tap();
  await expect(quickName(page)).toHaveText("b-second.txt");
});
