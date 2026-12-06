// M0 proof: a folder picked or dropped in the browser reaches the hub with its
// relative paths intact. Full upload is M4; this uses the dev-only probe.
// A real desktop drag-and-drop of a folder can't be synthesized headlessly
// (the traversal code is unit-tested in web/src/features/upload).
import { expect, test } from "@playwright/test";
import path from "node:path";
import { NODE_A_DIR, signedIn } from "./helpers";

test("folder upload keeps its structure", async ({ page }) => {
  await signedIn(page);
  await page.goto("/dev/upload-probe");
  await page.getByTestId("folder-input").setInputFiles(path.join(NODE_A_DIR, "docs"));
  const items = page.getByTestId("probe-result").locator("li");
  await expect(items.first()).toBeVisible();
  const paths = await items.allTextContents();
  expect(paths).toContain("docs/about.txt");
  expect(paths).toContain("docs/reports/2024/q1 report.txt");
  expect(paths).toContain("docs/Café notes.md");
  expect(paths).toContain("docs/item-25.txt");
  expect(paths.length).toBe(29);
});
