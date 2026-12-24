/**
 * Toolbar scale guard.
 *
 * The interface scale is a webview zoom, so the CSS viewport shrinks as the
 * scale grows: a 1400 px window is 933 CSS px at 1.5 and 700 at 2. This guard
 * renders the real Toolbar, inlines the real stylesheet, and measures every
 * `.toolbar-btn` in headless Chrome at both scales: each one must sit inside the
 * viewport, or — below 900 px, where the strip becomes a horizontal scroller —
 * inside that scroller. Preferences and Browse stay pinned at every width.
 *
 * Run with `npm run layout-check`.
 */
import { afterAll, beforeAll, describe, expect, it, onTestFinished, vi } from "vitest";
import { render, waitFor } from "@solidjs/testing-library";
import { readFileSync } from "node:fs";
import path from "node:path";
import { chromium, type Browser } from "@playwright/test";
import { invokeMock, makeSnapshot, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import { panelStore } from "../../stores/panels";
import { Toolbar } from "../../components/Toolbar";
import { ResourcesDock } from "../../components/ResourcesPanel";
import { ClipTimeline } from "../../components/ClipTimeline";
import { Timeline } from "../../components/Timeline";
import { Brand } from "../../components/Brand";
import { AiPanel } from "../../components/AiPanel";
import { indexClipUses } from "../../utils/clipUses";

const STYLE_ROOT = path.resolve(process.cwd(), "src/styles");
const WINDOW_WIDTH = 1400;
const SCALES = [1.5, 2] as const;

/** The daw.css manifest followed in order, inline in the fixture page. */
function stylesheet(): string {
  const manifest = readFileSync(path.join(STYLE_ROOT, "daw.css"), "utf8");
  const imports = [...manifest.matchAll(/@import\s+"([^"]+)";/g)]
    .map((match) => path.resolve(STYLE_ROOT, match[1]));
  expect(imports.length).toBeGreaterThan(10);
  imports.push(path.resolve(STYLE_ROOT, "../components/ClipTimeline.css"));
  imports.push(path.resolve(STYLE_ROOT, "../components/ResourcesPanel.css"));
  return imports
    .map((file) => `/* ${path.basename(file)} */\n${readFileSync(file, "utf8")}`)
    .join("\n");
}

function mountFixture(includeTimeline: boolean | "clip", includeAi = false) {
  let cursorLayer!: HTMLDivElement;
  return render(() => <>
    <Brand />
    <div class="clip-cursor-layer" ref={cursorLayer} />
    <Toolbar />
    {includeTimeline && <div class="daw-body">{includeTimeline === "clip" && <ResourcesDock />}<div class="daw-main">
      <div class="split-top" style={{ height: "100%" }}>{includeTimeline === "clip" ? <ClipTimeline cursorLayer={cursorLayer} /> : <Timeline />}</div>
    </div>{includeAi && <aside class="right-sidebar" style={{ width: "360px" }}><AiPanel /></aside>}</div>}
  </>);
}

/** Freeze the actual controls after their owning fixture has initialized. */
function frozenFixtureHtml(container: HTMLElement, scale: number, platform: string): string {
  for (const input of container.querySelectorAll("input")) {
    input.setAttribute("value", input.value);
  }
  for (const select of container.querySelectorAll("select")) {
    for (const option of select.options) {
      if (option.value === select.value) option.setAttribute("selected", "");
      else option.removeAttribute("selected");
    }
  }
  const markup = container.innerHTML;
  return `<!doctype html>
<html lang="en" data-platform="${platform}" style="--ui-scale: ${scale}">
<head>
<meta charset="utf-8">
<title>toolbar scale guard</title>
<style>
${stylesheet()}
html, body { margin: 0; height: 100%; }
.daw-root { height: 100vh; }
</style>
</head>
<body><div class="daw-root">${markup}</div></body>
</html>`;
}

function fixtureHtml(scale: number, platform = "macos", includeTimeline: boolean | "clip" = false): string {
  const mounted = mountFixture(includeTimeline);
  try { return frozenFixtureHtml(mounted.container, scale, platform); }
  finally { mounted.unmount(); }
}

async function themeFixtureHtml(): Promise<string> {
  const mounted = mountFixture(true, true);
  try {
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_list", {}));
    // The session read is the final mocked startup read. Let its resolved
    // continuation and listener registrations finish while their owner is live.
    await new Promise<void>(resolve => setTimeout(resolve, 0));
    expect(mounted.container.querySelectorAll(".ai-quick-btn")).toHaveLength(4);
    return frozenFixtureHtml(mounted.container, 1, "macos");
  } finally { mounted.unmount(); }
}

interface ButtonBox {
  label: string;
  left: number;
  right: number;
  width: number;
  top: number;
  bottom: number;
  reachable: boolean;
}

let browser: Browser;
const unexpectedCommands: string[] = [];

beforeAll(async () => {
  browser = await chromium.launch({ headless: true });
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    switch (cmd) {
      case "get_project": return makeSnapshot();
      case "get_transport_state": return TRANSPORT_STOPPED();
      case "get_undo_state": return { can_undo: false, can_redo: false,    };
      case "history_page":
      case "scan_plugins":
      case "sessions_list":
      case "ai_toolsets":
      case "ai_tools":
      case "workspaces_list": return [];
      case "set_loop_region": return { enabled: false, start_beats: null, end_beats: null };
      case "ai_batch_recover":
      case "ai_active_turn":
      case "preview_state": return null;
      case "load_ai_config": return { version: 2, active_provider: "", providers: [] };
      case "save_ai_config": return { path: "fixture-ai.yaml", warnings: [] };
      case "ai_key_status": return false;
      case "ai_warm_key": return undefined;
      case "ai_catalog": return { version: "fixture", providers: [] };
      case "ai_model_limits": return { provider_id: "fixture", model_id: "fixture", bundled: null, overridden: null };
      case "workspace_current": return { path: null, name: null, detached: true, projects: [] };
      default:
        unexpectedCommands.push(cmd);
        throw new Error(`Unexpected layout fixture command: ${cmd}`);
    }
  });
  await store.initProject();
});

afterAll(async () => {
  await browser?.close();
  expect(unexpectedCommands, "layout fixture received unhandled IPC").toEqual([]);
});

describe("the toolbar keeps its rendered size as the scale grows", () => {
  it("fits one row at 1.5x without horizontal overflow", async () => {
    const page = await browser.newPage({ viewport: { width: 764, height: 700 } });
    try {
      await page.setContent(fixtureHtml(1.5));
      const m = await page.evaluate(() => {
        const bar = document.querySelector(".daw-toolbar")!;
        const strip = document.querySelector(".toolbar-scroll")!;
        const box = bar.getBoundingClientRect();
        const btn = document.querySelector(".toolbar-btn:not(.text-btn)")!.getBoundingClientRect();
        return {
          height: Math.round(box.height),
          scrollWidth: strip.scrollWidth,
          clientWidth: strip.clientWidth,
          buttonWidth: btn.width,
          actionsRight: document.querySelector(".toolbar-actions")!.getBoundingClientRect().right,
          viewportWidth: window.innerWidth,
        };
      });
      // The controls are divided by the scale, so the row keeps its rendered
      // size and the pinned actions stay on screen even when the strip scrolls.
      expect(m.height).toBeLessThanOrEqual(48);
      expect(m.buttonWidth).toBeLessThan(30);
      expect(m.actionsRight).toBeLessThanOrEqual(m.viewportWidth + 1);
    } finally {
      await page.close();
    }
  });
});

describe("the toolbar with a window-controls block at 600px", () => {
  it("keeps Preferences and Browse inside the viewport", async () => {
    const page = await browser.newPage({ viewport: { width: 600, height: 900 } });
    try {
      await page.setContent(fixtureHtml(2));
      // The real app appends window controls after the actions; the strip must
      // yield before anything pinned to the right does.
      await page.evaluate(() => {
        const bar = document.querySelector(".daw-toolbar");
        const controls = document.createElement("div");
        controls.className = "window-controls";
        controls.textContent = "controls";
        controls.style.cssText = "flex:0 0 120px;width:120px";
        bar?.appendChild(controls);
      });
      for (const selector of [".preferences-btn", ".browse-btn"]) {
        const box = await page.locator(selector).boundingBox();
        expect(box, selector).not.toBeNull();
        expect(box!.x + box!.width, selector).toBeLessThanOrEqual(600 + 0.5);
        expect(box!.x, selector).toBeGreaterThanOrEqual(0);
      }
    } finally {
      await page.close();
    }
  });
});

describe("the toolbar at a large interface scale", () => {
  for (const scale of SCALES) {
    it(`keeps every control inside a ${WINDOW_WIDTH}px window at scale ${scale}`, async () => {
      const width = Math.round(WINDOW_WIDTH / scale);
      const page = await browser.newPage({ viewport: { width, height: 900 } });
      try {
        await page.setContent(fixtureHtml(scale));

        const boxes: ButtonBox[] = await page.evaluate(() => {
          const strip = document.querySelector(".toolbar-scroll");
          // Below 900 px the strip scrolls, so a control past the right edge is
          // reachable as long as it sits in that scroller.
          const scrolls = !!strip && strip.scrollWidth > strip.clientWidth + 1;
          return [...document.querySelectorAll(".toolbar-btn")].map((element) => {
            const rect = element.getBoundingClientRect();
            return {
              label:
                element.getAttribute("aria-label")
                ?? (element.textContent ?? "").trim()
                ?? "?",
              left: rect.left,
              right: rect.right,
              width: rect.width,
              top: rect.top,
              bottom: rect.bottom,
              reachable: scrolls && !!strip?.contains(element),
            };
          });
        });

        // The bar carries a real control set, not a truncated one.
        expect(boxes.length).toBeGreaterThanOrEqual(18);

        const outside = boxes.filter(
          (box) => box.width <= 0 || box.left < -0.5 || (box.right > width + 0.5 && !box.reachable),
        );
        expect(
          outside,
          `controls outside the ${width}px viewport: ${JSON.stringify(outside)}`,
        ).toEqual([]);

        // The two actions a large scale could push away are reachable.
        const preferences = await page.locator(".preferences-btn").boundingBox();
        const browse = await page.locator(".browse-btn").boundingBox();
        expect(preferences).not.toBeNull();
        expect(browse).not.toBeNull();
        expect(preferences!.x + preferences!.width).toBeLessThanOrEqual(width + 0.5);
        expect(browse!.x + browse!.width).toBeLessThanOrEqual(width + 0.5);

        // Nothing spills out of the document either.
        const overflow = await page.evaluate(
          () => document.documentElement.scrollWidth - window.innerWidth,
        );
        expect(overflow).toBeLessThanOrEqual(1);
      } finally {
        await page.close();
      }
    });
  }
});


function mockStackRow() {
  const index = indexClipUses();
  const uses = vi.spyOn(store, "authoredClipUses").mockImplementation(() => index(store.authoredRows()));
  onTestFinished(() => { uses.mockRestore(); });
  return vi.spyOn(store, "authoredRows").mockReturnValue([{
    id: 1, name: "Row", muted: false, placements: [{
      id: 2, clipId: 3, shared: true, label: "Stack", clipName: "Stack", kind: "notes",
      start: 0, end: 4, pass: 4, offset: 0, muted: false, data: { instruments: [] },
    }],
  }]);
}

it("keeps clip and empty-band hit targets aligned when the musical span resizes", async () => {
  const page = await browser.newPage();
  const rows = mockStackRow();
  const [row] = store.authoredRows();
  rows.mockReturnValue([{ ...row, placements: [{ ...row.placements[0], start: 2 }] }]);
  try {
    await page.setContent(fixtureHtml(1, "macos", "clip"));
    const targets = await page.locator(".clip-use").evaluate(clip => {
      const lane = clip.parentElement!;
      const band = lane.parentElement!;
      const before = lane.getBoundingClientRect();
      const first = clip.getBoundingClientRect();
      lane.style.width = before.width * 1.5 + "px";
      const after = clip.getBoundingClientRect();
      const hit = (x: number) => document.elementFromPoint(x, after.top + after.height / 2);
      return {
        offset: (after.left - before.left) / (first.left - before.left),
        width: after.width / first.width,
        clip: hit(after.left + after.width / 2)?.closest(".clip-use") === clip,
        empty: hit(before.left + 1) === band,
      };
    });
    expect(targets.offset).toBeCloseTo(1.5);
    expect(targets.width).toBeCloseTo(1.5);
    expect(targets.clip).toBe(true);
    expect(targets.empty).toBe(true);
  } finally {
    rows.mockRestore();
    await page.close();
  }
});

it("distinguishes clip selection from keyboard focus with and without a caption", async () => {
  const page = await browser.newPage();
  const rows = mockStackRow();
  const state = vi.spyOn(store, "authored").mockReturnValue({
    project: { tracks: [], buses: [] }, playback_gap: null,
  });
  try {
    await page.setContent(fixtureHtml(1, "macos", "clip"));
    const clip = page.locator(".clip-use").first();
    for (const theme of ["graphite", "ivory", "signal"]) {
      const result = await clip.evaluate((button, theme) => {
        document.documentElement.dataset.theme = theme;
        button.setAttribute("aria-pressed", "false");
        const idleEdge = getComputedStyle(button).outlineColor;
        const idleFill = getComputedStyle(button).backgroundColor;
        button.setAttribute("aria-pressed", "true");
        const edge = getComputedStyle(button).outlineColor;
        const title = button.querySelector("span")!;
        const surface = getComputedStyle(button).backgroundColor;
        const tint = getComputedStyle(title).backgroundColor;
        const initialInk = button.style.getPropertyValue("--clip-ink");
        button.style.setProperty("--clip-ink", "#fc0080");
        const changed = getComputedStyle(title).backgroundColor;
        const thumbnail = getComputedStyle(button).backgroundColor;
        title.remove();
        const strip = getComputedStyle(button, "::after").backgroundColor;
        button.setAttribute("aria-pressed", "false");
        button.style.setProperty("--clip-ink", initialInk);
        const compactEdge = getComputedStyle(button).outlineColor;
        button.prepend(title);
        button.setAttribute("aria-pressed", "true");
        return { tint, changed, surface, thumbnail, strip, idleEdge, idleFill, edge, compactEdge };
      }, theme);
      expect(result.idleEdge).not.toBe(result.idleFill);
      if (theme !== "signal") {
        expect(result.edge).not.toBe(result.idleEdge);
        expect(result.compactEdge).not.toBe(result.idleEdge);
      }
      expect(result.tint).not.toBe(result.changed);
      expect(result.surface).toBe(result.thumbnail);
      expect(result.strip).toBe(result.changed);
    }
    await page.keyboard.press("Tab");
    await clip.focus();
    expect(await clip.evaluate(el => getComputedStyle(el).outlineStyle)).toBe("dashed");
  } finally {
    rows.mockRestore();
    state.mockRestore();
    await page.close();
  }
});

describe("the brand corner leaves the actual timeline controls reachable", () => {
  for (const platform of ["macos", "windows", "linux"]) {
    for (const scale of [0.7, 1, 1.5]) {
      it(`${platform} at ${scale}x shares one divider with the authored clip ruler`, async () => {
        const page = await browser.newPage();
        const documentState = vi.spyOn(store, "authored");
        const resources = vi.spyOn(panelStore, "resourcesOpen");
        const rows = mockStackRow();
        rows.mockReturnValue(store.authoredRows().map(row => ({
          ...row, name: "Main orchestral performance with an exceptionally long track name",
        })));
        try {
          const wide = Math.round(WINDOW_WIDTH / scale);
          for (const [width, open] of [[wide, false], [640, false], [wide, true], [640, true]] as const) {
            resources.mockReturnValue(open);
            await page.setViewportSize({ width, height: Math.round(900 / scale) });
            documentState.mockReturnValue({
              project: { tracks: [], buses: [] },
              playback_gap: width === 640 ? { code: "missing", message: "Playback unavailable" } : null,
            });
            await page.setContent(fixtureHtml(scale, platform, "clip"));
            const geometry = await page.evaluate(theme => {
              document.documentElement.dataset.theme = theme;
              const brand = document.querySelector(".brand-block")!;
              const axis = document.querySelector(".clip-axis")!;
              const handle = document.querySelector(".clip-cursor-layer .clip-cursor-head")!;
              const head = handle.getBoundingClientRect();
              const line = document.querySelector(".clip-lines b")!.getBoundingClientRect();
              const dock = document.querySelector(".clip-resources")?.getBoundingClientRect();
              const search = document.querySelector(".clip-resources input")?.getBoundingClientRect();
              const categories = document.querySelector(".clip-resources .resources-categories")?.getBoundingClientRect();
              const createButton = document.querySelector<HTMLButtonElement>(".resources-new");
              const create = createButton?.getBoundingClientRect();
              const divider = brand.getBoundingClientRect().right + (dock?.width ?? 0);
              const center = head.left + head.width / 2;
              const beatZero = axis.querySelector(".clip-bars")!.getBoundingClientRect().left;
              const axisButtons = [...document.querySelectorAll<HTMLButtonElement>(".clip-track-tools button")];
              const trackHeader = document.querySelector(".clip-track-header")!;
              const rowName = trackHeader.querySelector<HTMLElement>(".clip-row-button span")!;
              const rowControls = [...trackHeader.querySelectorAll<HTMLButtonElement>("button:not(.clip-row-button)")];
              const hit = (button: HTMLButtonElement) => {
                const { left, right, top, bottom, width, height } = button.getBoundingClientRect();
                return right <= divider && top >= brand.getBoundingClientRect().bottom - .5 &&
                  bottom <= document.querySelector(".clip-footer")!.getBoundingClientRect().bottom + .5 && width >= 20 && height >= 18 &&
                  button.contains(document.elementFromPoint(left + width / 2, top + height / 2));
              };
              const createActions = dock ? [...document.querySelectorAll<HTMLButtonElement>(".clip-resources button")]
                .filter(button => button.getAttribute("aria-label") === "New clip" || button.textContent?.includes("New clip")) : [];
              return {
                // New clip is a square icon on the search row, inside the dock.
                dockVisible: !!(dock && search && categories && create && createButton) &&
                  dock.top >= brand.getBoundingClientRect().bottom - .5 && createActions.length === 1 &&
                  createActions[0] === createButton && createButton.textContent === "" &&
                  Math.abs(create.top - search.top) <= .5 && Math.abs(create.bottom - search.bottom) <= .5 &&
                  Math.abs(create.width - create.height) <= 1 && create.left >= search.right &&
                  create.right <= dock.right && search.bottom <= categories.top + .5 &&
                  categories.bottom <= dock.bottom + .5 && hit(createButton),
                originOffsets: [
                  center, line.left + line.width / 2, beatZero,
                  axis.querySelector(".clip-ticks span")!.getBoundingClientRect().left,
                  document.querySelector(".clip-use")!.getBoundingClientRect().left,
                ].map(x => Math.abs(x - divider)),
                wingHits: [-1.5, -1, 1, 1.5].map(direction =>
                  document.elementFromPoint(center + direction * head.width / 4, head.top + head.height / 8) === handle),
                headHeight: head.height,
                headBottom: head.bottom - axis.getBoundingClientRect().bottom,
                warningTop: document.querySelector(".clip-warning")?.getBoundingClientRect().top,
                scrollBottom: document.querySelector(".clip-scroll")!.getBoundingClientRect().bottom,
                rowHeights: [".clip-row", ".clip-row-button", ".clip-use"].map(selector =>
                  document.querySelector(selector)!.getBoundingClientRect().height),
                noSpacer: Math.abs(trackHeader.getBoundingClientRect().top - axis.getBoundingClientRect().bottom) <= .5,
                axisActions: axisButtons.length === 2 && axisButtons.every(hit) &&
                  axisButtons[0].getBoundingClientRect().right < axisButtons[1].getBoundingClientRect().left,
                // The labelled Add Track action keeps clear of Follow playhead.
                addFollowGap: axisButtons.length === 2 && /Add Track/.test(axisButtons[0].textContent ?? "") &&
                  axisButtons[1].hasAttribute("aria-pressed")
                  ? axisButtons[1].getBoundingClientRect().left - axisButtons[0].getBoundingClientRect().right : -1,
                rowActions: rowControls.length === 2 && rowControls.every(hit) &&
                  rowControls[1].matches('[data-track-action="mute"][aria-haspopup="menu"]') &&
                  rowName.scrollWidth > rowName.clientWidth && getComputedStyle(rowName).textOverflow === "ellipsis",
                noteHeight: document.querySelector(".clip-picture svg")!.getBoundingClientRect().height,
                delta: brand.getBoundingClientRect().bottom - axis.getBoundingClientRect().bottom,
                corner: getComputedStyle(brand).borderBottom,
                ruler: getComputedStyle(axis).borderBottom,
              };
            }, width === 640 ? "signal" : "ivory");
            if (width === 640) expect(geometry.warningTop).toBeGreaterThanOrEqual(geometry.scrollBottom);
            else expect(geometry.warningTop).toBeUndefined();
            expect(geometry.rowHeights).toEqual([54, 54, 54]);
            expect(geometry.dockVisible).toBe(open);
            expect(geometry.noSpacer).toBe(true);
            expect(geometry.axisActions, JSON.stringify({ width, open, geometry })).toBe(true);
            expect(geometry.addFollowGap).toBeGreaterThanOrEqual(4);
            expect(geometry.rowActions).toBe(true);
            expect(geometry.noteHeight).toBeGreaterThanOrEqual(32);
            expect(Math.max(...geometry.originOffsets)).toBeLessThanOrEqual(0.5);
            expect(geometry.wingHits).toEqual([true, true, true, true]);
            expect(geometry.headHeight).toBeGreaterThan(0);
            expect(geometry.headBottom).toBeLessThanOrEqual(0);
            expect(geometry.corner).toMatch(/^1px solid/);
            expect(geometry.corner).toBe(geometry.ruler);
            expect(Math.abs(geometry.delta)).toBeLessThanOrEqual(0.5);
          }
        } finally {
          rows.mockRestore();
          resources.mockRestore();
          documentState.mockRestore();
          await page.close();
        }
      });

      it(`${platform} at ${scale}x keeps Add Track below the brand at ordinary and narrow widths`, async () => {
        expect(store.project.tracks).toHaveLength(0);
        const page = await browser.newPage();
        try {
          for (const width of [Math.round(WINDOW_WIDTH / scale), 640]) {
            await page.setViewportSize({ width, height: Math.round(900 / scale) });
            await page.setContent(fixtureHtml(scale, platform, true));
            const geometry = await page.evaluate(theme => {
              document.documentElement.dataset.theme = theme;
              const brand = document.querySelector(".brand-block")!;
              const ruler = document.querySelector(".timeline-ruler")!;
              const brandStyle = getComputedStyle(brand);
              const rulerStyle = getComputedStyle(ruler);
              const toolbar = document.querySelector(".daw-toolbar")!.getBoundingClientRect();
              const body = document.querySelector(".daw-body")!.getBoundingClientRect();
              const spacer = document.querySelector(".timeline-ruler-spacer")!.getBoundingClientRect();
              const add = document.querySelector<HTMLButtonElement>(".track-headers .toolbar-btn")!;
              const addBox = add.getBoundingClientRect();
              const row = add.parentElement!.getBoundingClientRect();
              const reachable = [0.25, 0.5, 0.75].map(fraction => {
                const hit = document.elementFromPoint(addBox.left + addBox.width / 2, addBox.top + addBox.height * fraction);
                return hit === add || (hit !== null && add.contains(hit));
              });
              return {
                brandBottom: brand.getBoundingClientRect().bottom,
                rulerBottom: ruler.getBoundingClientRect().bottom,
                brandBorder: brandStyle.borderBottom, rulerBorder: rulerStyle.borderBottom,
                rowTop: row.top, spacerBottom: spacer.bottom,
                toolbarBottom: toolbar.bottom, bodyTop: body.top,
                addWidth: addBox.width, addHeight: addBox.height, reachable,
              };
            }, width === 640 ? "signal" : "ivory");
            expect(geometry.brandBorder).toBe(geometry.rulerBorder);
            expect(Math.abs(geometry.brandBottom - geometry.rulerBottom)).toBeLessThanOrEqual(0.5);
            expect(geometry.brandBottom, `${width}px: brand paints into the add-track row`).toBeLessThanOrEqual(geometry.rowTop + 0.5);
            expect(geometry.brandBottom).toBeLessThanOrEqual(geometry.spacerBottom + 0.5);
            expect(geometry.bodyTop).toBeGreaterThanOrEqual(geometry.toolbarBottom - 0.5);
            expect(geometry.addWidth).toBeGreaterThan(0);
            expect(geometry.addHeight).toBeGreaterThan(0);
            expect(geometry.reachable, `${width}px: Add Track is covered`).toEqual([true, true, true]);
          }
        } finally { await page.close(); }
      });
    }
  }
});


it("keeps the cursor behind the divider when the timeline scrolls past it", async () => {
  const page = await browser.newPage({ viewport: { width: 640, height: 600 } });
  const rows = mockStackRow();
  const mounted = mountFixture("clip");
  try {
    const scroller = mounted.container.querySelector<HTMLElement>(".clip-scroll")!;
    scroller.scrollLeft = 40;
    scroller.dispatchEvent(new Event("scroll"));
    await page.setContent(frozenFixtureHtml(mounted.container, 1, "macos"));
    const geometry = await page.evaluate(() => {
      const scroll = document.querySelector(".clip-scroll")!;
      scroll.scrollLeft = 40;
      const brand = document.querySelector(".brand-block")!;
      const corner = brand.getBoundingClientRect();
      const head = document.querySelector<HTMLElement>(".clip-cursor-head")!;
      const line = document.querySelector<HTMLElement>(".clip-lines b")!;
      return {
        scroll: scroll.scrollLeft,
        head: head.getBoundingClientRect().width,
        line: line.getBoundingClientRect().width,
        corner: brand.contains(document.elementFromPoint(corner.right - 3, corner.bottom - 4)),
      };
    });
    expect(geometry).toEqual({ scroll: 40, head: 0, line: 0, corner: true });
  } finally {
    mounted.unmount();
    rows.mockRestore();
    await page.close();
  }
});

describe("the brand lockup sits below the caption row", () => {
  for (const platform of ["macos", "windows", "linux"]) {
    it(`${platform} keeps the lockup in the lower half of the toolbar band`, async () => {
      const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
      try {
        await page.setContent(fixtureHtml(1, platform));
        const geometry = await page.evaluate(() => {
          const lockup = document.querySelector(".brand-lockup")!.getBoundingClientRect();
          const toolbar = document.querySelector(".daw-toolbar")!.getBoundingClientRect();
          return { top: lockup.top - toolbar.top, height: toolbar.height };
        });
        // A caption row owns the top of the window on every platform, so the
        // wordmark sits in the lower half of the band instead of against it.
        expect(geometry.top).toBeGreaterThanOrEqual(geometry.height * 0.5);
      } finally { await page.close(); }
    });
  }
});

it("keeps toolbar labels at their rendered size and preserves score selection and active pane outlines", async () => {
  const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
  try {
    await page.setContent(fixtureHtml(1, "macos", true));
    const themes = await page.evaluate(() => {
      const root = document.documentElement;
      const label = document.querySelector(".preferences-btn .toolbar-btn-label")!;
      const panel = document.querySelector(".timeline-panel")!;
      panel.closest(".split-top")!.classList.add("region-active");
      const clip = document.createElement("div");
      clip.className = "clip-block selected";
      panel.append(clip);
      return ["graphite", "ivory", "signal"].map(theme => {
        root.dataset.theme = theme;
        const sizes = [1, 1.5].map(scale => {
          root.style.setProperty("--ui-scale", String(scale));
          return parseFloat(getComputedStyle(label).fontSize) * scale;
        });
        return { theme, sizes, ring: getComputedStyle(clip).boxShadow, pane: getComputedStyle(panel).boxShadow };
      });
    });
    for (const { theme, sizes, ring, pane } of themes) {
      expect(sizes[1], theme).toBeCloseTo(sizes[0]);
      expect(ring, theme).toContain("3px");
      expect(pane, theme).toContain("inset");
    }
  } finally {
    await page.close();
  }
});

describe("custom buttons follow live theme changes without replacing their DOM", () => {
  it("updates toolbar, Add Track and AI quick actions through light-dark-light", async () => {
    const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
    try {
      await page.setContent(await themeFixtureHtml());
      await page.evaluate(() => {
        const selectors = [".preferences-btn", ".track-headers .toolbar-btn", ".ai-quick-btn"];
        Reflect.set(window, "themeCycleButtons", selectors.map(selector => document.querySelector(selector)));
      });
      for (const theme of ["ivory", "graphite", "ivory"]) {
        await page.evaluate(async next => {
          document.documentElement.dataset.theme = next;
          // Reading the active transitions flushes the style change. Their
          // start time can lag the theme switch on a busy browser worker.
          const transitions = document.getAnimations().filter(animation => animation instanceof CSSTransition);
          await Promise.all(transitions.map(transition => transition.finished));
        }, theme);
        const metrics = await page.evaluate(() => {
          const selectors = [".preferences-btn", ".track-headers .toolbar-btn", ".ai-quick-btn"];
          // The flat toolbar shares its surface with Preferences. The other
          // two controls have their own opaque fills.
          const backgroundTokens = ["--bg-secondary", "--bg-input", "--bg-surface"];
          const foregroundTokens = ["--text-primary", "--text-primary", "--text-secondary"];
          const previous = Reflect.get(window, "themeCycleButtons") as Element[];
          const tokenColor = (token: string) => {
            const probe = document.createElement("span");
            probe.style.color = `var(${token})`;
            document.body.append(probe);
            const color = getComputedStyle(probe).color;
            probe.remove();
            return color;
          };
          const luminance = (color: string) => {
            const channels = color.match(/[\d.]+/g)!.slice(0, 3).map(Number).map(value => {
              const unit = value / 255;
              return unit <= 0.04045 ? unit / 12.92 : ((unit + 0.055) / 1.055) ** 2.4;
            });
            return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722;
          };
          return selectors.map((selector, index) => {
            const button = document.querySelector<HTMLElement>(selector)!;
            const style = getComputedStyle(button);
            const box = button.getBoundingClientRect();
            const foreground = luminance(style.color);
            const fill = style.backgroundColor === "rgba(0, 0, 0, 0)"
              ? getComputedStyle(button.closest(".daw-toolbar") ?? button).backgroundColor
              : style.backgroundColor;
            const background = luminance(fill);
            return {
              selector, sameNode: button === previous[index], appearance: style.appearance,
              foreground: style.color, expectedForeground: tokenColor(foregroundTokens[index]),
              background: fill, expectedBackground: tokenColor(backgroundTokens[index]),
              contrast: (Math.max(foreground, background) + 0.05) / (Math.min(foreground, background) + 0.05),
              visible: box.width > 0 && box.height > 0 && box.left >= 0 && box.right <= window.innerWidth,
            };
          });
        });
        for (const metric of metrics) {
          expect(metric.sameNode, `${theme} ${metric.selector}: control was replaced`).toBe(true);
          expect(metric.appearance, `${theme} ${metric.selector}`).toBe("none");
          expect(metric.background, `${theme} ${metric.selector}: stale fill`).toBe(metric.expectedBackground);
          expect(metric.foreground, `${theme} ${metric.selector}: stale foreground`).toBe(metric.expectedForeground);
          expect(metric.contrast, `${theme} ${metric.selector}: text contrast`).toBeGreaterThanOrEqual(4.5);
          expect(metric.visible, `${theme} ${metric.selector}: geometry`).toBe(true);
        }
      }
    } finally { await page.close(); }
  });
});
