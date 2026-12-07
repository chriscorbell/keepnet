// M5 verified copies and moves between nodes, through the real UI against the real hub and two
// agents: drag a folder from node-a onto a pinned folder on node-b (copy), Shift-drag and
// Ctrl+X / Ctrl+V (move), and a name clash answered in the conflict dialog.
//
// The e2e hub paces node-to-node copies (scripts/dev.sh --e2e sets [transfers] max_bytes_per_sec,
// about 1 MiB/s unless KEEPNET_E2E_TRANSFER_BPS says otherwise), so a few MiB take several seconds:
// that is the window in which the tests below look at a copy that is half done.
//
// Every test works in its own scratch folders (e2e-xfer-<random>) under the two fixture folders,
// pins its node-b folder for the sidebar drop target, and cleans everything up afterwards, so the
// fixtures other specs rely on never change.
import { expect, test, type APIRequestContext, type Locator, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { CSRF, FILES, browseUrl, pinFolder, sha256, signedIn, unpin } from "./helpers";

const NODE_B_DIR = path.join(FILES, "node-b");

/** Whether the e2e hub paces copies (KEEPNET_E2E_TRANSFER_BPS=0 turns that off). */
const PACED = (process.env.KEEPNET_E2E_TRANSFER_BPS ?? "1048576") !== "0";
const needsPacing = "needs paced copies (KEEPNET_E2E_TRANSFER_BPS=0 turned them off)";

const scratchDirs: string[] = [];
const pins: number[] = [];

function scratchName(prefix: string): string {
  return `${prefix}-${randomBytes(4).toString("hex")}`;
}

interface Fixture {
  /** Folder on node-a that holds `top`. */
  srcDir: string;
  /** The folder that is copied or moved. */
  top: string;
  topPath: string;
  /** Folder on node-b that receives it (pinned in the sidebar). */
  destDir: string;
  destName: string;
  /** Relative paths and contents of everything inside `top`. */
  files: Record<string, Buffer>;
}

/** A folder with files, a subfolder and an empty file on node-a, an empty target folder on node-b, pinned. */
async function newFixture(request: APIRequestContext, opts: { bigBytes?: number } = {}): Promise<Fixture> {
  const id = scratchName("e2e-xfer");
  const srcDir = path.join(FILES, "node-a", id);
  const destName = scratchName("dest");
  const destDir = path.join(NODE_B_DIR, id, destName);
  const top = scratchName("proj");
  const files: Record<string, Buffer> = {
    "a.txt": Buffer.from("alpha\n"),
    "b.bin": randomBytes(600_000),
    "sub/c.txt": Buffer.from("naïve café 日本語\n"),
    "sub/deep/d.txt": Buffer.from("deep\n"),
    "empty.dat": Buffer.alloc(0),
  };
  // A file that takes several seconds at the e2e pace, for tests that watch a copy in progress.
  if (opts.bigBytes) files["big.bin"] = randomBytes(opts.bigBytes);
  for (const [rel, bytes] of Object.entries(files)) {
    const full = path.join(srcDir, top, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, bytes);
  }
  mkdirSync(destDir, { recursive: true });
  // A file in the target keeps its listing (and the keyboard scope) up for the paste test.
  writeFileSync(path.join(destDir, "keep.txt"), "keep\n");
  scratchDirs.push(srcDir, path.dirname(destDir));
  pins.push(await pinFolder(request, "node-b", destDir));
  return { srcDir, top, topPath: path.join(srcDir, top), destDir, destName, files };
}

test.afterEach(async ({ page }) => {
  for (const id of pins.splice(0)) await unpin(page.request, id);
  for (const dir of scratchDirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

test.beforeEach(async ({ page }) => {
  await signedIn(page);
});

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);
const pinFor = (page: Page, name: string) => page.getByTestId("starred-item").filter({ hasText: name });

async function openFolder(page: Page, node: string, dir: string): Promise<void> {
  await page.goto(browseUrl(node, dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

/**
 * Drags `from` onto `to` with the mouse, like a person: press on the row, pull it out, move over
 * the target and let go. `whileOver` runs while the pointer hovers the target, before the drop.
 */
async function drag(page: Page, from: Locator, to: Locator, opts: { shift?: boolean; whileOver?: () => Promise<void> } = {}): Promise<void> {
  // An open machine's places can push the sidebar's pinned folders below the fold.
  await to.scrollIntoViewIfNeeded();
  await from.scrollIntoViewIfNeeded();
  const a = await from.locator(".cell-size").boundingBox();
  const b = await to.boundingBox();
  if (!a || !b) throw new Error("drag source or target isn't on screen");
  await page.mouse.move(a.x + a.width / 2, a.y + a.height / 2);
  await page.mouse.down();
  await page.mouse.move(a.x + a.width / 2 + 12, a.y + a.height / 2 + 24, { steps: 4 });
  if (opts.shift) await page.keyboard.down("Shift");
  await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2, { steps: 12 });
  await page.mouse.move(b.x + b.width / 2 + 2, b.y + b.height / 2 + 1);
  await opts.whileOver?.();
  await page.mouse.up();
  if (opts.shift) await page.keyboard.up("Shift");
}

/** Reads every file below `dir` as relative path -> bytes (folders as their own entries). */
function readTree(dir: string): Record<string, Buffer> {
  const out: Record<string, Buffer> = {};
  for (const rel of readdirSync(dir, { recursive: true, withFileTypes: false }).map(String)) {
    if (rel.includes(".keepnet-")) throw new Error(`leftover ${rel} in ${dir}`);
    const full = path.join(dir, rel);
    try {
      out[rel] = readFileSync(full);
    } catch {
      // a folder
    }
  }
  return out;
}

/** Everything in `fx.files` is there with identical bytes below `dir`, and nothing else. */
function expectCopy(dir: string, fx: Fixture): void {
  const got = readTree(dir);
  expect(Object.keys(got).sort()).toEqual(Object.keys(fx.files).sort());
  for (const [rel, bytes] of Object.entries(fx.files)) {
    expect(got[rel]!.length, rel).toBe(bytes.length);
    expect(sha256(got[rel]!), rel).toBe(sha256(bytes));
  }
}

/** What the hub lists in `node`'s trash. */
async function trashedOn(page: Page, node: string): Promise<{ name: string; original_path: string; kind: string }[]> {
  const res = await page.request.get("/api/v1/trash");
  expect(res.status()).toBe(200);
  const body = (await res.json()) as { nodes: { node: string; items: { name: string; original_path: string; kind: string }[] }[] };
  return body.nodes.find((n) => n.node === node)?.items ?? [];
}

/** The hub's job whose items include `source` (newest first). */
async function hubJobFor(page: Page, source: string): Promise<{ id: string; state: string; bytes_total: number; bytes_done: number } | undefined> {
  const res = await page.request.get("/api/v1/transfers");
  expect(res.status()).toBe(200);
  const body = (await res.json()) as { jobs: { id: string; state: string; bytes_total: number; bytes_done: number; items: { source: string }[] }[] };
  return body.jobs.find((j) => j.items.some((i) => i.source === source));
}

/** The panel's row for the job that mentions `name`, once it is done and verified. */
async function expectVerified(page: Page, name: string, title: RegExp): Promise<Locator> {
  const job = page.getByTestId("transfer-job").filter({ hasText: name });
  await expect(job).toHaveCount(1);
  await expect(job).toHaveAttribute("data-job-status", "done", { timeout: 45_000 });
  await expect(job).toHaveAttribute("data-verification", "verified");
  await expect(job).toContainText(title);
  await expect(job.getByRole("progressbar")).toBeVisible();
  return job;
}

test("copies a folder to another node by dragging, verified", async ({ page }) => {
  const fx = await newFixture(page.request);
  await openFolder(page, "node-a", fx.srcDir);
  await expect(rowFor(page, fx.topPath)).toBeVisible();

  await drag(page, rowFor(page, fx.topPath), pinFor(page, fx.destName), {
    whileOver: async () => {
      // The chip next to the pointer says what the drop does, and how to make it a move.
      const chip = page.getByTestId("drop-chip");
      await expect(chip).toContainText("Copy to node-b");
      await expect(chip).toContainText("Hold Shift to move");
      await expect(pinFor(page, fx.destName)).toHaveClass(/is-drop-valid/);
    },
  });

  await expectVerified(page, fx.top, /Copying/);
  // On node-b's disk: the same tree and identical bytes; the source is untouched.
  expectCopy(path.join(fx.destDir, fx.top), fx);
  expectCopy(fx.topPath, fx);
  // And through the UI and the hub's own listing.
  await page.goto(browseUrl("node-b", fx.destDir));
  await expect(rowFor(page, path.join(fx.destDir, fx.top))).toBeVisible();
  const listing = await page.request.get(`/api/v1/nodes/node-b/list?path=${encodeURIComponent(path.join(fx.destDir, fx.top))}`);
  expect(listing.status()).toBe(200);
  const names = ((await listing.json()) as { entries: { name: string }[] }).entries.map((e) => e.name).sort();
  expect(names).toEqual(["a.txt", "b.bin", "empty.dat", "sub"]);
});

test("moves a folder to another node with Shift while dragging", async ({ page }) => {
  const fx = await newFixture(page.request);
  await openFolder(page, "node-a", fx.srcDir);
  await expect(rowFor(page, fx.topPath)).toBeVisible();

  await drag(page, rowFor(page, fx.topPath), pinFor(page, fx.destName), {
    shift: true,
    whileOver: async () => {
      await expect(page.getByTestId("drop-chip")).toContainText("Move to node-b");
    },
  });

  await expectVerified(page, fx.top, /Moving/);
  expectCopy(path.join(fx.destDir, fx.top), fx);
  // The source went to node-a's trash: gone from the folder, on disk and on screen...
  expect(existsSync(fx.topPath)).toBe(false);
  await expect(rowFor(page, fx.topPath)).toHaveCount(0);
  // ...and it is in node-a's trash (the hub's list, then the trash page), not deleted.
  const trashed = await trashedOn(page, "node-a");
  expect(trashed.filter((t) => t.original_path === fx.topPath).map((t) => t.name)).toEqual([fx.top]);
  expect(trashed.filter((t) => t.original_path === fx.topPath)[0]!.kind).toBe("dir");
  await page.goto("/trash");
  const section = page.locator('[data-testid="trash-node"][data-node="node-a"]');
  await expect(section.getByTestId("trash-item").filter({ hasText: fx.top })).toHaveCount(1);
  // And not in node-b's: that one got the copy.
  expect((await trashedOn(page, "node-b")).some((t) => t.original_path === path.join(fx.destDir, fx.top))).toBe(false);
});

test("moves with Ctrl+X and Ctrl+V between nodes", async ({ page }) => {
  const fx = await newFixture(page.request);
  await openFolder(page, "node-a", fx.srcDir);
  const row = rowFor(page, fx.topPath);
  await row.locator(".cell-size").click();
  await expect(row).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Control+x");

  // Open node-b's folder through the sidebar (the clipboard lives in this page), then paste.
  await pinFor(page, fx.destName).click();
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(fx.destName);
  await expect(rowFor(page, path.join(fx.destDir, "keep.txt"))).toBeVisible();
  await rowFor(page, path.join(fx.destDir, "keep.txt")).locator(".cell-size").click();
  await page.keyboard.press("Control+v");

  await expectVerified(page, fx.top, /Moving/);
  expectCopy(path.join(fx.destDir, fx.top), fx);
  expect(existsSync(fx.topPath)).toBe(false);
  // The folder shows up where it was pasted without reloading.
  await expect(rowFor(page, path.join(fx.destDir, fx.top))).toBeVisible();
});

test("asks about a name clash and keeps both", async ({ page }) => {
  const fx = await newFixture(page.request);
  await openFolder(page, "node-a", fx.srcDir);
  await expect(rowFor(page, fx.topPath)).toBeVisible();

  await drag(page, rowFor(page, fx.topPath), pinFor(page, fx.destName));
  await expectVerified(page, fx.top, /Copying/);

  // The same folder again: the hub finds the name taken and the dialog asks.
  await drag(page, rowFor(page, fx.topPath), pinFor(page, fx.destName));
  const dialog = page.getByRole("dialog", { name: `“${fx.top}” already exists in ${fx.destName}` });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Keep both" }).click();
  await expect(dialog).toBeHidden();

  // Earlier tests' jobs stay in the panel (the hub is shared), so look at this folder's two.
  const jobs = page.getByTestId("transfer-job").filter({ hasText: fx.top });
  await expect(jobs).toHaveCount(2);
  for (const job of await jobs.all()) {
    await expect(job).toHaveAttribute("data-job-status", "done", { timeout: 45_000 });
    await expect(job).toHaveAttribute("data-verification", "verified");
  }
  expectCopy(path.join(fx.destDir, fx.top), fx);
  expectCopy(path.join(fx.destDir, `${fx.top} (1)`), fx);
  // Both copies are listed on node-b.
  const names = readdirSync(fx.destDir).sort();
  expect(names).toEqual([`${fx.top}`, `${fx.top} (1)`, "keep.txt"].sort());
});

test("the hub refuses a transfer within one node", async ({ page }) => {
  const res = await page.request.post("/api/v1/transfers", {
    headers: CSRF,
    data: { kind: "copy", source_node: "node-a", sources: ["/srv/x"], dest_node: "node-a", dest_dir: "/srv/y" },
  });
  expect(res.status()).toBe(400);
});

test("the transfer panel shows a copy that is half done, then finishes it verified", async ({ page }) => {
  test.skip(!PACED, needsPacing);
  const fx = await newFixture(page.request, { bigBytes: 6 * 1024 * 1024 });
  await openFolder(page, "node-a", fx.srcDir);
  await expect(rowFor(page, fx.topPath)).toBeVisible();

  await drag(page, rowFor(page, fx.topPath), pinFor(page, fx.destName));

  const job = page.getByTestId("transfer-job").filter({ hasText: fx.top });
  await expect(job).toHaveCount(1);
  const bar = job.getByRole("progressbar");
  // Mid-progress: running, not yet verified, with a bar that is neither empty nor full.
  await expect(job).toHaveAttribute("data-job-status", "running", { timeout: 20_000 });
  await expect
    .poll(async () => Number(await bar.getAttribute("aria-valuenow")), { timeout: 30_000, message: "the bar to move" })
    .toBeGreaterThan(5);
  const seen = Number(await bar.getAttribute("aria-valuenow"));
  expect(seen).toBeLessThan(100);
  await expect(job).not.toHaveAttribute("data-job-status", "done");
  await expect(job).not.toHaveAttribute("data-verification", "verified");
  // The hub agrees: some bytes are across, not all, and what is across never goes back.
  const midway = await hubJobFor(page, path.join(fx.srcDir, fx.top));
  expect(midway?.state).toBe("running");
  expect(midway!.bytes_done).toBeGreaterThan(0);
  expect(midway!.bytes_done).toBeLessThan(midway!.bytes_total);
  // The copy goes on to the end: the bar never goes back, and the job ends verified.
  let last = seen;
  await expect
    .poll(
      async () => {
        const status = await job.getAttribute("data-job-status");
        const now = Number((await bar.getAttribute("aria-valuenow", { timeout: 500 }).catch(() => null)) ?? last);
        if (now < last) return `the bar went back from ${last} to ${now}`;
        last = now;
        return status;
      },
      { timeout: 45_000, intervals: [250] },
    )
    .toBe("done");
  await expect(job).toHaveAttribute("data-verification", "verified");
  expectCopy(path.join(fx.destDir, fx.top), fx);
});

test("a cut stays on the clipboard until the move to another node is done", async ({ page }) => {
  test.skip(!PACED, needsPacing);
  const fx = await newFixture(page.request, { bigBytes: 6 * 1024 * 1024 });
  await openFolder(page, "node-a", fx.srcDir);
  const row = rowFor(page, fx.topPath);
  await row.locator(".cell-size").click();
  await page.keyboard.press("Control+x");

  await pinFor(page, fx.destName).click();
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(fx.destName);
  const keep = rowFor(page, path.join(fx.destDir, "keep.txt"));
  await expect(keep).toBeVisible();
  await keep.locator(".cell-size").click();
  await page.keyboard.press("Control+v");

  const job = page.getByTestId("transfer-job").filter({ hasText: fx.top });
  await expect(job).toHaveAttribute("data-job-status", "running", { timeout: 20_000 });
  // Pasting the same cut again while it moves is refused, with a reason, and starts nothing.
  await keep.locator(".cell-size").click();
  await page.keyboard.press("Control+v");
  await expect(page.getByRole("alert").filter({ hasText: "already being moved" })).toBeVisible();
  await expect(page.getByTestId("transfer-job").filter({ hasText: fx.top })).toHaveCount(1);
  expect(existsSync(fx.topPath)).toBe(true);

  // Done: the cut is spent, so another paste has nothing to paste.
  await expect(job).toHaveAttribute("data-job-status", "done", { timeout: 45_000 });
  expect(existsSync(fx.topPath)).toBe(false);
  await keep.locator(".cell-size").click();
  await page.keyboard.press("Control+v");
  await expect(page.getByRole("status").filter({ hasText: "Nothing to paste." })).toBeVisible();
});

test("a cut whose move is cancelled stays on the clipboard and can be pasted again", async ({ page }) => {
  test.skip(!PACED, needsPacing);
  const fx = await newFixture(page.request, { bigBytes: 6 * 1024 * 1024 });
  await openFolder(page, "node-a", fx.srcDir);
  await rowFor(page, fx.topPath).locator(".cell-size").click();
  await page.keyboard.press("Control+x");
  await pinFor(page, fx.destName).click();
  const keep = rowFor(page, path.join(fx.destDir, "keep.txt"));
  await expect(keep).toBeVisible();
  await keep.locator(".cell-size").click();
  await page.keyboard.press("Control+v");

  const job = page.getByTestId("transfer-job").filter({ hasText: fx.top });
  await expect(job).toHaveAttribute("data-job-status", "running", { timeout: 20_000 });
  const hub = await hubJobFor(page, path.join(fx.srcDir, fx.top));
  expect(hub).toBeTruthy();
  const cancelled = await page.request.post(`/api/v1/transfers/${hub!.id}/cancel`, { headers: CSRF });
  expect(cancelled.status()).toBe(200);
  await expect(job).toHaveAttribute("data-job-status", "cancelled", { timeout: 20_000 });
  // The source was never touched and the cut is still there: paste it again and it goes through.
  expect(existsSync(fx.topPath)).toBe(true);
  await keep.locator(".cell-size").click();
  await page.keyboard.press("Control+v");
  await expect(page.getByTestId("transfer-job").filter({ hasText: fx.top })).toHaveCount(2);
  await expect.poll(async () => (await hubJobFor(page, path.join(fx.srcDir, fx.top)))?.state, { timeout: 60_000 }).toBe("done");
  expectCopy(path.join(fx.destDir, fx.top), fx);
  expect(existsSync(fx.topPath)).toBe(false);
});
