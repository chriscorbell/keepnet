// M0 proof: a file streamed agent -> hub -> browser, with Range requests and
// <video> seeking working through the relay.
import { expect, test } from "@playwright/test";
import { statSync } from "node:fs";
import { VIDEO, rawUrl, readFixture, sha256, signedIn } from "./helpers";

test.beforeEach(async ({ page }) => {
  await signedIn(page);
});

test("full download and Range requests at several offsets match the file", async ({ page }) => {
  const file = readFixture(VIDEO);
  const size = statSync(VIDEO).size;
  const url = rawUrl("node-a", VIDEO);

  const full = await page.request.get(url);
  expect(full.status()).toBe(200);
  expect(full.headers()["content-length"]).toBe(String(size));
  expect(full.headers()["accept-ranges"]).toBe("bytes");
  expect(full.headers()["content-type"]).toContain("video/webm");
  expect(full.headers()["content-disposition"]).toMatch(/^inline/);
  expect(sha256(await full.body())).toBe(sha256(file));

  const mid = Math.floor(size / 2);
  const cases: { range: string; start: number; end: number }[] = [
    { range: "bytes=0-99", start: 0, end: 99 },
    { range: `bytes=${mid}-${mid + 65535}`, start: mid, end: mid + 65535 },
    { range: "bytes=-500", start: size - 500, end: size - 1 },
    { range: `bytes=${size - 1}-${size - 1}`, start: size - 1, end: size - 1 },
    { range: `bytes=${size - 1000}-`, start: size - 1000, end: size - 1 },
    { range: `bytes=${mid}-${size + 5000}`, start: mid, end: size - 1 },
  ];
  for (const c of cases) {
    const res = await page.request.get(url, { headers: { Range: c.range } });
    expect(res.status(), c.range).toBe(206);
    expect(res.headers()["content-range"], c.range).toBe(`bytes ${c.start}-${c.end}/${size}`);
    expect(res.headers()["content-length"], c.range).toBe(String(c.end - c.start + 1));
    const body = await res.body();
    expect(sha256(body), c.range).toBe(sha256(file.subarray(c.start, c.end + 1)));
  }

  const bad = await page.request.get(url, { headers: { Range: `bytes=${size + 10}-` } });
  expect(bad.status()).toBe(416);
  expect(bad.headers()["content-range"]).toBe(`bytes */${size}`);

  const dl = await page.request.get(rawUrl("node-a", VIDEO, true));
  expect(dl.headers()["content-disposition"]).toMatch(/^attachment/);
  expect(dl.headers()["content-disposition"]).toContain("test-video.webm");
});

test("a <video> element plays and seeks through the relay", async ({ page }) => {
  const url = rawUrl("node-a", VIDEO);
  const partials: string[] = [];
  page.on("response", (res) => {
    if (res.url().includes("/raw/") && res.status() === 206) {
      partials.push(res.request().headers()["range"] ?? "");
    }
  });
  await page.goto("/");

  const result = await page.evaluate(async (src) => {
    const video = document.createElement("video");
    video.muted = true;
    video.preload = "auto";
    video.src = src;
    document.body.appendChild(video);
    const once = (ev: string) =>
      new Promise<void>((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error(`timeout waiting for ${ev}`)), 20_000);
        video.addEventListener(ev, () => {
          clearTimeout(timer);
          resolve();
        }, { once: true });
        video.addEventListener("error", () => {
          clearTimeout(timer);
          reject(new Error(`video error ${video.error?.code}`));
        }, { once: true });
      });
    await once("loadedmetadata");
    const duration = video.duration;
    const seeks: number[] = [];
    for (const t of [20, 5, 27.5, 12]) {
      video.currentTime = t;
      await once("seeked");
      seeks.push(video.currentTime);
    }
    await video.play();
    await new Promise((r) => setTimeout(r, 500));
    const playedTo = video.currentTime;
    video.pause();
    return { duration, seeks, playedTo, readyState: video.readyState };
  }, url);

  expect(result.duration).toBeGreaterThan(29);
  expect(result.seeks[0]).toBeCloseTo(20, 0);
  expect(result.seeks[1]).toBeCloseTo(5, 0);
  expect(result.seeks[2]).toBeCloseTo(27.5, 0);
  expect(result.seeks[3]).toBeCloseTo(12, 0);
  expect(result.playedTo).toBeGreaterThan(12);
  expect(result.readyState).toBeGreaterThanOrEqual(2);
  // The browser fetched the media with Range requests (206) through the hub.
  // At least one seek needed bytes the browser didn't have yet, so it asked
  // the relay for a range starting past the beginning.
  expect(partials.some((r) => /^bytes=[1-9]/.test(r))).toBe(true);
  console.log(`video seek proof: ${partials.length} partial responses, ranges: ${partials.slice(0, 8).join(", ")}`);
});
