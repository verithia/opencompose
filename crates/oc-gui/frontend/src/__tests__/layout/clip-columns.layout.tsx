import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { chromium, webkit } from "@playwright/test";
import { render } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { store } from "../../stores/project";
import { i18n, LOCALES } from "../../stores/i18n";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("components/InstrumentPicker.css") + css("components/ClipRoutes.css") + css("components/ClipEditor.css");

async function loadClips() {
  const preset = "Concert grand piano with close microphones";
  const instruments = Array.from({ length: 19 }, (_, i) => ({
    id: 400 + i, name: "Countermelody in the upper register " + i, preset, events: [],
  }));
  const clips = Array.from({ length: 101 }, (_, i) => ({
    id: i + 1, name: "Variation on a long theme " + i,
    content: { Instrument: { instruments: i ? [] : instruments } },
  }));
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const project = { clips, buses: [],
    presets: [{ id: 301, name: preset, source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } } }],
    tracks: [{ id: 300, name: "Melody", placements: clips.map(({ id, name }) => ({
      id: 101 + id, pass: { start: at(id), end: at(id + 1) }, content: { Shared: { id, name } },
    })) }],
  };
  invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), revision: 1, document_start: 1,
    content_epoch: 1, save_epoch: 0, authored: { project, playback_gap: null } });
  await store.initProject();
  store.setSelectedPlacementId(102);
}

for (const engine of [chromium, webkit]) {
  it(engine.name() + " keeps the clip columns compact and the narrow dock navigable at zoom", async () => {
    await loadClips();
    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1600, height: 600 } });
      for (const locale of LOCALES) {
        i18n.setLocale(locale);
        const mounted = render(() => <ClipEditor />);
        const markup = mounted.container.innerHTML;
        mounted.unmount();
        await page.setContent(`<!doctype html><html lang="${locale}"><style>${styles}</style><body>${markup}</body></html>`);
        const issues = await page.evaluate(() => {
          const editor = document.querySelector<HTMLElement>(".clip-editor")!;
          const get = (selector: string) => editor.querySelector<HTMLElement>(selector)!;
          const problems: string[] = [];
          const columns = [".ce-clips", ".ce-parts", ".ce-outputs", ".ce-performance"];
          for (const [width, zoom] of [[1340, 1], [920, 1], [1340, 1.5], [920, 0.8], [850, 1], [960, 1.5], [800, 2]]) {
            // Only the host dimensions and webview scale change. The dock
            // owns the grid, breakpoints, scrolling and text truncation.
            document.body.style.zoom = String(zoom);
            document.documentElement.style.setProperty("--ui-scale", String(zoom));
            editor.style.width = width / zoom + "px";
            editor.style.height = "225px";
            const wide = width / zoom > 850;
            const fail = (what: string) => problems.push(width + " at " + zoom + " " + what);
            const fits = (el: HTMLElement) => el.scrollWidth <= el.clientWidth + 1;
            const switches = get(".ce-switch");
            if (!!switches.offsetWidth === wide || !fits(editor) || !fits(get(".ce-body"))) fail("navigation");
            for (const [index, column] of columns.entries()) {
              editor.dataset.column = ["clips", "parts", "outputs", "roll"][index];
              const section = get(column);
              if (!wide && columns.some((selector, i) => !!get(selector).offsetWidth !== (i === index))) fail("hidden column");
              const expected = wide ? [108, 138, 210, editor.clientWidth - 456][index] : editor.clientWidth;
              if (Math.abs(section.offsetWidth - expected) > 1) fail(column + " width " + section.offsetWidth);
              if (index === 3) continue;
              const header = get(column + " > header");
              if (!fits(header) || [...header.children].some(el => !fits(el as HTMLElement))) fail(column + " count");
              if (header.offsetHeight > 34) fail(column + " header height " + header.offsetHeight);
              if (index > 0) {
                const add = get(index === 1 ? ".ce-parts header button" : "[data-add-route]");
                if (getComputedStyle(add).backgroundColor === getComputedStyle(header).backgroundColor) fail(column + " add tint");
              }
              for (const button of section.querySelectorAll<HTMLElement>("header button, [data-add-route]")) {
                const box = button.getBoundingClientRect();
                const target = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
                if (button.offsetWidth < 22 || button.offsetHeight < 22 || !button.contains(target)) fail(column + " action");
              }
              if (index === 2) continue;
              const list = get(column + " .ce-list");
              if (!fits(list) || list.scrollHeight <= list.clientHeight) fail(column + " list");
              const row = get(column + " .ce-list button");
              if (row.offsetHeight > (index ? 43 : 25)) fail(column + " row height " + row.offsetHeight);
              if (index === 1) {
                const detail = row.querySelector("span")!;
                if (parseFloat(getComputedStyle(detail).fontSize) >= parseFloat(getComputedStyle(row).fontSize))
                  fail("preset size");
                if (wide && (fits(detail) || getComputedStyle(detail).textOverflow !== "ellipsis")) fail("preset truncation");
              }
            }
          }
          return problems;
        });
        expect(issues, locale).toEqual([]);
      }
    } finally {
      await browser.close();
      i18n.setLocale("en");
    }
  });
}
