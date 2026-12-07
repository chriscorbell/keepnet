import { expect, type APIRequestContext, type Page } from "@playwright/test";
import { NODE_A_DIR } from "./helpers";

export const RANDOM_BIN = `${NODE_A_DIR}/docs/random-1mib.bin`;
export const HIDDEN_NOTE = `${NODE_A_DIR}/.hidden-note.txt`;

export const row = (page: Page, wirePath: string) => page.locator(`[data-testid="storage-row"][data-path="${wirePath}"]`);

interface Largest {
  items: { node: string; entry: { path: string; size: number } }[];
  next_cursor?: string;
}

/** Waits until the hub's index has files of `node` (the agents scan their fixture folders after they connect). */
export async function waitForIndexed(request: APIRequestContext, node: string, wirePath: string): Promise<void> {
  await expect
    .poll(
      async () => {
        const res = await request.get(`/api/v1/storage/largest?node=${node}&limit=200`);
        if (!res.ok()) return false;
        return ((await res.json()) as Largest).items.some((i) => i.entry.path === wirePath);
      },
      { timeout: 60_000, intervals: [500, 1000, 2000] },
    )
    .toBe(true);
}

/** Clicks "Load more" until the list has everything. */
export async function loadAll(page: Page): Promise<void> {
  const more = page.getByTestId("storage-load-more");
  for (let i = 0; i < 60; i++) {
    if ((await more.count()) === 0) return;
    await more.click({ timeout: 2_000 }).catch(() => undefined);
    await page.waitForTimeout(150);
  }
  await expect(more).toHaveCount(0);
}

export async function sizesOf(page: Page): Promise<number[]> {
  return page.getByTestId("storage-row").evaluateAll((els) => els.map((e) => Number(e.getAttribute("data-size"))));
}
