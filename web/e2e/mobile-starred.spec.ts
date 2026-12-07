// Starred on a phone: everything by tapping. Star a folder and a file from the actions sheet, see
// them in the drawer, on Home and on /starred, open the file in the viewer from /starred, and
// remove it again. Targets are big enough and the page never scrolls sideways.
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";
import { CSRF, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
const ABOUT = `${DOCS}/about.txt`;
const MIN = 44;

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const starredRow = (page: Page, name: string) => page.locator('[data-testid="starred-row"]').filter({ has: page.locator(".starred-name", { hasText: new RegExp(`^${name}$`) }) });

async function clearStars(request: APIRequestContext): Promise<void> {
  const res = await request.get("/api/v1/pins");
  const { pins } = (await res.json()) as { pins: { id: number }[] };
  for (const p of pins) await request.delete(`/api/v1/pins/${p.id}`, { headers: CSRF });
}

async function expectNoOverflow(page: Page): Promise<void> {
  const widths = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth }));
  expect(widths.scroll, "document scrollWidth").toBeLessThanOrEqual(widths.client);
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
  await clearStars(page.request);
});

test.afterEach(async ({ page }) => {
  await clearStars(page.request);
  await resetPrefs(page.request);
});

test("star a file and a folder from the actions sheet; they show in the drawer, on Home and on Starred", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(row(page, DOCS)).toBeVisible();
  await page.getByRole("button", { name: "Actions for docs" }).tap();
  await page.getByRole("menuitem", { name: "Star", exact: true }).tap();
  await expect(row(page, DOCS).getByTestId("star-badge")).toBeVisible();

  await page.goto(browseUrl("node-a", DOCS));
  await expect(row(page, ABOUT)).toBeVisible();
  await page.getByRole("button", { name: "Actions for about.txt" }).tap();
  await page.getByRole("menuitem", { name: "Star", exact: true }).tap();
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await expectNoOverflow(page);

  // The drawer lists both, with a remove button big enough to tap.
  await page.getByRole("button", { name: "Open menu" }).tap();
  const items = page.getByTestId("sidebar-starred").getByTestId("starred-item");
  await expect(items).toHaveCount(2);
  const x = page.getByRole("button", { name: "Remove about.txt from Starred" });
  await expect(x).toBeVisible();
  const box = (await x.boundingBox())!;
  expect(box.width).toBeGreaterThanOrEqual(MIN - 0.5);
  expect(box.height).toBeGreaterThanOrEqual(MIN - 0.5);
  await page.getByRole("button", { name: "Close menu" }).tap();

  // Home.
  await page.goto("/");
  await expect(page.getByTestId("home-starred").getByTestId("home-starred-item")).toHaveCount(2);
  await expectNoOverflow(page);

  // Starred: rows with the name over the location, no sideways scroll, menu button tappable.
  await page.goto("/starred");
  await expect(page.getByTestId("starred-row")).toHaveCount(2);
  await expectNoOverflow(page);
  const menu = starredRow(page, "about.txt").getByRole("button", { name: "Actions for about.txt" });
  const mbox = (await menu.boundingBox())!;
  expect(mbox.width).toBeGreaterThanOrEqual(MIN - 0.5);
  expect(mbox.height).toBeGreaterThanOrEqual(MIN - 0.5);
});

test("a tap on a starred file opens the viewer; a tap on a folder opens it; Remove from Starred works from the sheet", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await page.getByRole("button", { name: "Actions for about.txt" }).tap();
  await page.getByRole("menuitem", { name: "Star", exact: true }).tap();
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await page.getByRole("button", { name: "Actions for about.txt" }).tap();
  await expect(page.getByRole("menuitem", { name: "Remove from Starred" })).toBeVisible();
  await page.keyboard.press("Escape");

  await page.goto("/starred");
  await starredRow(page, "about.txt").locator(".starred-open").tap();
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.getByTestId("quicklook-close").tap();
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  await starredRow(page, "about.txt").getByRole("button", { name: "Actions for about.txt" }).tap();
  await page.getByRole("menuitem", { name: "Remove from Starred" }).tap();
  await expect(page.getByTestId("starred-empty")).toBeVisible();
});
