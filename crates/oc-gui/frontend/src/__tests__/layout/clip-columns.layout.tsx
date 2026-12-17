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
  + css("styles/catppuccin.css") + css("components/InstrumentPicker.css") + css("components/ClipRoutes.css") + css("components/ClipEditor.css");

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
          // Read computed rgb and color-mix colors through the same sRGB conversion.
          const ctx = document.createElement("canvas").getContext("2d")!;
          const luminance = (color: string) => {
            ctx.fillStyle = color;
            ctx.fillRect(0, 0, 1, 1);
            const [r, g, b] = Array.from(ctx.getImageData(0, 0, 1, 1).data, channel => {
              const v = channel / 255;
              return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
            });
            return 0.2126 * r + 0.7152 * g + 0.0722 * b;
          };
          const selected = get(".ce-parts .ce-list button[aria-pressed=true]");
          for (const theme of ["catppuccin-latte", "midnight", "ivory", "graphite"]) {
            document.documentElement.dataset.theme = theme;
            const bg = luminance(getComputedStyle(selected).backgroundColor);
            const fg = luminance(getComputedStyle(selected.querySelector("span")!).color);
            const contrast = (Math.max(bg, fg) + 0.05) / (Math.min(bg, fg) + 0.05);
            if (contrast < 4.5) problems.push(theme + " selected preset contrast " + contrast);
          }
          for (const [width, zoom, height = 225] of [
            [1340, 1], [920, 1], [1340, 1.5], [1340, 1.25], [920, 0.8], [920, 0.7, 185],
            [851, 1, 185], [850, 1], [960, 1.5], [800, 2],
          ]) {
            // Only the host dimensions and webview scale change. The dock
            // owns the grid, breakpoints, scrolling and text truncation.
            document.body.style.zoom = String(zoom);
            document.documentElement.style.setProperty("--ui-scale", String(zoom));
            editor.style.width = width / zoom + "px";
            editor.style.height = height + "px";
            const wide = width / zoom > 850;
            // At 70% WebKit can enforce a nine-device-pixel font minimum.
            // Keep the em sizing and allow both text sizes to meet at that floor.
            const em = parseFloat(getComputedStyle(editor).fontSize);
            const scale = em / 12;
            const fail = (what: string) => problems.push(width + " at " + zoom + " " + what);
            const fits = (el: HTMLElement) => el.scrollWidth <= el.clientWidth + 1;
            const switches = get(".ce-switch");
            if (!!switches.offsetWidth === wide || !fits(editor) || !fits(get(".ce-body"))) fail("navigation");
            for (const [index, column] of columns.entries()) {
              editor.dataset.column = ["clips", "parts", "outputs", "roll"][index];
              const section = get(column);
              if (!wide && columns.some((selector, i) => !!get(selector).offsetWidth !== (i === index))) fail("hidden column");
              const outputs = Math.max(210, 210 * scale);
              const expected = wide ? [108 * scale, 138 * scale, outputs, editor.clientWidth - 246 * scale - outputs][index] : editor.clientWidth;
              if (Math.abs(section.offsetWidth - expected) > 2) fail(column + " width " + section.offsetWidth);
              if (index === 3) continue;
              const header = get(column + " > header");
              if (!fits(header) || [...header.children].some(el => !fits(el as HTMLElement))) fail(column + " count");
              if (header.offsetHeight > 34 * scale) fail(column + " header height " + header.offsetHeight);
              if (index === 1) {
                const count = header.querySelector<HTMLElement>(".ce-part-count");
                const value = count?.querySelector("b");
                const label = count?.querySelector("span");
                if (!count || !value || !label || value.textContent !== "19" || count.offsetHeight > 16 ||
                  !section.getAttribute("aria-label")?.includes("19")) fail("instrument count");
                if (value && label && (value.getBoundingClientRect().right > header.getBoundingClientRect().right ||
                  Math.abs(value.getBoundingClientRect().top - label.getBoundingClientRect().top) > 1)) fail("count clipped or wrapped");
                if (header.querySelectorAll("button").length !== 2) fail("instrument actions");
              }
              if (index > 0) {
                const add = get(index === 1 ? ".ce-parts header button" : "[data-add-route]");
                if (getComputedStyle(add).backgroundColor === getComputedStyle(header).backgroundColor) fail(column + " add tint");
              }
              for (const button of section.querySelectorAll<HTMLElement>("header button, [data-add-route]")) {
                const box = button.getBoundingClientRect();
                const target = document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
                const min = index === 1 ? 24 : 22;
                if (button.offsetWidth < min || button.offsetHeight < min || !button.contains(target)) fail(column + " action");
              }
              if (index === 2) continue;
              const list = get(column + " .ce-list");
              if (!fits(list) || list.scrollHeight <= list.clientHeight) fail(column + " list");
              const row = get(column + " .ce-list button");
              if (row.offsetHeight > (index ? 43 : 25) * scale) fail(column + " row height " + row.offsetHeight);
              if (index === 1) {
                const detail = row.querySelector("span")!;
                const font = parseFloat(getComputedStyle(detail).fontSize);
                if (font > em || (em <= 12 && font === em)) fail("preset size");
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
