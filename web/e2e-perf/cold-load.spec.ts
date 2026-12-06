// Cold load of the production UI: no HTTP cache, a LAN-like link (2 ms latency, 100 Mbit/s), a
// signed-in browser. "Ready" is the moment the first file rows of the browse view are in the DOM.
// Also reports the JavaScript that crossed the wire and which chunks loaded.
import { expect, test, type Browser } from "@playwright/test";
import { apiLogin, browseUrl, waitForNodes } from "../e2e/helpers";
import { FOLDER_10K, FOLDER_SMALL, RECORD_FIRST_ROWS, RUNS, ensure10kFolder, summarize } from "./support";

/** Lazy chunks: viewers, editors, the admin pages. None may load for a plain folder view. */
const VIEWER_CHUNKS = /PdfViewer|TextViewer|MarkdownViewer|pdf\.worker|pdfjs|codemirror|MediaViewer|VideoPlayer|AudioPlayer|hls|AdminPage/i;

interface Run {
  rowsAt: number;
  fcp: number;
  listMs: number;
  scripts: { name: string; bytes: number }[];
  scriptBytes: number;
  totalBytes: number;
}

async function coldRun(browser: Browser, baseURL: string, wirePath: string): Promise<Run> {
  const context = await browser.newContext({ baseURL });
  const login = await context.newPage();
  await apiLogin(login.request);
  await waitForNodes(login.request);
  await login.close();

  const page = await context.newPage();
  await page.addInitScript(RECORD_FIRST_ROWS);
  const cdp = await context.newCDPSession(page);
  await cdp.send("Network.enable");
  await cdp.send("Network.setCacheDisabled", { cacheDisabled: true });
  await cdp.send("Network.emulateNetworkConditions", {
    offline: false,
    latency: 2,
    downloadThroughput: 12_500_000, // 100 Mbit/s
    uploadThroughput: 12_500_000,
  });
  const meta = new Map<string, { url: string; type: string }>();
  const sizes = new Map<string, number>();
  cdp.on("Network.requestWillBeSent", (e) => meta.set(e.requestId, { url: e.request.url, type: e.type ?? "" }));
  cdp.on("Network.loadingFinished", (e) => sizes.set(e.requestId, e.encodedDataLength));

  await page.goto(browseUrl("node-a", wirePath), { waitUntil: "commit" });
  await page.getByTestId("file-row").first().waitFor({ timeout: 30_000 });
  await page.waitForFunction(() => (window as unknown as { __rowsAt: number }).__rowsAt > 0);
  const timing = await page.evaluate(() => {
    const entries = performance.getEntriesByType("resource") as PerformanceResourceTiming[];
    const list = entries.find((e) => e.name.includes("/list?"));
    const fcp = performance.getEntriesByName("first-contentful-paint")[0]?.startTime ?? 0;
    return {
      rowsAt: (window as unknown as { __rowsAt: number }).__rowsAt,
      fcp,
      listMs: list ? list.responseEnd - list.startTime : 0,
    };
  });
  // Let late requests (thumbnails, lazy chunks) show up before counting.
  await page.waitForTimeout(500);
  const scripts: Run["scripts"] = [];
  let totalBytes = 0;
  for (const [id, m] of meta) {
    const bytes = sizes.get(id) ?? 0;
    totalBytes += bytes;
    if (m.type === "Script") scripts.push({ name: new URL(m.url).pathname, bytes });
  }
  await context.close();
  return {
    ...timing,
    scripts,
    scriptBytes: scripts.reduce((n, s) => n + s.bytes, 0),
    totalBytes,
  };
}

test.beforeAll(() => ensure10kFolder());

for (const [label, folder] of [
  ["small folder", FOLDER_SMALL],
  ["10,000-entry folder", FOLDER_10K],
] as const) {
  test(`cold load, ${label}`, async ({ browser, baseURL }) => {
    const runs: Run[] = [];
    for (let i = 0; i < RUNS; i++) runs.push(await coldRun(browser, baseURL!, folder));
    const kib = (n: number) => `${(n / 1024).toFixed(1)} KiB`;
    const last = runs[runs.length - 1];
    console.log(`\ncold load, ${label}, cache off, 2 ms latency, 100 Mbit/s:`);
    console.log(`  first rows in the DOM: ${summarize(runs.map((r) => r.rowsAt))}`);
    console.log(`  first contentful paint: ${summarize(runs.map((r) => r.fcp))}`);
    console.log(`  listing request (start to last byte): ${summarize(runs.map((r) => r.listMs))}`);
    console.log(`  JavaScript on the wire: ${kib(last.scriptBytes)} in ${last.scripts.length} script(s); all requests ${kib(last.totalBytes)}`);
    for (const s of last.scripts) console.log(`    ${kib(s.bytes).padStart(10)}  ${s.name}`);
    const lazy = runs.flatMap((r) => r.scripts.map((s) => s.name)).filter((n) => VIEWER_CHUNKS.test(n));
    expect(lazy, "viewer chunks must not load on a folder view").toEqual([]);
  });
}
