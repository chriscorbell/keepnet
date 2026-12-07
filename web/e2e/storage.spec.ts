// Storage (`/storage`): disk usage per machine, and the largest files across all of them.
import { expect, test } from "@playwright/test";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { HIDDEN_NOTE, RANDOM_BIN, loadAll, row, sizesOf, waitForIndexed } from "./storage-helpers";

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
  await waitForIndexed(page.request, "node-a", RANDOM_BIN);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("Storage lists the volumes of both machines with used and free space", async ({ page }) => {
  await page.goto("/storage");
  await expect(page.getByTestId("storage-page")).toBeVisible();
  const volumes = page.getByTestId("storage-volumes");
  for (const name of ["node-a", "node-b"]) {
    const card = volumes.locator(`[data-testid="storage-machine-card"][data-node="${name}"]`);
    await expect(card).toBeVisible();
    await expect(card).toHaveAttribute("data-online", "true");
    const volume = card.getByTestId("storage-volume").first();
    await expect(volume.getByTestId("storage-volume-used")).toHaveText(/\d.* used of \d/);
    await expect(volume.getByTestId("storage-volume-free")).toHaveText(/\d.* free/);
    await expect(volume.getByRole("progressbar")).toHaveAttribute("aria-valuenow", /^\d+$/);
  }
  await expect(page.getByTestId("storage-summary")).toContainText(/used of/);
  // A mount point opens its folder.
  await volumes.locator('[data-testid="storage-machine-card"][data-node="node-a"]').getByTestId("storage-volume").first().getByRole("link").click();
  await expect(page).toHaveURL(/\/n\/node-a\//);
});

test("the largest files are listed biggest first, each with its machine, folder and size", async ({ page }) => {
  await page.goto("/storage");
  const rows = page.getByTestId("storage-row");
  await expect(rows.first()).toBeVisible();
  const sizes = await sizesOf(page);
  expect(sizes.length).toBeGreaterThan(3);
  expect(sizes).toEqual([...sizes].sort((a, b) => b - a));

  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await expect(bin).toBeVisible();
  await expect(bin.getByTestId("storage-name")).toHaveText("random-1mib.bin");
  await expect(bin.getByTestId("storage-machine")).toHaveText("node-a");
  await expect(bin.getByTestId("storage-size")).toContainText("1 MB");
  await expect(bin.getByTestId("storage-folder-link")).toHaveAttribute("href", browseUrl("node-a", `${NODE_A_DIR}/docs`));
});

test("the machine filter narrows the list to that machine", async ({ page }) => {
  await page.goto("/storage");
  await expect(page.getByTestId("storage-row").first()).toBeVisible();
  const filter = page.getByTestId("storage-node-filter");
  await expect(filter.locator("option")).toContainText(["All machines", "node-a", "node-b"]);

  await filter.selectOption("node-a");
  await expect(row(page, RANDOM_BIN)).toBeVisible();
  let nodes = await page.getByTestId("storage-row").evaluateAll((els) => els.map((e) => e.getAttribute("data-node")));
  expect(nodes.length).toBeGreaterThan(0);
  expect(new Set(nodes)).toEqual(new Set(["node-a"]));

  await filter.selectOption("node-b");
  await expect(row(page, RANDOM_BIN)).toHaveCount(0);
  await expect(page.getByTestId("storage-row").first()).toBeVisible();
  nodes = await page.getByTestId("storage-row").evaluateAll((els) => els.map((e) => e.getAttribute("data-node")));
  expect(new Set(nodes)).toEqual(new Set(["node-b"]));

  await filter.selectOption("");
  await expect(page.getByTestId("storage-row").first()).toHaveAttribute("data-node", /node-[ab]/);
});

test("a click selects a file, a double-click opens it in the viewer, Escape closes it", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.locator(".st-open").click();
  await expect(bin.locator(".st-open")).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  await bin.locator(".st-open").dblclick();
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(page.getByTestId("quicklook-name")).toHaveText("random-1mib.bin");
  // The list is still there behind it.
  await expect(page).toHaveURL(/\/storage$/);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  await expect(bin.locator(".st-open")).toBeFocused();
});

test("Enter opens the focused file and the arrow keys move between files", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const first = page.getByTestId("storage-row").first();
  await first.locator(".st-open").focus();
  await page.keyboard.press("ArrowDown");
  await expect(page.getByTestId("storage-row").nth(1).locator(".st-open")).toBeFocused();
  await expect(page.getByTestId("storage-row").nth(1).locator(".st-open")).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("quicklook")).toBeVisible();
});

test("Show in folder, from the menu and from the folder link, goes to the folder", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Show in folder" }).click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs`)}$`));

  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  await row(page, RANDOM_BIN).getByTestId("storage-folder-link").click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs`)}$`));
});

test("the row menu stars a file and takes the star back", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).click();
  await page.getByRole("menuitem", { name: "Star" }).click();
  await expect(bin.getByTestId("star-badge")).toBeVisible();
  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).click();
  await page.getByRole("menuitem", { name: "Remove from Starred" }).click();
  await expect(bin.getByTestId("star-badge")).toHaveCount(0);
});

test("a right-click outside the open menu closes it for good, and Escape gives the keyboard back to the row", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await bin.click({ button: "right", position: { x: 200, y: 20 } });
  await expect(page.getByRole("menu")).toBeVisible();
  // Right-clicking the backdrop (over the same row) must not reopen it.
  await page.locator(".entry-menu-backdrop").click({ button: "right", position: { x: 5, y: 5 } });
  await expect(page.getByRole("menu")).toHaveCount(0);
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).click();
  await expect(page.getByRole("menu")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("menu")).toHaveCount(0);
  await expect(bin.locator(".st-open")).toBeFocused();
});

test("the hidden-files preference hides a dotfile, and showing hidden files lists it", async ({ page }) => {
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  await expect(row(page, RANDOM_BIN)).toBeVisible();
  await loadAll(page);
  await expect(row(page, HIDDEN_NOTE)).toHaveCount(0);

  const res = await page.request.patch("/api/v1/prefs", { headers: { "x-keepnet-csrf": "1" }, data: { show_hidden: true } });
  expect(res.status()).toBe(200);
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  await expect(row(page, RANDOM_BIN)).toBeVisible();
  await loadAll(page);
  await expect(row(page, HIDDEN_NOTE)).toBeVisible();
});

test("files of an offline machine are dimmed with the reason, and can't be downloaded or trashed", async ({ page }) => {
  await page.route("**/api/v1/nodes", async (route) => {
    const res = await route.fetch();
    const body = (await res.json()) as { nodes: { name: string; online: boolean }[] };
    await route.fulfill({ response: res, json: { ...body, nodes: body.nodes.map((n) => (n.name === "node-a" ? { ...n, online: false } : n)) } });
  });
  await page.goto("/storage");
  await page.getByTestId("storage-node-filter").selectOption("node-a");
  const bin = row(page, RANDOM_BIN);
  await expect(bin).toHaveClass(/is-dim/);
  await expect(bin.getByTestId("storage-reason")).toHaveText("Offline");
  await expect(page.locator('[data-testid="storage-machine-card"][data-node="node-a"]').getByTestId("storage-last-known")).toContainText("Last known");
  await bin.getByRole("button", { name: "Actions for random-1mib.bin" }).click();
  await expect(page.getByRole("menuitem", { name: "Download" })).toHaveAttribute("aria-disabled", "true");
  await expect(page.getByRole("menuitem", { name: "Move to trash" })).toHaveAttribute("aria-disabled", "true");
});
