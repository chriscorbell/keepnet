// Folder view: hidden files, the view options menu, the New menu and the New file flow,
// type-to-select, Go to folder, automatic grid and the start folder. Preferences live on the hub
// and are shared by every spec, so this one resets them before and after each test.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { PASSWORD, USER, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { readPrefs } from "./folder-helpers";

const HIDDEN_NOTE = path.join(NODE_A_DIR, ".hidden-note.txt");
const DOT_FOLDER = path.join(NODE_A_DIR, ".config");
const DOCS = path.join(NODE_A_DIR, "docs");
const PHOTOS = path.join(NODE_A_DIR, "photos");

const created: string[] = [];

/** A fresh scratch folder under node-a's fixtures, removed after the test. */
function newScratch(files: Record<string, string> = {}, dirs: string[] = []): string {
  const dir = path.join(NODE_A_DIR, `e2e-fux-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  for (const [name, text] of Object.entries(files)) writeFileSync(path.join(dir, name), text);
  for (const d of dirs) mkdirSync(path.join(dir, d), { recursive: true });
  return dir;
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const tile = (page: Page, p: string) => page.locator(`[data-testid="file-tile"][data-path="${p}"]`);

async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

/** Waits for the hub to confirm a change of preferences (they are sent in the background). */
const prefsSaved = (page: Page) => page.waitForResponse((r) => r.url().endsWith("/api/v1/prefs") && r.request().method() === "PATCH" && r.ok());

async function openViewOptions(page: Page) {
  await page.getByTestId("view-options").click();
  const menu = page.getByRole("menu", { name: "View options" });
  await expect(menu).toBeVisible();
  return menu;
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("hidden files stay out of the listing until the view options menu shows them, and the choice survives a reload", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await expect(row(page, DOCS)).toBeVisible();
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);
  await expect(row(page, DOT_FOLDER)).toHaveCount(0);
  const before = await page.getByTestId("item-count").innerText();

  const menu = await openViewOptions(page);
  const toggle = menu.getByRole("menuitemcheckbox", { name: "Show hidden files" });
  await expect(toggle).toHaveAttribute("aria-checked", "false");
  const saved = prefsSaved(page);
  await toggle.click();
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  await expect(row(page, DOT_FOLDER)).toBeVisible();
  expect(await page.getByTestId("item-count").innerText()).not.toBe(before);
  await saved;

  await page.reload();
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  const again = await openViewOptions(page);
  await expect(again.getByRole("menuitemcheckbox", { name: "Show hidden files" })).toHaveAttribute("aria-checked", "true");
});

test("Cmd/Ctrl+Shift+. toggles hidden files from anywhere in the folder view", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await expect(row(page, DOCS)).toBeVisible();
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);

  await page.keyboard.press("ControlOrMeta+Shift+Period");
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  // Also with focus on a toolbar button.
  await page.getByRole("button", { name: "Refresh" }).focus();
  await page.keyboard.press("ControlOrMeta+Shift+Period");
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);
  expect((await readPrefs(page.request)).show_hidden).toBe(false);
});

test("the hidden-files choice comes from the hub: it is still on after signing out and back in", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await expect(row(page, DOCS)).toBeVisible();
  await page.keyboard.press("ControlOrMeta+Shift+Period");
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  await expect.poll(async () => (await readPrefs(page.request)).show_hidden).toBe(true);

  // Sign out through the account menu.
  await page.locator(".account-menu .menu-trigger").click();
  await page.getByRole("menuitem", { name: "Sign out", exact: true }).click();
  await page.getByLabel("Username").fill(USER);
  // The browser's own copy goes: what shows next can only have come from the hub.
  await page.evaluate(() => window.localStorage.clear());
  await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
  await expect(row(page, DOCS)).toBeVisible();
});

test("the folder is empty of everything but hidden items: say so, and offer to show them", async ({ page }) => {
  const dir = newScratch({ ".only-hidden": "x" }, [".also-hidden"]);
  await openFolder(page, dir);
  await expect(page.getByTestId("hidden-only-folder")).toContainText("This folder only has hidden items");
  await page.getByRole("button", { name: "Show hidden files" }).click();
  await expect(row(page, path.join(dir, ".only-hidden"))).toBeVisible();
});

test("the New menu in the toolbar: New folder, New file, Upload files, Upload folder", async ({ page }) => {
  const dir = newScratch();
  await openFolder(page, dir);
  await page.getByTestId("new-button-toolbar").click();
  const menu = page.getByRole("menu", { name: "New" });
  await expect(menu.getByRole("menuitem")).toHaveText(["New folder", "New file", "Upload files…", "Upload folder…"]);
  await page.getByTestId("new-folder").click();
  // The new folder is listed and its name is ready to type over.
  const rename = page.getByRole("textbox", { name: /New name for/ });
  await expect(rename).toHaveValue("New folder");
  await expect(row(page, path.join(dir, "New folder"))).toBeVisible();
  await page.keyboard.press("Escape");
});

test("New file: a name dialog, the stem selected, then the editor takes the keyboard and Cmd/Ctrl+S saves", async ({ page }) => {
  const dir = newScratch();
  await openFolder(page, dir);
  await page.getByTestId("new-button-toolbar").click();
  await page.getByTestId("new-file").click();

  const dialog = page.getByRole("dialog", { name: "New file" });
  const name = dialog.getByRole("textbox", { name: "Name" });
  await expect(name).toHaveValue("Untitled.txt");
  await expect(name).toBeFocused();
  // Only "Untitled" is selected: typing replaces it and keeps the extension.
  expect(await name.evaluate((el: HTMLInputElement) => [el.selectionStart, el.selectionEnd])).toEqual([0, 8]);
  await page.keyboard.type("notes");
  await expect(name).toHaveValue("notes.txt");
  await dialog.getByRole("button", { name: "Create" }).click();

  const file = path.join(dir, "notes.txt");
  await expect(row(page, file)).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("quicklook-name")).toHaveText("notes.txt");
  const editor = page.locator(".cm-content");
  await expect(editor).toBeFocused();
  expect(readFileSync(file, "utf8")).toBe("");

  await page.keyboard.type("hello from the new file");
  await expect(page.getByText("Unsaved changes")).toBeVisible();
  await page.keyboard.press("ControlOrMeta+s");
  await expect(page.getByText("No changes")).toBeVisible();
  expect(readFileSync(file, "utf8")).toBe("hello from the new file");

  // Unsaved edits are guarded like any quick look edit.
  await page.keyboard.type("!");
  await page.getByTestId("quicklook-close").click();
  await expect(page.getByRole("dialog", { name: "Discard unsaved changes?" })).toBeVisible();
  await page.getByRole("button", { name: "Discard changes" }).click();
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  expect(readFileSync(file, "utf8")).toBe("hello from the new file");
});

test("New file in the empty-space menu suggests a free name and refuses one that is taken", async ({ page }) => {
  const dir = newScratch({ "Untitled.txt": "already here" });
  await openFolder(page, dir);
  await expect(row(page, path.join(dir, "Untitled.txt"))).toBeVisible();
  await page.getByTestId("file-list").click({ button: "right", position: { x: 300, y: 320 } });
  await page.getByRole("menuitem", { name: "New file", exact: true }).click();

  const dialog = page.getByRole("dialog", { name: "New file" });
  const name = dialog.getByRole("textbox", { name: "Name" });
  await expect(name).toHaveValue("Untitled 2.txt");
  await name.fill("Untitled.txt");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(dialog.getByRole("alert")).toContainText("already exists");
  expect(readFileSync(path.join(dir, "Untitled.txt"), "utf8")).toBe("already here");

  // A name the folder doesn't know yet works, dotfiles included.
  await name.fill("Untitled 2.txt");
  await dialog.getByRole("button", { name: "Create" }).click();
  await expect(page.getByTestId("quicklook-name")).toHaveText("Untitled 2.txt");
  await expect(page.locator(".cm-content")).toBeFocused();
});

test("New file makes things like .env, notes.md and config.json that open ready to type", async ({ page }) => {
  const dir = newScratch();
  await openFolder(page, dir);
  for (const fileName of ["config.json", "notes.md"]) {
    await page.getByTestId("new-button-toolbar").click();
    await page.getByTestId("new-file").click();
    const dialog = page.getByRole("dialog", { name: "New file" });
    await dialog.getByRole("textbox", { name: "Name" }).fill(fileName);
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("quicklook-name")).toHaveText(fileName);
    await expect(page.locator(".cm-content")).toBeFocused();
    await page.keyboard.type("{}");
    await page.keyboard.press("ControlOrMeta+s");
    await expect(page.getByText("No changes")).toBeVisible();
    expect(readFileSync(path.join(dir, fileName), "utf8")).not.toBe("");
    await page.getByTestId("quicklook-close").click();
  }
  // A dotfile is made, but hidden files are off, so it says so instead of opening it.
  await page.getByTestId("new-button-toolbar").click();
  await page.getByTestId("new-file").click();
  await page.getByRole("dialog", { name: "New file" }).getByRole("textbox", { name: "Name" }).fill(".env");
  await page.keyboard.press("Enter");
  await expect(page.getByText(/Created \.env\. Hidden files are off/)).toBeVisible();
  expect(readFileSync(path.join(dir, ".env"), "utf8")).toBe("");
});

test("type-to-select: letters jump to the first match, more letters narrow it, a pause starts over", async ({ page }) => {
  const dir = newScratch({ "alpha.txt": "", "apricot.txt": "", "banana.txt": "", "beta.txt": "" }, ["docs"]);
  await openFolder(page, dir);
  await expect(row(page, path.join(dir, "beta.txt"))).toBeVisible();
  const selected = async () => page.locator('[data-testid="file-row"][aria-selected="true"]').evaluateAll((els) => els.map((e) => e.getAttribute("data-path")!.split("/").pop()));

  await page.getByTestId("file-list").click({ position: { x: 600, y: 5 } }).catch(() => undefined);
  await page.keyboard.press("b");
  await expect.poll(selected).toEqual(["banana.txt"]);
  await page.keyboard.press("e");
  await expect.poll(selected).toEqual(["beta.txt"]);
  await page.waitForTimeout(1200);
  await page.keyboard.press("a");
  await expect.poll(selected).toEqual(["alpha.txt"]);
  // The same letter again steps to the next match.
  await page.keyboard.press("a");
  await expect.poll(selected).toEqual(["apricot.txt"]);
  await page.waitForTimeout(1200);
  await page.keyboard.press("d");
  await expect.poll(selected).toEqual(["docs"]);
  // Space still opens quick look when nothing is being typed.
  await page.waitForTimeout(1200);
  await page.keyboard.press("b");
  await page.waitForTimeout(1200);
  await page.keyboard.press("Space");
  await expect(page.getByTestId("quicklook")).toBeVisible();
});

test("Go to folder: Cmd/Ctrl+Shift+G, subfolder suggestions, Tab completes and Enter goes", async ({ page }) => {
  await openFolder(page, NODE_A_DIR);
  await expect(row(page, DOCS)).toBeVisible();
  await page.keyboard.press("ControlOrMeta+Shift+g");
  const dialog = page.getByRole("dialog", { name: "Go to folder" });
  const input = dialog.getByRole("combobox");
  await expect(input).toHaveValue(NODE_A_DIR);
  expect(await input.evaluate((el: HTMLInputElement) => [el.selectionStart, el.selectionEnd])).toEqual([0, NODE_A_DIR.length]);

  await input.fill(`${NODE_A_DIR}/do`);
  const options = dialog.getByRole("option");
  await expect(options).toHaveText(["docs"]);
  await input.press("ArrowDown");
  await expect(options.first()).toHaveAttribute("aria-selected", "true");
  await input.press("Tab");
  await expect(input).toHaveValue(`${DOCS}/`);
  // The folder's own subfolders are offered next.
  await expect(dialog.getByRole("option", { name: "reports" })).toBeVisible();
  await input.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
  await expect(dialog).toHaveCount(0);
  // The new folder's view takes the shortcut once its listing is up.
  await expect(row(page, path.join(DOCS, "reports"))).toBeVisible();

  // Hidden folders are offered only when shown or asked for with a dot.
  await page.keyboard.press("ControlOrMeta+Shift+g");
  await input.fill(`${NODE_A_DIR}/`);
  await expect(dialog.getByRole("option", { name: "docs" })).toBeVisible();
  await expect(dialog.getByRole("option", { name: ".config" })).toHaveCount(0);
  await input.fill(`${NODE_A_DIR}/.`);
  await expect(dialog.getByRole("option", { name: ".config" })).toBeVisible();
  await input.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("a folder of pictures opens as a grid, and a list chosen for it wins after a reload", async ({ page }) => {
  await openFolder(page, PHOTOS);
  await expect(page.getByTestId("file-grid")).toBeVisible();
  await expect(tile(page, path.join(PHOTOS, "sunrise.png"))).toBeVisible();
  await expect(page.getByRole("button", { name: "Grid view" })).toHaveAttribute("aria-pressed", "true");

  const saved = prefsSaved(page);
  await page.getByRole("button", { name: "List view" }).click();
  await expect(page.getByTestId("file-list")).toBeVisible();
  await saved;
  await page.reload();
  await expect(page.getByTestId("file-list")).toBeVisible();

  // Documents stay a list; the default view option turns every other folder into a grid.
  await openFolder(page, DOCS);
  await expect(page.getByTestId("file-list")).toBeVisible();
  const menu = await openViewOptions(page);
  await menu.getByRole("menuitemradio", { name: "Grid" }).click();
  await expect(page.getByTestId("file-grid")).toBeVisible();
  // The view chosen for photos earlier still wins.
  await openFolder(page, PHOTOS);
  await expect(page.getByTestId("file-list")).toBeVisible();
});

test("Set as start folder: the machine opens there from the sidebar, and Reset start folder puts it back", async ({ page }) => {
  const reports = path.join(DOCS, "reports");
  await openFolder(page, reports);
  const nodeLink = page.locator('[data-testid="node-item"][data-node="node-a"]');
  const original = await nodeLink.getAttribute("href");

  await page.getByTestId("file-list").click({ button: "right", position: { x: 300, y: 320 } });
  await page.getByRole("menuitem", { name: "Set as start folder" }).click();
  await expect(page.getByText("node-a now opens at reports")).toBeVisible();
  await expect(nodeLink).toHaveAttribute("href", browseUrl("node-a", reports));

  await openFolder(page, DOCS);
  await nodeLink.click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", reports)}$`));

  await page.getByTestId("file-list").click({ button: "right", position: { x: 300, y: 320 } });
  await expect(page.getByRole("menuitem", { name: "Set as start folder" })).toHaveCount(0);
  await page.getByRole("menuitem", { name: "Reset start folder" }).click();
  await expect(page.getByText("node-a opens at its default folder again")).toBeVisible();
  await expect(nodeLink).toHaveAttribute("href", original!);
  // The breadcrumb still goes all the way up.
  await expect(page.locator("nav.breadcrumb a").first()).toHaveAttribute("href", browseUrl("node-a", "/"));
});
