import { readFileSync } from "node:fs";
import { chromium, webkit } from "@playwright/test";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { expect, it } from "vitest";
import { TooltipLayer, useTooltip } from "../../components/Tooltip";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file));

function ClipWithDetails() {
  const tooltip = useTooltip(() => ({
    title: "Pattern 25 · 4 instrument parts",
    rows: [
      { label: "Clips", value: "Pattern 25 · 2 uses" },
      { label: "Position", value: "128.1 – 132.1" },
      { label: "InstrumentWithLongUnbrokenIdentifier".repeat(3),
        value: "OpenSynth · Main → Hall reverb → Master" },
      { label: "Lead", value: "OpenSynth · Main → Master" },
      { label: "Bass", value: "OpenSynth · Main → Master" },
      { label: "Pads", value: "OpenSynth · Main → Master" },
    ],
  }), { delay: 0 });
  return <button {...tooltip}>Pattern 25</button>;
}

it.each([["Chromium", chromium], ["WebKit", webkit]] as const)(
  "keeps long clip labels from crowding out tooltip values in %s", async (_name, engine) => {
    const view = render(() => <><ClipWithDetails /><TooltipLayer /></>);
    fireEvent.mouseEnter(screen.getByRole("button", { name: "Pattern 25" }));
    const markup = screen.getByRole("tooltip").outerHTML;
    view.unmount();

    const browser = await engine.launch({ headless: true });
    try {
      const page = await browser.newPage({ viewport: { width: 360, height: 500 } });
      await page.setContent(`<!doctype html><html><style>${styles}</style><body>${markup}</body></html>`);
      const size = await page.getByRole("tooltip").evaluate(element => {
        const grid = element.querySelector(".oc-tooltip-rows")!.getBoundingClientRect();
        const values = Array.from(element.querySelectorAll(".oc-tooltip-value"), node => node.getBoundingClientRect().width);
        return { card: element.getBoundingClientRect().width, grid: grid.width,
          narrowest: Math.min(...values), height: element.scrollHeight };
      });
      expect(size.card).toBeLessThanOrEqual(344);
      expect(size.narrowest).toBeGreaterThan(size.grid / 2);
      expect(size.height).toBeLessThan(260);
    } finally {
      await browser.close();
    }
  },
);
