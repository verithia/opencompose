import { expect, it } from "vitest";
import { render } from "@solidjs/testing-library";
import { readFileSync } from "node:fs";
import { chromium, webkit } from "@playwright/test";
import { ClipRoll } from "../../components/ClipRoll";
import { createProjectClock } from "../../utils/projectClock";
import { makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("components/ClipEditor.css");

function keyboard() {
  const clock = createProjectClock(makeSnapshot().project.properties);
  const roll = render(() => <div class="clip-editor" data-column="roll" style={{ height: "480px", width: "640px" }}>
    <div class="ce-body">
      <ClipRoll onEditing={() => {}} placement={3} scope="linked" length={24} origin={0} clock={clock}
        part={{ id: 4, name: "Lead", preset: "Keys", events: [
          { id: 5, kind: { Notes: { pitches: [{ note: "C", octave: 4, accidental: "Natural" }],
            performance: { duration: { num: 1, den: 1 } } } } },
        ] }} />
    </div>
  </div>);
  try { return roll.container.innerHTML; }
  finally { roll.unmount(); }
}

for (const engine of [chromium, webkit]) {
  it(engine.name() + " aligns the selected piano key and keeps extreme octaves legible", async () => {
    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 1900, height: 800 } });
      await page.setContent('<!doctype html><style>' + styles + '</style>' + keyboard());
      for (const scale of [0.8, 1, 1.5]) {
        const problems = await page.evaluate(zoom => {
          document.body.style.zoom = String(zoom);
          const roll = document.querySelector<HTMLElement>(".ce-roll")!;
          const keys = roll.querySelectorAll<HTMLElement>(".ce-pitch");
          const errors: string[] = [];
          if (keys.length !== 128) return ["missing pitches"];
          for (const height of [12, 20, 64]) {
            roll.style.setProperty("--ce-height", height + "px");
            const keyboard = roll.querySelector(".ce-lanes")!;
            roll.scrollLeft = 120;
            roll.scrollTop = 67 * height - 50;
            const box = roll.querySelector(".ce-current")!.getBoundingClientRect();
            const note = roll.querySelector(".ce-key")!.getBoundingClientRect();
            const y = (box.top + box.bottom) / 2;
            if (!roll.scrollLeft || Math.abs(box.left - roll.getBoundingClientRect().left) > 1 ||
                !keyboard.contains(document.elementFromPoint(box.right - 3, y)) ||
                !roll.querySelector(".ce-grid")!.contains(document.elementFromPoint(box.right + 3, y))) {
              errors.push("sticky edge " + height);
            }
            if (!box.width || Math.abs(box.width - zoom * 44) > 2 ||
                Math.abs((box.top + box.bottom - note.top - note.bottom) / 2) > 1) errors.push("alignment " + height);
            for (const key of keys) {
              const span = key.querySelector("span")!;
              if (span.scrollWidth > span.clientWidth + 1 || span.scrollHeight > key.clientHeight + 1 ||
                  span.getBoundingClientRect().left < key.getBoundingClientRect().left - 1) {
                errors.push(key.title + " at " + height);
              }
            }
          }
          return errors;
        }, scale);
        expect(problems, "scale " + scale).toEqual([]);
      }
    } finally { await browser.close(); }
  });
}
