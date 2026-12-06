// Screenshots of the folder view's new screens, for a person to look at. Skipped unless
// KEEPNET_SHOTS_DIR is set (they write PNGs there, one per screen, theme and device).
import { expect, type Page, type TestInfo } from "@playwright/test";
import { mkdirSync, rmSync } from "node:fs";
import path from "node:path";
import { randomBytes } from "node:crypto";
import { NODE_A_DIR, browseUrl } from "./helpers";
import { patchPrefs } from "./folder-helpers";

export const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";

/** Takes every folder-view screenshot for the current project and `theme`. */
export async function shootFolderScreens(page: Page, testInfo: TestInfo, theme: "dark" | "light", tap: boolean): Promise<void> {
  mkdirSync(SHOTS_DIR, { recursive: true });
  // Menus and dialogs fade in; wait that out so the picture shows them settled.
  const shot = async (name: string) => {
    await page.waitForTimeout(500);
    await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-${name}.png`) });
  };
  const click = (l: ReturnType<Page["locator"]>) => (tap ? l.tap() : l.click());
  await patchPrefs(page.request, { theme });
  const scratch = path.join(NODE_A_DIR, `e2e-shot-${randomBytes(3).toString("hex")}`);
  mkdirSync(scratch, { recursive: true });
  try {
    await page.goto(browseUrl("node-a", NODE_A_DIR));
    await expect(page.locator('[data-testid="file-row"]').first()).toBeVisible();
    await shot("toolbar");

    await click(page.getByTestId("new-button-toolbar"));
    await expect(page.getByRole("menu", { name: "New" })).toBeVisible();
    await shot("new-menu");
    await click(page.getByTestId("new-file"));
    await expect(page.getByRole("dialog", { name: "New file" })).toBeVisible();
    await shot("new-file-dialog");
    await page.keyboard.press("Escape");

    await click(page.getByTestId("view-options"));
    await expect(page.getByRole("menu", { name: "View options" })).toBeVisible();
    await shot("view-options");
    await click(page.getByRole("menuitem", { name: "Go to folder…" }));
    const input = page.getByRole("dialog", { name: "Go to folder" }).getByRole("combobox");
    await input.fill(`${NODE_A_DIR}/`);
    await expect(page.getByRole("option").first()).toBeVisible();
    await shot("go-to-folder");
    await page.keyboard.press("Escape");

    // The new-file editor.
    await page.goto(browseUrl("node-a", scratch));
    await expect(page.getByTestId("new-button-toolbar")).toBeVisible();
    await click(page.getByTestId("new-button-toolbar"));
    await click(page.getByTestId("new-file"));
    await page.getByRole("dialog", { name: "New file" }).getByRole("textbox", { name: "Name" }).fill("Draft.txt");
    await page.keyboard.press("Enter");
    await expect(page.locator(".cm-content")).toBeFocused();
    await page.keyboard.type("A first line, typed straight away.");
    await shot("new-file-editor");

    await page.goto(browseUrl("node-a", path.join(NODE_A_DIR, "photos")));
    await expect(page.getByTestId("file-grid")).toBeVisible();
    await shot("photos-grid");
  } finally {
    rmSync(scratch, { recursive: true, force: true });
    await patchPrefs(page.request, { theme: null, show_hidden: false, folder_views: [], default_view: null, sort: null, start_folders: {} });
  }
}
