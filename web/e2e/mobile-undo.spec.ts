// The undo toast on a phone, against the real hub and agents: trash a file with taps, the toast
// shows inside the screen with a full-size Undo button that doesn't cover the transfer pill, the
// page doesn't scroll sideways, and a tap on Undo puts the file back.
//
// Set KEEPNET_SHOTS=<dir> to also write screenshots of the toast there (dark and light).
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { CSRF, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const created: string[] = [];

function scratchName(prefix: string): string {
  return `${prefix}-${randomBytes(4).toString("hex")}`;
}

function newScratch(): string {
  const dir = path.join(NODE_A_DIR, scratchName("e2e-mundo"));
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

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);

async function trashByTap(page: Page, scratch: string, name: string): Promise<void> {
  await page.goto(browseUrl("node-a", scratch));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(scratch));
  await page.getByRole("button", { name: `Actions for ${name}`, exact: true }).tap();
  await page.getByRole("menu", { name: `Actions for ${name}` }).getByRole("menuitem", { name: "Move to trash", exact: true }).tap();
  await expect(rowFor(page, path.join(scratch, name))).toHaveCount(0);
}

test("the undo toast fits the screen, has a full-size button, and a tap puts the file back", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("tapped-with-a-rather-long-file-name")}.txt`;
  const file = path.join(scratch, name);
  writeFileSync(file, "back soon\n");

  await trashByTap(page, scratch, name);
  expect(existsSync(file)).toBe(false);
  const note = page.getByTestId("notices").locator(".notice").filter({ hasText: "to the trash" });
  await expect(note).toBeVisible();

  const view = page.viewportSize()!;
  const box = (await note.boundingBox())!;
  expect(box.x).toBeGreaterThanOrEqual(0);
  expect(box.x + box.width).toBeLessThanOrEqual(view.width);
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.y + box.height).toBeLessThanOrEqual(view.height);
  const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth }));
  expect(widths.scroll).toBeLessThanOrEqual(widths.client);

  const undo = note.getByRole("button", { name: "Undo", exact: true });
  const undoBox = (await undo.boundingBox())!;
  expect(undoBox.width).toBeGreaterThanOrEqual(43.5);
  expect(undoBox.height).toBeGreaterThanOrEqual(43.5);
  const dismiss = (await note.getByRole("button", { name: "Dismiss" }).boundingBox())!;
  expect(dismiss.width).toBeGreaterThanOrEqual(43.5);
  // The buttons sit inside the toast and don't overlap each other.
  expect(undoBox.x + undoBox.width).toBeLessThanOrEqual(dismiss.x + 0.5);

  // It stays clear of the transfer pill and the selection bar, wherever they are.
  for (const other of [".transfers", ".selection-bar"]) {
    const el = page.locator(other).first();
    if (await el.isVisible()) {
      const b = (await el.boundingBox())!;
      const overlaps = box.x < b.x + b.width && box.x + box.width > b.x && box.y < b.y + b.height && box.y + box.height > b.y;
      expect(overlaps, `${other} overlap`).toBe(false);
    }
  }

  const shots = process.env.KEEPNET_SHOTS;
  if (shots) {
    mkdirSync(shots, { recursive: true });
    await page.waitForTimeout(400);
    await page.screenshot({ path: path.join(shots, `undo-phone-dark.png`) });
  }

  await undo.tap();
  await expect(page.getByRole("status").filter({ hasText: "Restored" })).toBeVisible();
  await expect(rowFor(page, file)).toBeVisible();
  expect(existsSync(file)).toBe(true);
});

test("the toast in the light theme", async ({ page }) => {
  test.skip(!process.env.KEEPNET_SHOTS, "only for screenshots");
  const res = await page.request.patch("/api/v1/prefs", { headers: CSRF, data: { theme: "light" } });
  expect(res.status()).toBe(200);
  const scratch = newScratch();
  const name = "light-theme.txt";
  writeFileSync(path.join(scratch, name), "x\n");
  await trashByTap(page, scratch, name);
  await expect(page.getByRole("status").filter({ hasText: "to the trash" })).toBeVisible();
  const shots = process.env.KEEPNET_SHOTS!;
  mkdirSync(shots, { recursive: true });
  await page.waitForTimeout(400);
  await page.screenshot({ path: path.join(shots, "undo-phone-light.png") });
});
