// Starred (the API's "pins"): star a folder from the toolbar, a file from its actions menu and
// another with the S key. They show up in the sidebar, on Home and on /starred, survive a reload,
// a starred file opens in the viewer from /starred, and "Remove from Starred" takes them away.
// The old /pinned address still opens the page.
import { expect, test, type APIRequestContext, type Page } from "@playwright/test";
import { CSRF, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
/** The link a starred file has: its folder, with the hint that opens it in the viewer. */
const openFileHrefFor = (node: string, p: string) => `${browseUrl(node, p.slice(0, p.lastIndexOf("/")))}?open=${encodeURIComponent(p)}`;
const ABOUT = `${DOCS}/about.txt`;
const NOTES = `${DOCS}/Café notes.md`;

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const starredRow = (page: Page, name: string) => page.locator('[data-testid="starred-row"]').filter({ has: page.locator(".starred-name", { hasText: new RegExp(`^${name}$`) }) });
const sidebarItem = (page: Page, name: string) => page.getByTestId("sidebar-starred").getByTestId("starred-item").filter({ hasText: name });
const homeItem = (page: Page, name: string) => page.getByTestId("home-starred").getByTestId("home-starred-item").filter({ hasText: name });

/** Takes every star off, through the API (the hub keeps them between specs). */
async function clearStars(request: APIRequestContext): Promise<void> {
  const res = await request.get("/api/v1/pins");
  const { pins } = (await res.json()) as { pins: { id: number }[] };
  for (const p of pins) await request.delete(`/api/v1/pins/${p.id}`, { headers: CSRF });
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

test("a folder from the toolbar, a file from its menu and a file with S all land in the sidebar, Home and Starred, and survive a reload", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await expect(row(page, ABOUT)).toBeVisible();

  // The folder, from the toolbar.
  const toggle = page.getByTestId("star-folder");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  await expect(sidebarItem(page, "docs")).toBeVisible();

  // A file, from its actions menu: the badge shows after the name.
  await row(page, ABOUT).hover();
  await page.getByRole("button", { name: "Actions for about.txt" }).click();
  await page.getByRole("menuitem", { name: "Star", exact: true }).click();
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await expect(page.getByText("Added “about.txt” to Starred")).toBeVisible();

  // Another file, with S.
  await row(page, NOTES).locator(".cell-kind").click();
  await page.keyboard.press("s");
  await expect(row(page, NOTES).getByTestId("star-badge")).toBeVisible();
  await expect(page.getByText("Added “Café notes.md” to Starred")).toBeVisible();

  // Sidebar: the folder and both files; a file's link opens it in its folder.
  await expect(page.getByTestId("sidebar-starred").getByTestId("starred-item")).toHaveCount(3);
  await expect(sidebarItem(page, "about.txt")).toHaveAttribute("href", openFileHrefFor("node-a", ABOUT));
  await expect(sidebarItem(page, "docs")).toHaveAttribute("href", browseUrl("node-a", DOCS));

  // Home.
  await page.goto("/");
  await expect(page.getByTestId("home-starred").getByTestId("home-starred-item")).toHaveCount(3);
  await expect(homeItem(page, "docs")).toHaveAttribute("href", browseUrl("node-a", DOCS));
  await expect(homeItem(page, "about.txt")).toHaveAttribute("data-kind", "file");

  // The Starred page, and again after a reload.
  await page.goto("/starred");
  await expect(page.getByTestId("starred-page")).toBeVisible();
  await expect(page.getByTestId("starred-row")).toHaveCount(3);
  await page.reload();
  await expect(page.getByTestId("starred-row")).toHaveCount(3);
  await expect(starredRow(page, "docs")).toHaveAttribute("data-kind", "dir");
  await expect(starredRow(page, "about.txt")).toHaveAttribute("data-kind", "file");
  await expect(page.getByTestId("sidebar-starred").getByTestId("starred-item")).toHaveCount(3);

  // Back in the folder the badges are still there.
  await page.goto(browseUrl("node-a", DOCS));
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await expect(row(page, NOTES).getByTestId("star-badge")).toBeVisible();
});

test("S on a starred file takes the star off again, and on several it stars all or none", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await row(page, ABOUT).locator(".cell-kind").click();
  await page.keyboard.press("s");
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await page.keyboard.press("s");
  await expect(row(page, ABOUT).getByTestId("star-badge")).toHaveCount(0);

  await row(page, ABOUT).locator(".cell-kind").click();
  await row(page, NOTES).locator(".cell-kind").click({ modifiers: ["ControlOrMeta"] });
  await page.keyboard.press("s");
  await expect(page.getByText("Added 2 items to Starred")).toBeVisible();
  await expect(page.getByTestId("star-badge")).toHaveCount(2);
  await page.keyboard.press("s");
  await expect(page.getByText("Removed 2 items from Starred")).toBeVisible();
  await expect(page.getByTestId("star-badge")).toHaveCount(0);
});

test("a starred file opens in the viewer from the Starred page, and Remove from Starred takes it away", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await row(page, ABOUT).locator(".cell-kind").click();
  await page.keyboard.press("s");
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();

  await page.goto("/starred");
  const about = starredRow(page, "about.txt");
  await expect(about).toBeVisible();
  // A click only selects; a double-click opens the viewer over the list.
  await about.locator(".starred-open").click();
  await expect(about.locator(".starred-open")).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  await about.locator(".starred-open").dblclick();
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  await expect(page.getByTestId("starred-list")).toBeVisible();

  // Remove it from the row's menu: gone from the page, the sidebar and (after a reload) for good.
  await about.getByRole("button", { name: "Actions for about.txt" }).click();
  await page.getByRole("menuitem", { name: "Remove from Starred" }).click();
  await expect(about).toHaveCount(0);
  await expect(page.getByTestId("starred-empty")).toBeVisible();
  await expect(page.getByTestId("sidebar-starred")).toHaveCount(0);
  await page.reload();
  await expect(page.getByTestId("starred-empty")).toBeVisible();
});

test("a starred folder navigates, and Show in folder goes to the folder of a file", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await page.getByTestId("star-folder").click();
  await row(page, ABOUT).locator(".cell-kind").click();
  await page.keyboard.press("s");
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();

  await page.goto("/starred");
  await starredRow(page, "about.txt").getByRole("button", { name: "Actions for about.txt" }).click();
  await page.getByRole("menuitem", { name: "Show in folder" }).click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));

  await page.goto("/starred");
  await starredRow(page, "docs").locator(".starred-open").dblclick();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
});

test("a starred file opens in the viewer from Home too", async ({ page }) => {
  await page.goto(browseUrl("node-a", DOCS));
  await row(page, ABOUT).locator(".cell-kind").click();
  await page.keyboard.press("s");
  await expect(row(page, ABOUT).getByTestId("star-badge")).toBeVisible();
  await page.goto("/");
  await homeItem(page, "about.txt").click();
  await expect(page.getByTestId("quicklook-name")).toHaveText("about.txt");
});

test("the old /pinned address still opens the Starred page", async ({ page }) => {
  await page.goto("/pinned");
  await expect(page.getByTestId("starred-page")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Starred", level: 1 })).toBeVisible();
  await expect(page.getByTestId("starred-empty")).toBeVisible();
});
