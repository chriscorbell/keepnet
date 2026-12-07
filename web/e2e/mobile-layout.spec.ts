// M6b phone layout: every main screen has no horizontal page scroll in portrait and landscape,
// in both themes, and its visible controls are at least 44 px tall and wide (touch targets).
// Runs in the `mobile-iphone` and `mobile-pixel` Playwright projects (touch, small viewports).
// Screenshots land in web/test-results/mobile-shots/ so a person can look at them.
import { expect, test, type Page, type TestInfo } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { CSRF, FILES, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { setFolderViewPref } from "./folder-helpers";

// Playwright empties test-results/ at the start of a run; KEEPNET_SHOTS_DIR keeps screenshots across runs.
const SHOTS = path.resolve(process.env.KEEPNET_SHOTS_DIR ?? "test-results/mobile-shots");
const MIN = 44;
/** The folder view itself (toolbar, rows, tiles) is checked by mobile-actions.spec.ts. */
const BROWSER = ".main";
const THEMES = ["dark", "light"] as const;

/** Controls that must be at least MIN x MIN under touch. Inline text links are exempt. */
const CONTROLS = [
  "button",
  "input:not([type=hidden]):not([type=file])",
  "select",
  "textarea",
  "summary",
  "[role=button]",
  "[role=menuitem]",
  "[role=option]",
  "a.btn",
  "a.side-link",
  "a.node-item",
  "a.brand",
].join(",");

interface Size {
  name: string;
  width: number;
  height: number;
}

function sizes(page: Page, testInfo: TestInfo): Size[] {
  const vp = page.viewportSize()!;
  const list: Size[] = [
    { name: "portrait", width: vp.width, height: vp.height },
    { name: "landscape", width: vp.height, height: vp.width },
  ];
  if (testInfo.project.name === "mobile-iphone") list.push({ name: "narrow", width: 375, height: 667 });
  return list;
}

async function setTheme(page: Page, theme: string): Promise<void> {
  await page.evaluate((t) => {
    document.documentElement.dataset.theme = t;
  }, theme);
}

interface Small {
  desc: string;
  w: number;
  h: number;
}

/** Visible controls (outside `skip`) smaller than MIN in either direction. */
async function smallControls(page: Page, skip: string): Promise<Small[]> {
  return page.evaluate(
    ({ controls, skip, min }) => {
      const out: { desc: string; w: number; h: number }[] = [];
      for (const el of document.querySelectorAll<HTMLElement>(controls)) {
        if (skip && el.closest(skip)) continue;
        if (el.closest(".visually-hidden, [hidden], [aria-hidden=true]")) continue;
        const cs = getComputedStyle(el);
        if (cs.visibility === "hidden" || cs.display === "none" || Number(cs.opacity) === 0) continue;
        if (el.matches("input[type=checkbox], input[type=radio]") && el.closest("label")) {
          // The label is the tap target.
          const r = el.closest("label")!.getBoundingClientRect();
          if (r.width >= min && r.height >= min) continue;
        }
        const r = el.getBoundingClientRect();
        if (r.width === 0 || r.height === 0) continue;
        // Scrolled out of an overflow container's clip? Still counts; size is what matters.
        if (r.width < min - 0.5 || r.height < min - 0.5) {
          const label = el.getAttribute("aria-label") || el.textContent?.trim().slice(0, 30) || el.className;
          out.push({ desc: `${el.tagName.toLowerCase()}.${String(el.className).slice(0, 40)} "${label}"`, w: Math.round(r.width), h: Math.round(r.height) });
        }
      }
      return out;
    },
    { controls: CONTROLS, skip, min: MIN },
  );
}

interface Check {
  /** Selector whose subtree is exempt from the touch-size check (another builder's screen). */
  skipTouch?: string;
  /** Run before each screenshot (reopen a sheet that a resize closed). */
  settle?: (page: Page) => Promise<void>;
}

/** The shared assertions, in every size and theme, with a screenshot each. */
async function checkLayout(page: Page, testInfo: TestInfo, name: string, check: Check = {}): Promise<void> {
  mkdirSync(SHOTS, { recursive: true });
  for (const size of sizes(page, testInfo)) {
    await page.setViewportSize({ width: size.width, height: size.height });
    for (const theme of THEMES) {
      await setTheme(page, theme);
      await check.settle?.(page);
      await page.waitForTimeout(250);
      const tag = `${name} ${size.name} ${theme} (${size.width}x${size.height})`;
      const overflow = await page.evaluate(() => ({
        scroll: document.documentElement.scrollWidth,
        client: document.documentElement.clientWidth,
        body: document.body.scrollWidth,
      }));
      expect(overflow.scroll, `${tag}: page scrolls sideways`).toBeLessThanOrEqual(overflow.client);
      expect(overflow.body, `${tag}: body scrolls sideways`).toBeLessThanOrEqual(overflow.client);
      const small = await smallControls(page, check.skipTouch ?? "");
      expect(small, `${tag}: controls under ${MIN}px`).toEqual([]);
      await page.screenshot({
        path: path.join(SHOTS, `${testInfo.project.name}-${name.replace(/\W+/g, "-")}-${size.name}-${theme}.png`),
      });
    }
  }
}

const hasMobileBar = async (page: Page) => (await page.locator(".mobilebar").isVisible());

async function openDrawer(page: Page): Promise<void> {
  if (!(await hasMobileBar(page))) return; // Wide landscape keeps the desktop sidebar.
  const btn = page.getByRole("button", { name: "Open menu" });
  if ((await btn.getAttribute("aria-expanded")) !== "true") await btn.click();
  await expect(page.locator(".app.drawer-open")).toBeVisible();
  await page.waitForTimeout(300);
}

test.describe("signed out", () => {
  test("login screen", async ({ page }, testInfo) => {
    await page.goto("/");
    await expect(page.getByRole("button", { name: "Sign in" })).toBeVisible();
    await checkLayout(page, testInfo, "login");
  });

  test("first-run setup screen", async ({ page }, testInfo) => {
    await page.route("**/api/v1/session", async (route) => {
      const res = await route.fetch();
      const body = (await res.json()) as Record<string, unknown>;
      await route.fulfill({ response: res, json: { ...body, setup_required: true, user: null } });
    });
    await page.goto("/");
    await expect(page.getByRole("button", { name: /create|set up/i })).toBeVisible();
    await checkLayout(page, testInfo, "setup");
  });

  test("login: the keyboard-sized viewport keeps the form reachable", async ({ page }) => {
    await page.goto("/");
    const submit = page.getByRole("button", { name: "Sign in" });
    await page.setViewportSize({ width: 667, height: 220 });
    await submit.scrollIntoViewIfNeeded();
    await expect(submit).toBeInViewport();
  });
});

test.describe("signed in", () => {
  test.afterEach(async ({ page }) => {
    await resetPrefs(page.request);
  });

  test.beforeEach(async ({ page }) => {
    await signedIn(page);
    await resetPrefs(page.request);
  });

  test("home: every machine offline lists the machine cards", async ({ page }, testInfo) => {
    await page.route("**/api/v1/nodes", async (route) => {
      const res = await route.fetch();
      const body = (await res.json()) as { nodes: { online: boolean }[] };
      await route.fulfill({ response: res, json: { ...body, nodes: body.nodes.map((n) => ({ ...n, online: false })) } });
    });
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Machines" })).toBeVisible();
    await checkLayout(page, testInfo, "home");
  });

  test("home: no nodes at all", async ({ page }, testInfo) => {
    await page.route("**/api/v1/nodes", async (route) => {
      const res = await route.fetch();
      const body = (await res.json()) as Record<string, unknown>;
      await route.fulfill({ response: res, json: { ...body, nodes: [] } });
    });
    await page.goto("/");
    await expect(page.getByTestId("home-empty")).toBeVisible();
    await checkLayout(page, testInfo, "home-empty");
  });

  // The file browser itself is builder A2's; the shell around it (mobile bar, upload button) is checked here.
  for (const view of ["list", "grid"] as const) {
    test(`browse root of node-a in ${view} view`, async ({ page }, testInfo) => {
      await setFolderViewPref(page.request, "node-a", NODE_A_DIR, view);
      await page.goto(browseUrl("node-a", NODE_A_DIR));
      await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
      await expect(page.getByTestId("file-row").or(page.getByTestId("file-tile")).first()).toBeVisible();
      await checkLayout(page, testInfo, `browse-${view}`, { skipTouch: BROWSER });
    });
  }

  test("drawer: nodes, volume bars, pinned, recent, trash, activity and the account menu", async ({ page }, testInfo) => {
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
    await checkLayout(page, testInfo, "drawer", { settle: openDrawer, skipTouch: BROWSER });
    if (await hasMobileBar(page)) {
      await page.setViewportSize({ width: 390, height: 664 });
      await page.getByRole("button", { name: "Close menu" }).click();
      await expect(page.locator(".app.drawer-open")).toHaveCount(0);
    }
  });

  test("drawer: the account menu opens inside the drawer", async ({ page }, testInfo) => {
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await openDrawer(page);
    await page.locator(".account-menu .menu-trigger").click();
    const menu = page.getByRole("menu");
    await expect(menu).toBeVisible();
    const box = (await menu.boundingBox())!;
    const vp = page.viewportSize()!;
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.y).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(vp.width);
    expect(box.y + box.height).toBeLessThanOrEqual(vp.height);
    await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-account-menu.png`) });
  });

  test("search palette is a full-screen sheet with a close button", async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
    await page.getByRole("button", { name: "Search" }).first().click();
    const input = page.getByRole("combobox", { name: "Search files and folders" });
    await expect(input).toBeVisible();
    await input.fill("item");
    await expect(page.getByTestId("search-result").first()).toBeVisible({ timeout: 60_000 });
    await checkLayout(page, testInfo, "search", { skipTouch: BROWSER });

    await page.setViewportSize({ width: 390, height: 664 });
    // The filter chips open their panels inside the sheet.
    await page.getByRole("button", { name: /Node/ }).first().click();
    await expect(page.locator(".chip-panel")).toBeVisible();
    const panel = (await page.locator(".chip-panel").boundingBox())!;
    expect(panel.x).toBeGreaterThanOrEqual(0);
    expect(panel.x + panel.width).toBeLessThanOrEqual(390);
    await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-search-filter-panel.png`) });
    await page.keyboard.press("Escape");

    // On a phone there is no Escape key: the close button must be there and work.
    await page.getByRole("button", { name: "Close search" }).click();
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test("transfer panel: an upload is a bottom sheet with its actions in reach", async ({ page }, testInfo) => {
    test.setTimeout(90_000);
    const scratch = `e2e-mobile-${randomBytes(4).toString("hex")}`;
    const dir = path.join(FILES, "node-a", scratch);
    mkdirSync(dir, { recursive: true });
    try {
      await page.goto(browseUrl("node-a", dir));
      await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(scratch);
      // The upload button opens the file picker on touch.
      await page.getByRole("button", { name: "Upload" }).click();
      const chooser = page.waitForEvent("filechooser");
      await page.getByRole("menuitem", { name: "Files…" }).click();
      const picker = await chooser;
      await picker.setFiles([
        { name: "a-rather-long-file-name-for-a-narrow-screen-to-truncate-politely.bin", mimeType: "application/octet-stream", buffer: randomBytes(300_000) },
        { name: "second.txt", mimeType: "text/plain", buffer: Buffer.from("hello\n") },
      ]);
      const panel = page.getByRole("region", { name: "Transfers" });
      await expect(panel).toBeVisible();
      await expect(panel.getByTestId("transfer-job").first()).toBeVisible();
      await checkLayout(page, testInfo, "transfers", { skipTouch: BROWSER });
      // Collapsed pill is a big enough target and does not sit under the home indicator.
      await page.setViewportSize({ width: 390, height: 664 });
      await page.getByRole("button", { name: "Collapse transfers" }).click();
      await expect(page.locator(".transfers.is-collapsed")).toBeVisible();
      await checkLayout(page, testInfo, "transfers-collapsed", { skipTouch: BROWSER });
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("upload button opens the file picker from the toolbar", async ({ page }) => {
    const scratch = `e2e-mobile-${randomBytes(4).toString("hex")}`;
    const dir = path.join(FILES, "node-a", scratch);
    mkdirSync(dir, { recursive: true });
    try {
      await page.goto(browseUrl("node-a", dir));
      const btn = page.getByRole("button", { name: "Upload" });
      await expect(btn).toBeVisible();
      await expect(btn).toBeInViewport();
      const box = (await btn.boundingBox())!;
      expect(box.height).toBeGreaterThanOrEqual(MIN);
      await btn.click();
      const chooser = page.waitForEvent("filechooser");
      await page.getByRole("menuitem", { name: "Files…" }).click();
      expect(await chooser).toBeTruthy();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("trash with an item", async ({ page }, testInfo) => {
    const name = `e2e-mobile-trash-${randomBytes(3).toString("hex")}-a-name-that-is-long-enough-to-need-truncating.txt`;
    const file = path.join(FILES, "node-a", name);
    writeFileSync(file, "x\n");
    try {
      const res = await page.request.post("/api/v1/nodes/node-a/trash", { headers: CSRF, data: { paths: [file] } });
      expect(res.status(), await res.text()).toBeLessThan(300);
      await page.goto("/trash");
      await expect(page.getByTestId("trash-item").filter({ hasText: name.slice(0, 30) }).first()).toBeVisible();
      await checkLayout(page, testInfo, "trash");
      // Select an item: the bulk bar appears and stays inside the screen.
      await page.getByTestId("trash-item").first().getByRole("checkbox").check();
      await expect(page.getByRole("toolbar", { name: "Selected items" })).toBeVisible();
      await checkLayout(page, testInfo, "trash-selected");
    } finally {
      rmSync(file, { force: true });
    }
  });

  test("activity", async ({ page }, testInfo) => {
    await page.goto("/audit");
    await expect(page.getByTestId("audit-page")).toBeVisible();
    await expect(page.getByTestId("activity-table")).toBeVisible();
    await checkLayout(page, testInfo, "activity");
  });

  test("admin: nodes, join token and indexing settings", async ({ page }, testInfo) => {
    await page.goto("/admin");
    await expect(page.getByTestId("admin-nodes")).toBeVisible();
    await expect(page.getByTestId("admin-node-row").first()).toBeVisible();
    // Make a join command (long copy block) appear.
    await page.getByRole("button", { name: /join (command|token)|generate|create/i }).first().click();
    await expect(page.getByTestId("copy-block-text").first()).toBeVisible();
    await checkLayout(page, testInfo, "admin");
  });

  test("admin: the indexing section's ignore editor and network mounts", async ({ page }, testInfo) => {
    await page.goto("/admin");
    await expect(page.getByTestId("admin-nodes")).toBeVisible();
    const editor = page.locator(".ignore-text").first();
    await editor.scrollIntoViewIfNeeded();
    await expect(editor).toBeVisible();
    await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-admin-ignore-editor.png`) });
  });

  test("starred", async ({ page }, testInfo) => {
    const pin = await page.request.post("/api/v1/pins", { headers: CSRF, data: { node: "node-a", path: `${NODE_A_DIR}/docs` } });
    expect(pin.status()).toBeLessThan(300);
    const { id } = (await pin.json()) as { id: number };
    try {
      await page.goto("/starred");
      await expect(page.getByTestId("starred-page")).toBeVisible();
      await expect(page.getByTestId("starred-list")).toBeVisible();
      await checkLayout(page, testInfo, "starred");
      // Drawer shows the pin with a reachable remove button.
      if (await hasMobileBar(page)) {
        await openDrawer(page);
        const x = page.locator(".pin-item .pin-x").first();
        await expect(x).toBeVisible();
        const box = (await x.boundingBox())!;
        expect(box.width).toBeGreaterThanOrEqual(MIN);
        expect(box.height).toBeGreaterThanOrEqual(MIN);
        await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-drawer-starred.png`) });
      }
    } finally {
      await page.request.delete(`/api/v1/pins/${id}`, { headers: CSRF });
    }
  });

  test("recent", async ({ page }, testInfo) => {
    await page.goto(browseUrl("node-a", `${NODE_A_DIR}/docs`));
    await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("docs");
    await page.goto("/recent");
    await expect(page.getByTestId("recent-page").or(page.getByRole("heading", { name: "Recent" })).first()).toBeVisible();
    await checkLayout(page, testInfo, "recent");
  });

  test("safe areas: nothing sits under the notch or the home indicator", async ({ page }, testInfo) => {
    const cdp = await page.context().newCDPSession(page);
    const inset = { top: 47, bottom: 34, left: 0, right: 0 };
    await cdp.send("Emulation.setSafeAreaInsetsOverride", { insets: inset });
    const scratch = `e2e-mobile-${randomBytes(4).toString("hex")}`;
    const dir = path.join(FILES, "node-a", scratch);
    mkdirSync(dir, { recursive: true });
    try {
      await page.goto(browseUrl("node-a", dir));
      await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(scratch);
      const bar = (await page.locator(".mobilebar").boundingBox())!;
      const menu = (await page.getByRole("button", { name: "Open menu" }).boundingBox())!;
      expect(menu.y, "menu button starts below the notch").toBeGreaterThanOrEqual(inset.top);
      expect(bar.y).toBe(0);

      await page.getByRole("button", { name: "Open menu" }).click();
      await page.waitForTimeout(350);
      const close = (await page.getByRole("button", { name: "Close menu" }).boundingBox())!;
      expect(close.y, "drawer header starts below the notch").toBeGreaterThanOrEqual(inset.top);
      const account = (await page.locator(".account-menu .menu-trigger").boundingBox())!;
      const vh = page.viewportSize()!.height;
      expect(account.y + account.height, "account row clears the home indicator").toBeLessThanOrEqual(vh - inset.bottom);
      await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-safe-area-drawer.png`) });
      await page.getByRole("button", { name: "Close menu" }).click();

      await page.getByRole("button", { name: "Upload" }).click();
      const chooser = page.waitForEvent("filechooser");
      await page.getByRole("menuitem", { name: "Files…" }).click();
      await (await chooser).setFiles([{ name: "safe.txt", mimeType: "text/plain", buffer: Buffer.from("x\n") }]);
      const panel = page.getByRole("region", { name: "Transfers" });
      await expect(panel.getByTestId("transfer-job").first()).toBeVisible();
      const dismiss = (await panel.getByRole("button", { name: /^Dismiss/ }).first().boundingBox())!;
      expect(dismiss.y + dismiss.height, "transfer actions clear the home indicator").toBeLessThanOrEqual(vh - inset.bottom);
      await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-safe-area-transfers.png`) });

      await page.getByRole("button", { name: "Search" }).first().click();
      const field = page.getByRole("combobox", { name: "Search files and folders" });
      // The sheet slides in; measure once it has settled.
      await expect
        .poll(async () => (await field.boundingBox())?.y ?? -1, { message: "search field starts below the notch" })
        .toBeGreaterThanOrEqual(inset.top);
      await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-safe-area-search.png`) });
    } finally {
      await cdp.send("Emulation.setSafeAreaInsetsOverride", { insets: { top: 0, bottom: 0, left: 0, right: 0 } });
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("not found", async ({ page }, testInfo) => {
    await page.goto("/definitely/not/here");
    await expect(page.getByTestId("not-found")).toBeVisible();
    await checkLayout(page, testInfo, "not-found");
  });

  test("conflict and confirm dialogs fit the screen with their buttons reachable", async ({ page }, testInfo) => {
    test.setTimeout(90_000);
    const scratch = `e2e-mobile-${randomBytes(4).toString("hex")}`;
    const dir = path.join(FILES, "node-a", scratch);
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, "clash.txt"), "old\n");
    try {
      await page.goto(browseUrl("node-a", dir));
      await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(scratch);
      await page.getByRole("button", { name: "Upload" }).click();
      const chooser = page.waitForEvent("filechooser");
      await page.getByRole("menuitem", { name: "Files…" }).click();
      await (await chooser).setFiles([{ name: "clash.txt", mimeType: "text/plain", buffer: Buffer.from("new contents\n") }]);
      const dialog = page.getByRole("dialog");
      await expect(dialog).toBeVisible();
      await checkLayout(page, testInfo, "conflict-dialog", {
        skipTouch: BROWSER,
        settle: async (p) => {
          await expect(p.getByRole("dialog")).toBeVisible();
        },
      });
      // Every dialog button is on screen at the smallest size.
      await page.setViewportSize({ width: 667, height: 375 });
      for (const b of await dialog.getByRole("button").all()) {
        await b.scrollIntoViewIfNeeded();
        await expect(b).toBeInViewport();
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
