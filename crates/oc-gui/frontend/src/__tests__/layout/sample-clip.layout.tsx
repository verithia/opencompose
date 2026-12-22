import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { chromium, webkit } from "@playwright/test";
import { render } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { AuthoredMixerInserts } from "../../components/AuthoredMixerInserts";
import { ParameterKnob } from "../../components/ParameterKnob";
import { CLIP_CONTROLS } from "../../data/clipControls.gen";
import { i18n, LOCALES } from "../../stores/i18n";
import { store } from "../../stores/project";
import { THEME_CATALOG } from "../../stores/theme";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("styles/catppuccin.css") + css("styles/synth.css")
  + css("components/InstrumentPicker.css") + css("components/ClipRoutes.css")
  + css("components/ClipSampleSettings.css") + css("components/OpenedClips.css")
  + css("components/ClipEditor.css");

const ALL_THEMES = THEME_CATALOG.flatMap(family => family.variants.map(variant => variant.css));
const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });

async function loadSampleProject() {
  const project = {
    clips: [
      {
        id: 10,
        name: "Lead vocal phrase with extended label",
        content: {
          Sample: {
            sample: "audio/vocals/chorus_lead_take_04.wav",
            gain: "Silence",
            speed: 1,
            stretch: 1,
            pitch: { semitones: 0 },
            formant: 24,
            mix: {
              gain: { Db: -3 },
              pan: 0.15,
              routes: {
                Explicit: [
                  { destination: { Bus: "Vocal hall return" }, level: { Db: -6 } },
                  { destination: "Master" },
                ],
              },
            },
          },
        },
      },
    ],
    buses: [{ id: 20, name: "Vocal hall return", effects: [] }],
    presets: [],
    tracks: [
      {
        id: 30,
        name: "Vocals",
        placements: [
          {
            id: 40,
            name: "Chorus A",
            pass: { start: at(1), end: at(5) },
            content: { Shared: { id: 10, name: "Lead vocal phrase with extended label" } },
          },
          {
            id: 41,
            name: "Chorus B",
            pass: { start: at(5), end: at(9) },
            content: { Shared: { id: 10, name: "Lead vocal phrase with extended label" } },
          },
        ],
      },
    ],
  };
  invokeMock.mockResolvedValueOnce({
    ...makeSnapshot(),
    revision: 1,
    document_start: 1,
    content_epoch: 1,
    save_epoch: 0,
    authored: { project, playback_gap: null },
  });
  await store.initProject();
  store.selectPlacement(40);
}

for (const engine of [chromium, webkit]) {
  it(engine.name() + " renders visible dial tracks, borders, markers, and resting values across all themes", async () => {
    await loadSampleProject();
    const clip = render(() => <ClipEditor />);
    const sampleMarkup = clip.container.innerHTML;
    clip.unmount();

    const mixer = render(() => <AuthoredMixerInserts />);
    const mixerMarkup = mixer.container.innerHTML;
    mixer.unmount();

    const synth = render(() => <div class="synth-workbench" style="padding:8px">
      <ParameterKnob label="Cutoff" value={-24} range={CLIP_CONTROLS.outputGainDb} disabled={false}
        format={v => `${v} dB`} capture={() => () => {}} />
    </div>);
    const synthMarkup = synth.container.innerHTML;
    synth.unmount();

    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1200, height: 700 } });
      await page.setContent(`<!doctype html><html><style>${styles}</style><body>
        <div id="sample-host" style="width:920px;height:300px">${sampleMarkup}</div>
        <div id="mixer-host" style="width:320px;background:var(--bg-primary)">${mixerMarkup}</div>
        <div id="synth-host" style="width:200px">${synthMarkup}</div>
      </body></html>`);

      const issues = await page.evaluate((themes: string[]) => {
        const problems: string[] = [];
        const ctx = document.createElement("canvas").getContext("2d")!;
        const rgba = (color: string) => {
          ctx.clearRect(0, 0, 1, 1);
          ctx.fillStyle = color;
          ctx.fillRect(0, 0, 1, 1);
          return Array.from(ctx.getImageData(0, 0, 1, 1).data);
        };
        const composite = (fg: number[], bg: number[]) => {
          const a = fg[3] / 255;
          return [0, 1, 2].map(i => fg[i] * a + bg[i] * (1 - a));
        };
        const lum = ([r, g, b]: number[]) => [r, g, b].map(c => {
          const v = c / 255;
          return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
        }).reduce((s, v, i) => s + v * [0.2126, 0.7152, 0.0722][i], 0);
        const contrast = (a: number[], b: number[]) => {
          const l1 = lum(a), l2 = lum(b);
          return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
        };

        const sampleDials = [...document.querySelectorAll<HTMLElement>("#sample-host .ce-sample-grid .synth-param-button")];
        const routeDials = [...document.querySelectorAll<HTMLElement>("#sample-host .cr-level .synth-param-button")];
        const mixerDials = [...document.querySelectorAll<HTMLElement>("#mixer-host .authored-mixer-fader .synth-param-button")];
        const synthDials = [...document.querySelectorAll<HTMLElement>("#synth-host .synth-param-button")];
        if (sampleDials.length !== 6) problems.push(`expected 6 sample dials, got ${sampleDials.length}`);
        if (routeDials.length < 2) problems.push(`expected output + send dials, got ${routeDials.length}`);
        if (mixerDials.length < 2) problems.push(`expected mixer output + incoming dials, got ${mixerDials.length}`);
        if (synthDials.length !== 1) problems.push(`expected synth dial, got ${synthDials.length}`);

        for (const theme of themes) {
          document.documentElement.dataset.theme = theme;
          const panel = rgba(getComputedStyle(document.querySelector("#sample-host .clip-editor")!).backgroundColor);
          for (const [group, list] of [
            ["sample", sampleDials], ["route", routeDials], ["mixer", mixerDials], ["synth", synthDials],
          ] as const) {
            for (const btn of list) {
              const face = btn.querySelector<HTMLElement>(".synth-param-dial-face")!;
              const marker = btn.querySelector<HTMLElement>(".synth-param-dial-marker")!;
              const faceStyle = getComputedStyle(face);
              const beforeStyle = getComputedStyle(face, "::before");
              const markerBefore = getComputedStyle(marker, "::before");

              if (!faceStyle.backgroundImage.includes("conic-gradient")) {
                problems.push(`${theme}/${group}: missing conic-gradient (${faceStyle.backgroundImage})`);
              }
              if (beforeStyle.borderTopStyle !== "solid" || parseFloat(beforeStyle.borderTopWidth) < 1) {
                problems.push(`${theme}/${group}: missing inset border (${beforeStyle.borderTopStyle} ${beforeStyle.borderTopWidth})`);
              }
              const borderColor = composite(rgba(beforeStyle.borderTopColor), panel);
              const insetBg = composite(rgba(beforeStyle.backgroundColor), panel);
              const markerColor = composite(rgba(markerBefore.backgroundColor), insetBg);
              const vsPanel = contrast(borderColor, panel);
              const vsInset = contrast(borderColor, insetBg);
              const markerCr = contrast(markerColor, insetBg);
              if (vsPanel < 3) problems.push(`${theme}/${group}: dial track vs panel ${vsPanel.toFixed(2)}`);
              if (vsInset < 3) problems.push(`${theme}/${group}: dial border vs face ${vsInset.toFixed(2)}`);
              if (markerCr < 3) problems.push(`${theme}/${group}: marker vs face ${markerCr.toFixed(2)}`);
            }
          }
          // Sample dials show resting values and labels with >= 4.5:1 contrast without hover.
          for (const btn of sampleDials) {
            const value = btn.querySelector<HTMLElement>(".synth-param-value")!;
            const caption = btn.querySelector<HTMLElement>(".synth-param-caption")!;
            const valStyle = getComputedStyle(value);
            const capStyle = getComputedStyle(caption);
            if (valStyle.display === "none" || value.offsetHeight <= 0) {
              problems.push(`${theme}: hidden sample value "${value.textContent}"`);
            }
            const valCr = contrast(composite(rgba(valStyle.color), panel), panel);
            const capCr = contrast(composite(rgba(capStyle.color), panel), panel);
            if (valCr < 4.5) problems.push(`${theme}: value contrast ${valCr.toFixed(2)}`);
            if (capCr < 4.5) problems.push(`${theme}: caption contrast ${capCr.toFixed(2)}`);
          }
        }
        return problems;
      }, ALL_THEMES);
      expect(issues).toEqual([]);
    } finally {
      await browser.close();
    }
  });

  it(engine.name() + " keeps sample output and playback controls bounded, visible, and scrollable across dock sizes and locales", async () => {
    await loadSampleProject();
    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1600, height: 600 } });
      for (const locale of LOCALES) {
        i18n.setLocale(locale);
        const mounted = render(() => <ClipEditor />);
        const markup = mounted.container.innerHTML;
        mounted.unmount();
        await page.setContent(`<!doctype html><html lang="${locale}" data-theme="ivory"><style>${styles}</style><body>${markup}</body></html>`);
        const issues = await page.evaluate(() => {
          const problems: string[] = [];
          const editor = document.querySelector<HTMLElement>(".clip-editor")!;
          const details = editor.querySelector<HTMLElement>(".ce-details")!;
          const grid = editor.querySelector<HTMLElement>(".ce-sample-grid")!;
          const output = editor.querySelector<HTMLElement>(".ce-sample-output")!;
          const playback = editor.querySelector<HTMLElement>(".ce-sample-playback")!;
          const routeBtn = output.querySelector<HTMLElement>('[data-route="0"]')!;
          const addBtn = output.querySelector<HTMLElement>("[data-add-route]")!;
          const dials = [...grid.querySelectorAll<HTMLElement>(".synth-param-dial")];

          for (const [width, zoom, height] of [
            [1340, 1, 260], [920, 1, 225], [1340, 1.5, 240], [920, 0.8, 225], [600, 1, 240], [920, 1, 185],
          ] as const) {
            document.body.style.zoom = String(zoom);
            document.documentElement.style.setProperty("--ui-scale", String(zoom));
            editor.style.width = width / zoom + "px";
            editor.style.height = height + "px";
            details.scrollTop = 0;
            const label = `${width}@${zoom}x${height}`;
            const em = parseFloat(getComputedStyle(editor).fontSize);
            const scale = em / 12;

            if (editor.scrollWidth > editor.clientWidth + 1) problems.push(`${label}: editor horizontal overflow`);
            if (details.scrollWidth > details.clientWidth + 1) problems.push(`${label}: details horizontal overflow`);

            // Bounded dial cell width (in CSS px): never stretched across a wide dock.
            for (const dial of dials) {
              const w = dial.offsetWidth;
              if (w > 105 * scale) problems.push(`${label}: dial cell stretched (${w.toFixed(1)}px)`);
              if (w < 60) problems.push(`${label}: dial cell too narrow (${w.toFixed(1)}px)`);
            }

            // Current destination and first route action must sit in the first visible dock viewport.
            const hostRect = details.getBoundingClientRect();
            const routeRect = routeBtn.getBoundingClientRect();
            const addRect = addBtn.getBoundingClientRect();
            if (routeRect.bottom > hostRect.bottom + 1) problems.push(`${label}: first route below fold`);
            if (addRect.bottom > hostRect.bottom + 1) problems.push(`${label}: add send below fold`);
            if (addBtn.offsetWidth < 22 || addBtn.offsetHeight < 22) problems.push(`${label}: add send too small`);

            // At wide container (> 720px), Output sits beside Sample playback; at narrow (<= 720px), Output stacks above.
            const wideWorkspace = width / zoom > 720;
            const outRect = output.getBoundingClientRect();
            const playRect = playback.getBoundingClientRect();
            if (wideWorkspace && Math.abs(outRect.top - playRect.top) > 4) {
              problems.push(`${label}: expected side-by-side output and playback`);
            }
            if (!wideWorkspace && playRect.top < outRect.bottom - 1) {
              problems.push(`${label}: expected stacked playback below output`);
            }

            // Short dock remains scrollable to reach the bottom action buttons.
            if (height <= 185) {
              const apply = playback.querySelector<HTMLElement>('button[type="submit"]')!;
              details.scrollTop = details.scrollHeight;
              const applyRect = apply.getBoundingClientRect();
              if (applyRect.bottom > hostRect.bottom + 2) {
                problems.push(`${label}: Apply unreachable after scroll`);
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
