// M2 search palette against the real hub and the dev agents' indexes: Ctrl+K from
// anywhere, ranked results as you type, node and kind filters, keyboard open and download.
import { expect, test, type Page } from "@playwright/test";
import { NODE_A_DIR, browseUrl, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;

/** Indexing runs in the background after the agents connect; wait until a fixture shows up. */
async function waitSearchable(page: Page, q: string, node?: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const url = `/api/v1/search?q=${encodeURIComponent(q)}${node ? `&node=${node}` : ""}`;
        const res = await page.request.get(url);
        if (!res.ok()) return 0;
        return ((await res.json()) as { hits: unknown[] }).hits.length;
      },
      { timeout: 90_000, intervals: [500, 1000, 2000] },
    )
    .toBeGreaterThan(0);
}

const results = (page: Page) => page.getByTestId("search-result");
const row = (page: Page, path: string) => page.locator(`[data-testid="search-result"][data-path="${path}"]`);

/**
 * Opens the palette. On a desktop Ctrl+K focuses the header search field, and Enter on its text
 * hands that text to the palette; on a phone Ctrl+K opens the palette itself.
 */
async function openPalette(page: Page) {
  await page.keyboard.press("Control+K");
  const header = page.getByRole("combobox", { name: "Search files", exact: true });
  if (await header.isVisible()) {
    await expect(header).toBeFocused();
    await page.keyboard.type("x");
    await page.keyboard.press("Enter");
  }
  const input = page.getByRole("combobox", { name: "Search files and folders" });
  await expect(page.getByRole("dialog", { name: "Search" })).toBeVisible();
  await expect(input).toBeFocused();
  return input;
}

test.beforeEach(async ({ page }) => {
  test.setTimeout(150_000);
  await signedIn(page);
  await waitSearchable(page, "q1 report");
  await waitSearchable(page, "Café");
  await waitSearchable(page, "item-1");
  await page.goto(browseUrl("node-a", DOCS));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("docs");
});

test("the palette opens from anywhere, ranks results, and Enter opens the folder", async ({ page }) => {
  const input = await openPalette(page);
  await input.fill("q1 report");
  const hit = row(page, `${DOCS}/reports/2024/q1 report.txt`);
  await expect(hit).toBeVisible();
  await expect(results(page).first()).toHaveAttribute("data-path", `${DOCS}/reports/2024/q1 report.txt`);
  await expect(hit).toHaveAttribute("data-node", "node-a");
  await expect(hit.locator("mark").first()).toHaveText("q1");
  await expect(page.getByTestId("search-status")).toContainText(/\d+ results?/);

  // A file hit opens its folder with the file selected and open in the viewer.
  await page.keyboard.press("Enter");
  await expect(page.getByRole("dialog", { name: "Search" })).toHaveCount(0);
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${DOCS}/reports/2024`)}$`));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("2024");
  await expect(page.getByRole("dialog", { name: "Quick look: q1 report.txt" })).toBeVisible();
  await expect(page.locator(`[data-testid="file-row"][data-path="${DOCS}/reports/2024/q1 report.txt"]`)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);

  // It reopens from anywhere, and Escape closes it.
  await openPalette(page);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("accents, arrow keys, and opening the selected result's folder", async ({ page }) => {
  let input = await openPalette(page);
  await input.fill("Café");
  await expect(row(page, `${DOCS}/Café notes.md`)).toBeVisible();
  await page.keyboard.press("Escape");

  input = await openPalette(page);
  await input.fill("item-1");
  await expect(results(page).nth(1)).toBeVisible();
  const first = results(page).first();
  await expect(first).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowDown");
  const second = results(page).nth(1);
  await expect(second).toHaveAttribute("aria-selected", "true");
  await expect(input).toHaveAttribute("aria-activedescendant", (await second.getAttribute("id"))!);
  const path = (await second.getAttribute("data-path"))!;
  const node = (await second.getAttribute("data-node"))!;
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${browseUrl(node, path.slice(0, path.lastIndexOf("/")) || "/")}$`));
});

test("filters by node and kind", async ({ page }) => {
  const input = await openPalette(page);
  await input.fill("item-1");
  await expect(results(page).first()).toBeVisible();
  for (const r of await results(page).all()) await expect(r).toHaveAttribute("data-node", "node-a");

  // Only node-b: nothing named item-1 lives there.
  await page.getByTestId("filter-nodes").click();
  await page.getByRole("checkbox", { name: /node-b/ }).check();
  await expect(page.getByTestId("search-empty")).toBeVisible();
  await expect(results(page)).toHaveCount(0);
  await page.getByRole("checkbox", { name: /node-b/ }).uncheck();
  await page.getByRole("checkbox", { name: /node-a/ }).check();
  await expect(results(page).first()).toBeVisible();
  await page.keyboard.press("Escape"); // closes the menu only
  await expect(page.getByRole("dialog", { name: "Search" })).toBeVisible();
  await page.getByTestId("filter-clear").click();

  // Kind: "reports" is a folder; as an image filter there is nothing.
  await input.fill("reports");
  await expect(row(page, `${DOCS}/reports`)).toBeVisible();
  await page.getByTestId("filter-kind").click();
  await page.getByRole("checkbox", { name: "Image" }).check();
  await expect(page.getByTestId("search-empty")).toBeVisible();
  await page.getByRole("checkbox", { name: "Image" }).uncheck();
  await page.getByRole("checkbox", { name: "Folder" }).check();
  await expect(row(page, `${DOCS}/reports`)).toBeVisible();
  // Earlier results stay on screen (dimmed) while the filtered search runs; wait for it to land.
  await expect(row(page, `${DOCS}/reports/2024/q1 report.txt`)).toHaveCount(0);
  await expect(page.locator('[aria-busy="true"]')).toHaveCount(0);
  for (const r of await results(page).all()) await expect(r.locator("svg.cat-folder").first()).toBeVisible();

  // A filter alone (no text) is a valid search: every folder, newest first.
  await input.fill("");
  await expect(results(page).first()).toBeVisible();
  await expect(page.getByTestId("search-hint")).toHaveCount(0);

  // Enter on a folder result opens the folder itself.
  await input.fill("reports");
  await expect(row(page, `${DOCS}/reports`)).toBeVisible();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${DOCS}/reports`)}$`));
});

test("Ctrl+Enter downloads the selected file", async ({ page }) => {
  const input = await openPalette(page);
  await input.fill("about.txt");
  await expect(row(page, `${DOCS}/about.txt`)).toBeVisible();
  const download = page.waitForEvent("download");
  await page.keyboard.press("Control+Enter");
  const file = await download;
  expect(file.suggestedFilename()).toBe("about.txt");
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("the Search button opens the palette on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await page.getByTestId("search-open-mobile").click();
  const input = page.getByRole("combobox", { name: "Search files and folders" });
  await expect(input).toBeFocused();
  await input.fill("about.txt");
  await expect(row(page, `${DOCS}/about.txt`)).toBeVisible();
  await row(page, `${DOCS}/about.txt`).click();
  await expect(page.getByRole("dialog", { name: "Search" })).toHaveCount(0);
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", DOCS)}$`));
  // The file opened in the viewer, full screen.
  await expect(page.getByRole("dialog", { name: "Quick look: about.txt" })).toBeVisible();
});
