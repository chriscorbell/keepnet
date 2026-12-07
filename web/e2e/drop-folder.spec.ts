// Files dragged in from the desktop can be dropped right onto a folder: a row, a tile, the sidebar's
// machines, places and starred folders. The target lights up and says "Upload to <folder>", the
// page-wide "drop to upload" card steps aside, and the files land in that folder rather than in the
// one on screen. The drag is synthesized in the page with a DataTransfer that holds real File objects.
import { expect, test, type Locator, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { FILES, NODE_A_DIR, browseUrl, pinFolder, resetPrefs, signedIn, unpin } from "./helpers";

const SHOTS = path.resolve(fileURLToPath(new URL(".", import.meta.url)), "../../.dev/shots");
const created: string[] = [];
const pins: number[] = [];

function newScratch(): { dir: string; target: string; other: string } {
  const dir = path.join(NODE_A_DIR, `e2e-drop-${randomBytes(4).toString("hex")}`);
  const target = path.join(dir, "target-folder");
  mkdirSync(target, { recursive: true });
  created.push(dir);
  writeFileSync(path.join(dir, "already-here.txt"), "here\n");
  return { dir, target, other: path.join(dir, "elsewhere") };
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const overlay = (page: Page) => page.getByTestId("drop-overlay");
const chip = (page: Page) => page.getByTestId("drop-chip");

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByTestId("file-list")).toBeVisible();
}

/** Starts a desktop drag of one file over `target`: dragenter and dragover, holding the DataTransfer for the drop. */
async function dragOver(target: Locator, name: string, text: string): Promise<void> {
  await target.evaluate(
    (el, f) => {
      const dt = new DataTransfer();
      dt.items.add(new File([f.text], f.name, { type: "text/plain" }));
      (window as unknown as { __dropDt: DataTransfer }).__dropDt = dt;
      const r = el.getBoundingClientRect();
      const at = { clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 };
      for (const type of ["dragenter", "dragover"]) el.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt, ...at }));
    },
    { name, text },
  );
}

async function dropOn(target: Locator): Promise<void> {
  await target.evaluate((el) => {
    const dt = (window as unknown as { __dropDt: DataTransfer }).__dropDt;
    const r = el.getBoundingClientRect();
    el.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: dt, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 }));
  });
}

async function leave(target: Locator): Promise<void> {
  await target.evaluate((el) => {
    const dt = (window as unknown as { __dropDt: DataTransfer }).__dropDt;
    el.dispatchEvent(new DragEvent("dragleave", { bubbles: true, cancelable: true, dataTransfer: dt, relatedTarget: document.body }));
  });
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const id of pins.splice(0)) await unpin(page.request, id);
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("dropping on a folder row uploads into that folder, not the one on screen", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  const target = row(page, s.target);
  const plain = row(page, path.join(s.dir, "already-here.txt"));

  // Over a file row (not a folder) the page-wide card shows, as before.
  await dragOver(plain, "dropped.txt", "from the desktop\n");
  await expect(overlay(page)).toBeVisible();
  await leave(plain);

  // Over a folder: it lights up with the chip, and the full-page card steps aside.
  await dragOver(target, "dropped.txt", "from the desktop\n");
  await expect(target).toHaveClass(/is-drop-valid/);
  await expect(chip(page)).toHaveText("Upload to target-folder");
  await expect(overlay(page)).toHaveCount(0);
  mkdirSync(SHOTS, { recursive: true });
  await page.waitForTimeout(300);
  await page.screenshot({ path: path.join(SHOTS, "drop-folder-row.png") });

  await dropOn(target);
  const landed = path.join(s.target, "dropped.txt");
  await expect.poll(() => existsSync(landed)).toBe(true);
  expect(readFileSync(landed, "utf8")).toBe("from the desktop\n");
  expect(existsSync(path.join(s.dir, "dropped.txt"))).toBe(false);
  await expect(target).not.toHaveClass(/is-drop/);
  await expect(chip(page)).toHaveCount(0);
  await expect(overlay(page)).toHaveCount(0);
});

test("a folder tile in the grid takes the drop too", async ({ page }) => {
  const s = newScratch();
  await page.goto(browseUrl("node-a", s.dir));
  await page.getByRole("button", { name: "Grid view" }).click();
  const tile = page.locator(`[data-testid="file-tile"][data-path="${s.target}"]`);
  await expect(tile).toBeVisible();
  await dragOver(tile, "tile.txt", "tile\n");
  await expect(tile).toHaveClass(/is-drop-valid/);
  await dropOn(tile);
  await expect.poll(() => existsSync(path.join(s.target, "tile.txt"))).toBe(true);
});

test("the breadcrumb of a parent folder takes the drop", async ({ page }) => {
  const s = newScratch();
  await page.goto(browseUrl("node-a", s.target));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("target-folder");
  const parent = page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: path.basename(s.dir) });
  await dragOver(parent, "up.txt", "up\n");
  await expect(parent).toHaveClass(/is-drop-valid/);
  await expect(chip(page)).toHaveText(`Upload to ${path.basename(s.dir)}`);
  await dropOn(parent);
  await expect.poll(() => existsSync(path.join(s.dir, "up.txt"))).toBe(true);
});

test("the sidebar takes drops on every page, Home included: starred folder, machine and place", async ({ page }) => {
  const s = newScratch();
  pins.push(await pinFolder(page.request, "node-a", s.target));
  await page.goto("/");
  await expect(page.getByTestId("sidebar-starred")).toBeVisible();

  const starred = page.getByTestId("starred-item").filter({ hasText: "target-folder" });
  await dragOver(starred, "from-home.txt", "home\n");
  await expect(starred).toHaveClass(/is-drop-valid/);
  await expect(chip(page)).toHaveText("Upload to target-folder");
  await page.waitForTimeout(300);
  await page.screenshot({ path: path.join(SHOTS, "drop-folder-sidebar.png") });
  await dropOn(starred);
  await expect.poll(() => existsSync(path.join(s.target, "from-home.txt"))).toBe(true);

  // A machine takes it into its start folder.
  const machine = page.locator('[data-testid="node-item"][data-node="node-b"]');
  await dragOver(machine, "e2e-drop-machine.txt", "machine\n");
  await expect(machine).toHaveClass(/is-drop-valid/);
  const landed = path.join(FILES, "node-b", "e2e-drop-machine.txt");
  created.push(landed);
  await dropOn(machine);
  await expect.poll(() => existsSync(landed)).toBe(true);

  // So does one of its places (Media on node-a).
  const place = page.getByTestId("place-item").filter({ hasText: "Media" });
  if ((await place.count()) === 0) await page.getByRole("button", { name: "Places on node-a" }).click();
  await expect(place).toBeVisible();
  await dragOver(place, "e2e-drop-place.txt", "place\n");
  await expect(place).toHaveClass(/is-drop-valid/);
  const placed = path.join(NODE_A_DIR, "media", "e2e-drop-place.txt");
  created.push(placed);
  await dropOn(place);
  await expect.poll(() => existsSync(placed)).toBe(true);
});

test("a machine that is offline refuses the drop and says why", async ({ page }) => {
  await page.goto("/");
  const offline = page.locator('[data-testid="node-item"][data-online="false"]').first();
  if ((await offline.count()) === 0) test.skip(true, "no offline machine in this run");
  await dragOver(offline, "nope.txt", "nope\n");
  await expect(offline).toHaveClass(/is-drop-invalid/);
  await expect(chip(page)).toContainText("offline");
  await dropOn(offline);
  await expect(page.getByTestId("transfer-panel")).toHaveCount(0);
});

test("dropping on empty space still uploads into the folder on screen", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  const list = page.getByTestId("file-list");
  await dragOver(list, "page-wide.txt", "page\n");
  await expect(overlay(page)).toBeVisible();
  await expect(overlay(page)).toContainText("Drop to upload to e2e-drop-");
  await dropOn(list);
  await expect.poll(() => existsSync(path.join(s.dir, "page-wide.txt"))).toBe(true);
  await expect(overlay(page)).toHaveCount(0);
});
