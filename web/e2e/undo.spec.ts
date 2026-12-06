// Undo toasts after file operations, through the real UI against the real hub and agents:
// trash then Undo restores the item, a move (drag-and-drop, cut and paste) is moved back (and asks
// when the old name got taken), a rename is renamed back, a copy only says it happened, and the
// toast goes away by itself after about eight seconds.
//
// Every test works in its own scratch folder (e2e-undo-<random>) under node-a's fixture folder and
// removes it afterwards, so the fixtures other specs rely on never change.
import { expect, test, type Locator, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { CSRF, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const created: string[] = [];

function scratchName(prefix: string): string {
  return `${prefix}-${randomBytes(4).toString("hex")}`;
}

/** A fresh scratch folder under node-a's fixtures, removed after the test. */
function newScratch(): string {
  const dir = path.join(NODE_A_DIR, scratchName("e2e-undo"));
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

test.afterEach(() => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
});

test.beforeEach(async ({ page }) => {
  await signedIn(page);
});

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

/** Selects a row without hitting its link. */
async function selectRow(page: Page, p: string): Promise<void> {
  const row = rowFor(page, p);
  await expect(row).toBeVisible();
  await row.locator(".cell-size").click();
  await expect(row).toHaveAttribute("aria-selected", "true");
}

/** The toast that says `text`: one notice in the stack (the stack itself is the live region). */
const toast = (page: Page, text: string | RegExp): Locator => page.getByTestId("notices").locator(".notice").filter({ hasText: text });

/** What the hub lists in a folder of node-a, by name. */
async function listing(page: Page, dir: string): Promise<string[]> {
  const res = await page.request.get(`/api/v1/nodes/node-a/list?path=${encodeURIComponent(dir)}`);
  expect(res.status()).toBe(200);
  return ((await res.json()) as { entries: { name: string }[] }).entries.map((e) => e.name).sort();
}

/** Drags `from` onto `to` with the mouse, like a person (the same way transfers.spec does). */
async function drag(page: Page, from: Locator, to: Locator, opts: { ctrl?: boolean } = {}): Promise<void> {
  const a = await from.locator(".cell-size").boundingBox();
  const b = await to.boundingBox();
  if (!a || !b) throw new Error("drag source or target isn't on screen");
  await page.mouse.move(a.x + a.width / 2, a.y + a.height / 2);
  await page.mouse.down();
  await page.mouse.move(a.x + a.width / 2 + 12, a.y + a.height / 2 + 24, { steps: 4 });
  if (opts.ctrl) await page.keyboard.down("Control");
  await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2, { steps: 12 });
  await page.mouse.move(b.x + b.width / 2 + 2, b.y + b.height / 2 + 1);
  await page.mouse.up();
  if (opts.ctrl) await page.keyboard.up("Control");
}

test("trash, then Undo puts the file back in the same folder", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("gone")}.txt`;
  const file = path.join(scratch, name);
  writeFileSync(file, "come back\n");

  await openFolder(page, scratch);
  await selectRow(page, file);
  await page.keyboard.press("Delete");
  await expect(rowFor(page, file)).toHaveCount(0);
  expect(existsSync(file)).toBe(false);
  expect(await listing(page, scratch)).toEqual([]);

  const note = toast(page, `Moved “${name}” to the trash`);
  await expect(note).toBeVisible();
  await note.getByRole("button", { name: "Undo", exact: true }).click();

  await expect(toast(page, `Restored “${name}”`)).toBeVisible();
  await expect(note).toHaveCount(0);
  await expect(rowFor(page, file)).toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("come back\n");
  expect(await listing(page, scratch)).toEqual([name]);
  // It left the trash too.
  const trash = await page.request.get("/api/v1/trash");
  const body = (await trash.json()) as { nodes: { node: string; items: { original_path: string }[] }[] };
  expect(body.nodes.find((n) => n.node === "node-a")?.items.some((i) => i.original_path === file) ?? false).toBe(false);
});

test("trashing three files says so, and Undo restores all three", async ({ page }) => {
  const scratch = newScratch();
  const names = ["one.txt", "two.txt", "three.txt"];
  for (const n of names) writeFileSync(path.join(scratch, n), `${n}\n`);

  await openFolder(page, scratch);
  await selectRow(page, path.join(scratch, "one.txt"));
  for (const n of names.slice(1)) await rowFor(page, path.join(scratch, n)).locator(".cell-size").click({ modifiers: ["ControlOrMeta"] });
  await page.keyboard.press("Delete");
  await expect(toast(page, "Moved 3 items to the trash")).toBeVisible();
  expect(await listing(page, scratch)).toEqual([]);

  await toast(page, "Moved 3 items to the trash").getByRole("button", { name: "Undo", exact: true }).click();
  await expect(toast(page, "Restored 3 items")).toBeVisible();
  expect(await listing(page, scratch)).toEqual([...names].sort());
});

test("a move by dragging into a folder, then Undo moves it back", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("mover")}.txt`;
  const file = path.join(scratch, name);
  const dest = path.join(scratch, "Landing");
  mkdirSync(dest);
  writeFileSync(file, "move me\n");

  await openFolder(page, scratch);
  await drag(page, rowFor(page, file), rowFor(page, dest));
  await expect.poll(() => existsSync(path.join(dest, name))).toBe(true);
  await expect(rowFor(page, file)).toHaveCount(0);

  const note = toast(page, `Moved “${name}” to Landing`);
  await expect(note).toBeVisible();
  await note.getByRole("button", { name: "Undo", exact: true }).click();

  await expect(toast(page, `Moved “${name}” back`)).toBeVisible();
  await expect(rowFor(page, file)).toBeVisible();
  expect(existsSync(path.join(dest, name))).toBe(false);
  expect(readFileSync(file, "utf8")).toBe("move me\n");
  expect(await listing(page, dest)).toEqual([]);
  // The undo itself is not undoable.
  await expect(page.getByRole("button", { name: "Undo", exact: true })).toHaveCount(0);
});

test("a move with cut and paste can be undone too", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("cutme")}.txt`;
  const file = path.join(scratch, name);
  const dest = path.join(scratch, "Target");
  mkdirSync(dest);
  writeFileSync(file, "cut\n");

  await openFolder(page, scratch);
  await selectRow(page, file);
  await page.keyboard.press("Control+x");
  // Open the folder (the clipboard lives in this page, so go in through the UI) and paste there.
  await rowFor(page, dest).locator(".cell-size").dblclick();
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("Target");
  // The folder view takes the shortcut once its listing is on screen.
  await expect(page.getByRole("heading", { name: "This folder is empty" })).toBeVisible();
  await page.keyboard.press("Control+v");
  await expect.poll(() => existsSync(path.join(dest, name))).toBe(true);

  await toast(page, `Moved “${name}” to Target`).getByRole("button", { name: "Undo", exact: true }).click();
  await expect.poll(() => existsSync(file)).toBe(true);
  expect(existsSync(path.join(dest, name))).toBe(false);
});

test("moving back asks when the original name has been taken meanwhile", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("clash")}.txt`;
  const file = path.join(scratch, name);
  const dest = path.join(scratch, "Landing");
  mkdirSync(dest);
  writeFileSync(file, "the original\n");

  await openFolder(page, scratch);
  await drag(page, rowFor(page, file), rowFor(page, dest));
  await expect.poll(() => existsSync(path.join(dest, name))).toBe(true);
  const note = toast(page, `Moved “${name}” to Landing`);
  await expect(note).toBeVisible();

  // Someone puts another file under the old name.
  writeFileSync(file, "the newcomer\n");
  await note.getByRole("button", { name: "Undo", exact: true }).click();

  const dialog = page.getByRole("dialog", { name: new RegExp(`“${name}” already exists`) });
  await expect(dialog).toBeVisible();
  // Nothing was overwritten while the question is open.
  expect(readFileSync(file, "utf8")).toBe("the newcomer\n");
  await dialog.getByRole("button", { name: "Keep both" }).click();

  await expect(dialog).toHaveCount(0);
  const base = name.replace(/\.txt$/, "");
  await expect.poll(() => existsSync(path.join(scratch, `${base} (1).txt`))).toBe(true);
  expect(readFileSync(file, "utf8")).toBe("the newcomer\n");
  expect(readFileSync(path.join(scratch, `${base} (1).txt`), "utf8")).toBe("the original\n");
  expect(existsSync(path.join(dest, name))).toBe(false);
});

test("a rename, then Undo renames it back", async ({ page }) => {
  const scratch = newScratch();
  const from = path.join(scratch, "before.txt");
  const to = path.join(scratch, "after.txt");
  writeFileSync(from, "rename me\n");

  await openFolder(page, scratch);
  await selectRow(page, from);
  await page.keyboard.press("F2");
  const input = page.getByRole("textbox", { name: "New name for before.txt" });
  await input.fill("after.txt");
  await page.keyboard.press("Enter");
  await expect(rowFor(page, to)).toBeVisible();

  await toast(page, "Renamed to “after.txt”").getByRole("button", { name: "Undo", exact: true }).click();
  await expect(toast(page, "Renamed back to “before.txt”")).toBeVisible();
  await expect(rowFor(page, from)).toBeVisible();
  await expect(rowFor(page, to)).toHaveCount(0);
  expect(readFileSync(from, "utf8")).toBe("rename me\n");
});

test("undoing a rename whose old name is taken now says so and changes nothing", async ({ page }) => {
  const scratch = newScratch();
  const from = path.join(scratch, "before.txt");
  const to = path.join(scratch, "after.txt");
  writeFileSync(from, "mine\n");

  await openFolder(page, scratch);
  await selectRow(page, from);
  await page.keyboard.press("F2");
  await page.getByRole("textbox", { name: "New name for before.txt" }).fill("after.txt");
  await page.keyboard.press("Enter");
  await expect(rowFor(page, to)).toBeVisible();

  writeFileSync(from, "someone else's\n");
  await toast(page, "Renamed to “after.txt”").getByRole("button", { name: "Undo", exact: true }).click();
  await expect(page.getByRole("alert").filter({ hasText: "Couldn't undo: “before.txt” is taken now" })).toBeVisible();
  expect(readFileSync(from, "utf8")).toBe("someone else's\n");
  expect(readFileSync(to, "utf8")).toBe("mine\n");
});

test("a copy says it happened and offers no Undo", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("dup")}.txt`;
  const file = path.join(scratch, name);
  const dest = path.join(scratch, "Copies");
  mkdirSync(dest);
  writeFileSync(file, "copy me\n");

  await openFolder(page, scratch);
  await drag(page, rowFor(page, file), rowFor(page, dest), { ctrl: true });
  await expect.poll(() => existsSync(path.join(dest, name))).toBe(true);

  await expect(toast(page, `Copied “${name}” to Copies`)).toBeVisible();
  await expect(page.getByRole("button", { name: "Undo", exact: true })).toHaveCount(0);
  expect(existsSync(file)).toBe(true);
});

test("a new undoable action replaces the previous undo toast", async ({ page }) => {
  const scratch = newScratch();
  const one = path.join(scratch, "one.txt");
  const two = path.join(scratch, "two.txt");
  writeFileSync(one, "1\n");
  writeFileSync(two, "2\n");

  await openFolder(page, scratch);
  await selectRow(page, one);
  await page.keyboard.press("Delete");
  await expect(toast(page, "Moved “one.txt” to the trash")).toBeVisible();
  await selectRow(page, two);
  await page.keyboard.press("Delete");
  await expect(toast(page, "Moved “two.txt” to the trash")).toBeVisible();
  await expect(toast(page, "Moved “one.txt” to the trash")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Undo", exact: true })).toHaveCount(1);
});

test("the toast stays for about eight seconds, and a hover keeps it", async ({ page }) => {
  const scratch = newScratch();
  const file = path.join(scratch, "fleeting.txt");
  writeFileSync(file, "soon gone\n");

  await openFolder(page, scratch);
  await selectRow(page, file);
  await page.keyboard.press("Delete");
  const note = toast(page, "Moved “fleeting.txt” to the trash");
  await expect(note).toBeVisible();
  const shown = Date.now();

  // Hovered, it stays well past eight seconds.
  await note.hover();
  await page.waitForTimeout(9000);
  await expect(note).toBeVisible();

  // Moved away, it goes after what was left of the time (a little more than a second at most).
  await page.mouse.move(600, 300);
  await expect(note).toHaveCount(0, { timeout: 12_000 });
  expect(Date.now() - shown).toBeGreaterThan(9000);
  expect(existsSync(file)).toBe(false);
});

test("the toast goes by itself after eight seconds", async ({ page }) => {
  const scratch = newScratch();
  const file = path.join(scratch, "fleeting.txt");
  writeFileSync(file, "soon gone\n");

  await openFolder(page, scratch);
  await selectRow(page, file);
  await page.keyboard.press("Delete");
  const note = toast(page, "Moved “fleeting.txt” to the trash");
  await expect(note).toBeVisible();
  const shown = Date.now();
  await page.waitForTimeout(6000);
  await expect(note).toBeVisible();
  await expect(note).toHaveCount(0, { timeout: 8000 });
  expect(Date.now() - shown).toBeGreaterThan(7000);
});

test.describe("screenshots", () => {
  test.skip(!process.env.KEEPNET_SHOTS, "only for screenshots (KEEPNET_SHOTS=<dir>)");
  test.beforeEach(async ({ page }) => resetPrefs(page.request));
  test.afterEach(async ({ page }) => resetPrefs(page.request));

  for (const theme of ["dark", "light"] as const) {
    test(`the undo toast in the ${theme} theme`, async ({ page }) => {
      const res = await page.request.patch("/api/v1/prefs", { headers: CSRF, data: { theme } });
      expect(res.status()).toBe(200);
      const scratch = newScratch();
      const file = path.join(scratch, "quarterly report.txt");
      writeFileSync(file, "numbers\n");
      writeFileSync(path.join(scratch, "notes.txt"), "more\n");
      await page.setViewportSize({ width: 1280, height: 800 });
      await openFolder(page, scratch);
      await selectRow(page, file);
      await page.keyboard.press("Delete");
      const note = toast(page, "Moved “quarterly report.txt” to the trash");
      await expect(note).toBeVisible();
      await page.waitForTimeout(400);
      const dir = process.env.KEEPNET_SHOTS!;
      mkdirSync(dir, { recursive: true });
      await page.screenshot({ path: path.join(dir, `undo-desktop-${theme}.png`) });
      await note.getByRole("button", { name: "Undo", exact: true }).focus();
      await page.waitForTimeout(100);
      await page.screenshot({ path: path.join(dir, `undo-desktop-${theme}-focus.png`), clip: { x: 0, y: 600, width: 520, height: 200 } });
    });
  }
});
