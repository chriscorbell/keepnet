// The always-visible header search on desktop: Cmd/Ctrl+K focuses it, live results appear under it
// as you type, arrows and Enter open a result, Enter alone hands the text to the full palette, and
// hidden files stay out unless the query names a dotfile (or "Show hidden files" is on).
import { expect, test, type Page } from "@playwright/test";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { CSRF, FILES, NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;
const FIXTURE_DIR = path.join(DOCS, "hs-fixture");
const VISIBLE = `${FIXTURE_DIR}/zzsecret-note.txt`;
const DOTFILE = `${FIXTURE_DIR}/.zzsecret-note.txt`;

/** Indexing runs in the background; wait until a query finds something. */
async function waitSearchable(page: Page, q: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const res = await page.request.get(`/api/v1/search?q=${encodeURIComponent(q)}`);
        if (!res.ok()) return 0;
        return ((await res.json()) as { hits: unknown[] }).hits.length;
      },
      { timeout: 90_000, intervals: [500, 1000, 2000] },
    )
    .toBeGreaterThan(0);
}

const field = (page: Page) => page.getByRole("combobox", { name: "Search files", exact: true });
const rows = (page: Page) => page.getByTestId("header-search-results").getByTestId("search-result");
const row = (page: Page, p: string) => page.locator(`[data-testid="header-search-results"] [data-testid="search-result"][data-path="${p}"]`);

test.beforeAll(() => {
  mkdirSync(FIXTURE_DIR, { recursive: true });
  writeFileSync(VISIBLE, "visible\n");
  writeFileSync(DOTFILE, "hidden\n");
});
test.afterAll(() => {
  rmSync(FIXTURE_DIR, { recursive: true, force: true });
});

test.beforeEach(async ({ page }) => {
  test.setTimeout(150_000);
  await signedIn(page);
  await resetPrefs(page.request);
  await waitSearchable(page, "q1 report");
  await waitSearchable(page, "zzsecret");
  await waitSearchable(page, ".zzsecret");
  await page.goto(browseUrl("node-a", DOCS));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("docs");
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

test("the field is always on screen, and Ctrl+K focuses it instead of opening the palette", async ({ page }) => {
  await expect(field(page)).toBeVisible();
  await expect(field(page)).toHaveAttribute("placeholder", "Search files");
  await expect(field(page)).not.toBeFocused();

  await page.keyboard.press("Control+K");
  await expect(field(page)).toBeFocused();
  await expect(page.getByRole("dialog")).toHaveCount(0);

  // Again, with text in it: the text gets selected, so typing replaces it.
  await page.keyboard.type("abc");
  await page.keyboard.press("Control+K");
  await page.keyboard.type("q1 report");
  await expect(field(page)).toHaveValue("q1 report");
});

test("typing shows live results; arrows and Enter open the highlighted result's folder", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await page.keyboard.type("q1 report");
  const hit = row(page, `${DOCS}/reports/2024/q1 report.txt`);
  await expect(hit).toBeVisible();
  await expect(rows(page).first()).toHaveAttribute("data-path", `${DOCS}/reports/2024/q1 report.txt`);
  await expect(hit).toHaveAttribute("data-node", "node-a");
  await expect(hit.locator("mark").first()).toHaveText("q1");
  expect(await rows(page).count()).toBeLessThanOrEqual(8);

  // Nothing is highlighted until an arrow key.
  await expect(field(page)).not.toHaveAttribute("aria-activedescendant", /.+/);
  await page.keyboard.press("ArrowDown");
  await expect(rows(page).first()).toHaveAttribute("aria-selected", "true");
  await expect(field(page)).toHaveAttribute("aria-activedescendant", (await rows(page).first().getAttribute("id"))!);

  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${DOCS}/reports/2024`)}$`));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("2024");
  await expect(field(page)).toHaveValue("");
  await expect(page.getByTestId("header-search-pop")).toHaveCount(0);
});

test("Enter with nothing highlighted opens the palette with the same text", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await page.keyboard.type("item-1");
  await expect(rows(page).first()).toBeVisible();
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog", { name: "Search" });
  await expect(dialog).toBeVisible();
  const input = dialog.getByRole("combobox", { name: "Search files and folders" });
  await expect(input).toHaveValue("item-1");
  await expect(input).toBeFocused();
  await expect(dialog.getByTestId("search-result").first()).toBeVisible();
  // The palette has the filters the dropdown doesn't.
  await expect(dialog.getByTestId("filter-kind")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("Ctrl+Enter downloads the highlighted file", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await page.keyboard.type("about.txt");
  await expect(row(page, `${DOCS}/about.txt`)).toBeVisible();
  await page.keyboard.press("ArrowDown");
  const download = page.waitForEvent("download");
  await page.keyboard.press("Control+Enter");
  expect((await download).suggestedFilename()).toBe("about.txt");
});

test("Escape closes the dropdown, then leaves the field; a click outside closes it too", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await page.keyboard.type("q1 report");
  await expect(rows(page).first()).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("header-search-pop")).toHaveCount(0);
  await expect(field(page)).toBeFocused();
  await expect(field(page)).toHaveValue("q1 report");
  await page.keyboard.press("Escape");
  await expect(field(page)).not.toBeFocused();

  await field(page).click();
  await expect(rows(page).first()).toBeVisible();
  await page.getByRole("main").click({ position: { x: 5, y: 5 } });
  await expect(page.getByTestId("header-search-pop")).toHaveCount(0);
});

test("hidden files stay out of the results unless the query starts with a dot or hidden files are shown", async ({ page }) => {
  await field(page).fill("zzsecret");
  await expect(row(page, VISIBLE)).toBeVisible();
  await expect(row(page, DOTFILE)).toHaveCount(0);
  await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);

  await field(page).fill(".zzsecret");
  await expect(row(page, DOTFILE)).toBeVisible();

  // With "Show hidden files" on, the plain query finds the dotfile too.
  const res = await page.request.patch("/api/v1/prefs", { headers: CSRF, data: { show_hidden: true } });
  expect(res.status()).toBe(200);
  await page.reload();
  await field(page).fill("zzsecret");
  await expect(row(page, VISIBLE)).toBeVisible();
  await expect(row(page, DOTFILE)).toBeVisible();
});

test("the dropdown fits in both themes", async ({ page }) => {
  const shots = path.join(FILES, "..", "shots", "search");
  mkdirSync(shots, { recursive: true });
  for (const theme of ["dark", "light"] as const) {
    await page.request.patch("/api/v1/prefs", { headers: CSRF, data: { theme } });
    await page.reload();
    await field(page).click();
    await page.keyboard.type("item");
    await expect(rows(page).first()).toBeVisible();
    await page.keyboard.press("ArrowDown");
    await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);
    await page.screenshot({ path: path.join(shots, `header-search-${theme}.png`) });
    await field(page).fill("");
    await page.keyboard.press("Escape");
  }
});
