// The Details pane beside the folder view, against the real hub and agents: the toolbar toggle
// (kept in the owner's prefs on the hub, so it survives a reload), what the pane says about a
// file, a folder, several items and the folder itself, and its Activity tab.
//
// Every test works in its own scratch folder (e2e-details-<random>) under node-a's fixtures and
// removes it afterwards. Prefs are hub state shared by every spec, so they are reset around each test.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { chmodSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { userInfo } from "node:os";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const created: string[] = [];

function newScratch(): string {
  const dir = path.join(NODE_A_DIR, `e2e-details-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

/** note.txt (11 bytes, rw-r-----), data.bin (2 KiB), a folder of three files, and before.txt. */
function fill(scratch: string): { note: string; bin: string; sub: string; before: string } {
  const note = path.join(scratch, "note.txt");
  const bin = path.join(scratch, "data.bin");
  const sub = path.join(scratch, "sub");
  const before = path.join(scratch, "before.txt");
  writeFileSync(note, "hello world");
  chmodSync(note, 0o640);
  writeFileSync(bin, Buffer.alloc(2048, 1));
  mkdirSync(sub);
  for (const n of ["a.txt", "b.txt", "c.txt"]) writeFileSync(path.join(sub, n), n);
  writeFileSync(before, "rename me\n");
  return { note, bin, sub, before };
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
const pane = (page: Page) => page.getByTestId("details-pane");
const rowValue = (page: Page, label: string) =>
  pane(page).locator('[data-testid="details-row"]', { has: page.locator("dt", { hasText: new RegExp(`^${label}$`) }) }).locator("dd");

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
  await expect(page.locator('[data-testid="file-row"]').first()).toBeVisible();
}

async function select(page: Page, p: string, add = false): Promise<void> {
  const row = rowFor(page, p);
  await expect(row).toBeVisible();
  await row.locator(".cell-size").click({ modifiers: add ? ["Control"] : [] });
  await expect(row).toHaveAttribute("aria-selected", "true");
}

test("the toolbar toggle opens and closes the pane, and the choice survives a reload", async ({ page }) => {
  const scratch = newScratch();
  fill(scratch);
  await openFolder(page, scratch);
  const toggle = page.getByTestId("details-toggle");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect(pane(page)).toHaveCount(0);

  await toggle.click();
  await expect(pane(page)).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  await expect.poll(async () => ((await (await page.request.get("/api/v1/prefs")).json()) as { prefs: { details_open: boolean } }).prefs.details_open).toBe(true);

  await page.reload();
  await expect(pane(page)).toBeVisible();
  await expect(page.getByTestId("details-toggle")).toHaveAttribute("aria-pressed", "true");

  await pane(page).getByTestId("details-close").click();
  await expect(pane(page)).toHaveCount(0);
  await page.reload();
  await expect(page.getByTestId("details-toggle")).toHaveAttribute("aria-pressed", "false");
  await expect(pane(page)).toHaveCount(0);
});

test("a file: type, size, location, dates, owner and permissions", async ({ page }) => {
  const scratch = newScratch();
  const { note } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, note);

  await expect(pane(page).getByTestId("details-name")).toHaveText("note.txt");
  await expect(rowValue(page, "Type")).toHaveText("TXT document");
  await expect(rowValue(page, "Size")).toHaveText("11 B (11 bytes)");
  await expect(rowValue(page, "Owner")).toContainText(userInfo().username);
  await expect(rowValue(page, "Permissions")).toContainText("rw-r-----");
  await expect(rowValue(page, "Permissions")).toContainText("(640)");
  await expect(rowValue(page, "Modified")).not.toBeEmpty();
  await expect(rowValue(page, "Items")).toHaveCount(0);

  const location = rowValue(page, "Location").getByRole("link");
  await expect(location).toContainText("node-a");
  await expect(location).toContainText(scratch);
});

test("the location link opens the folder the item is in", async ({ page }) => {
  const scratch = newScratch();
  const { sub } = fill(scratch);
  // Inside `sub` nothing is selected, so the pane describes `sub` itself; its location is the scratch folder.
  await openFolder(page, sub);
  await page.getByTestId("details-toggle").click();
  await expect(pane(page).getByTestId("details-name")).toHaveText("sub");
  await rowValue(page, "Location").getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`${path.basename(scratch)}$`));
  await expect(rowFor(page, sub)).toBeVisible();
});

test("a folder: its item count and no size", async ({ page }) => {
  const scratch = newScratch();
  const { sub } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, sub);

  await expect(pane(page).getByTestId("details-name")).toHaveText("sub");
  await expect(rowValue(page, "Type")).toHaveText("Folder");
  await expect(rowValue(page, "Items")).toHaveText("3 items");
  await expect(rowValue(page, "Size")).toHaveCount(0);
});

test("several items: how many, what kind and the files' total size", async ({ page }) => {
  const scratch = newScratch();
  const { note, bin, sub } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, note);
  await select(page, bin, true);
  await expect(pane(page).getByTestId("details-name")).toHaveText("2 items selected");
  await expect(rowValue(page, "Contains")).toHaveText("2 files");
  await expect(rowValue(page, "Total size")).toHaveText("2 KB (2,059 bytes)");

  await select(page, sub, true);
  await expect(pane(page).getByTestId("details-name")).toHaveText("3 items selected");
  await expect(rowValue(page, "Contains")).toHaveText("2 files, 1 folder");
  await expect(pane(page)).toContainText("Folders aren’t counted");
  await expect(pane(page).getByRole("tab")).toHaveCount(0);
});

test("nothing selected: the folder on screen", async ({ page }) => {
  const scratch = newScratch();
  fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await expect(pane(page).getByTestId("details-name")).toHaveText(path.basename(scratch));
  await expect(rowValue(page, "Type")).toHaveText("Folder");
  await expect(rowValue(page, "Items")).toHaveText("4 items");
});

test("the pane follows the selection with the arrow keys and keeps its tab", async ({ page }) => {
  const scratch = newScratch();
  const { bin, note } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, bin);
  await expect(pane(page).getByTestId("details-name")).toHaveText("data.bin");
  await page.keyboard.press("ArrowDown");
  await expect(rowFor(page, note)).toHaveAttribute("aria-selected", "true");
  await expect(pane(page).getByTestId("details-name")).toHaveText("note.txt");
});

test("Activity shows a rename made in the test, newest first", async ({ page }) => {
  const scratch = newScratch();
  const { before } = fill(scratch);
  const after = path.join(scratch, "after.txt");
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, before);
  await pane(page).getByRole("tab", { name: "Activity" }).click();
  await expect(pane(page).getByTestId("details-activity-empty")).toBeVisible();

  // Clicking the selected row hands the keyboard back to the list.
  await rowFor(page, before).locator(".cell-size").click();
  await page.keyboard.press("F2");
  const input = page.getByRole("textbox", { name: "New name for before.txt" });
  await input.fill("after.txt");
  await page.keyboard.press("Enter");
  await expect(rowFor(page, after)).toBeVisible();

  // The renamed file is still selected; its path is new, and the rename is the newest thing recorded about it.
  await expect(pane(page).getByTestId("details-name")).toHaveText("after.txt");
  const first = pane(page).getByTestId("details-activity-row").first();
  await expect(first).toContainText("Renamed");
  await expect(first).toContainText("You");

  // Rename again: two rows, the newest on top.
  await rowFor(page, after).locator(".cell-size").click();
  await page.keyboard.press("F2");
  await page.getByRole("textbox", { name: "New name for after.txt" }).fill("third.txt");
  await page.keyboard.press("Enter");
  await expect(pane(page).getByTestId("details-name")).toHaveText("third.txt");
  await expect(pane(page).getByTestId("details-activity-row").first()).toContainText("Renamed");
});

test("the folder's Activity tab lists what happened inside it", async ({ page }) => {
  const scratch = newScratch();
  const { before } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, before);
  await page.keyboard.press("F2");
  await page.getByRole("textbox", { name: "New name for before.txt" }).fill("after.txt");
  await page.keyboard.press("Enter");
  await expect(rowFor(page, path.join(scratch, "after.txt"))).toBeVisible();

  // Click empty space: nothing selected, so the pane is about the folder.
  await page.keyboard.press("Escape");
  await page.locator('[data-testid="file-row"] .cell-size').first().click({ modifiers: ["Control"] });
  await page.keyboard.press("Escape");
  await pane(page).getByRole("tab", { name: "Activity" }).click();
  await expect(pane(page).getByTestId("details-activity-list")).toContainText("Renamed");
});

test("tabs move with the arrow keys", async ({ page }) => {
  const scratch = newScratch();
  const { note } = fill(scratch);
  await openFolder(page, scratch);
  await page.getByTestId("details-toggle").click();
  await select(page, note);
  const details = pane(page).getByRole("tab", { name: "Details" });
  const activity = pane(page).getByRole("tab", { name: "Activity" });
  await details.focus();
  await page.keyboard.press("ArrowRight");
  await expect(activity).toHaveAttribute("aria-selected", "true");
  await expect(activity).toBeFocused();
  await page.keyboard.press("ArrowLeft");
  await expect(details).toHaveAttribute("aria-selected", "true");
});
