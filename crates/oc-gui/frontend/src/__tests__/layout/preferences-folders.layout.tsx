/**
 * Real-layout guard for the Folders page in Preferences.
 *
 * The page is rendered in jsdom with a realistic folder list, one folder
 * selected, then measured in headless Chrome with the real stylesheets: every
 * row and group head stays one line inside the list, long paths are clipped
 * rather than widening it, and the details strip wraps a long path inside the
 * block.
 *
 * Run with `npm run layout-check`. Screenshots land in
 * `tmp/layout-check/shots/preferences-folders-<locale>-<theme>.png`.
 */
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { capture } from "./capture";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { mkdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { chromium, webkit, type Browser } from "@playwright/test";
import { PreferencesModal } from "../../components/PreferencesModal";
import { reserveBelow } from "../../components/preferences/FoldersPage";
import { i18n } from "../../stores/i18n";
import { localScan } from "../../stores/localScan";
import type { LocalContentSummary, SearchedFolder } from "../../stores/pluginApi";
import { invokeMock, listenMock } from "../setup";

const STYLE_ROOT = path.resolve(process.cwd(), "src/styles");
const SHOT_DIR = path.resolve(process.cwd(), "tmp/layout-check/shots");
const manifest = readFileSync(path.join(STYLE_ROOT, "daw.css"), "utf8");
const stylesheet = [...manifest.matchAll(/@import\s+"([^"]+)";/g)]
  .map((match) => readFileSync(path.resolve(STYLE_ROOT, match[1]), "utf8")).join("\n")
  + "\n" + readFileSync(path.join(STYLE_ROOT, "catppuccin.css"), "utf8")
  + "\n" + readFileSync(path.resolve(process.cwd(), "src/components/preferences/Preferences.css"), "utf8");

const LONG = "/Users/mira/Library/Application Support/com.opencompose.app/Sounds/Installed Packs/Orchestral Strings Ensemble (Long Articulations)";

const folder = (path: string, origin: SearchedFolder["origin"], count: number, extra: Partial<SearchedFolder> = {}): SearchedFolder =>
  ({ path, origin, exists: true, count, ...extra });

function summary(): LocalContentSummary {
  const plugins = [
    folder("/Volumes/Studio/Plugins", "user", 9),
    folder("/Users/mira/Music/Custom VST", "user", 4),
    folder("/Library/Audio/Plug-Ins/VST3", "standard", 42),
    folder("/Library/Audio/Plug-Ins/Components", "standard", 18),
    folder("/Library/Audio/Plug-Ins/LV2", "standard", 0, { exists: false }),
    folder("/opt/audio/plugins", "environment", 3),
    folder("D:\\Audio\\VST3", "host_settings", 5),
  ];
  const sounds = [
    folder("/Users/mira/Music/My Instruments", "user", 6, { library_id: "lib-1" }),
    folder("/Volumes/Archive/Drum Samples", "user", 0, { library_id: "lib-2" }),
    folder(LONG, "managed", 34),
    folder("/Users/mira/Documents/Samples", "convention", 0),
  ];
  const kind = (folders: SearchedFolder[], total: number) => ({ total, formats: [], folders, items: [], truncated: false });
  return {
    plugins: kind(plugins, 81),
    instruments: kind(sounds, 40),
    samples: kind(sounds.map((entry, index) => ({ ...entry, count: [128, 2048, 412, 96][index] })), 2684),
    scanning: false,
  };
}

let browser: Browser;
let safari: Browser;
beforeAll(async () => {
  browser = await chromium.launch({ headless: true });
  safari = await webkit.launch({ headless: true });
  mkdirSync(SHOT_DIR, { recursive: true });
});
afterAll(async () => {
  await browser?.close();
  await safari?.close();
});
afterEach(() => {
  cleanup();
  localScan.reset();
  i18n.setLocale("en");
});

/** Attach the production focus behavior to the smallest real layout. */
async function openPage(engine: Browser, theme: string, viewport = { width: 960, height: 600 }) {
  const page = await engine.newPage({ viewport });
  await page.setContent(`<!doctype html><html data-theme="${theme}"><head>
    <meta charset="utf-8"><style>${stylesheet} html,body{margin:0}
    *,*::before,*::after{animation:none!important;transition:none!important}</style></head>
    <body>${document.body.innerHTML}</body></html>`);
  await page.addScriptTag({
    content: `(${reserveBelow.toString()})(document.querySelector(".preferences-folder-details"))`,
  });
  return page;
}

// The interface scale is a webview zoom: a 1400 x 900 point window is a
// 933 x 600 CSS px viewport at 150 % and 1400 x 900 at 100 %.
const SCALES = [
  { scale: "150 %", viewport: { width: 933, height: 600 } },
  { scale: "100 %", viewport: { width: 1400, height: 900 } },
];

describe("Folders preferences page keyboard focus", () => {
  const runs = (["chromium", "webkit"] as const).flatMap((name) => SCALES.flatMap(({ scale, viewport }) =>
    (["forward", "backward"] as const).map((direction) => ({ name, scale, viewport, direction }))));
  for (const { name, scale, viewport, direction } of runs) {
    const engine = () => (name === "webkit" ? safari : browser);
    it(`${name} ${scale}: every row reached with Tab ${direction} stays clear of the details strip`, async () => {
      listenMock.mockImplementation(async () => () => {});
      invokeMock.mockImplementation(async (command: string) =>
        command === "local_content_summary" || command === "local_content_scan" ? summary() : null);
      render(() => <PreferencesModal open onClose={() => {}} />);
      fireEvent.click(document.querySelector('[data-page="folders"]')!);
      await screen.findByText(i18n.t("folders.plugins"));
      fireEvent.click(screen.getByTitle(LONG));

      const page = await openPage(engine(), "graphite", viewport);
      try {
        // Backward traversal enters the list from the strip's last control.
        if (direction === "forward") await page.focus(".preferences-folder-tab.active");
        else {
          await page.evaluate(() => {
            const controls = document.querySelectorAll<HTMLElement>(".preferences-folder-details button");
            controls[controls.length - 1].focus();
          });
        }
        // WebKit moves focus to buttons with Alt+Tab, as Safari does by default.
        const shift = direction === "backward" ? "Shift+" : "";
        const key = engine() === safari ? `Alt+${shift}Tab` : `${shift}Tab`;
        const hidden: string[] = [];
        let rows = 0;
        for (let step = 0; step < 40; step += 1) {
          await page.keyboard.press(key);
          const state = await page.evaluate(async () => {
            await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
            const focused = document.activeElement as HTMLElement | null;
            if (!focused?.closest(".preferences-folder-panel")) return null;
            const box = focused.getBoundingClientRect();
            const strip = document.querySelector(".preferences-folder-details")!.getBoundingClientRect();
            const scroller = document.querySelector(".preferences-page")!.getBoundingClientRect();
            // The strip's own controls sit inside it; only rows can hide under it.
            const inStrip = focused.closest(".preferences-folder-details") !== null;
            return {
              text: focused.textContent?.slice(0, 30) ?? "",
              under: !inStrip && (box.bottom > strip.top + 1 || box.top < scroller.top - 1),
            };
          });
          if (!state) continue;
          rows += 1;
          if (state.under) hidden.push(state.text);
        }
        expect(rows).toBeGreaterThan(10);
        expect(hidden).toEqual([]);

        if (scale !== "150 %" || direction !== "forward") return;
        // Exercise the fallback even when native Tab scrolling honors padding.
        const recovered = await page.evaluate(async () => {
          const scroller = document.querySelector<HTMLElement>(".preferences-page")!;
          const strip = document.querySelector(".preferences-folder-details")!;
          scroller.scrollTop = 0;
          const occluded = Array.from(document.querySelectorAll<HTMLButtonElement>(".preferences-folder-select"))
            .find((row) => row.getBoundingClientRect().bottom > strip.getBoundingClientRect().top + 1);
          if (!occluded) throw new Error("The fixture needs a folder below the details strip");
          occluded.blur();
          occluded.focus({ preventScroll: true });
          await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
          return document.activeElement === occluded
            && occluded.getBoundingClientRect().bottom <= strip.getBoundingClientRect().top + 1;
        });
        expect(recovered).toBe(true);
      } finally {
        await page.close();
      }
    });
  }
});

describe("Folders preferences page layout", () => {
  for (const locale of ["en", "zh-Hans"] as const) {
    for (const theme of ["graphite", "catppuccin-latte"]) {
      it(`${locale} ${theme}: rows stay one line and the details fit the block`, async () => {
        i18n.setLocale(locale);
        listenMock.mockImplementation(async () => () => {});
        invokeMock.mockImplementation(async (command: string) =>
          command === "local_content_summary" || command === "local_content_scan" ? summary() : null);
        render(() => <PreferencesModal open onClose={() => {}} />);
        fireEvent.click(document.querySelector('[data-page="folders"]')!);
        await screen.findByText(i18n.t("folders.plugins"));
        fireEvent.click(screen.getByTitle(LONG));

        const page = await browser.newPage({ viewport: { width: 1280, height: 860 } });
        try {
          await page.setContent(`<!doctype html><html data-theme="${theme}"><head>
            <meta charset="utf-8"><style>${stylesheet} html,body{margin:0}
            *,*::before,*::after{animation:none!important;transition:none!important}</style></head>
            <body>${document.body.innerHTML}</body></html>`);
          const found = await page.evaluate(() => {
            const problems: string[] = [];
            const block = document.querySelector(".preferences-folder-browser")!.getBoundingClientRect();
            const inside = (selector: string) => {
              for (const element of document.querySelectorAll(selector)) {
                const box = element.getBoundingClientRect();
                if (box.left < block.left - 1 || box.right > block.right + 1) {
                  problems.push(`overflows: ${element.className} ${element.textContent?.slice(0, 40)}`);
                }
              }
            };
            inside(".preferences-folder-row, .preferences-folder-row > *, .preferences-folder-group-head, .preferences-folder-details *, .preferences-folder-tab");
            for (const element of document.querySelectorAll(".preferences-folder-row")) {
              const height = element.getBoundingClientRect().height;
              if (height > 32) problems.push(`row wraps (${height}px): ${element.textContent?.slice(0, 40)}`);
            }
            for (const element of document.querySelectorAll(".preferences-folder-group-head")) {
              const height = element.getBoundingClientRect().height;
              if (height > 30) problems.push(`group head wraps (${height}px): ${element.textContent?.slice(0, 40)}`);
            }
            for (const element of document.querySelectorAll(".preferences-folder-name")) {
              if (element.getBoundingClientRect().width < 24) problems.push(`name squeezed: ${element.textContent}`);
            }
            // The details strip stays at the foot of the visible page.
            const pageBox = document.querySelector(".preferences-page")!.getBoundingClientRect();
            const details = document.querySelector(".preferences-folder-details")!.getBoundingClientRect();
            if (details.bottom > pageBox.bottom + 1) problems.push("details below the page");
            if (details.bottom < pageBox.bottom - 1) problems.push(`rows show beneath the details: ${pageBox.bottom - details.bottom}px`);
            if (details.top < pageBox.top) problems.push("details above the page");
            return problems;
          });
          expect(found).toEqual([]);
          await capture(page, path.join(SHOT_DIR, `preferences-folders-${locale}-${theme}.png`));
          // Scrolled to the end, the last row clears the strip instead of hiding under it.
          const hidden = await page.evaluate(() => {
            const scroller = document.querySelector(".preferences-page")!;
            scroller.scrollTop = scroller.scrollHeight;
            const strip = document.querySelector(".preferences-folder-details")!.getBoundingClientRect();
            const rows = [...document.querySelectorAll(".preferences-folder-row")];
            const last = rows[rows.length - 1].getBoundingClientRect();
            return last.bottom > strip.top + 1 ? `last row under the details by ${last.bottom - strip.top}px` : null;
          });
          expect(hidden).toBeNull();
          await capture(page, path.join(SHOT_DIR, `preferences-folders-${locale}-${theme}-end.png`));
        } finally {
          await page.close();
        }
      });
    }
  }
});
