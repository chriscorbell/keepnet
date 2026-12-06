// Places in the sidebar: a machine opens at its start folder (the agent's, or the owner's own),
// and expands to the places its agent reports (here node-a's "Media" folder).
import { expect, test, type Page } from "@playwright/test";
import { CSRF, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const MEDIA = `${NODE_A_DIR}/media`;
const DOCS = `${NODE_A_DIR}/docs`;

const nodeItem = (page: Page, name: string) => page.locator(`[data-testid="node-item"][data-node="${name}"]`);
const placeList = (page: Page, name: string) => page.locator(`[data-testid="place-list"][data-node="${name}"]`);

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("clicking a machine opens its start folder, and the breadcrumb still goes up to /", async ({ page }) => {
  await page.goto("/");
  await nodeItem(page, "node-a").click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", NODE_A_DIR)}$`));

  // The first crumb is the machine itself (the fixture folder's own name is node-a too).
  await page.getByRole("navigation", { name: "Breadcrumb" }).getByRole("link", { name: "node-a" }).first().click();
  await expect(page).toHaveURL(/\/n\/node-a\/?$/);
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toBeVisible();
});

test("the open machine shows its places; Media navigates and is the current item", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  const list = placeList(page, "node-a");
  await expect(list).toBeVisible();
  const media = list.getByTestId("place-item").filter({ hasText: "Media" });
  await expect(media).toHaveAttribute("href", browseUrl("node-a", MEDIA));
  await expect(media).not.toHaveAttribute("aria-current", "page");
  await expect(nodeItem(page, "node-a")).toHaveAttribute("aria-current", "page");

  await media.click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", MEDIA)}$`));
  await expect(media).toHaveAttribute("aria-current", "page");
  await expect(nodeItem(page, "node-a")).not.toHaveAttribute("aria-current", "page");
  // The folder on screen is the place.
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("media");
});

test("other machines expand from their chevron, and what the owner chose is remembered", async ({ page }) => {
  await page.goto(browseUrl("node-a", NODE_A_DIR));
  await expect(placeList(page, "node-b")).toHaveCount(0);
  await page.getByRole("button", { name: "Expand places on node-b" }).click();
  await expect(placeList(page, "node-b").getByTestId("place-item").filter({ hasText: "Big folder" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Collapse places on node-b" })).toHaveAttribute("aria-expanded", "true");

  // Close the open machine's list, reload: both stay as left.
  await page.getByRole("button", { name: "Collapse places on node-a" }).click();
  await expect(placeList(page, "node-a")).toHaveCount(0);
  await page.reload();
  await expect(placeList(page, "node-b")).toBeVisible();
  await expect(placeList(page, "node-a")).toHaveCount(0);
});

test("a start folder the owner set wins over the machine's own", async ({ page }) => {
  const nodes = (await (await page.request.get("/api/v1/nodes")).json()) as { nodes: { id: string; name: string }[] };
  const a = nodes.nodes.find((n) => n.name === "node-a")!;
  const res = await page.request.patch("/api/v1/prefs", { headers: CSRF, data: { start_folders: { [a.id]: DOCS } } });
  expect(res.status(), await res.text()).toBe(200);

  await page.goto("/");
  await expect(nodeItem(page, "node-a")).toHaveAttribute("href", browseUrl("node-a", DOCS));
  await nodeItem(page, "node-a").click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));

  // The Home card goes there too.
  await page.goto("/");
  await expect(page.locator('[data-testid="machine-card"][data-node="node-a"]').getByTestId("machine-link")).toHaveAttribute("href", browseUrl("node-a", DOCS));
  // node-b is untouched.
  await expect(nodeItem(page, "node-b")).toHaveAttribute("href", browseUrl("node-b", `${NODE_A_DIR.replace(/node-a$/, "node-b")}`));
});
