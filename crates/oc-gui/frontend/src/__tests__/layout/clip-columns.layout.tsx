import { readFileSync } from "node:fs";
import { expect, it, onTestFinished } from "vitest";
import { chromium, webkit } from "@playwright/test";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { store } from "../../stores/project";
import { THEME_CATALOG } from "../../stores/theme";
import { i18n, LOCALES } from "../../stores/i18n";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("styles/catppuccin.css") + css("components/InstrumentPicker.css") + css("components/ClipRoutes.css")
  + css("components/ClipRoll.css") + css("components/OpenedClips.css") + css("components/ClipEditor.css");

async function loadClips(routeBuses: readonly string[] = []) {
  const preset = "Concert grand piano with close microphones";
  const instruments = Array.from({ length: 19 }, (_, i) => ({
    id: 400 + i, name: "Countermelody in the upper register " + i, preset, events: [],
    ...(i === 0 && routeBuses.length ? { main_mix: {
      routes: { Explicit: routeBuses.map(name => ({ destination: { Bus: name } })) },
    } } : {}),
  }));
  const clips = Array.from({ length: 101 }, (_, i) => ({
    id: i + 1, name: "Variation on a long theme " + i,
    content: { Instrument: { instruments: i ? [] : instruments } },
  }));
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const project = { clips, buses: [
    ...routeBuses.map((name, i) => ({ id: 350 + i, name })),
    { id: 302, name: "Concert hall with an exceptionally long return bus name one" },
    { id: 303, name: "Concert hall with an exceptionally long return bus name two", mix: {
      routes: { Explicit: [{ destination: { Bus: "Concert hall with an exceptionally long return bus name one" } }] },
    } },
  ],
    presets: [{ id: 301, name: preset, source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } } }],
    tracks: [{ id: 300, name: "Melody", placements: clips.map(({ id, name }) => ({
      id: 101 + id, pass: { start: at(id), end: at(id + 1) }, content: { Shared: { id, name } },
    })) }],
  };
  invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), revision: 1, document_start: 1,
    content_epoch: 1, save_epoch: 0, authored: { project, playback_gap: null } });
  await store.initProject();
  for (const { id } of clips) store.selectPlacement(101 + id);
  store.selectPlacement(102);
}

for (const engine of [chromium, webkit]) {
  it(engine.name() + " fits folded route labels and keeps numbered buses distinct", async () => {
    const buses = ["parallel_reverb_wet_103_0", "parallel_reverb_wet_104_0", "残響用の長いバス名を省略して表示する", "Room", "Room_wet_103_01_input"];
    await loadClips(buses);
    const mounted = render(() => <ClipEditor />);
    fireEvent.click(screen.getByRole("button", { name: "Compact audio output" }));
    buses.forEach(name => expect(screen.getByRole("button", { name: "Connection target · Bus · " + name })).toBeInTheDocument());
    const markup = mounted.container.innerHTML;
    mounted.unmount();

    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1400, height: 600 } });
      await page.setContent(`<!doctype html><html lang="en"><style>${styles}</style><body>${markup}</body></html>`);
      const issues = await page.evaluate((names) => {
        const editor = document.querySelector<HTMLElement>(".clip-editor")!;
        const strip = editor.querySelector<HTMLElement>(".ce-outputs[data-compact]")!;
        const mix = strip.querySelector<HTMLElement>(".ce-mix")!;
        const roll = editor.querySelector<HTMLElement>(".ce-performance")!;
        const problems: string[] = [];
        for (const [width, zoom] of [[1340, 1], [920, 1.5]]) {
          document.body.style.zoom = String(zoom);
          document.documentElement.style.setProperty("--ui-scale", String(zoom));
          editor.style.width = width / zoom + "px";
          editor.style.height = "245px";
          const fail = (reason: string) => problems.push(`${width} at ${zoom} ${reason}`);
          const fits = (el: HTMLElement) => el.scrollWidth <= el.clientWidth + 1;
          if (!fits(mix) || !fits(strip)) fail("horizontal output overflow");
          for (const [index, name] of names.entries()) {
            const button = strip.querySelector<HTMLElement>(`[data-route="${index}"]`)!;
            const target = button.closest<HTMLElement>(".cr-route-target")!;
            const label = button.querySelector<HTMLElement>(".cr-route-compact")!;
            const prefix = label.querySelector<HTMLElement>("bdi")!;
            const suffix = label.querySelector<HTMLElement>(".cr-route-suffix");
            const knob = target.parentElement!.querySelector<HTMLElement>("[data-clip-level]")!;
            const box = button.getBoundingClientRect();
            const bounds = strip.getBoundingClientRect();
            if (!box.width || !fits(button) || !fits(label) || box.left < bounds.left ||
              box.right > bounds.right || box.right > roll.getBoundingClientRect().left + 1) fail("route bounds: " + name);
            if (getComputedStyle(label).whiteSpace !== "nowrap" || label.textContent?.trim() !== name || !target.title.includes(name))
              fail("route text: " + name);
            if (index < 3 && (getComputedStyle(prefix).textOverflow !== "ellipsis" || fits(prefix))) fail("ellipsis: " + name);
            if (index < 2 && (!suffix || !fits(suffix) || suffix.textContent !== ["103_0", "104_0"][index])) fail("visible suffix: " + name);
            if (index === 3 && !fits(prefix)) fail("short route text: " + name);
            if (index === 4 && suffix) {
              const number = document.createRange();
              number.setStart(suffix.firstChild!, 0);
              number.setEnd(suffix.firstChild!, "103_01".length);
              const ellipsis = document.createElement("span");
              ellipsis.textContent = "…";
              ellipsis.style.position = "absolute";
              suffix.appendChild(ellipsis);
              const required = number.getBoundingClientRect().width + ellipsis.getBoundingClientRect().width;
              ellipsis.remove();
              if (!fits(suffix) && required > suffix.getBoundingClientRect().width + 1)
                fail("number group clipped: " + name);
            } else if (index === 4) fail("missing number group: " + name);
            const knobBox = knob.getBoundingClientRect();
            if (Math.abs((knobBox.left + knobBox.right) / 2 - (box.left + box.right) / 2) > 1 || knobBox.top < box.bottom)
              fail("knob placement: " + name);
          }
        }
        return problems;
      }, buses);
      expect(issues).toEqual([]);
    } finally {
      await browser.close();
    }
  });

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
        const issues = await page.evaluate((themes) => {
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
          for (const theme of themes) {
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
            editor.dataset.column = "roll";
            const lane = get('.ce-lanes > [title="C4"]');
            for (const h of [12, 20, 32]) {
              get(".ce-roll").style.setProperty("--ce-height", h + "px");
              const unit = lane.getBoundingClientRect().height;
              const box = (name: string) => get('.ce-lanes > [title="' + name + '4"] > span').getBoundingClientRect();
              const whites = Array.from("CDEFGAB", box);
              for (const [n, white] of whites.entries()) {
                // C, E, F and B span 1.5 rows; D, G and A span 2.
                if (Math.abs(white.height - unit * ("DGA".includes("CDEFGAB"[n]) ? 2 : 1.5)) > 1) fail("white key spacing");
                if (n && Math.abs(white.bottom - whites[n - 1].top) > 1) fail("white key seam");
              }
              for (const [name, semitone] of [["C♯", 1], ["D♯", 3], ["F♯", 6], ["G♯", 8], ["A♯", 10]] as const) {
                const black = box(name);
                const center = lane.getBoundingClientRect().bottom - unit * (semitone + .5);
                if (Math.abs((black.top + black.bottom) / 2 - center) > 1 || black.width >= whites[0].width)
                  fail("black key alignment");
              }
            }
            const switches = get(".ce-switch");
            if (!!switches.offsetWidth === wide || !fits(editor) || !fits(get(".ce-body"))) fail("navigation");
            for (const [index, column] of columns.entries()) {
              editor.dataset.column = ["clips", "parts", "outputs", "roll"][index];
              const section = get(column);
              if (!wide && columns.some((selector, i) => !!get(selector).offsetWidth !== (i === index))) fail("hidden column");
              const outputs = Math.max(210, 210 * scale);
              const expected = wide ? [132 * scale, 138 * scale, outputs, editor.clientWidth - 270 * scale - outputs][index] : editor.clientWidth;
              if (Math.abs(section.offsetWidth - expected) > 2) fail(column + " width " + section.offsetWidth);
              if (index === 0) {
                const list = get(".ce-open-list");
                const row = get(".ce-open-row");
                const close = get(".ce-close-clip");
                const suffix = get(".ce-clip-suffix");
                if (!fits(list) || list.scrollHeight <= list.clientHeight || !fits(suffix)) fail("opened clip overflow");
                if (list.querySelectorAll("[data-clip-id]").length > 20) fail("mounted clip list");
                if (section.querySelector("header, input") || row.offsetHeight > 25) fail("unexpected tab chrome");
                // CSS owns the row pitch; rows stack on it and the probe reports it to the window.
                const rows = [...list.querySelectorAll<HTMLElement>(".ce-open-row")];
                const pitch = row.getBoundingClientRect().height;
                const probe = get(".ce-open-probe").getBoundingClientRect().height;
                if (rows.length < 2 || Math.abs(probe - pitch) > .5 || rows.some((entry, i) => i > 0 &&
                  Math.abs(entry.getBoundingClientRect().top - rows[i - 1].getBoundingClientRect().bottom) > .5))
                  fail("opened clip row pitch");
                const label = row.querySelector<HTMLElement>("[data-clip-id]")!;
                if (label.scrollHeight > label.clientHeight + 1) fail("opened clip label clipped");
                if (wide && Math.abs(section.getBoundingClientRect().top - get(".ce-heading").getBoundingClientRect().top) > 1)
                  fail("tabs below the clip title");
                const box = close.getBoundingClientRect();
                if (close.offsetWidth < 20 || !close.contains(document.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)))
                  fail("inaccessible close action");
                continue;
              }
              if (index === 3) continue;
              const header = get(column + " > header");
              if (!fits(header) || [...header.children].some(el => !fits(el as HTMLElement))) fail(column + " count");
              if (header.offsetHeight > 34 * scale) fail(column + " header height " + header.offsetHeight);
              if (index === 1) {
                const count = header.querySelector<HTMLElement>(".ce-part-count");
                const value = count?.querySelector("b");
                const label = count?.querySelector("span");
                if (!count || !value || !label || value.textContent !== "19" || count.offsetHeight > 16 ||
                  (document.documentElement.lang === "en" && label.textContent !== "Inst") ||
                  !section.getAttribute("aria-label")?.includes("19")) fail("instrument count");
                if (value && label && (value.getBoundingClientRect().right > header.getBoundingClientRect().right ||
                  Math.abs(value.getBoundingClientRect().top - label.getBoundingClientRect().top) > 1)) fail("count clipped or wrapped");
                if (header.querySelectorAll("button").length !== 2) fail("instrument actions");
              }
              if (index > 0) {
                const add = get(index === 1 ? ".ce-parts header button" : "[data-add-route]");
                if (getComputedStyle(add).backgroundColor === getComputedStyle(header).backgroundColor) fail(column + " add tint");
              }
              if (index === 2) {
                // The route + sits centred in its square and on the routes heading row.
                const add = get("[data-add-route]");
                const heading = add.closest<HTMLElement>(".cr-heading")!;
                const middle = (r: DOMRect) => [(r.left + r.right) / 2, (r.top + r.bottom) / 2];
                const box = add.getBoundingClientRect();
                const [bx, by] = middle(box);
                const [ix, iy] = middle(add.querySelector("svg")!.getBoundingClientRect());
                const [, ty] = middle(heading.querySelector("strong")!.getBoundingClientRect());
                if (Math.abs(bx - ix) > .75 || Math.abs(by - iy) > .75) fail("route add icon off centre");
                if (Math.abs(box.width - box.height) > .5) fail("route add not square");
                if (Math.abs(by - ty) > 1 || box.right > heading.getBoundingClientRect().right + .5) fail("route add off its heading");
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
              if (row.offsetHeight > 43 * scale) fail(column + " row height " + row.offsetHeight);
              if (index === 1) {
                const detail = row.querySelector("span")!;
                const font = parseFloat(getComputedStyle(detail).fontSize);
                if (font > em || (em <= 12 && font === em)) fail("preset size");
                if (wide && (fits(detail) || getComputedStyle(detail).textOverflow !== "ellipsis")) fail("preset truncation");
              }
            }
          }
          return problems;
        }, THEME_CATALOG.flatMap(family => family.variants.map(variant => variant.css)));
        expect(issues, locale).toEqual([]);
      }
    } finally {
      await browser.close();
      i18n.setLocale("en");
    }
  });

  it(engine.name() + " separates picker sections and aligns long option names with their details", async () => {
    await loadClips();
    const fallback = invokeMock.getMockImplementation();
    onTestFinished(() => { if (fallback) invokeMock.mockImplementation(fallback); });
    const name = "Grand piano captured with an extended close microphone configuration";
    invokeMock.mockImplementation(async (command, args) => {
      if (command === "clip_instrument_sources") return {
        plugins: [
          { id: "grand-piano-clap", format: "Clap", vendor: "Concert Instruments", name },
          { id: "grand-piano-vst3", format: "Vst3", vendor: "Concert Instruments", name },
        ],
        programs: [], inventory_stamp: 1, plugin_inventory: "ready",
      };
      if (command === "clip_route_options") return {
        base: args.request.base,
        choices: [
          { to: { kind: "master" }, refusal: null },
          { to: { kind: "bus", bus_id: 302 }, refusal: null },
          { to: { kind: "bus", bus_id: 303 }, refusal: null },
        ],
      };
      return fallback?.(command, args);
    });
    const mounted = render(() => <ClipEditor />);
    fireEvent.click(screen.getByRole("button", { name: "Add instrument" }));
    await waitFor(() => expect(screen.getAllByRole("option", { name: new RegExp(name) })).toHaveLength(2));
    const instrument = screen.getByRole("dialog").outerHTML;
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    fireEvent.click(screen.getByRole("button", { name: /^Add send target/ }));
    await screen.findByRole("option", { name: /return bus name two/ });
    const route = screen.getByRole("dialog").outerHTML;
    mounted.unmount();

    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 760, height: 580 } });
      // The scrim follows the theme's deepest tone, so light and dark differ.
      const backdrops = new Map<string, string>();
      for (const [picker, markup] of [["instruments", instrument], ["routes", route]]) {
        for (const theme of ["ivory", "graphite"]) {
          for (const scale of [1, 1.8]) {
            await page.setContent(`<!doctype html><html data-theme="${theme}"><style>${styles}</style>
              <body style="zoom:${scale}"><div class="ce-backdrop">${markup}</div></body></html>`);
            await page.keyboard.press("Tab");
            const problems = await page.evaluate(() => {
              const issues: string[] = [];
              const panel = document.querySelector<HTMLElement>(".ce-dialog")!;
              const get = (selector: string) => panel.querySelector<HTMLElement>(selector)!;
              const options = [...panel.querySelectorAll<HTMLButtonElement>('[role="option"]')];
              const selected = options.find(option => option.getAttribute("aria-selected") === "true")!;
              const firstStyle = getComputedStyle(selected);
              const panelRect = panel.getBoundingClientRect();
              if (panel.scrollWidth > panel.clientWidth + 1 || panelRect.right > innerWidth + 1) issues.push("horizontal overflow");
              for (const [selector, border] of [["header", "border-bottom-width"], ["footer", "border-top-width"]]) {
                if (getComputedStyle(get(selector)).getPropertyValue(border) === "0px")
                  issues.push(selector + " divider");
              }
              const reuse = panel.querySelector<HTMLElement>(".ce-results section + section");
              if (reuse && getComputedStyle(reuse).borderTopWidth === "0px") issues.push("reuse divider");
              if (firstStyle.outlineStyle === "none" || firstStyle.boxShadow === "none") issues.push("keyboard focus or selection indicator");
              if (options.some(row => getComputedStyle(row).borderBottomWidth === "0px")) issues.push("row separation");
              const longRows = options.filter(row => (row.querySelector("strong")?.textContent?.length ?? 0) > 55);
              const details = longRows.map(row => row.querySelector("small")!);
              if (details.length < 2 || Math.abs(details[0].getBoundingClientRect().left - details[1].getBoundingClientRect().left) > 1)
                issues.push("misaligned details");
              const titles = longRows.map(row => row.title);
              if (new Set(titles).size !== titles.length) issues.push("indistinguishable duplicate titles");
              if (!longRows.every(row => {
                const title = row.querySelector("strong")!;
                return getComputedStyle(title).textOverflow === "ellipsis" && title.scrollWidth > title.clientWidth;
              })) issues.push("long title does not visibly truncate");
              return issues;
            });
            expect(problems, `${picker} · ${theme} · ${scale}`).toEqual([]);
            // Hover is its own state: it never looks like, or replaces, the keyboard choice.
            const look = (selector: string) => page.locator(selector).first().evaluate(el => {
              const style = getComputedStyle(el);
              return [style.backgroundColor, style.boxShadow].join(" | ");
            });
            const selected = '.ce-dialog [role="option"][aria-selected="true"]';
            const other = '.ce-dialog [role="option"][aria-selected="false"]';
            const [plain, chosen] = [await look(other), await look(selected)];
            await page.locator(other).first().hover();
            const hovered = await look(other);
            await page.locator(selected).first().hover();
            const chosenHovered = await look(selected);
            await page.mouse.move(0, 0);
            backdrops.set(theme, await look(".ce-backdrop"));
            const states = { plain, hovered, chosen, chosenHovered };
            expect(new Set(Object.values(states)).size, `${picker} · ${theme} · ${scale} ${JSON.stringify(states)}`).toBe(4);
          }
        }
      }
      expect(new Set(backdrops.values()).size, JSON.stringify([...backdrops])).toBe(2);
    } finally {
      await browser.close();
    }
  });
}
