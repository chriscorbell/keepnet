import { mkdirSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { NODE_A_DIR } from "../e2e/helpers";

/** A folder of 10,000 entries (9,980 files and 20 folders) in node-a's fixtures, made once. */
export const FOLDER_10K = path.join(NODE_A_DIR, "perf-10k");
/** A small folder: the app's ready time without a big listing in it. */
export const FOLDER_SMALL = path.join(NODE_A_DIR, "docs");

export function ensure10kFolder(): void {
  mkdirSync(FOLDER_10K, { recursive: true });
  if (readdirSync(FOLDER_10K).length >= 10_000) return;
  const exts = ["jpg", "png", "pdf", "txt", "mp4", "docx", "md", "zip", "heic", "csv"];
  for (let i = 0; i < 10_000; i++) {
    if (i % 500 === 0) {
      mkdirSync(path.join(FOLDER_10K, `Album ${String(i).padStart(5, "0")}`), { recursive: true });
      continue;
    }
    const ext = exts[i % exts.length];
    const name = i % 7 === 0 ? `Résumé draft ${i}.${ext}` : i % 7 === 1 ? `IMG_${i}.${ext}` : `file-${String(i).padStart(5, "0")}.${ext}`;
    writeFileSync(path.join(FOLDER_10K, name), "x");
  }
}

export function percentile(values: number[], p: number): number {
  const sorted = [...values].sort((a, b) => a - b);
  const i = Math.min(sorted.length - 1, Math.max(0, Math.ceil(sorted.length * p) - 1));
  return sorted[i];
}

export function summarize(values: number[]): string {
  const f = (n: number) => n.toFixed(0);
  return `min ${f(Math.min(...values))}, p50 ${f(percentile(values, 0.5))}, p95 ${f(percentile(values, 0.95))}, max ${f(Math.max(...values))} ms (n=${values.length})`;
}

export const RUNS = Number(process.env.KEEPNET_PERF_RUNS || 10);

/**
 * Runs before any page script: records, in the page's own clock (ms since navigation start), when
 * the first file rows entered the DOM.
 */
export const RECORD_FIRST_ROWS = `
  window.__rowsAt = 0;
  new MutationObserver(function (_m, obs) {
    if (document.querySelector('[data-testid="file-row"]')) {
      window.__rowsAt = performance.now();
      obs.disconnect();
    }
  }).observe(document, { childList: true, subtree: true });
`;
