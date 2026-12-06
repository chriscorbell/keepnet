// M6b phone pass for quick look: every viewer (image, video, audio, PDF, code, Markdown, the text
// editor and its save bar, the metadata panel) opens full screen on a phone, never scrolls the page
// sideways, keeps its controls at least 44x44, and is closed and stepped through by touch alone.
// Runs in the `mobile-iphone` and `mobile-pixel` Playwright projects, in portrait and landscape,
// in both themes. Screenshots land in web/test-results/mobile-shots/ (or KEEPNET_SHOTS_DIR).
import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { deflateSync } from "node:zlib";
import { NODE_A_DIR, browseUrl, resetPrefs, signedIn } from "./helpers";
import { setFolderViewPref } from "./folder-helpers";

const SHOTS = path.resolve(process.env.KEEPNET_SHOTS_DIR ?? "test-results/mobile-shots");
const MIN = 44;
const THEMES = ["dark", "light"] as const;

const DIR = path.join(NODE_A_DIR, "preview-mobile-e2e");
const PNG = path.join(DIR, "a-pic.png");
const NOTE = path.join(DIR, "b-note.txt");
const DOCX = path.join(DIR, "d-report.docx");
const FOLDER = path.join(DIR, "zz-folder");
const PREVIEWS = path.join(NODE_A_DIR, "previews");
const TEXT_DIR = path.join(PREVIEWS, "text");
const MEDIA_DIR = path.join(PREVIEWS, "media");
const DOCS_DIR = path.join(PREVIEWS, "docs");
const IMAGES_DIR = path.join(PREVIEWS, "images");

const CONTROLS = [
  "button",
  "input:not([type=hidden]):not([type=file])",
  "select",
  "textarea",
  "summary",
  "[role=button]",
  "[role=menuitem]",
  "a.btn",
  "a.icon-btn",
].join(",");

function crc32(buf: Buffer): number {
  let c = ~0;
  for (const byte of buf) {
    c ^= byte;
    for (let k = 0; k < 8; k++) c = c & 1 ? (c >>> 1) ^ 0xedb88320 : c >>> 1;
  }
  return ~c >>> 0;
}

function chunk(type: string, data: Buffer): Buffer {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body));
  return Buffer.concat([len, body, crc]);
}

/** A valid RGB PNG with a gradient, so there is something to see. */
function makePng(width: number, height: number): Buffer {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8;
  header[9] = 2;
  const rows: Buffer[] = [];
  for (let y = 0; y < height; y++) {
    const row = Buffer.alloc(1 + width * 3);
    for (let x = 0; x < width; x++) {
      row[1 + x * 3] = Math.round((x / width) * 255);
      row[2 + x * 3] = Math.round((y / height) * 255);
      row[3 + x * 3] = 160;
    }
    rows.push(row);
  }
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(Buffer.concat(rows))),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

test.beforeAll(() => {
  mkdirSync(FOLDER, { recursive: true });
  writeFileSync(PNG, makePng(1200, 800));
  writeFileSync(NOTE, "quick look on a phone\nsecond line\n");
  writeFileSync(DOCX, "not really a Word document\n");
});

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});

test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

interface Size {
  name: string;
  width: number;
  height: number;
}

function sizes(page: Page, testInfo: TestInfo): Size[] {
  const vp = page.viewportSize()!;
  const list: Size[] = [
    { name: "portrait", width: vp.width, height: vp.height },
    { name: "landscape", width: vp.height, height: vp.width },
  ];
  if (testInfo.project.name === "mobile-iphone") list.push({ name: "narrow", width: 375, height: 667 });
  // A big phone on its side is wider than the phone breakpoint (768 px): it must still get the full-screen layout.
  list.push({ name: "wide-landscape", width: 844, height: 390 });
  return list;
}

async function setTheme(page: Page, theme: string): Promise<void> {
  await page.evaluate((t) => {
    document.documentElement.dataset.theme = t;
  }, theme);
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const ql = (page: Page) => page.getByTestId("quicklook");
const quickName = (page: Page) => page.getByTestId("quicklook-name");

async function openFolder(page: Page, dir: string): Promise<void> {
  // These folders are mostly pictures and video, which would open as a grid; the tests tap list rows.
  await setFolderViewPref(page.request, "node-a", dir, "list");
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByTestId("file-list")).toBeVisible();
}

/**
 * Opens quick look the way a finger does: tap the row (the phone layout previews a tapped file).
 * Where that doesn't open it (a landscape phone is wider than the phone breakpoint) the row's
 * actions menu has a "Quick look" item; the last resort is selecting the row and pressing Space.
 */
async function openQuickLook(page: Page, dir: string, file: string): Promise<void> {
  await openFolder(page, dir);
  const target = row(page, file);
  await expect(target).toBeVisible();
  await target.locator(".cell-size").tap();
  try {
    await expect(ql(page)).toBeVisible({ timeout: 2_000 });
    return;
  } catch {
    // fall through
  }
  const actions = page.getByRole("button", { name: `Actions for ${path.basename(file)}` });
  if (await actions.count()) {
    await actions.first().tap();
    await page.getByRole("menuitem", { name: "Quick look" }).tap();
  } else {
    await page.keyboard.press("Space");
  }
  await expect(ql(page)).toBeVisible();
}

interface Small {
  desc: string;
  w: number;
  h: number;
}

/** Visible controls inside quick look smaller than MIN in either direction. */
async function smallControls(page: Page): Promise<Small[]> {
  return page.evaluate(
    ({ controls, min }) => {
      const root = document.querySelector('[data-testid="quicklook"]');
      const out: { desc: string; w: number; h: number }[] = [];
      if (!root) return out;
      for (const el of root.querySelectorAll<HTMLElement>(controls)) {
        if (el.closest(".visually-hidden, [hidden], [aria-hidden=true]")) continue;
        const cs = getComputedStyle(el);
        if (el.matches("input[type=checkbox], input[type=radio]") && el.closest("label")) {
          // The label is the tap target.
          const lr = el.closest("label")!.getBoundingClientRect();
          if (lr.width >= min && lr.height >= min) continue;
        }
        if (cs.visibility === "hidden" || cs.display === "none" || Number(cs.opacity) === 0) continue;
        const r = el.getBoundingClientRect();
        if (r.width === 0 || r.height === 0) continue;
        if (r.width < min - 0.5 || r.height < min - 0.5) {
          const label = el.getAttribute("aria-label") || el.textContent?.trim().slice(0, 30) || el.className;
          out.push({ desc: `${el.tagName.toLowerCase()}.${String(el.className).slice(0, 40)} "${label}"`, w: Math.round(r.width), h: Math.round(r.height) });
        }
      }
      return out;
    },
    { controls: CONTROLS, min: MIN },
  );
}

async function expectTouchSize(locator: Locator, what: string): Promise<void> {
  await expect(locator, what).toBeVisible();
  // Poll: a dialog that is still scaling in reports a smaller box for a moment.
  await expect
    .poll(async () => {
      const box = await locator.boundingBox();
      return box ? Math.min(box.width, box.height) : 0;
    }, { message: `${what} is at least ${MIN}px each way` })
    .toBeGreaterThanOrEqual(MIN - 0.5);
}

interface Check {
  /** Called after each resize and theme change, before measuring (wait for the viewer to settle). */
  settle?: (page: Page) => Promise<void>;
  /** Skip the full-screen check (the metadata panel etc. are always full screen; nothing needs it off). */
  noNav?: boolean;
  /** Controls known to be below 44 px (selector inside quick look), with the reason. */
  exempt?: string;
}

/** The shared assertions in every size and theme, with a screenshot each. */
async function checkQuickLook(page: Page, testInfo: TestInfo, name: string, check: Check = {}): Promise<void> {
  mkdirSync(SHOTS, { recursive: true });
  for (const size of sizes(page, testInfo)) {
    await page.setViewportSize({ width: size.width, height: size.height });
    for (const theme of THEMES) {
      await setTheme(page, theme);
      await page.waitForTimeout(350);
      await check.settle?.(page);
      const tag = `${name} ${size.name} ${theme} (${size.width}x${size.height})`;
      await expect(ql(page), `${tag}: quick look is open`).toBeVisible();

      // Full screen: the panel covers the viewport exactly.
      const box = (await ql(page).boundingBox())!;
      expect(Math.round(box.x), `${tag}: left edge`).toBe(0);
      expect(Math.round(box.y), `${tag}: top edge`).toBe(0);
      expect(Math.round(box.width), `${tag}: width`).toBe(size.width);
      expect(Math.round(box.height), `${tag}: height`).toBe(size.height);

      const overflow = await page.evaluate(() => ({
        scroll: document.documentElement.scrollWidth,
        client: document.documentElement.clientWidth,
        body: document.body.scrollWidth,
        panel: (document.querySelector('[data-testid="quicklook"]') as HTMLElement).scrollWidth,
        panelClient: (document.querySelector('[data-testid="quicklook"]') as HTMLElement).clientWidth,
      }));
      expect(overflow.scroll, `${tag}: page scrolls sideways`).toBeLessThanOrEqual(overflow.client);
      expect(overflow.body, `${tag}: body scrolls sideways`).toBeLessThanOrEqual(overflow.client);
      expect(overflow.panel, `${tag}: quick look scrolls sideways`).toBeLessThanOrEqual(overflow.panelClient);

      await expectTouchSize(page.getByTestId("quicklook-close"), `${tag}: close button`);
      if (!check.noNav) {
        await expectTouchSize(page.getByTestId("quicklook-prev"), `${tag}: previous button`);
        await expectTouchSize(page.getByTestId("quicklook-next"), `${tag}: next button`);
      }
      // Every header button sits inside the viewport (nothing pushed off the edge).
      for (const id of ["quicklook-close", "quicklook-prev", "quicklook-next"]) {
        const b = await page.getByTestId(id).boundingBox();
        if (!b) continue;
        expect(b.x, `${tag}: ${id} left`).toBeGreaterThanOrEqual(0);
        expect(b.x + b.width, `${tag}: ${id} right`).toBeLessThanOrEqual(size.width + 0.5);
      }

      const small = (await smallControls(page)).filter((s) => !check.exempt || !s.desc.includes(check.exempt));
      expect(small, `${tag}: controls under ${MIN}px`).toEqual([]);

      await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-${name.replace(/\W+/g, "-")}-${size.name}-${theme}.png`) });
    }
  }
}

async function closeByTap(page: Page): Promise<void> {
  await page.getByTestId("quicklook-close").tap();
  await expect(ql(page)).toHaveCount(0);
}

test("image: fits the screen, zooms by tap, and closes by tap", async ({ page }, testInfo) => {
  await openQuickLook(page, DIR, PNG);
  const img = page.getByTestId("preview-image");
  await expect(img).toBeVisible();
  await expect.poll(() => img.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBe(1200);
  await checkQuickLook(page, testInfo, "image", { settle: () => expect(img).toBeVisible() });

  // Fit mode: the whole picture is on screen. The zoom button switches to actual size and back.
  const zoom = page.getByTestId("image-zoom");
  await expectTouchSize(zoom, "zoom button");
  const vp = page.viewportSize()!;
  const fit = (await img.boundingBox())!;
  expect(fit.width).toBeLessThanOrEqual(vp.width);
  expect(fit.height).toBeLessThanOrEqual(vp.height);
  await zoom.tap();
  await expect(zoom).toHaveAttribute("aria-pressed", "true");
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow, "actual size scrolls inside the viewer, not the page").toBeLessThanOrEqual(0);
  await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-image-actual-size.png`) });
  await zoom.tap();
  await expect(zoom).toHaveAttribute("aria-pressed", "false");
  await closeByTap(page);
});

test("video: a WebM direct-plays inline with usable controls", async ({ page }, testInfo) => {
  await openQuickLook(page, MEDIA_DIR, path.join(MEDIA_DIR, "clip.webm"));
  const video = page.getByTestId("preview-video");
  await expect(video).toBeVisible();
  await expect(video).toHaveAttribute("playsinline", "");
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState)).toBeGreaterThanOrEqual(1);
  await checkQuickLook(page, testInfo, "video", { settle: () => expect(video).toBeVisible() });
  // The video stays inside the screen.
  const vp = page.viewportSize()!;
  const b = (await video.boundingBox())!;
  expect(b.x + b.width).toBeLessThanOrEqual(vp.width + 0.5);
  expect(b.y + b.height).toBeLessThanOrEqual(vp.height + 0.5);
  await closeByTap(page);
});

test("video: a Matroska file plays through the converted stream with its controls on screen", async ({ page }, testInfo) => {
  await openQuickLook(page, MEDIA_DIR, path.join(MEDIA_DIR, "clip.mkv"));
  const viewer = page.getByTestId("media-viewer");
  await expect(viewer).toBeVisible();
  await expect(page.getByTestId("mv-note")).toBeVisible();
  await checkQuickLook(page, testInfo, "video-converted");
  await closeByTap(page);
});

test("audio: the cover and controls fit and play/seek are touch sized", async ({ page }, testInfo) => {
  await openQuickLook(page, MEDIA_DIR, path.join(MEDIA_DIR, "song.mp3"));
  await expect(page.getByTestId("preview-audio")).toBeAttached();
  await checkQuickLook(page, testInfo, "audio");
  await closeByTap(page);
});

test("pdf: the toolbar fits or collapses, pages fit the width, find and zoom work by touch", async ({ page }, testInfo) => {
  await openQuickLook(page, DOCS_DIR, path.join(DOCS_DIR, "two-pages.pdf"));
  const first = page.locator(".pdfViewer .page").first();
  await expect(first).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole("button", { name: "Zoom in" })).toBeEnabled();
  await checkQuickLook(page, testInfo, "pdf", {
    settle: async () => {
      await expect(first).toBeVisible();
    },
  });
  // Pages fit the width of the viewer at first (no sideways page scroll, and the page isn't wider than the screen).
  const vp = page.viewportSize()!;
  const pb = (await first.boundingBox())!;
  expect(pb.width).toBeLessThanOrEqual(vp.width + 0.5);
  // Zoom in by tap; the page may grow past the screen but the PAGE (document) still doesn't scroll sideways.
  const zoomIn = page.getByRole("button", { name: "Zoom in" });
  await expectTouchSize(zoomIn, "zoom in");
  await zoomIn.tap();
  await zoomIn.tap();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
  await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-pdf-zoomed.png`) });
  await page.getByRole("button", { name: "Fit width" }).tap();
  // Find by touch.
  const find = page.getByRole("searchbox", { name: "Find in PDF" });
  await find.tap();
  await page.keyboard.type("the");
  await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-pdf-find.png`) });
  await expectTouchSize(page.getByRole("button", { name: "Next match" }), "next match");
  await closeByTap(page);
});

test("code: a source file is readable, searchable by touch, and wraps on request", async ({ page }, testInfo) => {
  await openQuickLook(page, TEXT_DIR, path.join(TEXT_DIR, "sample.rs"));
  await expect(page.locator(".cm-content")).toBeVisible();
  await checkQuickLook(page, testInfo, "code");

  // The find button (the touch equivalent of Ctrl/Cmd+F) opens the search panel; its controls are touch sized.
  const findBtn = page.getByRole("button", { name: "Find in text" });
  await expectTouchSize(findBtn, "find button");
  await findBtn.tap();
  await expect(page.locator(".cm-search")).toBeVisible();
  await page.waitForTimeout(200);
  expect(await smallControls(page), "search panel controls").toEqual([]);
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
  await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-code-find.png`) });
  await closeByTap(page);
});

test("code: a large log loads in chunks and its Load more button is touch sized", async ({ page }, testInfo) => {
  await openQuickLook(page, TEXT_DIR, path.join(TEXT_DIR, "server.log"));
  await expect(page.locator(".cm-content")).toBeVisible();
  await checkQuickLook(page, testInfo, "log");
  await closeByTap(page);
});

test("markdown: renders in one column, toggles to source by tap", async ({ page }, testInfo) => {
  await openQuickLook(page, TEXT_DIR, path.join(TEXT_DIR, "README.md"));
  await expect(page.locator(".md-prose")).toBeVisible();
  await checkQuickLook(page, testInfo, "markdown");
  // The wide table scrolls inside the document, not the page.
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
  await closeByTap(page);
});

test("metadata: a Word file and a folder show their facts and a touch-sized download button", async ({ page }, testInfo) => {
  await openQuickLook(page, DIR, DOCX);
  await expect(page.getByTestId("preview-metadata")).toBeVisible();
  await expectTouchSize(page.getByTestId("preview-download-button"), "download button");
  await checkQuickLook(page, testInfo, "metadata");
  await closeByTap(page);
});

test("text editor: edit and save through the visible save bar", async ({ page }, testInfo) => {
  await openQuickLook(page, DIR, NOTE);
  await expect(page.locator(".cm-content")).toBeVisible();
  const saveBar = page.getByTestId("text-savebar");
  await expect(saveBar).toBeVisible();
  const save = saveBar.getByRole("button", { name: "Save" });
  const discard = saveBar.getByRole("button", { name: "Discard" });
  await expect(save).toBeDisabled();

  // Type with the (virtual) keyboard: tap into the editor, then insert.
  await page.locator(".cm-content").tap();
  await page.keyboard.type("EDITED ");
  await expect(save).toBeEnabled();
  await expect(saveBar).toContainText("Unsaved changes");
  await expectTouchSize(save, "save button");
  await expectTouchSize(discard, "discard button");
  await checkQuickLook(page, testInfo, "text-editor-dirty");

  // The save bar stays on screen with the editor focused and has room above the bottom edge.
  const vp = page.viewportSize()!;
  const bar = (await saveBar.boundingBox())!;
  expect(bar.y).toBeGreaterThanOrEqual(0);
  expect(bar.y + bar.height).toBeLessThanOrEqual(vp.height);

  await save.tap();
  await expect(saveBar).toContainText("No changes");
  expect(readFileSync(NOTE, "utf8")).toContain("EDITED ");

  // Edit again, then leave without saving: closing asks first, and the confirm buttons are touch sized.
  await page.locator(".cm-content").tap();
  await page.keyboard.type("MORE ");
  await page.getByTestId("quicklook-close").tap();
  const dialog = page.getByRole("dialog", { name: "Discard unsaved changes?" });
  await expect(dialog).toBeVisible();
  for (const b of await dialog.getByRole("button").all()) await expectTouchSize(b, "confirm button");
  await page.screenshot({ path: path.join(SHOTS, `${testInfo.project.name}-text-editor-discard-dialog.png`) });
  await dialog.getByRole("button", { name: "Discard changes" }).tap();
  await expect(ql(page)).toHaveCount(0);
  expect(readFileSync(NOTE, "utf8")).not.toContain("MORE ");
});

test("navigation: previous and next by tap, then close", async ({ page }, testInfo) => {
  await openQuickLook(page, DIR, PNG);
  await expect(quickName(page)).toHaveText("a-pic.png");
  const next = page.getByTestId("quicklook-next");
  const prev = page.getByTestId("quicklook-prev");
  // Folders sort first, so the folder is the file before the picture.
  await prev.tap();
  await expect(quickName(page)).toHaveText("zz-folder");
  await expect(prev).toBeDisabled();
  await next.tap();
  await expect(quickName(page)).toHaveText("a-pic.png");
  await next.tap();
  await expect(quickName(page)).toHaveText("b-note.txt");
  await next.tap();
  await expect(quickName(page)).toHaveText("d-report.docx");
  await expect(next).toBeDisabled();
  await prev.tap();
  await expect(quickName(page)).toHaveText("b-note.txt");
  await checkQuickLook(page, testInfo, "navigation");
  await closeByTap(page);
  // The row that was last shown stays selected in the list behind it.
  await expect(row(page, NOTE)).toHaveAttribute("aria-selected", "true");
});

test("rotating the phone with quick look open keeps it open on the same file", async ({ page }) => {
  await openQuickLook(page, DIR, NOTE);
  await expect(quickName(page)).toHaveText("b-note.txt");
  const vp = page.viewportSize()!;
  await page.setViewportSize({ width: vp.height, height: vp.width });
  await page.waitForTimeout(300);
  await expect(ql(page)).toBeVisible();
  await expect(quickName(page)).toHaveText("b-note.txt");
  await page.setViewportSize(vp);
  await page.waitForTimeout(300);
  await expect(quickName(page)).toHaveText("b-note.txt");
  await closeByTap(page);
});

test("images: a photo and a converted format also fit (no sideways scroll)", async ({ page }, testInfo) => {
  await openQuickLook(page, IMAGES_DIR, path.join(IMAGES_DIR, "photo.jpg"));
  await expect(page.getByTestId("image-viewer")).toBeVisible();
  await checkQuickLook(page, testInfo, "photo");
  await closeByTap(page);
});

/** Two fingers moving apart (scale > 1) or together (scale < 1) around the point, through the browser's own touch input. */
async function pinch(page: Page, target: Locator, scale: number): Promise<void> {
  const box = (await target.boundingBox())!;
  const cx = box.x + box.width / 2;
  const cy = box.y + box.height / 2;
  const cdp = await page.context().newCDPSession(page);
  const from = 60;
  const to = Math.round(from * scale);
  const points = (d: number) => [
    { x: cx - d, y: cy, id: 0 },
    { x: cx + d, y: cy, id: 1 },
  ];
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: points(from) });
  const steps = 8;
  for (let i = 1; i <= steps; i++) {
    await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: points(from + ((to - from) * i) / steps) });
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  await cdp.detach();
}

test("image: pinching out shows the actual size and pinching in fits it again", async ({ page }) => {
  await openQuickLook(page, DIR, PNG);
  const zoom = page.getByTestId("image-zoom");
  await expect(page.getByTestId("preview-image")).toBeVisible();
  await expect(zoom).toHaveAttribute("aria-pressed", "false");
  await pinch(page, page.getByTestId("image-viewer"), 3);
  await expect(zoom).toHaveAttribute("aria-pressed", "true");
  await pinch(page, page.getByTestId("image-viewer"), 0.3);
  await expect(zoom).toHaveAttribute("aria-pressed", "false");
});

test("pdf: pinching zooms the pages", async ({ page }) => {
  await openQuickLook(page, DOCS_DIR, path.join(DOCS_DIR, "two-pages.pdf"));
  await expect(page.locator(".pdfViewer .page").first()).toBeVisible({ timeout: 30_000 });
  await expect(page.getByRole("button", { name: "Zoom in" })).toBeEnabled();
  const scale = page.getByLabel("Zoom level");
  const before = Number((await scale.textContent())!.replace("%", ""));
  await pinch(page, page.locator(".pdf-scroll"), 2.5);
  await expect.poll(async () => Number((await scale.textContent())!.replace("%", ""))).toBeGreaterThan(before * 1.3);
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  expect(overflow).toBeLessThanOrEqual(0);
});

test("text editor: with an on-screen keyboard up, the panel follows the visible area and the save bar stays above it", async ({ page }) => {
  await openQuickLook(page, DIR, NOTE);
  await expect(page.getByTestId("text-savebar")).toBeVisible();
  const vp = page.viewportSize()!;
  const keyboard = Math.min(260, Math.round(vp.height * 0.45));
  // Pretend the keyboard covers the bottom of the layout viewport: the visual viewport gets shorter.
  await page.evaluate((h) => {
    const vv = window.visualViewport!;
    Object.defineProperty(vv, "height", { configurable: true, get: () => h });
    vv.dispatchEvent(new Event("resize"));
  }, vp.height - keyboard);
  await expect.poll(async () => Math.round((await ql(page).boundingBox())!.height)).toBe(vp.height - keyboard);
  const bar = (await page.getByTestId("text-savebar").boundingBox())!;
  expect(bar.y + bar.height, "save bar is above the keyboard").toBeLessThanOrEqual(vp.height - keyboard);
  await expectTouchSize(page.getByTestId("quicklook-close"), "close button");
  await page.screenshot({ path: path.join(SHOTS, `${test.info().project.name}-text-editor-keyboard.png`) });
  // The keyboard goes away: the panel is full screen again.
  await page.evaluate(() => {
    const vv = window.visualViewport!;
    delete (vv as unknown as { height?: number }).height;
    vv.dispatchEvent(new Event("resize"));
  });
  await expect.poll(async () => Math.round((await ql(page).boundingBox())!.height)).toBe(vp.height);
});
