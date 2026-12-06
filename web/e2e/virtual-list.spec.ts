// M0 proof: a 100,000-entry folder renders as a virtualized list that keeps
// only a window of rows in the DOM and scrolls end to end.
import { expect, test } from "@playwright/test";
import { BIG_FOLDER, browseUrl, signedIn } from "./helpers";

test("100,000-row folder is virtualized and scrolls", async ({ page }) => {
  test.setTimeout(90_000);
  await signedIn(page);
  const started = Date.now();
  await page.goto(browseUrl("node-b", BIG_FOLDER));
  const list = page.getByTestId("file-list");
  const rows = page.getByTestId("file-row");
  await expect(rows.first()).toBeVisible({ timeout: 30_000 });
  console.log(`100k folder: first rows visible after ${Date.now() - started} ms`);

  const domRows = await rows.count();
  expect(domRows).toBeGreaterThan(5);
  expect(domRows).toBeLessThan(300);

  // Scroll in steps for ~2 s and record frame times.
  const frames = await list.evaluate(async (el) => {
    const times: number[] = [];
    let last = performance.now();
    const end = last + 2000;
    await new Promise<void>((resolve) => {
      const tick = (now: number) => {
        times.push(now - last);
        last = now;
        el.scrollTop += 3000;
        if (now < end) requestAnimationFrame(tick);
        else resolve();
      };
      requestAnimationFrame(tick);
    });
    return times.sort((a, b) => a - b);
  });
  const p50 = frames[Math.floor(frames.length / 2)];
  const p95 = frames[Math.floor(frames.length * 0.95)];
  console.log(`100k folder: ${frames.length} frames while scrolling, p50 ${p50.toFixed(1)} ms, p95 ${p95.toFixed(1)} ms`);
  expect(p50).toBeLessThan(50);

  // Jump to the end: the last file is rendered, the DOM still holds a window.
  await list.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect(page.locator('[data-testid="file-row"][data-path$="/file-100000.txt"]')).toBeVisible();
  expect(await rows.count()).toBeLessThan(300);

  // And back to the top.
  await list.evaluate((el) => {
    el.scrollTop = 0;
  });
  await expect(page.locator('[data-testid="file-row"][data-path$="/file-000001.txt"]')).toBeVisible();
});
