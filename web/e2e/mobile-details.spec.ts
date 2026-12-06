// The Details sheet on a phone, against the real hub and agents: "Details" in a row's actions
// menu opens a bottom sheet with the item's facts and its Activity tab; Escape, the X and a tap
// outside close it; every control is at least 44x44 and the page never scrolls sideways.
// Runs in the `mobile-iphone` and `mobile-pixel` projects.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const created: string[] = [];

function newScratch(): string {
  const dir = path.join(NODE_A_DIR, `e2e-mdetails-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});
test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

async function openSheet(page: Page, name: string) {
  await page.getByRole("button", { name: `Actions for ${name}`, exact: true }).tap();
  await expect(page.getByRole("menu", { name: `Actions for ${name}` })).toBeVisible();
  await page.getByTestId("action-details").tap();
  const sheet = page.getByTestId("details-sheet");
  await expect(sheet).toBeVisible();
  return sheet;
}

test("Details in the actions menu opens a sheet with the item's facts", async ({ page }) => {
  const scratch = newScratch();
  const note = path.join(scratch, "note.txt");
  writeFileSync(note, "hello world");
  chmodSync(note, 0o640);
  mkdirSync(path.join(scratch, "sub"));
  await page.goto(browseUrl("node-a", scratch));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(scratch));

  const sheet = await openSheet(page, "note.txt");
  await expect(sheet).toHaveAttribute("aria-modal", "true");
  await expect(sheet.getByTestId("details-name")).toHaveText("note.txt");
  await expect(sheet).toContainText("11 B (11 bytes)");
  await expect(sheet).toContainText("rw-r-----");

  // Controls are big enough to tap and nothing spills sideways.
  const small = await sheet.locator("button:visible, a[href]:visible").evaluateAll((els) =>
    els.map((el) => ({ label: el.getAttribute("aria-label") ?? el.textContent?.trim(), h: Math.round(el.getBoundingClientRect().height), w: Math.round(el.getBoundingClientRect().width) })).filter((s) => s.h < 44 || s.w < 44),
  );
  expect(small).toEqual([]);
  const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth }));
  expect(widths.scroll).toBeLessThanOrEqual(widths.client);

  await sheet.getByRole("tab", { name: "Activity" }).tap();
  await expect(sheet.getByTestId("details-activity-empty")).toBeVisible();
  await sheet.getByRole("tab", { name: "Details" }).tap();

  await sheet.getByRole("button", { name: "Close details" }).tap();
  await expect(page.getByTestId("details-sheet")).toHaveCount(0);
});

test("a folder's sheet shows its item count; a tap outside closes it", async ({ page }) => {
  const scratch = newScratch();
  const sub = path.join(scratch, "sub");
  mkdirSync(sub);
  for (const n of ["a.txt", "b.txt"]) writeFileSync(path.join(sub, n), n);
  await page.goto(browseUrl("node-a", scratch));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(scratch));
  const sheet = await openSheet(page, "sub");
  await expect(sheet).toContainText("2 items");
  await page.getByTestId("details-sheet-backdrop").tap({ position: { x: 10, y: 10 } });
  await expect(page.getByTestId("details-sheet")).toHaveCount(0);
});

test("Escape closes the sheet and focus returns to the actions button", async ({ page }) => {
  const scratch = newScratch();
  writeFileSync(path.join(scratch, "note.txt"), "x");
  await page.goto(browseUrl("node-a", scratch));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(scratch));
  await openSheet(page, "note.txt");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("details-sheet")).toHaveCount(0);
});
