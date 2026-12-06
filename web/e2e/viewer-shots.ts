// Screenshots of the pop-over viewer for a person to look at: one per viewer type (image, video,
// PDF, text editor), the viewer with its Details panel, and the folder toolbar with the Details
// toggle. Skipped unless KEEPNET_SHOTS_DIR is set (they write PNGs there, one per screen, theme
// and device).
import { expect, type Page, type TestInfo } from "@playwright/test";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR, browseUrl } from "./helpers";
import { patchPrefs, setFolderViewPref } from "./folder-helpers";

export const SHOTS_DIR = process.env.KEEPNET_SHOTS_DIR ?? "";

const PREVIEWS = path.join(NODE_A_DIR, "previews");
const IMAGES = path.join(PREVIEWS, "images");
const MEDIA = path.join(PREVIEWS, "media");
const DOCS = path.join(PREVIEWS, "docs");
const TEXT = path.join(PREVIEWS, "text");

const row = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);

/** Takes every viewer screenshot for the current project and `theme`; `tap` opens files the way a finger does. */
export async function shootViewerScreens(page: Page, testInfo: TestInfo, theme: "dark" | "light", tap: boolean): Promise<void> {
  mkdirSync(SHOTS_DIR, { recursive: true });
  const shot = async (name: string) => {
    // Menus and layers fade in; wait that out so the picture shows them settled.
    await page.waitForTimeout(500);
    await page.screenshot({ path: path.join(SHOTS_DIR, `${testInfo.project.name}-${theme}-${name}.png`) });
  };
  await patchPrefs(page.request, { theme, details_open: false });

  const open = async (dir: string, file: string) => {
    await setFolderViewPref(page.request, "node-a", dir, "list");
    await page.goto(browseUrl("node-a", dir));
    const target = row(page, path.join(dir, file));
    await expect(target).toBeVisible();
    if (tap) await target.locator(".cell-size").tap();
    else await target.locator(".cell-size").dblclick();
    await expect(page.getByTestId("quicklook")).toBeVisible();
  };
  const close = async () => {
    await page.getByTestId("quicklook-close").click();
    await expect(page.getByTestId("quicklook")).toHaveCount(0);
  };

  await open(IMAGES, "photo.jpg");
  const img = page.getByTestId("preview-image");
  await expect.poll(() => img.evaluate((el: HTMLImageElement) => el.naturalWidth)).toBeGreaterThan(0);
  await shot("image");
  await close();

  await open(MEDIA, "clip.webm");
  const video = page.getByTestId("preview-video");
  await expect.poll(() => video.evaluate((el: HTMLVideoElement) => el.readyState)).toBeGreaterThanOrEqual(2);
  await shot("video");
  await close();

  await open(DOCS, "two-pages.pdf");
  await expect(page.locator(".pdfViewer .page").first()).toBeVisible({ timeout: 30_000 });
  await shot("pdf");
  await close();

  await open(TEXT, "sample.rs");
  await expect(page.locator(".cm-content")).toBeVisible();
  await expect(page.getByTestId("text-savebar")).toBeVisible();
  await shot("text");
  if (!tap) {
    // The viewer's Details panel beside the editor.
    await page.getByTestId("viewer-details-toggle").click();
    await expect(page.getByTestId("quicklook").getByTestId("details-pane")).toBeVisible();
    await shot("text-details");
    await page.getByTestId("viewer-details-toggle").click();
  } else {
    // A phone's menu: Download, Details and the row's actions.
    await page.getByTestId("quicklook-menu").tap();
    await expect(page.getByRole("menu")).toBeVisible();
    await shot("menu");
    await page.getByTestId("action-details").tap();
    await expect(page.getByTestId("details-sheet")).toBeVisible();
    await shot("details-sheet");
    await page.keyboard.press("Escape");
  }
  await close().catch(async () => {
    await page.keyboard.press("Escape");
  });

  if (!tap) {
    // The folder toolbar with the Details toggle, with the pane open and a file selected.
    await patchPrefs(page.request, { details_open: true });
    await page.goto(browseUrl("node-a", TEXT));
    await row(page, path.join(TEXT, "sample.rs")).locator(".cell-kind").click();
    await expect(page.getByTestId("details-pane")).toBeVisible();
    await shot("toolbar-details");
    // A folder selected: its zip download is the widest the toolbar's right-hand end gets.
    await row(page, path.join(TEXT, "images")).locator(".cell-kind").click();
    await shot("toolbar-details-folder");
    await patchPrefs(page.request, { details_open: false });
  }
}
