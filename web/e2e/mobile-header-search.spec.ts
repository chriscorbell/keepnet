// Phones keep the full-screen palette: no header field, and the search icon (or Ctrl+K) opens it.
import { expect, test } from "@playwright/test";
import { NODE_A_DIR, browseUrl, signedIn } from "./helpers";

const DOCS = `${NODE_A_DIR}/docs`;

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await page.goto(browseUrl("node-a", DOCS));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("docs");
});

test("the header search field isn't shown on a phone", async ({ page }) => {
  await expect(page.getByTestId("search-open-mobile")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Search files", exact: true })).toBeHidden();
});

test("the search icon opens the full-screen palette", async ({ page }) => {
  await page.getByTestId("search-open-mobile").click();
  const dialog = page.getByRole("dialog", { name: "Search" });
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("combobox", { name: "Search files and folders" })).toBeFocused();
  // The dialog scales in for a moment; the tolerance covers that.
  const box = await dialog.boundingBox();
  const viewport = page.viewportSize()!;
  // A sheet over the whole screen, not the centered dialog of a desktop.
  expect(box!.x).toBeLessThanOrEqual(6);
  expect(box!.width).toBeGreaterThanOrEqual(viewport.width - 12);
  expect(box!.height).toBeGreaterThanOrEqual(viewport.height * 0.9);
});

test("Ctrl+K opens the palette on a phone too", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await expect(page.getByRole("dialog", { name: "Search" })).toBeVisible();
});
