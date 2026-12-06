// Home on a phone: no sideways scrolling, everything works by tapping, big enough touch targets,
// and the drawer lists a machine's places.
import { expect, test, type Page } from "@playwright/test";
import { CSRF, NODE_A_DIR, browseUrl, pinFolder, resetPrefs, signedIn, unpin } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
const ABOUT = `${DOCS}/about.txt`;
const MEDIA = `${NODE_A_DIR}/media`;
const MIN = 44;

const card = (page: Page, p: string) => page.locator(`[data-testid="recent-card"][data-path="${p}"]`);

async function noSidewaysScroll(page: Page): Promise<void> {
  const o = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, client: document.documentElement.clientWidth, body: document.body.scrollWidth }));
  expect(o.scroll).toBeLessThanOrEqual(o.client);
  expect(o.body).toBeLessThanOrEqual(o.client);
  const home = await page.getByTestId("home-page").evaluate((el) => ({ scroll: el.scrollWidth, client: el.clientWidth }));
  expect(home.scroll).toBeLessThanOrEqual(home.client);
}

let pinId = 0;
test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
  const res = await page.request.post("/api/v1/recent", { headers: CSRF, data: { node: "node-a", path: ABOUT, action: "previewed" } });
  expect(res.status(), await res.text()).toBeLessThan(300);
  pinId = await pinFolder(page.request, "node-a", DOCS);
});
test.afterEach(async ({ page }) => {
  await unpin(page.request, pinId);
  await resetPrefs(page.request);
});

test("Home fits the screen and has no desktop header", async ({ page }) => {
  await page.goto("/");
  await expect(card(page, ABOUT)).toBeVisible();
  await expect(page.locator('[data-testid="machine-card"][data-node="node-a"]')).toBeVisible();
  await expect(page.getByTestId("topbar")).toHaveCount(0);
  await noSidewaysScroll(page);
  for (const theme of ["dark", "light"]) {
    await page.evaluate((t) => (document.documentElement.dataset.theme = t), theme);
    await noSidewaysScroll(page);
  }
  // Every control on the page is a real touch target.
  const small = await page.getByTestId("home-page").evaluate((root, min) => {
    const out: string[] = [];
    for (const el of root.querySelectorAll<HTMLElement>("button, .chip, .mcard-link")) {
      const r = el.getBoundingClientRect();
      if (r.width === 0 || r.height === 0) continue;
      if (r.width < min - 0.5 || r.height < min - 0.5) out.push(`${el.className} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    return out;
  }, MIN);
  expect(small).toEqual([]);
});

test("a tap opens a recent file in quick look, and the menu shows it in its folder", async ({ page }) => {
  await page.goto("/");
  await card(page, ABOUT).locator(".rc-open").tap();
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.getByTestId("quicklook-close").tap();
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  await card(page, ABOUT).getByRole("button", { name: "Actions for about.txt" }).tap();
  await page.getByRole("menuitem", { name: "Show in folder" }).tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
});

test("a machine card and a pinned folder open by tapping", async ({ page }) => {
  await page.goto("/");
  await page.getByTestId("home-pin").filter({ hasText: "docs" }).tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
  await page.goto("/");
  await page.locator('[data-testid="machine-card"][data-node="node-a"]').getByTestId("machine-link").tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", NODE_A_DIR)}$`));
});

test("the drawer lists a machine's places", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await page.getByRole("button", { name: "Open menu" }).tap();
  const list = page.locator('[data-testid="place-list"][data-node="node-a"]');
  await expect(list).toBeVisible();
  const media = list.getByTestId("place-item").filter({ hasText: "Media" });
  const box = (await media.boundingBox())!;
  expect(box.height).toBeGreaterThanOrEqual(MIN - 0.5);
  const chevron = page.getByRole("button", { name: "Collapse places on node-a" });
  const cbox = (await chevron.boundingBox())!;
  expect(cbox.width).toBeGreaterThanOrEqual(MIN - 0.5);
  expect(cbox.height).toBeGreaterThanOrEqual(MIN - 0.5);
  await media.tap();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", MEDIA)}$`));
});
