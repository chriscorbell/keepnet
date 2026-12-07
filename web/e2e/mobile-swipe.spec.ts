// Swiping in the pop-over viewer on a phone: left goes to the next file, right to the previous one,
// down closes it. Never with two fingers, never from inside the text editor or while it has the
// keyboard, and at the first or last file the content rubber-bands back. Touches are real: they go
// through the browser's input pipeline (CDP), so the browser's own scrolling and gestures apply.
// Runs in the `mobile-iphone` and `mobile-pixel` projects.
import { expect, test, type CDPSession, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";

const PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==", "base64");
const created: string[] = [];

/** Three pictures, and (unless `withText` is off) a text file that sorts after them. */
function newScratch(withText = true): { dir: string; txt: string; a: string; b: string; c: string } {
  const dir = path.join(NODE_A_DIR, `e2e-swipe-${randomBytes(4).toString("hex")}`);
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  if (withText) writeFileSync(path.join(dir, "z-notes.txt"), "some notes\n".repeat(4));
  for (const n of ["a-one.png", "b-two.png", "c-three.png"]) writeFileSync(path.join(dir, n), PNG);
  const p = (n: string) => path.join(dir, n);
  return { dir, txt: p("z-notes.txt"), a: p("a-one.png"), b: p("b-two.png"), c: p("c-three.png") };
}

// A folder of pictures opens as a grid of tiles on its own; a mixed one is a list.
const item = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"], [data-testid="file-tile"][data-path="${p}"]`);
const viewer = (page: Page) => page.getByTestId("quicklook");
const quickName = (page: Page) => page.getByTestId("quicklook-name");

async function openViewer(page: Page, dir: string, file: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(item(page, file)).toBeVisible();
  await item(page, file).tap();
  await expect(viewer(page)).toBeVisible();
  await expect(quickName(page)).toHaveText(path.basename(file));
  await expect(file.endsWith(".png") ? page.getByTestId("preview-image") : page.locator(".text-viewer")).toBeVisible();
}

type Pt = { x: number; y: number };
const wait = (page: Page, ms: number) => page.waitForTimeout(ms);

/** A one-finger drag from `from` to `to` as real touch input, with a short pause between moves. */
async function swipe(page: Page, cdp: CDPSession, from: Pt, to: Pt, steps = 8): Promise<void> {
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [from] });
  for (let i = 1; i <= steps; i++) {
    await wait(page, 14);
    const p = { x: from.x + ((to.x - from.x) * i) / steps, y: from.y + ((to.y - from.y) * i) / steps };
    await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [p] });
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
}

/** A two-finger drag (a pinch or a two-finger pan), which must never swipe. */
async function twoFingers(page: Page, cdp: CDPSession, from: Pt, dx: number): Promise<void> {
  const pair = (d: number) => [
    { x: from.x + d, y: from.y, id: 1 },
    { x: from.x + d + 40, y: from.y, id: 2 },
  ];
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: pair(0) });
  for (let i = 1; i <= 8; i++) {
    await wait(page, 14);
    await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: pair((dx * i) / 8) });
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
}

const cardTransform = (page: Page) => page.locator(".ql-card").evaluate((el) => (el as HTMLElement).style.transform);
/** The card is back at rest (a swipe is over, including the next file sliding in). */
const settled = (page: Page) => expect.poll(() => cardTransform(page)).toBe("");

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
  await resetPrefs(page.request);
});

test("swiping left goes to the next file, right to the previous one", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.a);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const y = Math.round(vp.height / 2);
  const left = Math.round(vp.width * 0.8);
  const right = Math.round(vp.width * 0.15);

  await swipe(page, cdp, { x: left, y }, { x: right, y });
  await expect(quickName(page)).toHaveText("b-two.png");
  await settled(page);
  await swipe(page, cdp, { x: left, y }, { x: right, y });
  await expect(quickName(page)).toHaveText("c-three.png");
  await settled(page);
  await swipe(page, cdp, { x: right, y }, { x: left, y });
  await expect(quickName(page)).toHaveText("b-two.png");
  await settled(page);
  await expect(viewer(page)).toBeVisible();
});

test("a short swipe snaps back, and the first and last file rubber-band instead of stepping", async ({ page }) => {
  const s = newScratch(false);
  await openViewer(page, s.dir, s.a);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const y = Math.round(vp.height / 2);
  const mid = Math.round(vp.width / 2);

  // Short and slow: under a quarter of the width.
  await swipe(page, cdp, { x: mid, y }, { x: mid - 30, y }, 6);
  await expect(quickName(page)).toHaveText("a-one.png");
  await expect.poll(() => cardTransform(page)).toBe("");

  // Right on the first picture would go before it: nothing there.
  await swipe(page, cdp, { x: mid - 100, y }, { x: mid + 100, y });
  await settled(page);
  await expect(quickName(page)).toHaveText("a-one.png");

  // The last picture has nothing after it either.
  await page.getByTestId("quicklook-next").tap();
  await expect(quickName(page)).toHaveText("b-two.png");
  await page.getByTestId("quicklook-next").tap();
  await expect(quickName(page)).toHaveText("c-three.png");
  await swipe(page, cdp, { x: mid + 100, y }, { x: mid - 100, y });
  await expect(quickName(page)).toHaveText("c-three.png");
  await expect.poll(() => cardTransform(page)).toBe("");
});

test("the content follows the finger while it is down", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.b);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const y = Math.round(vp.height / 2);
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: 300, y }] });
  for (let i = 1; i <= 6; i++) {
    await wait(page, 14);
    await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x: 300 - i * 15, y }] });
  }
  await expect.poll(() => cardTransform(page)).toMatch(/translate3d\(-\d+(\.\d+)?px/);
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await expect(quickName(page)).toHaveText("b-two.png");
  await expect.poll(() => cardTransform(page)).toBe("");
});

test("swiping down closes the viewer, with the list behind it", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.b);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const x = Math.round(vp.width / 2);
  await swipe(page, cdp, { x, y: Math.round(vp.height * 0.3) }, { x, y: Math.round(vp.height * 0.75) });
  await expect(viewer(page)).toHaveCount(0);
  await expect(item(page, s.b)).toBeVisible();
});

test("two fingers never swipe", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.a);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  await twoFingers(page, cdp, { x: Math.round(vp.width * 0.6), y: Math.round(vp.height / 2) }, -200);
  await expect(quickName(page)).toHaveText("a-one.png");
  await expect(viewer(page)).toBeVisible();
  await expect.poll(() => cardTransform(page)).toBe("");
});

test("a swipe from inside the text editor, or while it holds focus, does not step", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.txt);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const left = Math.round(vp.width * 0.8);
  const right = Math.round(vp.width * 0.15);
  await expect(page.locator(".text-viewer")).toBeVisible();

  // Starting in the editor: the editor's own gestures (selecting, scrolling).
  await swipe(page, cdp, { x: right, y: 200 }, { x: left, y: 200 });
  await page.waitForTimeout(500);
  await expect(quickName(page)).toHaveText("z-notes.txt");

  // Focused: even from the bar above it, nothing steps.
  await page.locator(".cm-content").tap();
  await expect(page.locator(".cm-content")).toBeFocused();
  await swipe(page, cdp, { x: Math.round(vp.width * 0.35), y: 30 }, { x: Math.round(vp.width * 0.9), y: 30 });
  await page.waitForTimeout(500);
  await expect(quickName(page)).toHaveText("z-notes.txt");
  await expect(viewer(page)).toBeVisible();
  await expect.poll(() => cardTransform(page)).toBe("");

  // Control: with the editor not focused, the same swipe from the bar does step (to the picture before it).
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await swipe(page, cdp, { x: Math.round(vp.width * 0.35), y: 30 }, { x: Math.round(vp.width * 0.9), y: 30 });
  await expect(quickName(page)).toHaveText("c-three.png");
});

test("swiping on a picture, then the arrows, still step through the same files", async ({ page }) => {
  const s = newScratch();
  await openViewer(page, s.dir, s.a);
  const cdp = await page.context().newCDPSession(page);
  const vp = page.viewportSize()!;
  const y = Math.round(vp.height / 2);
  await swipe(page, cdp, { x: Math.round(vp.width * 0.8), y }, { x: Math.round(vp.width * 0.15), y });
  await expect(quickName(page)).toHaveText("b-two.png");
  await page.getByTestId("quicklook-prev").tap();
  await expect(quickName(page)).toHaveText("a-one.png");
});
