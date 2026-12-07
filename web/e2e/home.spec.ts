// Home (`/`): the machines with their status, the starred items and the recent files from every
// machine. A click selects a recent file, a double-click or Enter opens quick look, "Show in folder"
// goes to its folder, and a machine card opens the machine at its start folder.
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";
import { CSRF, NODE_A_DIR, browseUrl, pinFolder, resetPrefs, signedIn, unpin } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
const ABOUT = `${DOCS}/about.txt`;
const NOTES = `${DOCS}/Café notes.md`;
const ITEM = `${DOCS}/item-1.txt`;

const card = (page: Page, p: string) => page.locator(`[data-testid="recent-card"][data-path="${p}"]`);
const quickLook = (page: Page) => page.getByTestId("quicklook");

async function record(request: APIRequestContext, wirePath: string): Promise<void> {
  const res = await request.post("/api/v1/recent", { headers: CSRF, data: { node: "node-a", path: wirePath, action: "previewed" } });
  expect(res.status(), await res.text()).toBeLessThan(300);
}

let pinId = 0;

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
  // Oldest first: About ends up newest.
  for (const p of [ITEM, NOTES, ABOUT]) {
    await record(page.request, p);
    await page.waitForTimeout(15);
  }
  pinId = await pinFolder(page.request, "node-a", DOCS);
});

test.afterEach(async ({ page }) => {
  await unpin(page.request, pinId);
  await resetPrefs(page.request);
});

test("Home is the landing page: machines, starred items and recent files", async ({ page }) => {
  await page.goto("/");
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByTestId("topbar")).toBeVisible();

  for (const name of ["node-a", "node-b"]) {
    const machine = page.locator(`[data-testid="machine-card"][data-node="${name}"]`);
    await expect(machine).toBeVisible();
    await expect(machine.getByTestId("machine-status")).toHaveText("Online");
    await expect(machine.getByRole("progressbar").first()).toBeVisible();
  }

  const pin = page.getByTestId("home-starred-item").filter({ hasText: "docs" });
  await expect(pin).toHaveAttribute("href", browseUrl("node-a", DOCS));

  await expect(card(page, ABOUT)).toBeVisible();
  await expect(card(page, NOTES)).toBeVisible();
  // Newest first.
  const paths = await page.getByTestId("recent-card").evaluateAll((els) => els.map((e) => e.getAttribute("data-path")));
  expect(paths.indexOf(ABOUT)).toBeLessThan(paths.indexOf(NOTES));
  expect(paths.indexOf(NOTES)).toBeLessThan(paths.indexOf(ITEM));
});

test("a click selects a recent file, a double-click opens quick look, Escape closes it", async ({ page }) => {
  await page.goto("/");
  const about = card(page, ABOUT);
  await about.locator(".rc-open").click();
  await expect(about.locator(".rc-open")).toHaveAttribute("aria-pressed", "true");
  await expect(about).toHaveClass(/is-selected/);
  await expect(quickLook(page)).toHaveCount(0);

  await card(page, NOTES).locator(".rc-open").click();
  await expect(about.locator(".rc-open")).toHaveAttribute("aria-pressed", "false");
  await expect(card(page, NOTES).locator(".rc-open")).toHaveAttribute("aria-pressed", "true");

  await about.locator(".rc-open").dblclick();
  await expect(quickLook(page)).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.keyboard.press("Escape");
  await expect(quickLook(page)).toHaveCount(0);
});

test("Enter opens quick look and the arrow keys step to the next recent file", async ({ page }) => {
  await page.goto("/");
  const about = card(page, ABOUT).locator(".rc-open");
  await about.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.getByTestId("quicklook-next").click();
  await expect(page.getByTestId("quicklook-name")).not.toHaveText("about.txt");
  await page.getByTestId("quicklook-prev").click();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.getByTestId("quicklook-close").click();
  await expect(quickLook(page)).toHaveCount(0);
});

test("Show in folder goes to the folder, from the link and from the menu", async ({ page }) => {
  await page.goto("/");
  await card(page, ABOUT).getByTestId("recent-folder-link").click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));

  await page.goto("/");
  await card(page, NOTES).click({ button: "right" });
  await page.getByRole("menuitem", { name: "Show in folder" }).click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
});

test("a machine card opens the machine at its start folder", async ({ page }) => {
  await page.goto("/");
  await page.locator('[data-testid="machine-card"][data-node="node-a"]').getByTestId("machine-link").click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", NODE_A_DIR)}$`));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("node-a");
});

test("the Keepnet logo goes back Home", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await page.getByRole("link", { name: "Keepnet home" }).click();
  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByTestId("home-page")).toBeVisible();
});

test("files of an offline machine are dimmed with the reason", async ({ page }) => {
  await page.route("**/api/v1/nodes", async (route) => {
    const res = await route.fetch();
    const body = (await res.json()) as { nodes: { name: string; online: boolean }[] };
    await route.fulfill({ response: res, json: { ...body, nodes: body.nodes.map((n) => (n.name === "node-a" ? { ...n, online: false } : n)) } });
  });
  await page.goto("/");
  const about = card(page, ABOUT);
  await expect(about).toHaveClass(/is-dim/);
  await expect(about.getByTestId("recent-when")).toHaveText("node-a is offline");
  await expect(page.locator('[data-testid="machine-card"][data-node="node-a"]').getByTestId("machine-status")).toContainText("Offline");
  // It still opens in quick look, and says the machine is offline instead of showing the file.
  await about.locator(".rc-open").dblclick();
  await expect(quickLook(page)).toBeVisible();
});
