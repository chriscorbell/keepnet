// Time to the first rows of a big folder in the browser: with a warm HTTP cache (reload), and by
// opening the folder from its parent inside the running app.
import { expect, test } from "@playwright/test";
import { BIG_FOLDER, browseUrl, signedIn } from "../e2e/helpers";
import { FOLDER_10K, RECORD_FIRST_ROWS, RUNS, ensure10kFolder, summarize } from "./support";
import path from "node:path";

test.beforeAll(() => ensure10kFolder());

test("10,000-entry folder: reload with a warm cache", async ({ page }) => {
  await signedIn(page);
  await page.addInitScript(RECORD_FIRST_ROWS);
  const times: number[] = [];
  const lists: number[] = [];
  for (let i = 0; i < RUNS + 1; i++) {
    await page.goto(browseUrl("node-a", FOLDER_10K), { waitUntil: "commit" });
    await page.waitForFunction(() => (window as unknown as { __rowsAt: number }).__rowsAt > 0);
    const t = await page.evaluate(() => {
      const list = (performance.getEntriesByType("resource") as PerformanceResourceTiming[]).find((e) => e.name.includes("/list?"));
      return { rowsAt: (window as unknown as { __rowsAt: number }).__rowsAt, list: list ? list.responseEnd - list.startTime : 0 };
    });
    if (i > 0) {
      times.push(t.rowsAt);
      lists.push(t.list);
    }
  }
  console.log(`\n10,000-entry folder, warm cache, page load to first rows: ${summarize(times)}`);
  console.log(`  of which the listing request: ${summarize(lists)}`);
});

test("10,000-entry folder: open it from its parent in the running app", async ({ page }) => {
  await signedIn(page);
  await page.goto(browseUrl("node-a", path.dirname(FOLDER_10K)));
  const target = page.locator(`[data-testid="file-row"][data-path="${FOLDER_10K}"]`);
  await expect(target).toBeVisible();
  const times: number[] = [];
  for (let i = 0; i < RUNS; i++) {
    await page.goto(browseUrl("node-a", path.dirname(FOLDER_10K)));
    await expect(target).toBeVisible();
    const ms = await page.evaluate(
      (dir) =>
        new Promise<number>((resolve) => {
          const row = document.querySelector(`[data-testid="file-row"][data-path="${dir}"]`)!;
          const start = performance.now();
          const obs = new MutationObserver(() => {
            if (document.querySelector('[data-testid="file-row"][data-path^="' + dir + '/"]')) {
              obs.disconnect();
              resolve(performance.now() - start);
            }
          });
          obs.observe(document, { childList: true, subtree: true });
          row.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
        }),
      FOLDER_10K,
    );
    times.push(ms);
  }
  console.log(`\n10,000-entry folder, double-click in the running app to first rows: ${summarize(times)}`);
});

test("100,000-entry folder: page load to first rows", async ({ page }) => {
  await signedIn(page);
  await page.addInitScript(RECORD_FIRST_ROWS);
  const times: number[] = [];
  for (let i = 0; i < 3; i++) {
    await page.goto(browseUrl("node-b", BIG_FOLDER), { waitUntil: "commit" });
    await page.waitForFunction(() => (window as unknown as { __rowsAt: number }).__rowsAt > 0, undefined, { timeout: 60_000 });
    times.push(await page.evaluate(() => (window as unknown as { __rowsAt: number }).__rowsAt));
  }
  console.log(`\n100,000-entry folder, warm cache, page load to first rows: ${summarize(times)}`);
});
