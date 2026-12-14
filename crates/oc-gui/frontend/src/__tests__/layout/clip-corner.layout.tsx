/** Guard the authored toolbar corner and its timeline controls. */
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { render, waitFor } from "@solidjs/testing-library";
import { readFileSync } from "node:fs";
import { chromium, webkit, type Browser, type Page } from "@playwright/test";
import App from "../../App";
import { i18n } from "../../stores/i18n";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const stylesheet = [
  css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file)),
  css("styles/catppuccin.css"),
  css("components/ClipTimeline.css"),
].join("\n");

// Mount the actual App. A fixture supplying the
// clip-workspace class itself would miss a regression at the shell boundary.
async function fixture() {
  const base = { document_start: 1, revision: 1, content_epoch: 1, save_epoch: 1 };
  const project = {
    tracks: [{ id: 2, name: "Keys", placements: [] }], buses: [],
    clips: [{ id: 3, name: "Phrase", content: { Instrument: { instruments: [] } } }],
  };
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "get_project") return { ...makeSnapshot(), ...base, file_path: "/project/Keys.ocp",
      authored: { project, playback_gap: null } };
    if (cmd === "get_clip_preview") return { ...base, generation: 1, pending: false, stale: false, plan: null };
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
    if (cmd === "workspace_current") return { path: null, name: null, detached: true, projects: [] };
    if (cmd === "workspaces_list") return [];
    return fallback(cmd, args);
  });
  i18n.setLocale("en");
  const app = render(() => <App />);
  try {
    const root = app.container;
    await waitFor(() => {
      expect(root.querySelector(".clip-axis .clip-gutter button")).toBeInTheDocument();
      expect(root.querySelector(".onboarding-splash, .clip-warning")).toBeNull();
    });
    return root.innerHTML;
  } finally {
    app.unmount();
    invokeMock.mockImplementation(fallback);
  }
}

function geometry(page: Page) {
  return page.evaluate(() => {
    const box = (selector: string) => document.querySelector(selector)!.getBoundingClientRect();
    const brand = box(".brand-block");
    const name = box(".brand-name");
    const mark = box(".brand-block .app-logo");
    const body = box(".daw-body");
    const selectors = [".clip-axis .clip-gutter button", ".clip-bars"];
    const blocked = selectors.filter(selector => {
      const node = document.querySelector(selector);
      if (!node) return true;
      const r = node.getBoundingClientRect();
      // The ruler extends beyond the viewport by design. Probe
      // the first visible bar, adjacent to the sticky gutter.
      const x = r.left + (selector === ".clip-bars" ? 10 : r.width / 2);
      return r.height <= 0 || r.width <= 0 || [0.15, 0.5, 0.85].some(fraction => {
        const hit = document.elementFromPoint(x, r.top + r.height * fraction);
        return !hit || !node.contains(hit) || !!hit.closest("[data-tauri-drag-region=deep]");
      });
    });
    return {
      blocked,
      draggable: document.elementFromPoint(mark.left + mark.width / 2, mark.top + mark.height / 2)
        ?.closest(".brand-block")?.getAttribute("data-tauri-drag-region"),
      nameWidth: name.width, markWidth: mark.width,
      clipped: document.querySelector(".brand-name")!.scrollWidth > name.width + 1,
      gap: name.left - mark.right,
      misalignment: Math.abs(name.top + name.height / 2 - mark.top - mark.height / 2),
      left: Math.min(mark.left, name.left), top: Math.min(mark.top, name.top),
      paintBottom: Math.max(brand.bottom, name.bottom, mark.bottom),
      toolbarBottom: box(".daw-toolbar").bottom, bodyTop: body.top,
      rulerTop: box(".clip-axis").top,
    };
  });
}

async function checkCorner(page: Page, platform: string, scale: number, info: string) {
  const m = await geometry(page);
  expect(m.draggable, info).toBe("deep");
  expect(m.blocked, info).toEqual([]);
  expect(m.nameWidth, info).toBeGreaterThan(0);
  expect(m.markWidth, info).toBeGreaterThan(0);
  expect(m.clipped, info).toBe(false);
  expect(m.gap, info).toBeGreaterThanOrEqual(2);
  expect(m.gap, info).toBeLessThanOrEqual(10);
  expect(m.misalignment, info).toBeLessThan(1);
  expect(m.paintBottom, info).toBeLessThanOrEqual(m.bodyTop + 0.5);
  expect(Math.abs(m.bodyTop - m.toolbarBottom), info).toBeLessThan(1);
  expect(Math.abs(m.rulerTop - m.bodyTop), info).toBeLessThan(1);
  if (platform === "macos") {
    // Native lights aren't DOM elements. Enforce the reserved
    // 82 x 30 window-pixel corner independently of CSS zoom.
    expect(m.left * scale >= 81.5 || m.top * scale >= 29.5, info).toBe(true);
  }
}

let markup: string;
beforeAll(async () => { markup = await fixture(); });

for (const engine of [chromium, webkit]) {
  describe(engine.name() + " clip workspace", () => {
    let browser: Browser;
    beforeAll(async () => { browser = await engine.launch({ headless: true }); });
    afterAll(async () => { await browser?.close(); });

    // Native zoom shrinks the CSS viewport. Include the smallest supported
    // window and default size, especially the zoom-out range below 100%.
    const platforms = engine === webkit ? ["macos"] : ["macos", "windows", "linux"];
    for (const platform of platforms) {
      for (const scale of platform === "macos" ? [0.7, 0.8, 0.9, 1, 1.25, 1.5, 2] : [0.7, 1.5]) {
        it(platform + " at " + scale + "x keeps the drag area clear of clip controls", async () => {
          const page = await browser.newPage();
          try {
            await page.setContent(`<!doctype html><html lang="en" data-platform="${platform}" style="--ui-scale:${scale}">
              <head><meta charset="utf-8"><style>${stylesheet}</style></head>
              <body><div id="root">${markup}</div></body></html>`);
            for (const [width, height] of [[1400, 900], [960, 600]]) {
              await page.setViewportSize({ width: Math.round(width / scale), height: Math.round(height / scale) });
              await checkCorner(page, platform, scale, width + "px window");
            }
          } finally { await page.close(); }
        });
      }
    }
  });
}
