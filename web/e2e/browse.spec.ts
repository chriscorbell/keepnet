// M1 flows in a real browser: sign-in screen, sidebar, deep links, keyboard,
// real download links, the zip link, and the drag-out payload. (clicks.spec.ts has the click,
// double-click and keyboard behavior in detail.)
import { expect, test } from "@playwright/test";
import { E2E_HUB_URL } from "../playwright.config";
import { NODE_A_DIR, PASSWORD, USER, browseUrl, rawUrl, resetPrefs, waitForNodes } from "./helpers";

test("sign in, browse, navigate and download", async ({ page }) => {
  await page.goto(browseUrl("node-a", `${NODE_A_DIR}/docs`));
  await page.getByLabel("Username").fill(USER);
  await page.getByLabel("Password", { exact: true }).fill(PASSWORD);
  await page.getByRole("button", { name: "Sign in" }).click();
  await waitForNodes(page.request);

  // Back on the deep-linked folder after signing in.
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs`)}$`));
  await expect(page.locator('[data-testid="node-item"][data-node="node-a"]')).toHaveAttribute("data-online", "true");
  await expect(page.locator('[data-testid="node-item"][data-node="node-b"]')).toHaveAttribute("data-online", "true");
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("docs");

  const readme = page.locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/about.txt"]`);
  await expect(readme).toBeVisible();

  // The file name is a real download link.
  const link = readme.locator("a[download]");
  await expect(link).toHaveAttribute("href", rawUrl("node-a", `${NODE_A_DIR}/docs/about.txt`, true));
  const dl = await page.request.get((await link.getAttribute("href"))!);
  expect(await dl.text()).toBe("Keepnet test fixture.\n");

  // A double-click opens a folder; reload and back/forward keep the location.
  await page.locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/reports"] a`).first().dblclick();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs/reports`)}$`));
  await expect(page.locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/reports/2024"]`)).toBeVisible();
  await page.reload();
  await expect(page.locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/reports/2024"]`)).toBeVisible();
  await page.goBack();
  await expect(readme).toBeVisible();
  await page.goForward();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs/reports`)}$`));

  // Backspace goes up one level.
  await page.getByTestId("file-list").click({ position: { x: 5, y: 5 } }).catch(() => {});
  await page.keyboard.press("Backspace");
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-a", `${NODE_A_DIR}/docs`)}$`));
  await expect(readme).toBeVisible();

  // Multi-select two files: the zip link covers both and downloads a zip.
  await readme.click();
  await page
    .locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/item-1.txt"]`)
    .click({ modifiers: ["ControlOrMeta"] });
  const zipHref = await page.getByTestId("download-zip").getAttribute("href");
  expect(zipHref).toBeTruthy();
  const zip = await page.request.get(zipHref!);
  expect(zip.status()).toBe(200);
  expect(zip.headers()["content-type"]).toBe("application/zip");
  const zipBody = await zip.body();
  expect(zipBody.subarray(0, 4).toString("latin1")).toBe("PK\u0003\u0004");
  expect(zipBody.includes(Buffer.from("about.txt"))).toBe(true);
  expect(zipBody.includes(Buffer.from("item-1.txt"))).toBe(true);

  // Drag-out payloads (Chrome's DownloadURL format). The actual drop onto the
  // desktop needs a human on macOS/Windows.
  const payload = await page.evaluate((selector) => {
    const row = document.querySelector(selector)!;
    const dt = new DataTransfer();
    row.dispatchEvent(new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: dt }));
    return dt.getData("DownloadURL");
  }, `[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/about.txt"]`);
  // Multi-selection drag => one zip.
  expect(payload.startsWith("application/zip:")).toBe(true);
  expect(payload).toContain(`.zip:${E2E_HUB_URL}/api/v1/nodes/node-a/zip?`);

  await page.keyboard.press("Escape");
  await page.locator(`[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/item-1.txt"]`).click();
  const single = await page.evaluate((selector) => {
    const row = document.querySelector(selector)!;
    const dt = new DataTransfer();
    row.dispatchEvent(new DragEvent("dragstart", { bubbles: true, cancelable: true, dataTransfer: dt }));
    return dt.getData("DownloadURL");
  }, `[data-testid="file-row"][data-path="${NODE_A_DIR}/docs/item-1.txt"]`);
  const singleUrl = `${E2E_HUB_URL}${rawUrl("node-a", `${NODE_A_DIR}/docs/item-1.txt`, true)}`;
  expect(single.startsWith("text/plain:item-1.txt:") || single.startsWith("application/octet-stream:item-1.txt:")).toBe(true);
  expect(single.endsWith(`:${singleUrl}`)).toBe(true);
});

test("grid view is remembered per folder", async ({ page }) => {
  await page.request.post("/api/v1/login", {
    headers: { "x-keepnet-csrf": "1" },
    data: { username: USER, password: PASSWORD },
  });
  await waitForNodes(page.request);
  await resetPrefs(page.request);
  try {
    await page.goto(browseUrl("node-a", `${NODE_A_DIR}/docs`));
    // The choice goes to the hub in the background: let it land before leaving the page.
    const saved = page.waitForResponse((r) => r.url().endsWith("/api/v1/prefs") && r.request().method() === "PATCH");
    await page.getByRole("button", { name: "Grid view" }).click();
    await expect(page.getByTestId("file-grid")).toBeVisible();
    await saved;
    await page.goto(browseUrl("node-a", `${NODE_A_DIR}/media`));
    await expect(page.getByTestId("file-list")).toBeVisible();
    await page.goto(browseUrl("node-a", `${NODE_A_DIR}/docs`));
    await expect(page.getByTestId("file-grid")).toBeVisible();
  } finally {
    await resetPrefs(page.request);
  }
});
