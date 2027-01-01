import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { chromium, webkit } from "@playwright/test";
import { render } from "@solidjs/testing-library";
import { ClipTimeline } from "../../components/ClipTimeline";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("styles/catppuccin.css") + css("components/ClipSections.css") + css("components/ClipTimeline.css");

for (const engine of [chromium, webkit]) {
  it(engine.name() + " keeps the section lane aligned with bars and tracks while scrolling", async () => {
    const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
    const pass = (start: number, end: number) => ({ start: at(start), end: at(end) });
    const project = {
      clips: [{ id: 1, name: "Theme", content: { Instrument: { instruments: [] } } }],
      sections: [
        { name: "Intro", pass: pass(1, 3) },
        { name: "Verse", label: "Full band", pass: pass(3, 6) },
        { name: "Chorus", pass: pass(6, 11) },
      ],
      tracks: Array.from({ length: 8 }, (_, i) => ({
        id: i + 2, name: "Track " + (i + 1), placements: [{
          id: 20 + i, pass: pass(3, 6), content: { Shared: { name: "Theme", id: 1 } },
        }],
      })),
    };
    invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), revision: 1, document_start: 1,
      content_epoch: 1, save_epoch: 0, authored: { project, playback_gap: null } });
    invokeMock.mockImplementation(async (cmd) => {
      if (cmd === "set_loop_region") return { enabled: false, start_beats: null, end_beats: null };
      if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
      throw new Error("Unexpected command: " + cmd);
    });
    await store.initProject();
    const mounted = render(() => <ClipTimeline />);
    const markup = mounted.container.innerHTML;
    mounted.unmount();
    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 940, height: 290 } });
      await page.setContent(`<!doctype html><html lang="en"><style>${styles}</style><body>${markup}</body></html>`);
      const beat = (await page.locator(".clip-ticks .clip-beat-tick").first().boundingBox())!;
      const stripTop = (await page.locator(".timeline-loop-strip").boundingBox())!.y;
      expect(beat.y).toBeGreaterThanOrEqual(stripTop);
      const ruler = await page.locator(".clip-ticks span").first().evaluate(el => {
        const tick = getComputedStyle(el, "::before");
        const box = el.getBoundingClientRect();
        return {
          border: getComputedStyle(el).borderLeftWidth,
          top: box.bottom - parseFloat(tick.bottom) - parseFloat(tick.height),
        };
      });
      expect(ruler.border).toBe("0px");
      expect(ruler.top).toBeGreaterThanOrEqual(stripTop);
      const head = (await page.locator(".clip-cursor-head").boundingBox())!;
      expect(head.y + head.height).toBeCloseTo((await page.locator(".clip-form-lane").boundingBox())!.y);
      let initialX = 0;
      for (const offset of [0, 100]) {
        await page.locator(".clip-scroll").evaluate((el, n) => el.scrollTo(n, n), offset);
        const rect = async (selector: string) => (await page.locator(selector).first().boundingBox())!;
        const axis = await rect(".clip-axis");
        const lane = await rect(".clip-form-lane");
        const gutter = await rect(".clip-form-lane .clip-gutter");
        const track = await rect(".clip-row .clip-gutter");
        const cue = await rect(".clip-section:nth-child(2)");
        const placement = await rect(".clip-use");
        expect(lane.y).toBeCloseTo(axis.y + axis.height, 0);
        expect(gutter.x).toBeCloseTo(0, 0);
        expect(gutter.width).toBeCloseTo(track.width, 0);
        expect(cue.x).toBeCloseTo(placement.x, 0);
        expect(cue.width).toBeCloseTo(placement.width, 0);
        const bar = await rect(".clip-ticks span:nth-of-type(3)");
        expect(cue.x).toBeCloseTo(bar.x, 0);
        // The stem crosses the sticky lane without stealing clicks from its labels.
        const line = page.locator(".clip-lines b");
        const strip = { x: gutter.width - 6, y: lane.y, width: 570, height: lane.height };
        const tracks = { ...strip, y: lane.y + lane.height, height: 42 };
        const before = await page.screenshot({ clip: strip });
        const body = await page.screenshot({ clip: tracks });
        await line.evaluate((el, x) => { el.style.left = x + "px"; }, cue.x - gutter.width + offset + 18);
        expect(before.equals(await page.screenshot({ clip: strip }))).toBe(false);
        const hit = await page.evaluate(({x,y}) => document.elementFromPoint(x,y)?.className,
          { x: cue.x + 18, y: cue.y + cue.height / 2 });
        expect(hit).toBe("clip-cue-name");
        expect(body.equals(await page.screenshot({ clip: tracks }))).toBe(false);
        await line.evaluate(el => { el.style.left = "0px"; });
        if (!offset) initialX = cue.x;
        expect(cue.x).toBeCloseTo(initialX - offset, 0);
      }
    } finally {
      await browser.close();
    }
  });
}
