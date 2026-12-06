// M2: an offline node is still browsable from the hub's index, and Admin shows indexing
// status and settings. node-c (started by `scripts/dev.sh --e2e`) indexes .dev/files/node-c;
// the test waits for its index, then kills the agent. node-c stays offline for the rest of the run.
import { expect, test } from "@playwright/test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { FILES, browseUrl, signedIn } from "./helpers";

const NODE_C_DIR = path.join(FILES, "node-c");
const NODE_C_PID = path.resolve(FILES, "../e2e/node-c.pid");

type IndexStatus = { nodes: { node: string; online: boolean; supported: boolean; entries: number; agent?: { phase: string } }[] };

const row = (p: string) => `[data-testid="file-row"][data-path="${p}"]`;

test("an offline node is browsable from the cached index", async ({ page }) => {
  test.setTimeout(150_000);
  await signedIn(page);

  // The index has node-c's fixture folders (the agent is done walking and watching).
  await expect
    .poll(
      async () => {
        const res = await page.request.get("/api/v1/index/status");
        if (!res.ok()) return "no status";
        const c = ((await res.json()) as IndexStatus).nodes.find((n) => n.node === "node-c");
        return c && c.online && c.entries >= 5 && c.agent?.phase === "watching" ? "indexed" : `waiting: ${JSON.stringify(c)}`;
      },
      { timeout: 90_000, intervals: [500, 1000, 2000] },
    )
    .toBe("indexed");

  // While it is online the listing is live, not cached.
  const live = await page.request.get(`/api/v1/nodes/node-c/list?path=${encodeURIComponent(`${NODE_C_DIR}/archive`)}`);
  expect((await live.json()).cached).toBe(false);

  // Take node-c offline.
  process.kill(Number(readFileSync(NODE_C_PID, "utf8").trim()), "SIGTERM");
  await expect
    .poll(
      async () => {
        const res = await page.request.get("/api/v1/nodes");
        const body = (await res.json()) as { nodes: { name: string; online: boolean }[] };
        return body.nodes.find((n) => n.name === "node-c")?.online;
      },
      { timeout: 30_000 },
    )
    .toBe(false);

  // From the sidebar: the offline node still opens at its start folder (the fixture folder), with
  // the cached banner; its root lists the folders leading there.
  await page.goto("/");
  await page.locator('[data-testid="node-item"][data-node="node-c"]').click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-c", NODE_C_DIR)}$`));
  const banner = page.getByTestId("offline-banner");
  await expect(banner).toBeVisible();
  await expect(banner).toContainText("node-c is offline");
  await expect(banner).toContainText("Showing the cached index; it may be out of date.");
  await expect(page.locator(row(`${NODE_C_DIR}/archive`))).toBeVisible();
  await page.goto(browseUrl("node-c", "/"));
  const firstSegment = NODE_C_DIR.split("/").filter(Boolean)[0]!;
  await expect(page.locator(row(`/${firstSegment}`))).toBeVisible();

  // The fixture folder: files are listed, and everything that needs the node says why it is off.
  await page.goto(browseUrl("node-c", NODE_C_DIR));
  await expect(page.getByTestId("offline-banner")).toBeVisible();
  await expect(page.locator(row(`${NODE_C_DIR}/archive`))).toBeVisible();
  const marker = page.locator(row(`${NODE_C_DIR}/node-c-marker.txt`));
  await expect(marker).toBeVisible();
  const markerLink = marker.locator("a.entry-name");
  await expect(markerLink).toHaveAttribute("aria-disabled", "true");
  await expect(markerLink).not.toHaveAttribute("href", /.+/);
  await expect(markerLink).toHaveAttribute("title", "node-c is offline. Downloads need the node online.");
  await marker.click();
  const download = page.getByTestId("download-file");
  await expect(download).toHaveAttribute("aria-disabled", "true");
  await expect(download).toHaveAttribute("title", /node-c is offline\. Downloads need the node online\./);
  await expect(marker).toHaveAttribute("draggable", "false");

  // Folder navigation keeps working (a double-click opens): archive, then 2023.
  await page.locator(`${row(`${NODE_C_DIR}/archive`)} a.entry-name`).dblclick();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-c", `${NODE_C_DIR}/archive`)}$`));
  await expect(page.locator(row(`${NODE_C_DIR}/archive/readme-offline.txt`))).toBeVisible();
  await page.locator(`${row(`${NODE_C_DIR}/archive/2023`)} a.entry-name`).dblclick();
  await expect(page.locator(row(`${NODE_C_DIR}/archive/2023/ledger-2023.csv`))).toBeVisible();
  await expect(page.getByTestId("offline-banner")).toBeVisible();

  // A folder the index doesn't hold: an explanation and a way up, not an error.
  await page.goto(browseUrl("node-c", `${NODE_C_DIR}/not-indexed`));
  const empty = page.getByTestId("not-in-index");
  await expect(empty).toBeVisible();
  await expect(empty).toContainText("node-c is offline");
  await expect(empty).toContainText("this folder isn't in the index");
  await empty.getByRole("link", { name: "Go up a level" }).click();
  await expect(page).toHaveURL(new RegExp(`${browseUrl("node-c", NODE_C_DIR)}$`));
  await expect(page.getByTestId("offline-banner")).toBeVisible();
});

test("Admin shows indexing status and the ignore list", async ({ page }) => {
  await signedIn(page);
  await page.goto("/admin");
  const section = page.getByTestId("indexing-section");
  await expect(section).toBeVisible();
  await expect(section).toContainText("Settings live on the hub and are pushed to the agents.");

  for (const name of ["node-a", "node-b"]) {
    const card = section.locator(`[data-testid="index-node"][data-node="${name}"]`);
    await expect(card).toBeVisible();
    await expect(card.getByTestId("index-phase")).not.toHaveText("Not supported");
    await expect(card.getByRole("button", { name: `Rescan ${name} now` })).toBeVisible();
  }
  // An indexed node reports its entries and settles into watching.
  const a = section.locator('[data-testid="index-node"][data-node="node-a"]');
  await expect(a.getByTestId("index-phase")).toHaveText("Watching", { timeout: 60_000 });
  await expect(a.getByTestId("index-entries")).not.toHaveText("0");

  // The default ignore list is editable text.
  const ignore = section.getByLabel("Ignore patterns, one per line");
  await expect(ignore).toHaveValue(/node_modules\//);
  await expect(section.getByRole("button", { name: "Save" })).toBeDisabled();
  await ignore.fill(`${await ignore.inputValue()}\n# a note\n*.scratch`);
  await expect(section.getByTestId("ignore-state")).toHaveText("Unsaved changes");
  await section.getByRole("button", { name: "Discard changes" }).click();
  await expect(ignore).not.toHaveValue(/\*\.scratch/);

  // The server's validation message shows inline and the edit is kept.
  await ignore.fill("a/**/b");
  await section.getByRole("button", { name: "Save" }).click();
  await expect(section.getByTestId("ignore-error")).toBeVisible();
  await expect(ignore).toHaveValue("a/**/b");
  await section.getByRole("button", { name: "Discard changes" }).click();
});
