// M3 flows in a real browser against a real hub and agents: quick look from the keyboard, the
// image and media viewers, thumbnails (or the honest "this hub can't" path), and the metadata
// fallback. Which hub tools exist varies by machine, so tests read /previews/capabilities and
// assert whichever path applies.
import { expect, test, type Page } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { deflateSync } from "node:zlib";
import { NODE_A_DIR, VIDEO, browseUrl, encodeWirePath, resetPrefs, signedIn } from "./helpers";
import { setFolderViewPref } from "./folder-helpers";

const DIR = path.join(NODE_A_DIR, "preview-e2e");
const PNG = path.join(DIR, "a-pic.png");
const TEXT = path.join(DIR, "b-note.txt");
const DOCX = path.join(DIR, "d-report.docx");
const FOLDER = path.join(DIR, "zz-folder");
const MKV = path.join(DIR, "e-remux.mkv");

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

/** A small valid RGB PNG with a gradient, so there's something to see. */
function makePng(width: number, height: number): Buffer {
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header[8] = 8; // bit depth
  header[9] = 2; // RGB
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
  writeFileSync(PNG, makePng(96, 64));
  writeFileSync(TEXT, "quick look sample\nsecond line\n");
  writeFileSync(DOCX, "not really a Word document\n");
  // The same H.264 video in a Matroska container: browsers can't play that directly, so quick look
  // has to use the hub's transcode stream.
  const mp4 = path.join(path.dirname(VIDEO), "test-video.mp4");
  if (!existsSync(MKV) && existsSync(mp4)) {
    try {
      execFileSync("ffmpeg", ["-loglevel", "error", "-y", "-i", mp4, "-c", "copy", MKV]);
    } catch {
      // No ffmpeg on this machine: the transcode test skips itself.
    }
  }
});

test.beforeEach(async ({ page }) => {
  await signedIn(page);
  await resetPrefs(page.request);
});
test.afterEach(async ({ page }) => {
  await resetPrefs(page.request);
});

interface Caps {
  enabled: string[];
  disabled: { feature: string; reason: string }[];
  thumbnail_extensions: string[];
}

async function capabilities(page: Page): Promise<Caps> {
  const res = await page.request.get("/api/v1/previews/capabilities");
  expect(res.status()).toBe(200);
  return (await res.json()) as Caps;
}

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const quickName = (page: Page) => page.getByTestId("quicklook-name");

/** Selects a row (a click selects anywhere on it; the name would do too). */
async function selectRow(page: Page, p: string) {
  await row(page, p).locator(".cell-kind").click();
}

async function openFolder(page: Page, dir: string) {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByTestId("file-list")).toBeVisible();
}

test("Space opens the viewer, Left/Right step through the files, Escape closes it before clearing the selection", async ({ page }) => {
  await openFolder(page, DIR);
  await selectRow(page, PNG);
  await page.keyboard.press("Space");

  await expect(page.getByTestId("quicklook")).toBeVisible();
  await expect(quickName(page)).toHaveText("a-pic.png");
  // The image comes straight from the raw endpoint and really decodes.
  const img = page.getByTestId("preview-image");
  await expect(img).toBeVisible();
  await expect.poll(() => img.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBe(96);
  expect(await img.getAttribute("src")).toContain(`/raw/${encodeWirePath(PNG)}`);

  // Right: the next file; the cursor in the list behind it follows. Left goes back.
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("b-note.txt");
  await expect(row(page, TEXT)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("ArrowLeft");
  await expect(quickName(page)).toHaveText("a-pic.png");
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText("b-note.txt");

  // Escape closes the viewer first and keeps the selection; a second Escape clears it.
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  await expect(row(page, TEXT)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Escape");
  await expect(row(page, TEXT)).toHaveAttribute("aria-selected", "false");

  // Space closes it again, too.
  await selectRow(page, PNG);
  await page.keyboard.press("Space");
  await expect(page.getByTestId("quicklook")).toBeVisible();
  await page.keyboard.press("Space");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
});

test("a text file opens in quick look with its header actions and no error", async ({ page }) => {
  await openFolder(page, DIR);
  await selectRow(page, TEXT);
  await page.keyboard.press("Space");
  await expect(quickName(page)).toHaveText("b-note.txt");
  const panel = page.getByTestId("quicklook");
  await expect(panel.getByRole("link", { name: "Download" })).toHaveAttribute("href", /raw\/.*b-note\.txt\?download=1/);
  // The viewer chunk loads lazily; whatever it shows, it isn't the error/metadata fallback.
  await expect(panel.locator(".spinner")).toHaveCount(0, { timeout: 20_000 });
  await expect(page.getByTestId("preview-message")).toHaveCount(0);
  await expect(panel.locator(".ql-card")).not.toBeEmpty();
  await page.getByRole("button", { name: "Close quick look" }).click();
  await expect(panel).toHaveCount(0);
});

test("a folder never opens in the viewer: Space does nothing, and stepping skips it", async ({ page }) => {
  await openFolder(page, DIR);
  await selectRow(page, FOLDER);
  await page.keyboard.press("Space");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  // The folder sorts first: from the first file, Left has nowhere to go.
  await selectRow(page, PNG);
  await page.keyboard.press("Space");
  await expect(quickName(page)).toHaveText("a-pic.png");
  await expect(page.getByTestId("quicklook-prev")).toBeDisabled();
  await page.keyboard.press("ArrowLeft");
  await expect(quickName(page)).toHaveText("a-pic.png");
});

test("a Word file shows the hub's reason when Office previews are off", async ({ page }) => {
  const caps = await capabilities(page);
  const off = caps.disabled.find((d) => d.feature === "office");
  test.skip(!off, "this hub can convert Office files, and this fixture isn't a real one");
  await openFolder(page, DIR);
  await selectRow(page, DOCX);
  await page.keyboard.press("Space");
  const message = page.getByTestId("preview-message");
  await expect(message).toBeVisible();
  await expect(message).toContainText(/LibreOffice/i);
  await expect(page.getByTestId("preview-download-button")).toBeVisible();
});

test("grid thumbnails: shown when the hub can make them, an icon (and a stated reason) when it can't", async ({ page }) => {
  const caps = await capabilities(page);
  const canThumbPng = caps.thumbnail_extensions.includes("png");
  await setFolderViewPref(page.request, "node-a", DIR, "grid");
  const thumbRequests: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("/thumb/")) thumbRequests.push(r.url());
  });
  await page.goto(browseUrl("node-a", DIR));
  await expect(page.getByTestId("file-grid")).toBeVisible();
  const tile = page.locator(`[data-testid="file-tile"][data-path="${PNG}"]`);
  await expect(tile).toBeVisible();

  if (canThumbPng) {
    await expect(tile.getByTestId("thumb-img")).toBeVisible();
    await expect.poll(() => tile.getByTestId("thumb-img").evaluate((el: HTMLImageElement) => el.naturalWidth > 0)).toBe(true);
    expect(thumbRequests.some((u) => u.includes(`/thumb/${encodeWirePath(PNG)}?v=`))).toBe(true);
  } else {
    // No libvips here: the tile keeps its icon, the UI never asks for a thumbnail it can't get,
    // and the capabilities explain why.
    await expect(tile.locator("svg").first()).toBeVisible();
    await expect(tile.getByTestId("thumb-img")).toHaveCount(0);
    expect(thumbRequests.filter((u) => u.endsWith(".png") || u.includes("a-pic.png"))).toEqual([]);
    expect(caps.disabled.some((d) => d.feature === "image_thumbnails")).toBe(true);
  }
  // Text files never get thumbnail requests.
  expect(thumbRequests.some((u) => u.includes("b-note.txt"))).toBe(false);
});

test("a WebM video direct-plays in quick look and seeks", async ({ page }) => {
  const videoDir = path.dirname(VIDEO);
  const info = await page.request.get(`/api/v1/nodes/node-a/preview/info?path=${encodeURIComponent(VIDEO)}`);
  expect(info.status()).toBe(200);
  const body = (await info.json()) as { kind: string; media?: { direct_play: boolean } };
  expect(body.kind).toBe("video");
  test.skip(body.media?.direct_play !== true, "this hub couldn't probe the video (no ffprobe), so it won't claim direct play");

  await openFolder(page, videoDir);
  await selectRow(page, VIDEO);
  await page.keyboard.press("Space");
  const viewer = page.getByTestId("media-viewer");
  await expect(viewer).toBeVisible({ timeout: 20_000 });
  await expect(viewer).toHaveAttribute("data-mode", "direct");
  const video = page.getByTestId("preview-video");
  expect(await video.getAttribute("src")).toContain(`/raw/${encodeWirePath(VIDEO)}`);

  await video.evaluate(async (el: HTMLVideoElement) => {
    el.muted = true;
    await el.play();
  });
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 15_000 }).toBeGreaterThan(0.3);
  // Seeking uses Range requests through the hub.
  await video.evaluate((el: HTMLVideoElement) => {
    el.currentTime = 20;
  });
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 15_000 }).toBeGreaterThan(19.5);
  // Still direct: no fallback happened.
  await expect(viewer).toHaveAttribute("data-mode", "direct");

  // The video owns the arrow keys while it has focus; the viewer doesn't step.
  await video.focus();
  await page.keyboard.press("ArrowRight");
  await expect(quickName(page)).toHaveText(path.basename(VIDEO));
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
});

test("an H.264 MP4 plays directly, or switches to the converted stream where the browser can't decode it", async ({ page }) => {
  const mp4 = path.join(path.dirname(VIDEO), "test-video.mp4");
  await openFolder(page, path.dirname(mp4));
  await selectRow(page, mp4);
  await page.keyboard.press("Space");
  const viewer = page.getByTestId("media-viewer");
  await expect(viewer).toBeVisible({ timeout: 20_000 });
  // A browser without an H.264 decoder errors and the UI switches to a converted stream; one with a
  // decoder just plays. Both are correct.
  const video = page.getByTestId("preview-video");
  await expect
    .poll(async () => {
      if ((await viewer.getAttribute("data-mode")) !== "direct") return "converted";
      return (await video.evaluate((el: HTMLVideoElement) => el.readyState >= 2)) ? "direct" : "pending";
    }, { timeout: 20_000 })
    .not.toBe("pending");
  const mode = await viewer.getAttribute("data-mode");
  test.info().annotations.push({ type: "mode", description: String(mode) });
  console.log(`mp4 playback mode: ${mode}`);
  if (mode === "progressive") {
    await expect(video).toHaveAttribute("src", /\/preview\/stream\/.*test-video\.mp4\?start=0/);
    await expect(page.getByTestId("mv-seek")).toBeVisible();
  } else if (mode === "hls-native") {
    await expect(video).toHaveAttribute("src", /\/preview\/hls\/.*test-video\.mp4\?v=/);
  }
});

/** Forces how quick look plays converted media, the way a user could with `keepnet:media-engine`. */
async function forceEngine(page: Page, engine: "native" | "hlsjs" | "progressive") {
  await page.addInitScript((value) => window.localStorage.setItem("keepnet:media-engine", value), engine);
}

/** The probe says the MKV needs converting; returns its duration in seconds. */
async function mkvDuration(page: Page): Promise<number> {
  test.skip(!existsSync(MKV), "no ffmpeg here to make the Matroska fixture");
  const info = await page.request.get(`/api/v1/nodes/node-a/preview/info?path=${encodeURIComponent(MKV)}`);
  const body = (await info.json()) as { media?: { direct_play: boolean; transcode: boolean; duration_ms?: number } };
  test.skip(!body.media?.transcode, "this hub can't transcode (no ffmpeg)");
  expect(body.media?.direct_play).toBe(false);
  return (body.media?.duration_ms ?? 0) / 1000;
}

/** Notes which HLS segments the page asks the hub for (`part=<n>`; the init segment is -1). */
function watchHls(page: Page) {
  const parts: number[] = [];
  const playlists: string[] = [];
  page.on("request", (r) => {
    const url = new URL(r.url());
    if (!url.pathname.includes("/preview/hls/")) return;
    const part = url.searchParams.get("part");
    if (part === null) playlists.push(r.url());
    else parts.push(part === "init" ? -1 : Number(part));
  });
  return { parts, playlists };
}

async function openMkv(page: Page) {
  await openFolder(page, DIR);
  await selectRow(page, MKV);
  await page.keyboard.press("Space");
  const viewer = page.getByTestId("media-viewer");
  await expect(viewer).toBeVisible({ timeout: 20_000 });
  return { viewer, video: page.getByTestId("preview-video") };
}

const currentTime = (video: ReturnType<Page["getByTestId"]>) => video.evaluate((el: HTMLVideoElement) => el.currentTime);

test("a Matroska video plays through hls.js with native seeking", async ({ page }) => {
  const seconds = await mkvDuration(page);
  await forceEngine(page, "hlsjs");
  const hls = watchHls(page);
  const { viewer, video } = await openMkv(page);
  await expect(viewer).toHaveAttribute("data-mode", "hls-js");
  await expect(page.getByTestId("mv-note")).toContainText("converted stream");
  // The browser's own controls, no custom bar; the converted file is never fetched before play.
  await expect(video).toHaveJSProperty("controls", true);
  await expect(page.getByTestId("mv-seek")).toHaveCount(0);
  // Opening loads the playlist, then waits: poll until it was requested, so this isn't vacuous.
  await expect.poll(() => hls.playlists.length, { timeout: 20_000 }).toBeGreaterThan(0);
  await page.waitForTimeout(500);
  expect(hls.parts).toEqual([]);

  await video.evaluate(async (el: HTMLVideoElement) => {
    el.muted = true;
    await el.play();
  });
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(0.5);
  expect(hls.playlists.length).toBeGreaterThan(0);
  expect(hls.parts).toContain(0);
  await expect
    .poll(() => video.evaluate((el: HTMLVideoElement) => el.duration), { timeout: 15_000 })
    .toBeGreaterThan(seconds - 1);
  expect(await video.evaluate((el: HTMLVideoElement) => el.duration)).toBeLessThan(seconds + 1);

  // Seeking is the browser's: no new element, no ?start=.
  await video.evaluate((el: HTMLVideoElement) => {
    el.currentTime = 21;
  });
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(21.5);
  await expect(viewer).toHaveAttribute("data-mode", "hls-js");
  expect(await video.getAttribute("src")).toMatch(/^blob:/);
  expect(hls.parts).toContain(3);
});

test("seeking before play fetches only the segments around the target", async ({ page }) => {
  await mkvDuration(page);
  await forceEngine(page, "hlsjs");
  const hls = watchHls(page);
  const { viewer, video } = await openMkv(page);
  await expect(viewer).toHaveAttribute("data-mode", "hls-js");
  // Wait for the playlist, then jump to 21 s (segment 3 covers 19.2 to 25.6 s) before anything plays.
  await expect.poll(() => hls.playlists.length).toBeGreaterThan(0);
  await video.evaluate((el: HTMLVideoElement) => {
    el.muted = true;
    el.currentTime = 21;
  });
  await video.evaluate((el: HTMLVideoElement) => el.play());
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(21.5);
  expect(hls.parts).toContain(3);
  // Nothing before the target was converted or downloaded.
  expect(hls.parts.filter((n) => n >= 0 && n < 3)).toEqual([]);
});

test("a Matroska video plays through the browser's own HLS where it has it", async ({ page }) => {
  await mkvDuration(page);
  await page.goto("/");
  const nativeHls = await page.evaluate(() => document.createElement("video").canPlayType("application/vnd.apple.mpegurl"));
  test.skip(nativeHls === "", "this browser has no native HLS (Safari and iOS do)");
  await forceEngine(page, "native");
  const hls = watchHls(page);
  const { viewer, video } = await openMkv(page);
  await expect(viewer).toHaveAttribute("data-mode", "hls-native");
  expect(await video.getAttribute("src")).toMatch(/\/preview\/hls\/.*e-remux\.mkv\?v=\d+-\d+$/);
  await video.evaluate(async (el: HTMLVideoElement) => {
    el.muted = true;
    await el.play();
  });
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(0.5);
  await video.evaluate((el: HTMLVideoElement) => {
    el.currentTime = 21;
  });
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(21.5);
  expect(hls.parts).toContain(3);
});

test("the HLS playlist and segments need the session cookie", async ({ page, playwright, baseURL }) => {
  await mkvDuration(page);
  const playlist = `/api/v1/nodes/node-a/preview/hls/${encodeWirePath(MKV)}`;
  const text = await (await page.request.get(playlist)).text();
  expect(text.startsWith("#EXTM3U")).toBe(true);
  const anonymous = await playwright.request.newContext({ baseURL });
  try {
    expect((await anonymous.get(playlist)).status()).toBe(401);
    const init = text.match(/#EXT-X-MAP:URI="([^"]+)"/)?.[1];
    expect(init).toBeTruthy();
    const partUrl = new URL(init ?? "", `${baseURL}${playlist}`);
    expect((await anonymous.get(partUrl.href)).status()).toBe(401);
    expect((await page.request.get(partUrl.href)).status()).toBe(200);
  } finally {
    await anonymous.dispose();
  }
});

test("a failed playlist is reloaded once; a second failure falls back to the progressive stream", async ({ page }) => {
  await mkvDuration(page);
  await forceEngine(page, "hlsjs");
  let failures = 0;
  // The first playlist request fails (a fatal hls.js error); the reload gets through.
  await page.route(/\/preview\/hls\/[^?]*\?v=[\d-]+$/, (route) => (failures++ < 1 ? route.abort("failed") : route.continue()));
  const { viewer, video } = await openMkv(page);
  await video.evaluate(async (el: HTMLVideoElement) => {
    el.muted = true;
    await el.play().catch(() => undefined);
  });
  await expect.poll(() => currentTime(video), { timeout: 40_000 }).toBeGreaterThan(0.5);
  await expect(viewer).toHaveAttribute("data-mode", "hls-js");

  // Now nothing about HLS works: the viewer lands on the old stream, whose own controls take over.
  await page.unroute(/\/preview\/hls\/[^?]*\?v=[\d-]+$/);
  await page.keyboard.press("Escape");
  await expect(page.getByTestId("quicklook")).toHaveCount(0);
  await page.route(/\/preview\/hls\//, (route) => route.abort("failed"));
  await selectRow(page, MKV);
  await page.keyboard.press("Space");
  await expect(page.getByTestId("media-viewer")).toHaveAttribute("data-mode", "progressive", { timeout: 40_000 });
  await expect(page.getByTestId("mv-seek")).toBeVisible();
});

test("a Matroska video plays from the progressive transcode stream and seeking restarts it", async ({ page }) => {
  await mkvDuration(page);
  await forceEngine(page, "progressive");
  const { viewer, video } = await openMkv(page);
  await expect(viewer).toHaveAttribute("data-mode", "progressive", { timeout: 20_000 });
  await expect(video).toHaveAttribute("src", /\/preview\/stream\/.*e-remux\.mkv\?start=0/);

  await page.getByTestId("mv-play").click();
  await expect
    .poll(() => video.evaluate((el: HTMLVideoElement) => el.currentTime), { timeout: 30_000 })
    .toBeGreaterThan(0.5);

  // Letting go of the seek bar restarts the stream at that time; the clock shows absolute time.
  const seek = page.getByTestId("mv-seek");
  await seek.fill("20");
  await seek.dispatchEvent("pointerup");
  await expect(video).toHaveAttribute("src", /start=20$/);
  await expect
    .poll(
      async () => {
        const text = (await page.getByTestId("mv-time").textContent()) ?? "0:00";
        const [m, s] = text.split(":").map(Number);
        return m * 60 + s;
      },
      { timeout: 30_000 },
    )
    .toBeGreaterThanOrEqual(20);
});
