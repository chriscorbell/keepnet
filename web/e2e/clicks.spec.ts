// Drive-style clicks in the file browser with a mouse: a click selects (on the name too) and
// never downloads or navigates, a double-click opens (a folder navigates, a file opens quick
// look), Enter opens like a double-click, Space toggles quick look, and downloads stay one step
// away (the toolbar, the actions menu, Cmd/Ctrl+Enter and quick look's header). The names stay
// real links, so drag-out and (with Shift+right-click) "Save link as" keep working. A right-click
// opens the same actions menu as the row's "⋯" button.
import { expect, test, type Page } from "@playwright/test";
import { E2E_HUB_URL } from "../playwright.config";
import { NODE_A_DIR, browseUrl, rawUrl, resetPrefs, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
const ABOUT = `${DOCS}/about.txt`;
const NOTES = `${DOCS}/Café notes.md`;
const REPORTS = `${DOCS}/reports`;

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const tile = (page: Page, p: string) => page.locator(`[data-testid="file-tile"][data-path="${p}"]`);
const quickLook = (page: Page) => page.getByTestId("quicklook");

async function openDocs(page: Page): Promise<void> {
  await page.goto(browseUrl("node-a", DOCS));
  await expect(row(page, ABOUT)).toBeVisible();
}

/** Collects every download the page starts. */
function watchDownloads(page: Page): string[] {
  const seen: string[] = [];
  page.on("download", (d) => seen.push(d.suggestedFilename()));
  return seen;
}

/** Text the page has selected (a double-click must not leave a highlighted word behind). */
const selectedText = (page: Page) => page.evaluate(() => window.getSelection()?.toString() ?? "");

const docsUrl = () => new RegExp(`${browseUrl("node-a", DOCS)}$`);

// The view a folder was switched to is remembered on the hub, which every spec shares.
test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("a click on a name selects it, without a download or navigation, and the link stays intact", async ({ page }) => {
  const downloads = watchDownloads(page);
  await openDocs(page);

  const link = row(page, ABOUT).locator("a.entry-name");
  // Still a real download link: "Save link as", "Copy link" and drag-out depend on it.
  await expect(link).toHaveAttribute("href", rawUrl("node-a", ABOUT, true));
  await expect(link).toHaveAttribute("download", "about.txt");

  await link.click();
  await expect(row(page, ABOUT)).toHaveAttribute("aria-selected", "true");
  await expect(page.getByTestId("item-count")).toContainText("1 of");
  await expect(quickLook(page)).toHaveCount(0);

  // A folder's name selects it too, and the folder stays closed.
  await row(page, REPORTS).locator("a.entry-name").click();
  await expect(row(page, REPORTS)).toHaveAttribute("aria-selected", "true");
  await expect(row(page, ABOUT)).toHaveAttribute("aria-selected", "false");
  await expect(page).toHaveURL(docsUrl());

  // Dragging from the name is a drag of the row: the desktop gets the file's download URL.
  await link.click();
  const payload = await link.evaluate((el) => {
    const dt = new DataTransfer();
    el.dispatchEvent(new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: dt }));
    return dt.getData("DownloadURL");
  });
  expect(payload.endsWith(`:about.txt:${E2E_HUB_URL}${rawUrl("node-a", ABOUT, true)}`)).toBe(true);

  await page.waitForTimeout(500);
  expect(downloads).toEqual([]);
});

test("a double-click on a file opens quick look; on a folder it opens the folder", async ({ page }) => {
  const downloads = watchDownloads(page);
  await openDocs(page);

  await row(page, ABOUT).locator("a.entry-name").dblclick();
  await expect(quickLook(page)).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  expect(await selectedText(page)).toBe("");
  await page.keyboard.press("Escape");
  await expect(quickLook(page)).toHaveCount(0);

  // Anywhere on the row works too.
  await row(page, NOTES).locator(".cell-size").dblclick();
  await expect(page.getByTestId("quicklook-name")).toHaveText("Café notes.md");
  await page.keyboard.press("Escape");

  await row(page, REPORTS).locator("a.entry-name").dblclick();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", REPORTS)}$`));
  await expect(row(page, `${REPORTS}/2024`)).toBeVisible();

  await page.waitForTimeout(500);
  expect(downloads).toEqual([]);
});

test("Enter opens like a double-click and Space toggles quick look", async ({ page }) => {
  const downloads = watchDownloads(page);
  await openDocs(page);

  // Right after a click on the name (which leaves focus on its link), Enter still opens.
  await row(page, ABOUT).locator("a.entry-name").click();
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.keyboard.press("Escape");
  await expect(quickLook(page)).toHaveCount(0);

  await page.keyboard.press("Space");
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.keyboard.press("Space");
  await expect(quickLook(page)).toHaveCount(0);

  await row(page, REPORTS).locator(".cell-size").click();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", REPORTS)}$`));

  await page.waitForTimeout(500);
  expect(downloads).toEqual([]);
});

test("Cmd/Ctrl-click toggles and Shift-click selects a range, on names too", async ({ page }) => {
  await openDocs(page);
  // Folders first, then names in order: reports, about.txt, Café notes.md, item-1.txt, ...
  await row(page, REPORTS).locator("a.entry-name").click();
  await row(page, `${DOCS}/item-1.txt`).locator("a.entry-name").click({ modifiers: ["ControlOrMeta"] });
  await expect(page.getByTestId("item-count")).toContainText("2 of");
  await expect(row(page, ABOUT)).toHaveAttribute("aria-selected", "false");

  await row(page, ABOUT).locator("a.entry-name").click();
  await row(page, `${DOCS}/item-1.txt`).locator("a.entry-name").click({ modifiers: ["Shift"] });
  await expect(page.getByTestId("item-count")).toContainText("3 of");
  for (const p of [ABOUT, NOTES, `${DOCS}/item-1.txt`]) await expect(row(page, p)).toHaveAttribute("aria-selected", "true");
  await expect(row(page, REPORTS)).toHaveAttribute("aria-selected", "false");

  await row(page, NOTES).locator("a.entry-name").click({ modifiers: ["ControlOrMeta"] });
  await expect(page.getByTestId("item-count")).toContainText("2 of");
  await expect(row(page, NOTES)).toHaveAttribute("aria-selected", "false");
  await expect(page.getByTestId("download-zip")).toBeVisible();
  await expect(page).toHaveURL(docsUrl());
});

test("downloads: the toolbar, Cmd/Ctrl+Enter, the actions menu and quick look", async ({ page }) => {
  await openDocs(page);
  await row(page, ABOUT).locator("a.entry-name").click();

  let downloading = page.waitForEvent("download");
  await page.getByTestId("download-file").click();
  expect((await downloading).suggestedFilename()).toBe("about.txt");

  // The toolbar link kept focus; the shortcut belongs to the list, so click back into it first.
  await row(page, ABOUT).locator(".cell-size").click();
  downloading = page.waitForEvent("download");
  await page.keyboard.press("ControlOrMeta+Enter");
  expect((await downloading).suggestedFilename()).toBe("about.txt");
  await expect(quickLook(page)).toHaveCount(0);

  await row(page, NOTES).hover();
  await page.getByRole("button", { name: "Actions for Café notes.md", exact: true }).click();
  downloading = page.waitForEvent("download");
  await page.getByRole("menuitem", { name: "Download", exact: true }).click();
  expect((await downloading).suggestedFilename()).toBe("Café notes.md");

  await row(page, ABOUT).locator("a.entry-name").dblclick();
  await expect(quickLook(page)).toBeVisible();
  downloading = page.waitForEvent("download");
  await page.getByTestId("quicklook-download").click();
  expect((await downloading).suggestedFilename()).toBe("about.txt");
});

test("the grid: a click on a name selects, a double-click opens", async ({ page }) => {
  const downloads = watchDownloads(page);
  await openDocs(page);
  await page.getByRole("button", { name: "Grid view" }).click();
  await expect(tile(page, ABOUT)).toBeVisible();

  await tile(page, ABOUT).locator("a.entry-name").click();
  await expect(tile(page, ABOUT)).toHaveAttribute("aria-selected", "true");
  await expect(quickLook(page)).toHaveCount(0);

  await tile(page, ABOUT).locator("a.entry-name").dblclick();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  expect(await selectedText(page)).toBe("");
  await page.keyboard.press("Escape");

  await tile(page, REPORTS).locator("a.entry-name").click();
  await expect(page).toHaveURL(docsUrl());
  await tile(page, REPORTS).locator(".tile-thumb").dblclick();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", REPORTS)}$`));

  await page.waitForTimeout(500);
  expect(downloads).toEqual([]);
});

test.describe("the right-click menu", () => {
  const menu = (page: Page, name: string) => page.getByRole("menu", { name: `Actions for ${name}` });
  const labels = (page: Page, name: string) =>
    menu(page, name)
      .getByRole("menuitem")
      .evaluateAll((els) => els.map((el) => el.getAttribute("aria-label")));

  test("on a file that isn't selected: selects just it and opens its menu at the pointer, inside the window", async ({ page }) => {
    await openDocs(page);
    await row(page, REPORTS).locator(".cell-size").click();
    const target = row(page, ABOUT).locator("a.entry-name");
    await target.click({ button: "right" });
    await expect(menu(page, "about.txt")).toBeVisible();
    expect(await labels(page, "about.txt")).toEqual(["Open", "Quick look", "Download", "Select", "Star", "Rename", "Copy to…", "Move to…", "Move to trash"]);
    await expect(row(page, ABOUT)).toHaveAttribute("aria-selected", "true");
    await expect(row(page, REPORTS)).toHaveAttribute("aria-selected", "false");

    const downloading = page.waitForEvent("download");
    await menu(page, "about.txt").getByRole("menuitem", { name: "Download", exact: true }).click();
    expect((await downloading).suggestedFilename()).toBe("about.txt");
    await expect(menu(page, "about.txt")).toHaveCount(0);

    // Near the right edge of the window the menu still fits.
    const box = (await row(page, ABOUT).boundingBox())!;
    await page.mouse.click(box.x + box.width - 4, box.y + box.height / 2, { button: "right" });
    const panel = (await page.locator(".entry-menu").boundingBox())!;
    const vp = page.viewportSize()!;
    expect(panel.x + panel.width).toBeLessThanOrEqual(vp.width);
    expect(panel.y + panel.height).toBeLessThanOrEqual(vp.height);
  });

  test("on a folder: its menu, and Open goes in", async ({ page }) => {
    await openDocs(page);
    await row(page, REPORTS).locator(".cell-size").click({ button: "right" });
    await expect(menu(page, "reports")).toBeVisible();
    expect(await labels(page, "reports")).not.toContain("Quick look");
    await menu(page, "reports").getByRole("menuitem", { name: "Open", exact: true }).click();
    await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", REPORTS)}$`));
  });

  test("inside a selection of several: keeps it, and the menu acts on all of them", async ({ page }) => {
    await openDocs(page);
    await row(page, ABOUT).locator(".cell-size").click();
    await row(page, NOTES).locator(".cell-size").click({ modifiers: ["ControlOrMeta"] });
    await row(page, NOTES).locator("a.entry-name").click({ button: "right" });
    await expect(menu(page, "2 items")).toBeVisible();
    expect(await labels(page, "2 items")).toEqual(["Download as zip", "Add to Starred", "Copy to…", "Move to…", "Move to trash"]);
    await expect(page.getByTestId("item-count")).toContainText("2 of");
    const downloading = page.waitForEvent("download");
    await menu(page, "2 items").getByRole("menuitem", { name: "Download as zip", exact: true }).click();
    expect((await downloading).suggestedFilename()).toMatch(/\.zip$/);
  });

  test("on empty space: the folder's own menu", async ({ page }) => {
    await page.goto(browseUrl("node-a", REPORTS));
    await expect(row(page, `${REPORTS}/2024`)).toBeVisible();
    await page.getByTestId("file-list").click({ button: "right", position: { x: 200, y: 300 } });
    await expect(menu(page, "this folder")).toBeVisible();
    expect(await labels(page, "this folder")).toEqual(["New folder", "New file", "Upload files…", "Upload folder…", "Set as start folder"]);
    // A click outside closes it, and nothing was created.
    await page.mouse.click(5, 5);
    await expect(menu(page, "this folder")).toHaveCount(0);
  });

  test("Shift+right-click keeps the browser's own menu", async ({ page }) => {
    await openDocs(page);
    // Record, after the page's own handlers ran (the app listens on window too, and was first),
    // whether it cancelled the browser's menu.
    await page.evaluate(() => {
      window.addEventListener("contextmenu", (e) => {
        (window as unknown as { nativeMenu: boolean }).nativeMenu = !e.defaultPrevented;
      });
    });
    await row(page, ABOUT).locator("a.entry-name").click({ button: "right", modifiers: ["Shift"] });
    expect(await page.evaluate(() => (window as unknown as { nativeMenu?: boolean }).nativeMenu)).toBe(true);
    await page.waitForTimeout(300);
    await expect(page.getByRole("menu")).toHaveCount(0);
    // A plain right-click is ours.
    await row(page, ABOUT).locator("a.entry-name").click({ button: "right" });
    expect(await page.evaluate(() => (window as unknown as { nativeMenu?: boolean }).nativeMenu)).toBe(false);
    await expect(page.getByRole("menu", { name: "Actions for about.txt" })).toBeVisible();
    await page.keyboard.press("Escape");
    // The link the browser's menu offers ("Save link as", "Copy link") is the download URL.
    await expect(row(page, ABOUT).locator("a.entry-name")).toHaveAttribute("href", rawUrl("node-a", ABOUT, true));
  });

  test("the ContextMenu key and Shift+F10 open it; Escape closes it and the list keeps the keyboard", async ({ page }) => {
    await openDocs(page);
    await row(page, ABOUT).locator(".cell-size").click();
    await page.keyboard.press("ContextMenu");
    await expect(menu(page, "about.txt")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(menu(page, "about.txt")).toHaveCount(0);
    await expect(page.getByRole("grid", { name: "Files" })).toBeFocused();

    await page.keyboard.press("Shift+F10");
    await expect(menu(page, "about.txt")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(menu(page, "about.txt")).toHaveCount(0);
    // The arrows still work from the same row.
    await page.keyboard.press("ArrowDown");
    await expect(row(page, NOTES)).toHaveAttribute("aria-selected", "true");
  });

  test("the same in the grid", async ({ page }) => {
    await openDocs(page);
    await page.getByRole("button", { name: "Grid view" }).click();
    await tile(page, ABOUT).locator(".tile-thumb").click({ button: "right" });
    await expect(menu(page, "about.txt")).toBeVisible();
    await expect(tile(page, ABOUT)).toHaveAttribute("aria-selected", "true");
  });
});
