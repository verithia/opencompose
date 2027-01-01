import { readFileSync } from "node:fs";
import { expect, it } from "vitest";
import { chromium, webkit } from "@playwright/test";
import { render } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("styles/catppuccin.css") + css("components/ClipRoutes.css") + css("components/ClipRoll.css")
  + css("components/OpenedClips.css") + css("components/ClipEditor.css");

async function loadRoll() {
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const note = (id: number, name: string, start: number) => ({ id, position: { bar: 1, beat: 1, subdivision: 0, authored: start + "q",
    exact: { anchored: false, has_time: false, musical: { num: start, den: 1 }, time: { mantissa: 0, scale: 0 } } },
  kind: { Notes: { pitches: [{ note: name, accidental: "Natural", octave: 4 }], performance: { velocity: 90, duration: { num: 1, den: 1 } } } } });
  const project = {
    clips: [{ id: 2, name: "Theme", content: { Instrument: { step: "Follow", outputs: [], instruments: [
      { id: 10, name: "Lead", preset: "Keys", events: [note(20, "C", 0), note(21, "E", 4), note(22, "G", 12)] },
    ] } } }],
    buses: [],
    presets: [{ id: 301, name: "Keys", source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } }, effects: [] }],
    tracks: [{ id: 1, name: "Melody", placements: [
      { id: 3, pass: { start: at(1), end: at(5) }, content: { Shared: { id: 2, name: "Theme" } } },
    ] }],
  };
  invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), revision: 1, document_start: 1,
    content_epoch: 1, save_epoch: 0, authored: { project, playback_gap: null } });
  await store.initProject();
  store.selectPlacement(3);
}

for (const engine of [chromium, webkit]) {
  it(engine.name() + " draws the piano keyboard on row lines, hits keys after zoom and scroll and keeps the ruler sticky", async () => {
    await loadRoll();
    const mounted = render(() => <ClipEditor />);
    const markup = mounted.container.innerHTML;
    mounted.unmount();
    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1400, height: 700 } });
      for (const scale of [1, 1.5]) {
        await page.setContent(`<!doctype html><html lang="en"><style>${styles}</style><body style="zoom:${scale}">${markup}</body></html>`);
        // Page zoom changes the client coordinate space that point hits use,
        // so pointer checks run at 100 % and geometry checks at every scale.
        const problems = await page.evaluate(hits => {
          const issues: string[] = [];
          const editor = document.querySelector<HTMLElement>(".clip-editor")!;
          editor.style.width = "1300px";
          editor.style.height = "420px";
          editor.dataset.column = "roll";
          const roll = editor.querySelector<HTMLElement>(".ce-roll")!;
          const grid = roll.querySelector<HTMLElement>(".ce-grid")!;
          grid.dataset.tool = "draw";
          const pen = getComputedStyle(grid).cursor;
          grid.dataset.tool = "select";
          if (pen === getComputedStyle(grid).cursor) issues.push("roll tools share a cursor");
          const edges = grid.querySelectorAll<HTMLElement>(".ce-resize, .ce-resize-start");
          if (!edges.length || Array.from(edges).some(edge => getComputedStyle(edge).cursor !== "ew-resize"
            || getComputedStyle(edge).backgroundColor !== "rgba(0, 0, 0, 0)")) issues.push("idle handles");
          const lanes = roll.querySelector<HTMLElement>(".ce-lanes")!;
          const row = (name: string) => lanes.querySelector<HTMLElement>(`[title="${name}"]`)!;
          const face = (name: string) => row(name).querySelector("span")!.getBoundingClientRect();
          const close = (a: number, b: number) => Math.abs(a - b) <= 1;
          for (const height of [12, 20, 32]) {
            roll.style.setProperty("--ce-height", height + "px");
            const unit = row("C4").getBoundingClientRect().height;
            const whites = ["C4", "D4", "E4", "F4", "G4", "A4", "B4", "C5"];
            for (const [index, name] of whites.entries()) {
              const box = face(name);
              const rows = "DGA".includes(name[0]) ? 2 : 1.5;
              if (!close(box.height, unit * rows)) issues.push(`${height}px ${name} spans ${box.height / unit} rows`);
              if (index && !close(box.bottom, face(whites[index - 1]).top)) issues.push(`${height}px ${name} seam`);
            }
            // E–F and B–C have no black key between them, so their seam is a row line.
            if (!close(face("E4").top, row("E4").getBoundingClientRect().top)) issues.push(height + "px E–F off the row line");
            if (!close(face("F4").bottom, row("F4").getBoundingClientRect().bottom)) issues.push(height + "px F–E off the row line");
            if (!close(face("B4").top, row("B4").getBoundingClientRect().top)) issues.push(height + "px B–C off the row line");
            if (!close(face("C5").bottom, row("C5").getBoundingClientRect().bottom)) issues.push(height + "px C–B off the row line");
            for (const name of ["C♯4", "D♯4", "F♯4", "G♯4", "A♯4"]) {
              const black = face(name), lane = row(name).getBoundingClientRect();
              if (!close((black.top + black.bottom) / 2, (lane.top + lane.bottom) / 2) || black.width >= face("C4").width * 0.8)
                issues.push(`${height}px ${name} is not a short raised key on its row`);
            }
          }
          if (!hits) return issues;
          // Hit testing follows the drawn keys after row zoom and scrolling both ways.
          roll.style.setProperty("--ce-height", "22px");
          // Keep C4 to C5 below the sticky ruler after scrolling.
          const target = roll.scrollTop + row("C4").getBoundingClientRect().bottom - (roll.getBoundingClientRect().bottom - 60);
          roll.scrollTo({ top: target, left: roll.scrollWidth, behavior: "instant" });
          if (Math.abs(roll.scrollTop - target) > 1 || roll.scrollLeft < 20)
            issues.push(`roll did not scroll: ${roll.scrollTop}/${target}, ${roll.scrollLeft}`);
          const hit = (name: string, x: number, y: number) => {
            const lane = row(name).getBoundingClientRect(), keys = lanes.getBoundingClientRect();
            const target = document.elementFromPoint(keys.left + keys.width * x, lane.top + lane.height * y);
            return target?.closest<HTMLElement>("[data-lane]")?.title;
          };
          for (const [name, x, y, expected] of [
            ["C4", 0.5, 0.5, "C4"], ["E4", 0.9, 0.9, "E4"], ["F4", 0.9, 0.1, "F4"], ["B4", 0.5, 0.1, "B4"],
            ["C♯4", 0.3, 0.5, "C♯4"], ["C♯4", 0.85, 0.25, "D4"], ["C♯4", 0.85, 0.75, "C4"], ["A♯4", 0.85, 0.25, "B4"],
          ] as const) {
            const found = hit(name, x, y);
            if (found !== expected) issues.push(`point on ${name} at ${x},${y} hits ${found}`);
          }
          const view = roll.getBoundingClientRect();
          const ruler = roll.querySelector<HTMLElement>(".ce-ruler")!.getBoundingClientRect();
          const corner = roll.querySelector<HTMLElement>(".ce-ruler-corner")!.getBoundingClientRect();
          if (!close(ruler.top, view.top) || !close(corner.top, view.top) || !close(corner.left, view.left))
            issues.push("ruler or corner scrolled away");
          if (!close(lanes.getBoundingClientRect().left, view.left)) issues.push("keys scrolled horizontally");
          const cornerHit = document.elementFromPoint(corner.left + corner.width / 2, corner.top + corner.height / 2);
          if (!cornerHit?.classList.contains("ce-ruler-corner")) issues.push("corner is covered");
          const rulerHit = document.elementFromPoint(ruler.left + ruler.width / 2, ruler.top + ruler.height / 2);
          if (!rulerHit?.closest(".ce-ruler")) issues.push("ruler is covered");
          return issues;
        }, scale === 1);
        expect(problems, `${engine.name()} at ${scale}`).toEqual([]);
      }
    } finally {
      await browser.close();
    }
  });
}
