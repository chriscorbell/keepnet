// Storage on a phone: one column, nothing sideways, big touch targets, a tap opens the viewer and
// the row menu is a bottom sheet.
import { expect, test, type Page } from "@playwright/test";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { RANDOM_BIN, row, waitForIndexed } from "./storage-helpers";

const MIN = 44;

async function noSidewaysScroll(page: Page): Promise<void> {
  const o = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth, body: document.body.scrollWidth }));
  expect(o.scroll).toBeLessThanOrEqual(o.client);
  expect(o.body).toBeLessThanOrEqual(o.client);
  const el = await page.getByTestId("storage-page").evaluate((e) => ({ scroll: e.scrollWidth, client: e.clientWidth }));
  expect(el.scroll).toBeLessThanOrEqual(el.client);
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
  await waitForIndexed(page.request, "node-a", RANDOM_BIN);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("Storage fits the screen in both themes and every control is a touch target", async ({ page }) => {
  await page.goto("/storage");
  await expect(page.getByTestId("storage-row").first()).toBeVisible();
  await expect(page.getByTestId("storage-volumes")).toBeVisible();
  await expect(page.getByTestId("topbar")).toHaveCount(0);
  for (const theme of ["dark", "light"]) {
    await page.evaluate((t) => (document.documentElement.dataset.theme = t), theme);
    await noSidewaysScroll(page);
  }
  const small = await page.getByTestId("storage-largest").evaluate((root, min) => {
    const out: string[] = [];
    for (const el of root.querySelectorAll<HTMLElement>("button")) {
      const r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) continue;
      if (r.height < min - 0.5 || r.width < min - 0.5) out.push(`${el.className} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    return out;
  }, MIN);
  expect(small).toEqual([]);
});

test("the machines stack in one column", async ({ page }) => {
  await page.goto("/storage");
  const cards = page.getByTestId("storage-machine-card");
  await expect(cards.nth(1)).toBeVisible();
  const a = await cards.nth(0).boundingBox();
  const b = await cards.nth(1).boundingBox();
  expect(a && b && Math.abs(a.x - b.x) < 2 && b.y > a.y).toBe(true);
});

test("a tap opens a file in the viewer; the menu is a sheet that shows the file in its folder", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.locator(".st-open").tap();
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("random-1mib.bin");
  await page.getByTestId("quicklook-close").tap();
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).tap();
  await expect(page.locator(".entry-menu.is-sheet")).toBeVisible();
  await page.getByRole("menuitem", { name: "Show in folder" }).tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs`)}$`));
});

test("tapping outside the open sheet closes it and does not open the viewer behind it", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).tap();
  await expect(page.locator(".entry-menu.is-sheet")).toBeVisible();
  // The backdrop is above the whole page, rows included: a tap at the top of the screen is "outside".
  await page.locator(".entry-menu-backdrop").tap({ position: { x: 20, y: 20 } });
  await expect(page.locator(".entry-menu")).toHaveCount(0);
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
});

test("a file on an offline machine says Offline in its row", async ({ page }) => {
  await page.route("**/api/v1/nodes", async (route) => {
    const res = await route.fetch();
    const body = (await res.json()) as { nodes: { name: string; online: boolean }[] };
    await route.fulfill({ response: res, json: { ...body, nodes: body.nodes.map((n) => (n.name === "node-a" ? { ...n, online: false } : n)) } });
  });
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  await expect(row(page, RANDOM_BIN).getByTestId("storage-reason")).toBeVisible();
  await expect(row(page, RANDOM_BIN).getByTestId("storage-reason")).toHaveText("Offline");
  await noSidewaysScroll(page);
});

test("the machine filter works with a tap", async ({ page }) => {
  await page.goto("/storage");
  await expect(page.getByTestId("storage-row").first()).toBeVisible();
  await page.getByTestId("storage-node-filter").selectOption("node-b");
  await expect(row(page, RANDOM_BIN)).toHaveCount(0);
  await expect(page.getByTestId("storage-row").first()).toHaveAttribute("data-node", "node-b");
});
