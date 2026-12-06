import { expect, type APIRequestContext, type Page } from "@playwright/test";
import { CSRF } from "./helpers";

/** Remembers a list or grid view for one folder through the prefs API (the view lives on the hub, not in the browser). */
export async function setFolderViewPref(request: APIRequestContext, node: string, wirePath: string, view: "list" | "grid"): Promise<void> {
  const nodes = (await (await request.get("/api/v1/nodes")).json()) as { nodes: { id: string; name: string }[] };
  const id = nodes.nodes.find((n) => n.name === node)?.id;
  expect(id, `node ${node}`).toBeTruthy();
  const current = (await (await request.get("/api/v1/prefs")).json()) as { prefs: { folder_views: { node_id: string; path: string; view: string }[] } };
  const rest = current.prefs.folder_views.filter((v) => !(v.node_id === id && v.path === wirePath));
  const res = await request.patch("/api/v1/prefs", { headers: CSRF, data: { folder_views: [...rest, { node_id: id, path: wirePath, view }] } });
  expect(res.status(), await res.text()).toBe(200);
}

/** Sets prefs through the API. */
export async function patchPrefs(request: APIRequestContext, patch: Record<string, unknown>): Promise<void> {
  const res = await request.patch("/api/v1/prefs", { headers: CSRF, data: patch });
  expect(res.status(), await res.text()).toBe(200);
}

/** The prefs the hub holds. */
export async function readPrefs(request: APIRequestContext): Promise<Record<string, unknown>> {
  const res = await request.get("/api/v1/prefs");
  expect(res.status()).toBe(200);
  return ((await res.json()) as { prefs: Record<string, unknown> }).prefs;
}

/** A modifier-aware key chord for the app's shortcuts: Control on Linux and Windows browsers, Meta on macOS. */
export async function isMac(page: Page): Promise<boolean> {
  return page.evaluate(() => /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent));
}
