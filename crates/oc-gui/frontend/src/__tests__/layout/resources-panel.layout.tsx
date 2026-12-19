/**
 * Resources row states.
 *
 * Renders the real Resources dock, inlines the real stylesheets and checks in
 * headless Chromium that hover, selection and hover over the selection are
 * three visibly different row states in light and dark themes at 1x and 1.5x.
 */
import { readFileSync } from "node:fs";
import { chromium } from "@playwright/test";
import { fireEvent, render, screen, within } from "@solidjs/testing-library";
import { expect, it } from "vitest";
import { ResourcesDock } from "../../components/ResourcesPanel";
import { i18n } from "../../stores/i18n";
import { panelStore } from "../../stores/panels";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

const css = (file: string) => readFileSync("src/" + file, "utf8");
const styles = css("styles/daw.css").replace(/@import\s+"([^"]+)";/g, (_, file) => css("styles/" + file))
  + css("components/ResourcesPanel.css");

it("keeps hover, selection and hover over the selection distinct in light and dark themes", async () => {
  i18n.setLocale("en");
  const clip = (id: number, name: string) => ({ id, name, content: { Instrument: { instruments: [] } } });
  const clips = [clip(3, "Dawn"), clip(4, "Wind"), clip(5, "Moss")];
  invokeMock.mockResolvedValueOnce({ ...makeSnapshot(), revision: 1, document_start: 1, content_epoch: 1, save_epoch: 0,
    authored: { project: { tracks: [{ id: 9, name: "Keys", placements: [] }], clips, buses: [], presets: [] }, playback_gap: null } });
  await store.initProject();
  if (!panelStore.resourcesOpen()) panelStore.toggleResources();
  const mounted = render(() => <ResourcesDock />);
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  fireEvent.click(panel.getByRole("button", { name: "Wind, Instrument" }));
  const markup = mounted.container.innerHTML;
  mounted.unmount();
  panelStore.toggleResources();

  const browser = await chromium.launch({ headless: true });
  try {
    const page = await browser.newPage({ viewport: { width: 900, height: 600 } });
    for (const theme of ["ivory", "graphite"]) {
      for (const scale of [1, 1.5]) {
        await page.setContent(`<!doctype html><html data-theme="${theme}"><style>${styles}
          .clip-resources { height: 100vh; margin-top: 0; }</style>
          <body style="margin:0; zoom:${scale}"><div class="daw-root">${markup}</div></body></html>`);
        const selected = '.resource-list-row[aria-pressed="true"]';
        const other = '.resource-list-row[aria-pressed="false"]';
        const look = (selector: string) => page.locator(selector).first()
          .evaluate(el => getComputedStyle(el).backgroundColor);
        await page.mouse.move(0, 599);
        const plain = await look(other);
        const chosen = await look(selected);
        await page.locator(other).first().hover();
        const hovered = await look(other);
        await page.locator(selected).hover();
        const chosenHovered = await look(selected);
        const states = { plain, hovered, chosen, chosenHovered };
        expect(new Set(Object.values(states)).size, `${theme} · ${scale} ${JSON.stringify(states)}`).toBe(4);
      }
    }
  } finally {
    await browser.close();
  }
});
