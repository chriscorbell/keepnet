// Touch paths through the file browser on a phone, against the real hub and agents: open, quick
// look, download, rename, trash, copy to another node through the picker, search, select mode.
// Everything is done with taps (no hover, right-click or keyboard shortcuts), and the page never
// scrolls sideways with the menu, the selection bar or the picker open.
//
// Every test works in its own scratch folders (e2e-mact-<random>) under the two fixture folders
// and removes them afterwards, so the fixtures other specs rely on never change.
//
// Set KEEPNET_SHOTS=<dir> to also write screenshots of the browse screen there (390x844 and
// 375x667, portrait and landscape, dark and light).
import { expect, test, type Locator, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { FILES, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const NODE_B_DIR = path.join(FILES, "node-b");
const created: string[] = [];

function scratchName(prefix: string): string {
  return `${prefix}-${randomBytes(4).toString("hex")}`;
}

/** A fresh scratch folder under a node's fixtures, removed after the test. */
function newScratch(root: string): string {
  const dir = path.join(root, scratchName("e2e-mact"));
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  // The view a folder was switched to is remembered on the hub, which every spec shares.
  await resetPrefs(page.request);
});

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const tileFor = (page: Page, p: string) => page.locator(`[data-testid="file-tile"][data-path="${p}"]`);

async function openFolder(page: Page, node: string, dir: string): Promise<void> {
  await page.goto(browseUrl(node, dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

/** The page must never scroll sideways. */
async function expectNoOverflow(page: Page): Promise<void> {
  const widths = await page.evaluate(() => ({
    scroll: document.documentElement.scrollWidth,
    client: document.documentElement.clientWidth,
  }));
  expect(widths.scroll, "document scrollWidth").toBeLessThanOrEqual(widths.client);
}

/** Every interactive control in `root` is at least 44x44 CSS pixels. */
async function expectTouchTargets(root: Locator): Promise<void> {
  const small = await root
    // The upload button belongs to the upload feature (its own spec checks it).
    .locator(
      ["button", "a[href]", "select", "input", '[role="menuitem"]'].map((t) => `${t}:visible:not(.upload-button *)`).join(", "),
    )
    .evaluateAll((els) =>
      els
        .map((el) => {
          const r = el.getBoundingClientRect();
          const label = el.getAttribute("aria-label") ?? el.textContent?.trim() ?? el.tagName;
          return { label, w: Math.round(r.width), h: Math.round(r.height), hidden: r.width === 0 || r.height === 0 };
        })
        .filter((s) => !s.hidden && (s.w < 44 || s.h < 44)),
    );
  expect(small, "controls under 44px").toEqual([]);
}

async function openMenu(page: Page, name: string): Promise<Locator> {
  await page.getByRole("button", { name: `Actions for ${name}`, exact: true }).tap();
  const menu = page.getByRole("menu", { name: `Actions for ${name}` });
  await expect(menu).toBeVisible();
  return menu;
}

test.describe("actions menu", () => {
  test("every row has an actions button that is on screen, and its menu has the touch targets", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "tap-me.txt");
    writeFileSync(file, "hello\n");
    mkdirSync(path.join(scratch, "a-folder"));
    await openFolder(page, "node-a", scratch);

    await expect(rowFor(page, file)).toBeVisible();
    const button = page.getByRole("button", { name: "Actions for tap-me.txt", exact: true });
    await expect(button).toBeVisible();
    const box = (await button.boundingBox())!;
    expect(box.width).toBeGreaterThanOrEqual(44);
    expect(box.height).toBeGreaterThanOrEqual(44);
    await expectNoOverflow(page);

    const menu = await openMenu(page, "tap-me.txt");
    for (const name of ["Open", "Quick look", "Download", "Rename", "Copy to…", "Move to…", "Move to trash"]) {
      await expect(menu.getByRole("menuitem", { name, exact: true })).toBeVisible();
    }
    await expectTouchTargets(menu);
    await expectNoOverflow(page);
    // The menu is a sheet at the bottom of the screen, inside the window.
    const viewport = page.viewportSize()!;
    await expect
      .poll(async () => {
        const sheet = (await menu.locator("xpath=..").boundingBox())!;
        return sheet.y + sheet.height <= viewport.height + 1 && sheet.x >= 0 && sheet.x + sheet.width <= viewport.width + 1;
      })
      .toBe(true);

    // Tapping outside closes it.
    await page.mouse.click(viewport.width / 2, 8);
    await expect(menu).toHaveCount(0);
  });

  test("a folder opens with a tap on its row, and from its menu", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const sub = path.join(scratch, "sub");
    mkdirSync(sub);
    writeFileSync(path.join(sub, "inside.txt"), "in\n");
    mkdirSync(path.join(scratch, "other"));
    await openFolder(page, "node-a", scratch);

    await rowFor(page, sub).tap({ position: { x: 150, y: 20 } });
    await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", sub)}$`));
    await expect(rowFor(page, path.join(sub, "inside.txt"))).toBeVisible();

    await openFolder(page, "node-a", scratch);
    const menu = await openMenu(page, "other");
    await menu.getByRole("menuitem", { name: "Open", exact: true }).tap();
    await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", path.join(scratch, "other"))}$`));
  });

  test("a file opens in quick look with a tap, and in a new tab from its menu", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "notes.txt");
    writeFileSync(file, "some notes\n");
    await openFolder(page, "node-a", scratch);

    await rowFor(page, file).tap({ position: { x: 150, y: 20 } });
    const quick = page.getByTestId("quicklook");
    await expect(quick).toBeVisible();
    await expect(page.getByTestId("quicklook-name")).toHaveText("notes.txt");
    await page.getByTestId("quicklook-close").tap();
    await expect(quick).toHaveCount(0);

    // Quick look from the menu.
    await (await openMenu(page, "notes.txt")).getByRole("menuitem", { name: "Quick look", exact: true }).tap();
    await expect(page.getByTestId("quicklook-name")).toHaveText("notes.txt");
    await page.getByTestId("quicklook-close").tap();

    // Open: the raw file in a new tab.
    const popup = page.waitForEvent("popup");
    await (await openMenu(page, "notes.txt")).getByRole("menuitem", { name: "Open", exact: true }).tap();
    const tab = await popup;
    await expect.poll(() => tab.url()).toContain(encodeURIComponent("notes.txt").replace(/%20/g, "%20"));
    await tab.close();
  });

  test("a tap on a name opens it, not a download: a file in quick look, a folder by navigating", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "tap-me.txt");
    const sub = path.join(scratch, "inner");
    writeFileSync(file, "tap\n");
    mkdirSync(sub);
    const downloads: string[] = [];
    page.on("download", (d) => downloads.push(d.suggestedFilename()));
    await openFolder(page, "node-a", scratch);

    // The name is still a real download link (for "Save link as" and drag-out); a tap doesn't follow it.
    const link = rowFor(page, file).locator("a.entry-name");
    await expect(link).toHaveAttribute("href", /\/raw\/.*tap-me\.txt\?download=1$/);
    await link.tap();
    await expect(page.getByTestId("quicklook-name")).toHaveText("tap-me.txt");
    await page.getByTestId("quicklook-close").tap();
    await expect(page.getByTestId("quicklook")).toHaveCount(0);

    await rowFor(page, sub).locator("a.entry-name").tap();
    await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", sub)}$`));
    await page.waitForTimeout(500);
    expect(downloads).toEqual([]);
  });

  test("downloads a file from its menu", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "get-me.txt");
    writeFileSync(file, "download me\n");
    await openFolder(page, "node-a", scratch);

    const menu = await openMenu(page, "get-me.txt");
    const downloading = page.waitForEvent("download");
    await menu.getByRole("menuitem", { name: "Download", exact: true }).tap();
    const download = await downloading;
    expect(download.suggestedFilename()).toBe("get-me.txt");
    const saved = await download.path();
    expect(readFileSync(saved, "utf8")).toBe("download me\n");
  });

  test("renames with the inline field and the on-screen keyboard's Enter", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const from = path.join(scratch, "before.txt");
    const to = path.join(scratch, "after.txt");
    writeFileSync(from, "keep\n");
    await openFolder(page, "node-a", scratch);

    await (await openMenu(page, "before.txt")).getByRole("menuitem", { name: "Rename", exact: true }).tap();
    const input = page.getByRole("textbox", { name: "New name for before.txt" });
    await expect(input).toBeFocused();
    // The field is on screen, not hidden by a layout jump.
    await expect(input).toBeInViewport();
    expect((await input.evaluate((el) => getComputedStyle(el).fontSize))).toBe("16px");
    await expectNoOverflow(page);
    await input.fill("after.txt");
    await page.keyboard.press("Enter");
    await expect(rowFor(page, to)).toBeVisible();
    await expect(rowFor(page, from)).toHaveCount(0);
    expect(existsSync(to)).toBe(true);
    expect(existsSync(from)).toBe(false);
  });

  test("moves a file to the trash from its menu, and finds it in the trash", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const name = `${scratchName("gone")}.txt`;
    const file = path.join(scratch, name);
    writeFileSync(file, "bye\n");
    await openFolder(page, "node-a", scratch);

    await (await openMenu(page, name)).getByRole("menuitem", { name: "Move to trash", exact: true }).tap();
    await expect(rowFor(page, file)).toHaveCount(0);
    expect(existsSync(file)).toBe(false);

    await page.goto("/trash");
    const item = page
      .locator('[data-testid="trash-node"][data-node="node-a"]')
      .getByTestId("trash-item")
      .filter({ hasText: name });
    await expect(item).toBeVisible();
    await expectNoOverflow(page);
  });

  test("the grid view has the same actions button on every tile", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "tile.txt");
    writeFileSync(file, "x\n");
    await openFolder(page, "node-a", scratch);
    await page.getByRole("button", { name: "Grid view" }).tap();
    await expect(tileFor(page, file)).toBeVisible();
    await expectNoOverflow(page);
    const menu = await openMenu(page, "tile.txt");
    await menu.getByRole("menuitem", { name: "Rename", exact: true }).tap();
    await expect(page.getByRole("textbox", { name: "New name for tile.txt" })).toBeFocused();
    await expectNoOverflow(page);
  });
});

test.describe("copy to another node", () => {
  test("copies a file to a folder on node-b through the picker, and the bytes arrive", async ({ page }) => {
    const src = newScratch(NODE_A_DIR);
    const destRoot = newScratch(NODE_B_DIR);
    const dest = path.join(destRoot, "landing");
    mkdirSync(dest, { recursive: true });
    const name = "carry-me.bin";
    const bytes = randomBytes(200_000);
    writeFileSync(path.join(src, name), bytes);
    await openFolder(page, "node-a", src);

    const menu = await openMenu(page, name);
    await menu.getByRole("menuitem", { name: "Copy to…", exact: true }).tap();
    const picker = page.getByRole("dialog", { name: "Copy to" });
    await expect(picker).toBeVisible();
    await expectNoOverflow(page);

    // node-b is online, so it can be chosen. (That an offline node can't be is covered by the unit
    // test: another spec takes node-c down, and this one must not depend on when that happens.)
    const select = picker.getByRole("combobox", { name: "Destination node" });
    await expect(select.locator("option", { hasText: "node-b" })).toBeEnabled();
    await select.selectOption("node-b");

    // Walk to the landing folder from node-b's root.
    const folders = picker.getByRole("group", { name: "Folders" });
    for (const segment of dest.split("/").filter(Boolean)) {
      await folders.getByRole("button", { name: segment, exact: true }).tap();
    }
    await expect(picker.getByRole("navigation", { name: "Destination folder" })).toContainText("landing");
    await expectNoOverflow(page);
    await expectTouchTargets(picker);

    await picker.getByRole("button", { name: "Copy here", exact: true }).tap();
    await expect(picker).toHaveCount(0);
    await expect.poll(() => existsSync(path.join(dest, name)), { timeout: 30_000 }).toBe(true);
    await expect.poll(() => readFileSync(path.join(dest, name)).equals(bytes), { timeout: 30_000 }).toBe(true);
    // A copy leaves the original.
    expect(existsSync(path.join(src, name))).toBe(true);
  });

  test("moves a file into a new folder on the same node", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const file = path.join(scratch, "mover.txt");
    writeFileSync(file, "move me\n");
    await openFolder(page, "node-a", scratch);

    await (await openMenu(page, "mover.txt")).getByRole("menuitem", { name: "Move to…", exact: true }).tap();
    const picker = page.getByRole("dialog", { name: "Move to" });
    await expect(picker).toBeVisible();
    // Moving into the folder it is already in does nothing, and the dialog says so.
    await expect(picker.getByRole("button", { name: "Move here", exact: true })).toBeDisabled();
    await expect(picker.getByRole("status")).toContainText("already in this folder");

    await picker.getByRole("button", { name: "New folder", exact: true }).tap();
    const field = picker.getByRole("textbox", { name: "New folder name" });
    await field.fill("Landing");
    await picker.getByRole("button", { name: "Create", exact: true }).tap();
    await expect(picker.getByRole("navigation", { name: "Destination folder" })).toContainText("Landing");
    await expectNoOverflow(page);
    await picker.getByRole("button", { name: "Move here", exact: true }).tap();
    await expect(picker).toHaveCount(0);
    await expect.poll(() => existsSync(path.join(scratch, "Landing", "mover.txt"))).toBe(true);
    expect(existsSync(file)).toBe(false);
    await expect(rowFor(page, file)).toHaveCount(0);
  });
});

test.describe("select mode", () => {
  test("taps toggle rows, the bar counts and acts, nothing scrolls sideways", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    const names = ["one.txt", "two.txt", "three.txt"];
    for (const n of names) writeFileSync(path.join(scratch, n), `${n}\n`);
    await openFolder(page, "node-a", scratch);

    const toggle = page.getByRole("button", { name: "Select", exact: true });
    await expect(toggle).toHaveAttribute("aria-pressed", "false");
    await toggle.tap();
    await expect(toggle).toHaveAttribute("aria-pressed", "true");
    const bar = page.getByTestId("selection-bar");
    await expect(bar).toBeVisible();
    await expect(page.getByTestId("select-check")).toHaveCount(3);

    await rowFor(page, path.join(scratch, "one.txt")).tap({ position: { x: 150, y: 20 } });
    await rowFor(page, path.join(scratch, "two.txt")).tap({ position: { x: 150, y: 20 } });
    await expect(page.getByTestId("selection-count")).toHaveText("2 selected");
    // A tap in select mode toggles; it does not open quick look.
    await expect(page.getByTestId("quicklook")).toHaveCount(0);
    await expectNoOverflow(page);
    await expectTouchTargets(bar);

    // Deselect one (a different row than the last tap, so two taps are never read as a double
    // click), select all, then trash two of them from the bar.
    await rowFor(page, path.join(scratch, "one.txt")).tap({ position: { x: 150, y: 20 } });
    await expect(page.getByTestId("selection-count")).toHaveText("1 selected");
    await bar.getByRole("button", { name: "Select all", exact: true }).tap();
    await expect(page.getByTestId("selection-count")).toHaveText("3 selected");
    await rowFor(page, path.join(scratch, "three.txt")).tap({ position: { x: 150, y: 20 } });
    await expect(page.getByTestId("selection-count")).toHaveText("2 selected");

    await bar.getByRole("button", { name: "Move to trash", exact: true }).tap();
    await expect(rowFor(page, path.join(scratch, "one.txt"))).toHaveCount(0);
    await expect(rowFor(page, path.join(scratch, "two.txt"))).toHaveCount(0);
    await expect(rowFor(page, path.join(scratch, "three.txt"))).toBeVisible();
    expect(readdirSync(scratch)).toEqual(["three.txt"]);

    await bar.getByRole("button", { name: "Cancel", exact: true }).tap();
    await expect(bar).toHaveCount(0);
    await expect(toggle).toHaveAttribute("aria-pressed", "false");
  });

  test("the bar's Download takes several files as one zip", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    for (const n of ["a.txt", "b.txt"]) writeFileSync(path.join(scratch, n), `${n}\n`);
    await openFolder(page, "node-a", scratch);
    await page.getByRole("button", { name: "Select", exact: true }).tap();
    await page.getByTestId("selection-bar").getByRole("button", { name: "Select all", exact: true }).tap();
    const downloading = page.waitForEvent("download");
    await page.getByTestId("selection-bar").getByRole("button", { name: "Download", exact: true }).tap();
    const download = await downloading;
    expect(download.suggestedFilename()).toMatch(/\.zip$/);
    const body = readFileSync((await download.path())!);
    expect(body.subarray(0, 4).toString("latin1")).toBe("PK\u0003\u0004");
  });
});

test.describe("search", () => {
  test("searches from the phone's top bar and opens a result's folder with a tap", async ({ page }) => {
    test.setTimeout(150_000);
    await expect
      .poll(
        async () => {
          const res = await page.request.get(`/api/v1/search?q=${encodeURIComponent("q1 report")}`);
          return res.ok() ? ((await res.json()) as { hits: unknown[] }).hits.length : 0;
        },
        { timeout: 90_000, intervals: [500, 1000, 2000] },
      )
      .toBeGreaterThan(0);
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();

    await page.getByTestId("search-open-mobile").tap();
    const dialog = page.getByRole("dialog", { name: "Search" });
    await expect(dialog).toBeVisible();
    await dialog.getByRole("combobox", { name: "Search files and folders" }).fill("q1 report");
    const hit = page.locator(`[data-testid="search-result"][data-path="${NODE_A_DIR}/docs/reports/2024/q1 report.txt"]`);
    await expect(hit).toBeVisible();
    await expectNoOverflow(page);
    await hit.tap();
    await expect(page).toHaveURL(/reports\/2024/);
  });
});

test.describe("phone layout of the browser", () => {
  test("the toolbar wraps inside the screen and the offline badge stays visible", async ({ page }) => {
    const scratch = newScratch(NODE_A_DIR);
    writeFileSync(path.join(scratch, "x.txt"), "x\n");
    await openFolder(page, "node-a", scratch);
    const toolbar = page.getByRole("toolbar", { name: "Folder actions" });
    await expect(toolbar).toBeVisible();
    await expectNoOverflow(page);
    await expectTouchTargets(toolbar);
    // Every control in the toolbar sits inside the viewport width.
    const width = page.viewportSize()!.width;
    for (const b of await toolbar.getByRole("button").all()) {
      const box = await b.boundingBox();
      if (box) expect(box.x + box.width).toBeLessThanOrEqual(width + 1);
    }
    // The list header's sort buttons are tappable too.
    await expectTouchTargets(page.locator(".list-head"));
  });
});

const SHOTS = process.env.KEEPNET_SHOTS;
test.describe("screenshots", () => {
  test.skip(!SHOTS, "set KEEPNET_SHOTS=<dir> to write screenshots");
  const sizes = [
    { w: 390, h: 844 },
    { w: 844, h: 390 },
    { w: 375, h: 667 },
    { w: 667, h: 375 },
  ];
  for (const theme of ["dark", "light"] as const) {
    for (const size of sizes) {
      test(`${theme} ${size.w}x${size.h}`, async ({ page }, info) => {
        await page.addInitScript((t) => localStorage.setItem("keepnet:theme", t), theme);
        await page.setViewportSize({ width: size.w, height: size.h });
        const scratch = newScratch(NODE_A_DIR);
        const longName = "a-rather-long-file-name-for-a-phone-screen-that-has-to-truncate.txt";
        for (const n of ["notes.txt", "photo.png", longName, "report.pdf", "song.mp3"]) writeFileSync(path.join(scratch, n), `${n}\n`);
        mkdirSync(path.join(scratch, "Projects"));
        mkdirSync(path.join(scratch, "Archive"));
        await openFolder(page, "node-a", scratch);
        const dir = path.join(SHOTS!, `${info.project.name}`);
        mkdirSync(dir, { recursive: true });
        const tag = `${theme}-${size.w}x${size.h}`;
        // Let the sheet and dialog finish sliding in before looking at them.
        const shot = async (n: string) => {
          await page.waitForTimeout(450);
          await page.screenshot({ path: path.join(dir, `${tag}-${n}.png`) });
        };

        await expect(rowFor(page, path.join(scratch, "notes.txt"))).toBeVisible();
        await expectNoOverflow(page);
        await shot("list");
        await page.getByRole("button", { name: "Grid view" }).tap();
        await expect(tileFor(page, path.join(scratch, "notes.txt"))).toBeVisible();
        await expectNoOverflow(page);
        await shot("grid");
        await page.getByRole("button", { name: "List view" }).tap();

        await page.getByRole("button", { name: "Actions for notes.txt", exact: true }).tap();
        await expect(page.getByRole("menu")).toBeVisible();
        await expectNoOverflow(page);
        await shot("menu");
        await page.keyboard.press("Escape");
        await expect(page.getByRole("menu")).toHaveCount(0);

        await page.getByRole("button", { name: "Select", exact: true }).tap();
        await rowFor(page, path.join(scratch, "notes.txt")).tap({ position: { x: 100, y: 15 } });
        await rowFor(page, path.join(scratch, "photo.png")).tap({ position: { x: 100, y: 15 } });
        await expectNoOverflow(page);
        await shot("select");
        await page.getByTestId("selection-bar").getByRole("button", { name: "Copy to…", exact: true }).tap();
        await expect(page.getByRole("dialog", { name: "Copy to" })).toBeVisible();
        await expectNoOverflow(page);
        await shot("picker");
        await page.getByRole("dialog", { name: "Copy to" }).getByRole("button", { name: "New folder", exact: true }).tap();
        await shot("picker-new-folder");
        await page.getByRole("dialog", { name: "Copy to" }).getByRole("button", { name: "Cancel" }).last().tap();
        await page.getByTestId("selection-bar").getByRole("button", { name: "Cancel", exact: true }).tap();

        await (async () => {
          await page.getByRole("button", { name: "Actions for report.pdf", exact: true }).tap();
          await page.getByRole("menuitem", { name: "Rename", exact: true }).tap();
          await expect(page.getByRole("textbox", { name: /New name for/ })).toBeFocused();
          await shot("rename");
        })();
      });
    }
  }
});
