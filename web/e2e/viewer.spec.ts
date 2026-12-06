// The pop-over viewer ("quick look") and the Details toggle. A file opens in a large, modal layer
// over the whole window, never inside a side pane: Space and a double-click open it, Left/Right
// step through the folder's files (folders are skipped), Escape and Space close it and give the
// keyboard back to the list, and a click on the backdrop never closes it while there are unsaved
// edits. The toolbar's Details button keeps its state in the owner's preferences, so this spec
// resets them before and after each test.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { readPrefs, setFolderViewPref } from "./folder-helpers";

const created: string[] = [];

/** A scratch folder with two notes, a second text file, and a folder that sorts before them. */
function newScratch(): { dir: string; a: string; b: string; c: string; folder: string } {
  const dir = path.join(NODE_A_DIR, `e2e-viewer-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  const files = { a: "a-first.txt", b: "b-second.txt", c: "c-third.txt" };
  for (const name of Object.values(files)) writeFileSync(path.join(dir, name), `contents of ${name}\n`);
  const folder = path.join(dir, "zz-folder");
  mkdirSync(folder);
  return { dir, a: path.join(dir, files.a), b: path.join(dir, files.b), c: path.join(dir, files.c), folder };
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const viewer = (page: Page) => page.getByRole("dialog", { name: /^Quick look/ });
const quickName = (page: Page) => page.getByTestId("quicklook-name");

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
  await expect(page.getByTestId("file-list")).toBeVisible();
}

/** Waits for the hub to confirm a change of preferences (they are sent in the background). */
const prefsSaved = (page: Page) => page.waitForResponse((r) => r.url().endsWith("/api/v1/prefs") && r.request().method() === "PATCH" && r.ok());

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("Space and a double-click open the viewer as a modal layer over the whole window, not a side pane", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);

  await row(page, s.a).locator(".cell-kind").click();
  await page.keyboard.press("Space");
  const dialog = viewer(page);
  await expect(dialog).toBeVisible();
  await expect(dialog).toHaveAttribute("aria-modal", "true");
  await expect(quickName(page)).toHaveText("a-first.txt");
  // It covers the window edge to edge, and the list stays where it was.
  const vp = page.viewportSize()!;
  const box = (await dialog.boundingBox())!;
  expect(Math.round(box.x)).toBe(0);
  expect(Math.round(box.y)).toBe(0);
  expect(Math.round(box.width)).toBe(vp.width);
  expect(Math.round(box.height)).toBe(vp.height);
  // The content is large: it takes most of the window, nothing like a third-width side pane.
  const card = (await dialog.locator(".ql-card").boundingBox())!;
  expect(card.width).toBeGreaterThan(vp.width * 0.6);
  expect(card.height).toBeGreaterThan(vp.height * 0.7);
  await expect(dialog.getByTestId("quicklook-where")).toContainText(`node-a · ${s.dir}`);

  await page.keyboard.press("Space");
  await expect(dialog).toHaveCount(0);

  await row(page, s.b).locator(".cell-size").dblclick();
  await expect(quickName(page)).toHaveText("b-second.txt");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("Left and Right (and the arrow buttons) step through the files and skip folders", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  // The folder sorts first, so a-first.txt is the first file: nothing before it.
  await row(page, s.a).locator(".cell-kind").dblclick();
  await expect(quickName(page)).toHaveText("a-first.txt");
  await expect(page.getByTestId("quicklook-prev")).toBeDisabled();
  await page.keyboard.press("ArrowLeft");
  await expect(quickName(page)).toHaveText("a-first.txt");

  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("b-second.txt");
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("c-third.txt");
  await expect(page.getByTestId("quicklook-next")).toBeDisabled();
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("c-third.txt");

  await page.getByTestId("quicklook-prev").click();
  await expect(quickName(page)).toHaveText("b-second.txt");
  await page.keyboard.press("ArrowLeft");
  await expect(quickName(page)).toHaveText("a-first.txt");

  // The cursor in the list followed along.
  await page.keyboard.press("Escape");
  await expect(row(page, s.a)).toHaveAttribute("aria-selected", "true");
  // Now from the last file back: the folder in the list is never shown.
  await row(page, s.folder).locator(".cell-kind").click();
  await page.keyboard.press("Space");
  await expect(viewer(page)).toHaveCount(0);
});

test("Escape returns the keyboard to the list, on the row that was open", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").click();
  await page.keyboard.press("Space");
  await expect(quickName(page)).toHaveText("a-first.txt");
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("b-second.txt");

  await page.keyboard.press("Escape");
  await expect(viewer(page)).toHaveCount(0);
  const list = page.getByRole("grid", { name: "Files" });
  await expect(list).toBeFocused();
  await expect(row(page, s.b)).toHaveAttribute("aria-selected", "true");
  // The arrows work in the list again straight away.
  await page.keyboard.press("ArrowDown");
  await expect(row(page, s.c)).toHaveAttribute("aria-selected", "true");
});

test("Tab stays inside the open viewer", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").dblclick();
  await expect(quickName(page)).toHaveText("a-first.txt");
  await expect(page.locator(".cm-content")).toBeVisible();
  for (let i = 0; i < 14; i++) {
    await page.keyboard.press("Tab");
    expect(await page.evaluate(() => document.activeElement?.closest('[data-testid="quicklook"], [role="menu"]') !== null)).toBe(true);
  }
});

test("a click on the backdrop closes the viewer, but never while there are unsaved edits", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").dblclick();
  const editor = page.locator(".cm-content");
  await expect(editor).toBeVisible();

  // The left gutter of the stage is the backdrop.
  const backdrop = { x: 8, y: 200 };
  await editor.click();
  await page.keyboard.type("typed ");
  await expect(page.getByText("Unsaved changes")).toBeVisible();
  await page.mouse.click(backdrop.x, backdrop.y);
  await page.waitForTimeout(300);
  await expect(viewer(page)).toBeVisible();
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toHaveCount(0);

  // Every other way out still asks.
  await page.getByTestId("quicklook-close").click();
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toHaveCount(0);
  await page.getByTestId("quicklook-next").click();
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(quickName(page)).toHaveText("a-first.txt");

  // Saved, the backdrop closes it like any viewer.
  await editor.click();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(page.getByText("No changes")).toBeVisible();
  expect(readFileSync(s.a, "utf8")).toContain("typed ");
  await page.mouse.click(backdrop.x, backdrop.y);
  await expect(viewer(page)).toHaveCount(0);
});

test("the toolbar's Details button persists in the preferences across a reload", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  const toggle = page.getByTestId("details-toggle");
  await expect(toggle).toHaveAttribute("aria-label", "Details");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect(page.getByTestId("details-pane")).toHaveCount(0);

  const saved = prefsSaved(page);
  await toggle.click();
  await saved;
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("details-pane")).toBeVisible();
  expect((await readPrefs(page.request)).details_open).toBe(true);

  await page.reload();
  await expect(page.getByTestId("file-list")).toBeVisible();
  await expect(page.getByTestId("details-toggle")).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("details-pane")).toBeVisible();

  // A double-click opens the pop-over; the pane stays information only.
  await row(page, s.a).locator(".cell-size").dblclick();
  await expect(viewer(page)).toBeVisible();
  await expect(page.getByTestId("details-pane").first()).toBeAttached();
  expect(await viewer(page).locator('[data-testid="details-pane"]').count()).toBe(0);
  await page.keyboard.press("Escape");

  const off = prefsSaved(page);
  await page.getByTestId("details-toggle").click();
  await off;
  await page.reload();
  await expect(page.getByTestId("file-list")).toBeVisible();
  await expect(page.getByTestId("details-toggle")).toHaveAttribute("aria-pressed", "false");
  await expect(page.getByTestId("details-pane")).toHaveCount(0);
});

test("the viewer's own Details button shows the pane beside the content", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.b).locator(".cell-kind").dblclick();
  const toggle = page.getByTestId("viewer-details-toggle");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  const pane = viewer(page).getByTestId("details-pane");
  await expect(pane).toBeVisible();
  const card = (await viewer(page).locator(".ql-card").boundingBox())!;
  const side = (await pane.boundingBox())!;
  expect(side.x).toBeGreaterThanOrEqual(card.x + card.width - 1);
  await page.keyboard.press("ArrowLeft");
  await expect(quickName(page)).toHaveText("a-first.txt");
  await expect(pane).toBeVisible();
  await toggle.click();
  await expect(pane).toHaveCount(0);
});

test("the ⋯ menu has the row's actions; Rename leaves the viewer and renames in the list", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").dblclick();
  await page.getByTestId("quicklook-menu").click();
  const menu = page.getByRole("menu", { name: "Actions for a-first.txt" });
  await expect(menu).toBeVisible();
  for (const name of ["Download", "Rename", "Copy to…", "Move to…", "Move to trash"]) {
    await expect(menu.getByRole("menuitem", { name, exact: true })).toBeVisible();
  }
  await expect(menu.getByRole("menuitem", { name: "Quick look" })).toHaveCount(0);
  // Escape closes the menu and leaves the viewer open, with the keyboard still in it.
  await page.keyboard.press("Escape");
  await expect(menu).toHaveCount(0);
  await expect(viewer(page)).toBeVisible();
  await page.getByTestId("quicklook-menu").click();
  await menu.getByRole("menuitem", { name: "Rename", exact: true }).click();
  await expect(viewer(page)).toHaveCount(0);
  const input = row(page, s.a).getByRole("textbox");
  await expect(input).toBeFocused();
});

test("New file ends in the pop-over editor, focused, and Cmd/Ctrl+S saves", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await page.getByTestId("new-button-toolbar").click();
  await page.getByTestId("new-file").click();
  const dialog = page.getByRole("dialog", { name: "New file" });
  await expect(dialog.getByRole("textbox", { name: "Name" })).toBeFocused();
  await page.keyboard.type("jot");
  await dialog.getByRole("button", { name: "Create" }).click();

  const file = path.join(s.dir, "jot.txt");
  await expect(row(page, file)).toHaveAttribute("aria-selected", "true");
  await expect(viewer(page)).toBeVisible();
  await expect(viewer(page)).toHaveAttribute("aria-modal", "true");
  await expect(quickName(page)).toHaveText("jot.txt");
  await expect(page.locator(".cm-content")).toBeFocused();
  await page.keyboard.type("first words");
  await page.keyboard.press("ControlOrMeta+s");
  await expect(page.getByText("No changes")).toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("first words");
  await page.keyboard.press("Escape");
  await expect(viewer(page)).toHaveCount(0);
});

test("a file link from a search result opens its folder with the file open in the viewer", async ({ page }) => {
  const s = newScratch();
  await page.goto(`${browseUrl("node-a", s.dir)}?open=${encodeURIComponent(s.c)}`);
  await expect(quickName(page)).toHaveText("c-third.txt");
  await expect(row(page, s.c)).toHaveAttribute("aria-selected", "true");
  // The hint is used up: reloading doesn't reopen the viewer.
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", s.dir)}$`));
  await page.keyboard.press("Escape");
  await page.reload();
  await expect(page.getByTestId("file-list")).toBeVisible();
  await expect(viewer(page)).toHaveCount(0);
});

test("a fast second click on Next at the end of the list keeps the viewer open", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.c).locator(".cell-kind").dblclick();
  await expect(quickName(page)).toHaveText("c-third.txt");
  const next = page.getByTestId("quicklook-next");
  await expect(next).toBeDisabled();
  // The hidden arrow still catches the pointer: the click never reaches the backdrop behind it.
  await next.click({ force: true, clickCount: 2 });
  await page.waitForTimeout(200);
  await expect(viewer(page)).toBeVisible();
  await expect(quickName(page)).toHaveText("c-third.txt");
});

for (const view of ["list", "grid"] as const) {
test(`the toolbar's New menu paints above the ${view}`, async ({ page }) => {
  const s = newScratch();
  await setFolderViewPref(page.request, "node-a", s.dir, view);
  await page.goto(browseUrl("node-a", s.dir));
  await expect(page.getByTestId(view === "grid" ? "file-grid" : "file-list")).toBeVisible();
  await page.getByTestId("new-button-toolbar").click();
  const menu = page.getByRole("menu").first();
  await expect(menu).toBeVisible();
  const items = menu.getByRole("menuitem");
  const count = await items.count();
  expect(count).toBeGreaterThan(1);
  for (let i = 0; i < count; i++) {
    const box = (await items.nth(i).boundingBox())!;
    const onTop = await page.evaluate(
      ([x, y]) => document.elementFromPoint(x!, y!)?.closest('[role="menuitem"]') !== null,
      [box.x + box.width / 2, box.y + box.height / 2],
    );
    expect(onTop, `menu item ${i} is under something`).toBe(true);
  }
});
}

test("while the viewer is open the page behind it is inert, and it is back when the viewer closes", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").dblclick();
  await expect(viewer(page)).toBeVisible();
  const inertOf = (sel: string) => page.evaluate((q) => document.querySelector(q)?.closest("[inert]") !== null, sel);
  expect(await inertOf('[data-testid="file-list"]')).toBe(true);
  expect(await inertOf('[data-testid="quicklook"]')).toBe(false);
  await page.keyboard.press("Escape");
  await expect(viewer(page)).toHaveCount(0);
  expect(await inertOf('[data-testid="file-list"]')).toBe(false);
});

test("after stepping on and closing, focus is on the file list, not on the link that opened the viewer", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-name a").dblclick();
  await expect(quickName(page)).toHaveText("a-first.txt");
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("c-third.txt");
  await page.getByTestId("quicklook-close").click();
  await expect(viewer(page)).toHaveCount(0);
  await expect(page.getByRole("grid", { name: "Files" })).toBeFocused();
  await expect(row(page, s.c)).toHaveAttribute("aria-selected", "true");
});

test("the selection bar does not show over the viewer", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await page.getByTestId("select-mode").click();
  await row(page, s.a).locator(".cell-kind").click();
  await expect(page.getByTestId("selection-bar")).toBeVisible();
  await page.keyboard.press("Space");
  await expect(viewer(page)).toBeVisible();
  await expect(page.getByTestId("selection-bar")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("selection-bar")).toBeVisible();
});

test("trashing the file being edited asks once, then closes the viewer and trashes it", async ({ page }) => {
  const s = newScratch();
  await openFolder(page, s.dir);
  await row(page, s.a).locator(".cell-kind").dblclick();
  const editor = page.locator(".cm-content");
  await expect(editor).toBeVisible();
  await editor.click();
  await page.keyboard.type("typed ");
  await expect(page.getByText("Unsaved changes")).toBeVisible();

  await page.getByTestId("quicklook-menu").click();
  await page.getByRole("menuitem", { name: "Move to trash", exact: true }).click();
  const discard = page.getByRole("dialog", { name: "Discard unsaved changes?" });
  await expect(discard).toBeVisible();
  await discard.getByRole("button", { name: "Discard changes" }).click();
  await expect(viewer(page)).toHaveCount(0);
  await expect(row(page, s.a)).toHaveCount(0);
  // No second question came up.
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toHaveCount(0);

  // Declining keeps everything as it was.
  await row(page, s.b).locator(".cell-kind").dblclick();
  await expect(editor).toBeVisible();
  await editor.click();
  await page.keyboard.type("typed ");
  await page.getByTestId("quicklook-menu").click();
  await page.getByRole("menuitem", { name: "Move to trash", exact: true }).click();
  await expect(discard).toBeVisible();
  await discard.getByRole("button", { name: "Cancel" }).click();
  await expect(viewer(page)).toBeVisible();
  await expect(row(page, s.b)).toBeVisible();
});

test("a ?open= link to a missing or hidden file says so instead of opening anything", async ({ page }) => {
  const s = newScratch();
  writeFileSync(path.join(s.dir, ".secret.txt"), "hidden\n");
  const url = browseUrl("node-a", s.dir);
  await page.goto(`${url}?open=${encodeURIComponent(path.join(s.dir, "nope.txt"))}`);
  await expect(page.getByTestId("file-list")).toBeVisible();
  await expect(page.getByTestId("notices")).toContainText("nope.txt wasn't found in this folder.");
  await expect(viewer(page)).toHaveCount(0);
  await expect(page).toHaveURL(new RegExp(`${url}$`));

  await page.goto(`${url}?open=${encodeURIComponent(path.join(s.dir, ".secret.txt"))}`);
  await expect(page.getByTestId("file-list")).toBeVisible();
  await expect(page.getByTestId("notices")).toContainText("Hidden files are off");
  await expect(viewer(page)).toHaveCount(0);
});
