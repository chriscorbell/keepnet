// Screenshots of the Starred screens for a person to look at (the Starred page, Home, the sidebar
// and a row with the star badge), dark and light, on the desktop project (mobile-starred-shots.spec.ts does the phones). Skipped unless
// KEEPNET_SHOTS_DIR is set.
import { expect, test } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { CSRF, NODE_A_DIR, browseUrl, signedIn } from "./helpers";
import { patchPrefs } from "./folder-helpers";

const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";
test.skip(!SHOTS_DIR, "set KEEPNET_SHOTS_DIR to write screenshots");

const DOCS = `${NODE_A_DIR}/docs`;

for (const theme of ["dark", "light"] as const) {
  test(`starred screens, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    mkdirSync(SHOTS_DIR, { recursive: true });
    await signedIn(page);
    await patchPrefs(page.request, { theme });
    const shot = async (name: string) => {
      await page.waitForTimeout(500);
      await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-starred-${name}.png`) });
    };
    const phone = testInfo.project.name.startsWith("mobile");
    const stars: number[] = [];
    try {
      const list = await page.request.get("/api/v1/pins");
      for (const p of ((await list.json()) as { pins: { id: number }[] }).pins) await page.request.delete(`/api/v1/pins/${p.id}`, { headers: CSRF });
      for (const [p, kind] of [
        [DOCS, "dir"],
        [`${DOCS}/about.txt`, "file"],
        [`${DOCS}/Café notes.md`, "file"],
      ] as const) {
        const res = await page.request.post("/api/v1/pins", { headers: CSRF, data: { node: "node-a", path: p, kind } });
        expect(res.status()).toBeLessThan(300);
        stars.push(((await res.json()) as { id: number }).id);
      }

      await page.goto("/starred");
      await expect(page.getByTestId("starred-row")).toHaveCount(3);
      await shot("page");

      await page.goto(browseUrl("node-a", DOCS));
      await expect(page.getByTestId("star-badge").first()).toBeVisible();
      await shot("badge");
      if (phone) {
        await page.getByRole("button", { name: "Open menu" }).click();
        await page.getByTestId("sidebar-starred").scrollIntoViewIfNeeded();
        await expect(page.getByTestId("sidebar-starred")).toBeVisible();
        await shot("sidebar");
      } else {
        await page.getByTestId("sidebar-starred").scrollIntoViewIfNeeded();
        await shot("sidebar");
      }

      await page.goto("/");
      await expect(page.getByTestId("home-starred")).toBeVisible();
      await shot("home");

      await page.goto("/starred");
      await page.locator('[data-testid="starred-row"]').filter({ hasText: "about.txt" }).locator(".starred-open").dblclick();
      await expect(page.getByTestId("quicklook")).toBeVisible();
      await shot("viewer");
    } finally {
      for (const id of stars) await page.request.delete(`/api/v1/pins/${id}`, { headers: CSRF });
      await patchPrefs(page.request, { theme: null });
    }
  });
}

// Windows between the phone layout and a wide desktop: the rows must keep room for the name.
for (const theme of ["dark", "light"] as const) {
  test(`starred rows at middling widths, ${theme}`, async ({ page }, testInfo) => {
    test.setTimeout(120_000);
    mkdirSync(SHOTS_DIR, { recursive: true });
    await signedIn(page);
    await patchPrefs(page.request, { theme });
    const stars: number[] = [];
    try {
      const list = await page.request.get("/api/v1/pins");
      for (const p of ((await list.json()) as { pins: { id: number }[] }).pins) await page.request.delete(`/api/v1/pins/${p.id}`, { headers: CSRF });
      for (const [p, kind] of [
        [DOCS, "dir"],
        [`${DOCS}/about.txt`, "file"],
        [`${DOCS}/Café notes.md`, "file"],
      ] as const) {
        const res = await page.request.post("/api/v1/pins", { headers: CSRF, data: { node: "node-a", path: p, kind } });
        expect(res.status()).toBeLessThan(300);
        stars.push(((await res.json()) as { id: number }).id);
      }
      for (const width of [800, 900, 1024]) {
        await page.setViewportSize({ width, height: 600 });
        await page.goto("/starred");
        await expect(page.getByTestId("starred-row")).toHaveCount(3);
        await page.waitForTimeout(400);
        await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-starred-w${width}.png`) });
      }
    } finally {
      for (const id of stars) await page.request.delete(`/api/v1/pins/${id}`, { headers: CSRF });
      await patchPrefs(page.request, { theme: null });
    }
  });
}
