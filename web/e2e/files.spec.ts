// M4 file management through the real UI against the real hub and agents:
// folder upload, inline rename, trash and restore, the name-clash dialog, and
// quick text edits (including the refused stale save).
//
// Every test works in a fresh scratch folder under node-a's fixture folder
// (named e2e-files-<random>, which none of the search specs' queries match)
// and removes it afterwards, so the fixtures other specs rely on never change.
import { expect, test, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { FILES, NODE_A_DIR, browseUrl, sha256, signedIn } from "./helpers";

/** Local files the browser uploads from. Inside the worktree's .dev, never anywhere else. */
const UPLOAD_SOURCES = path.join(FILES, "..", "e2e-upload");

const created: string[] = [];

function scratchName(prefix: string): string {
  return `${prefix}-${randomBytes(4).toString("hex")}`;
}

/** A fresh scratch folder under node-a's fixtures, removed after the test. */
function newScratch(): string {
  const dir = path.join(NODE_A_DIR, scratchName("e2e-files"));
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

/** A fresh folder of local files to upload from, removed after the test. */
function newSource(): string {
  const dir = path.join(UPLOAD_SOURCES, scratchName("src"));
  mkdirSync(dir, { recursive: true });
  created.push(dir);
  return dir;
}

test.afterEach(() => {
  for (const dir of created.splice(0)) rmSync(dir, { recursive: true, force: true });
});

const rowFor = (page: Page, p: string) => page.locator(`[data-testid="file-row"][data-path="${p}"]`);

/** Opens the folder and waits for the listing to settle. */
async function openFolder(page: Page, dir: string): Promise<void> {
  await page.goto(browseUrl("node-a", dir));
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText(path.basename(dir));
}

/** Selects a row without hitting its link (the name cell's link would navigate or download). */
async function selectRow(page: Page, p: string): Promise<void> {
  const row = rowFor(page, p);
  await expect(row).toBeVisible();
  await row.locator(".cell-size").click();
  await expect(row).toHaveAttribute("aria-selected", "true");
}

test.beforeEach(async ({ page }) => {
  await signedIn(page);
});

test("uploads a folder with its structure and bytes intact", async ({ page }) => {
  const scratch = newScratch();
  const src = newSource();
  const top = scratchName("proj");
  const unicodeName = "Café ünï 日本語.txt";
  const files: Record<string, Buffer> = {
    "a.txt": Buffer.from("alpha\n"),
    "sub/deep/b.bin": randomBytes(300_000),
    [`sub/${unicodeName}`]: Buffer.from("naïve café 日本語\n"),
    "empty.dat": Buffer.alloc(0),
  };
  for (const [rel, bytes] of Object.entries(files)) {
    const full = path.join(src, top, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, bytes);
  }

  await openFolder(page, scratch);
  await page.getByTestId("upload-button").getByRole("button", { name: "Upload" }).click();
  // The menu item opens the browser's folder picker; Playwright answers it with the local folder.
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("menuitem", { name: "Folder…" }).click();
  await (await chooser).setFiles(path.join(src, top));

  const job = page.getByTestId("transfer-job");
  await expect(job).toHaveCount(1);
  await expect(job).toHaveClass(/is-done/, { timeout: 30_000 });
  await expect(job).toContainText("Uploaded 4 files");
  await expect(job).toContainText("4 items");

  // The folder shows up in the listing, and navigating in shows its contents.
  await expect(rowFor(page, path.join(scratch, top))).toBeVisible();
  await page.goto(browseUrl("node-a", path.join(scratch, top, "sub")));
  await expect(rowFor(page, path.join(scratch, top, "sub", unicodeName))).toBeVisible();
  await expect(rowFor(page, path.join(scratch, top, "sub", "deep"))).toBeVisible();

  // On disk: same nested paths, identical bytes, no leftovers from the upload.
  for (const [rel, bytes] of Object.entries(files)) {
    const dest = path.join(scratch, top, rel);
    expect(existsSync(dest), rel).toBe(true);
    const got = readFileSync(dest);
    expect(got.length, rel).toBe(bytes.length);
    expect(sha256(got), rel).toBe(sha256(bytes));
  }
  const leftovers = readdirSync(path.join(scratch, top), { recursive: true }).map(String).filter((n) => n.includes(".keepnet-"));
  expect(leftovers).toEqual([]);
});

test("renames inline with F2", async ({ page }) => {
  const scratch = newScratch();
  const from = path.join(scratch, "before.txt");
  const to = path.join(scratch, "after name.txt");
  writeFileSync(from, "rename me\n");

  await openFolder(page, scratch);
  await selectRow(page, from);
  await page.keyboard.press("F2");
  const input = page.getByRole("textbox", { name: "New name for before.txt" });
  await expect(input).toBeFocused();
  await input.fill("after name.txt");
  await page.keyboard.press("Enter");

  await expect(rowFor(page, to)).toBeVisible();
  await expect(rowFor(page, from)).toHaveCount(0);
  await expect(input).toHaveCount(0);
  expect(existsSync(from)).toBe(false);
  expect(readFileSync(to, "utf8")).toBe("rename me\n");
});

test("Escape while renaming changes nothing, even after typing a new name", async ({ page }) => {
  const scratch = newScratch();
  const from = path.join(scratch, "keep me.txt");
  const typed = path.join(scratch, "typed then escaped.txt");
  writeFileSync(from, "stay\n");

  await openFolder(page, scratch);
  await selectRow(page, from);
  await page.keyboard.press("F2");
  const input = page.getByRole("textbox", { name: "New name for keep me.txt" });
  await expect(input).toBeFocused();
  await input.fill("typed then escaped.txt");
  await page.keyboard.press("Escape");

  await expect(input).toHaveCount(0);
  // Give a wrongly committed rename time to show up in the listing.
  await page.waitForTimeout(600);
  await expect(rowFor(page, from)).toBeVisible();
  await expect(rowFor(page, typed)).toHaveCount(0);
  expect(existsSync(from)).toBe(true);
  expect(existsSync(typed)).toBe(false);
  expect(readFileSync(from, "utf8")).toBe("stay\n");
});

test("trashes with Delete, lists it in the trash, and restores it", async ({ page }) => {
  const scratch = newScratch();
  const name = `${scratchName("gone")}.txt`;
  const file = path.join(scratch, name);
  writeFileSync(file, "bye\n");

  await openFolder(page, scratch);
  await selectRow(page, file);
  await page.keyboard.press("Delete");
  await expect(rowFor(page, file)).toHaveCount(0);
  expect(existsSync(file)).toBe(false);

  await page.goto("/trash");
  const section = page.locator('[data-testid="trash-node"][data-node="node-a"]');
  const item = section.getByTestId("trash-item").filter({ hasText: name });
  await expect(item).toBeVisible();
  await expect(item).toContainText(path.basename(scratch));
  await item.getByRole("checkbox", { name: `Select ${name}` }).check();
  await page.getByRole("button", { name: "Restore", exact: true }).click();
  await expect(item).toHaveCount(0);

  expect(readFileSync(file, "utf8")).toBe("bye\n");
  await openFolder(page, scratch);
  await expect(rowFor(page, file)).toBeVisible();
});

test("an upload that clashes asks: Keep both numbers the name, Replace trashes the old file", async ({ page }) => {
  const scratch = newScratch();
  const src = newSource();
  const existing = path.join(scratch, "report.txt");
  writeFileSync(existing, "original\n");

  await openFolder(page, scratch);
  const pick = (name: string, text: string) => {
    const dir = path.join(src, scratchName("pick"));
    mkdirSync(dir, { recursive: true });
    const file = path.join(dir, name);
    writeFileSync(file, text);
    return page.getByTestId("upload-files-input").setInputFiles(file);
  };

  // Keep both.
  await pick("report.txt", "second\n");
  const dialog = page.getByRole("dialog", { name: /“report.txt” already exists/ });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Keep both" }).click();
  await expect(dialog).toHaveCount(0);
  const numbered = path.join(scratch, "report (1).txt");
  await expect(rowFor(page, numbered)).toBeVisible();
  expect(readFileSync(numbered, "utf8")).toBe("second\n");
  expect(readFileSync(existing, "utf8")).toBe("original\n");

  // Replace: the new bytes take the name, the old file goes to the trash.
  await pick("report.txt", "third, longer replacement\n");
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Replace", exact: true }).click();
  await expect(dialog).toHaveCount(0);
  // Replace moves the old file to the trash before the new one takes its name, so the
  // name can be missing for a moment: read it as empty until it's there.
  await expect
    .poll(() => {
      try {
        return readFileSync(existing, "utf8");
      } catch {
        return "";
      }
    })
    .toBe("third, longer replacement\n");
  expect(readFileSync(numbered, "utf8")).toBe("second\n");

  await expect
    .poll(async () => {
      const res = await page.request.get("/api/v1/trash");
      const body = (await res.json()) as { nodes: { node: string; items: { name: string; original_path: string; size: number }[] }[] };
      const a = body.nodes.find((n) => n.node === "node-a");
      return (a?.items ?? []).filter((i) => i.name === "report.txt" && i.original_path === existing).map((i) => i.size);
    })
    .toEqual([Buffer.byteLength("original\n")]);

  await page.goto("/trash");
  const item = page
    .locator('[data-testid="trash-node"][data-node="node-a"]')
    .getByTestId("trash-item")
    .filter({ hasText: path.basename(scratch) });
  await expect(item).toHaveCount(1);
  await expect(item).toContainText("report.txt");
});

/** Opens a file in quick look with Space and waits until its editor is ready. */
async function openEditor(page: Page, file: string) {
  await selectRow(page, file);
  await page.keyboard.press(" ");
  await expect(page.getByTestId("quicklook")).toBeVisible();
  const editor = page.getByRole("textbox", { name: "File contents" });
  await expect(editor).toBeVisible();
  await expect(page.getByTestId("text-savebar")).toBeVisible();
  return editor;
}

test("edits a text file in quick look and saves with Ctrl+S and the button", async ({ page }) => {
  const scratch = newScratch();
  const file = path.join(scratch, "note.txt");
  writeFileSync(file, "hello\n");

  await openFolder(page, scratch);
  const editor = await openEditor(page, file);
  const savebar = page.getByTestId("text-savebar");
  await expect(savebar).toContainText("No changes");

  await editor.click();
  await page.keyboard.press("Control+End");
  await page.keyboard.type("world");
  await expect(savebar).toContainText("Unsaved changes");
  await page.keyboard.press("Control+S");
  await expect(savebar).toContainText("No changes");
  expect(readFileSync(file, "utf8")).toBe("hello\nworld");

  // A second edit, saved with the button this time.
  await page.keyboard.type("!");
  await expect(savebar).toContainText("Unsaved changes");
  await savebar.getByRole("button", { name: "Save", exact: true }).click();
  await expect(savebar).toContainText("No changes");
  expect(readFileSync(file, "utf8")).toBe("hello\nworld!");
  await expect(page.getByTestId("text-stale")).toHaveCount(0);
});

test("refuses a stale save, keeps the outside change, and overwrites only on request", async ({ page }) => {
  const scratch = newScratch();
  const file = path.join(scratch, "shared.txt");
  writeFileSync(file, "original text\n");

  await openFolder(page, scratch);
  const editor = await openEditor(page, file);
  await expect(editor).toContainText("original text");

  // Someone else changes the file after it was opened (a different size).
  const external = "changed from outside, and quite a bit longer\n";
  writeFileSync(file, external);

  await editor.click();
  await page.keyboard.press("Control+End");
  await page.keyboard.type("my edit");
  await page.getByTestId("text-savebar").getByRole("button", { name: "Save", exact: true }).click();

  const stale = page.getByTestId("text-stale");
  await expect(stale).toBeVisible();
  await expect(stale).toContainText("changed on disk");
  expect(readFileSync(file, "utf8")).toBe(external);

  await stale.getByRole("button", { name: "Overwrite" }).click();
  await expect(stale).toHaveCount(0);
  await expect(page.getByTestId("text-savebar")).toContainText("No changes");
  expect(readFileSync(file, "utf8")).toBe("original text\nmy edit");
});
