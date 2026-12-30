/**
 * Status bar guard: the whole bar, rendered by the real shell, while a project
 * loads. The interface scale is a webview zoom, so a 1400 px window at 150 %
 * is a ~933 CSS px viewport, and the open DSL sidebar takes its width out of
 * the bar. The loading chip, the transport time and the history toggle must
 * keep their whole text there: the stage and count are what tell the user the
 * load is moving, and a chip squeezed to a sliver hides them. The transport
 * state leading the bar stays whole as well, through a cold Play included.
 */
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { fireEvent, render } from "@solidjs/testing-library";
import { readFileSync } from "node:fs";
import path from "node:path";
import { chromium, webkit, type Browser } from "@playwright/test";
import { invokeMock, listenMock, makeSnapshot, makeTrack, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { panelStore } from "../../stores/panels";
import { i18n } from "../../stores/i18n";
import App from "../../App";

const STYLE_ROOT = path.resolve(process.cwd(), "src/styles");

function stylesheet(): string {
  const manifest = readFileSync(path.join(STYLE_ROOT, "daw.css"), "utf8");
  const importPattern = /@import\s+"([^"]+)";/g;
  return [
    ...[...manifest.matchAll(importPattern)].map((match) => readFileSync(path.resolve(STYLE_ROOT, match[1]), "utf8")),
    manifest.replace(importPattern, ""),
  ].join("\n");
}

const BUILDS = {
  background: { stage: "background", label: "", done: 21, total: 54, generation: 3, progress: 412 },
  instrument: { stage: "instruments", label: "Pad With A Long Preset Name", done: 2, total: 54, generation: 3, progress: 40 },
};
// A project name long enough to fill the bar's centre track.
const LONG_PROJECT = "QA Dark Sidebar With An Arrangement Name That Runs Long";

// The first instruments of a cold Play, before any of them is named.
const FOREGROUND = { stage: "instruments", label: "", done: 0, total: 14, generation: 4, progress: 0 };

// The desktop app paints with WebKit; Chromium guards the shared rules too.
const engines: Record<string, Browser> = {};
const markup: Record<string, string> = {};
const agentMarkup = new Map<string, string>();

beforeAll(async () => {
  engines.chromium = await chromium.launch({ headless: true });
  engines.webkit = await webkit.launch({ headless: true });
  i18n.setLocale("en");
  let build: object = BUILDS.background;
  let stamp = { document_start: 1, revision: 1, content_epoch: 1 };
  let acknowledge!: (stamp: { document_start: number; revision: number; content_epoch: number }) => void;
  const acknowledgement = new Promise<typeof stamp>(resolve => { acknowledge = resolve; });
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "get_transport_state") return TRANSPORT_STOPPED();
    if (cmd === "project_build_progress") return build;
    if (cmd === "terminal_edit_answer") return acknowledgement;
    // The worker is still preparing the arrangement.
    if (cmd === "transport_play") return new Promise(() => {});
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    if (cmd === "history_page" || cmd === "list_recoveries" || cmd === "scan_plugins") return [];
    return {
      ...makeSnapshot({
        name: "QA Dark Sidebar",
        tracks: Array.from({ length: 12 }, (_, index) => makeTrack(`lane${index + 1}`, index)),
      }),
      ...stamp,
      file_path: "/tmp/qa-dark-sidebar.ocp",
      duration_seconds: 118.5,
    };
  });
  await store.initProject();
  const { container } = render(() => <App />);
  panelStore.setSidebarWidth(320);
  panelStore.openSidebar("dsl");
  for (const [name, next] of Object.entries(BUILDS)) {
    build = next;
    const deadline = Date.now() + 3000;
    while (!container.querySelector(".build-progress-text")?.textContent?.includes(String(next.total))
      || (name === "instrument" && !container.querySelector(".build-progress-text")?.textContent?.includes(next.label))) {
      if (Date.now() > deadline) throw new Error(`the ${name} chip never rendered`);
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
    markup[name] = container.innerHTML;
  }

  const captureAgent = (state: string) => {
    for (const locale of ["en", "es", "ja"] as const) {
      i18n.setLocale(locale);
      agentMarkup.set(`${locale}-${state}`, container.innerHTML.replace("width: 320px", "width: 420px"));
    }
    i18n.setLocale("en");
  };
  const emit = (name: string, payload: unknown) => {
    const handler = listenMock.mock.calls.findLast(([event]) => event === name)![1];
    handler({ payload });
  };
  emit("terminal_attachment", true);
  captureAgent("connected");
  emit("terminal_edit_check", { ...stamp, reply: "terminal-ready-" + "a".repeat(64) });
  captureAgent("editing");
  const next = { ...stamp, revision: 2, content_epoch: 2 };
  acknowledge(next);
  await vi.waitFor(() => expect(container.querySelector(".status-external-agent button")).toBeInTheDocument());
  captureAgent("retry");
  emit("terminal_attachment", false);
  stamp = next;
  fireEvent.click(container.querySelector(".status-external-agent button")!);
  await vi.waitFor(() => expect(container.querySelector(".status-external-agent")).toBeNull());

  // A cold Play while the instruments load: the transport reads PLAY while the
  // worker prepares the arrangement.
  build = FOREGROUND;
  void store.play();
  const deadline = Date.now() + 3000;
  while (!store.loading() || !store.transport().playing
    || !container.querySelector(".build-progress-text")?.textContent?.includes(`/${FOREGROUND.total}`)) {
    if (Date.now() > deadline) throw new Error("the foreground load never rendered");
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  markup.foreground = container.innerHTML;
});

afterAll(async () => {
  panelStore.closeSidebar();
  await Promise.all(Object.values(engines).map((engine) => engine.close()));
});

async function measure(engine: string, body: string, viewport: { width: number; height: number }, theme: string) {
  const page = await engines[engine].newPage({ viewport });
  try {
    await page.setContent(`<!doctype html><html lang="en" data-theme="${theme}"><head><meta charset="utf-8">
      <style>${stylesheet()} html,body{margin:0;height:100%;overflow:hidden} #root{height:100%}
      *,*::before,*::after{transition:none!important;animation:none!important}</style></head>
      <body><div id="root">${body}</div></body></html>`);
    return await page.evaluate(() => {
      const bar = document.querySelector(".status-bar")!.getBoundingClientRect();
      // The chip may hold a full and a compact report; one of them is painted.
      const painted = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)]
        .find((element) => element.getBoundingClientRect().width > 1) ?? null;
      const whole = (selector: string) => {
        const element = painted(selector);
        if (!element) return { selector, missing: true };
        const box = element.getBoundingClientRect();
        return {
          text: element.textContent,
          selector,
          clipped: element.scrollWidth > element.clientWidth + 1,
          insideBar: box.left >= bar.left - 0.5 && box.right <= bar.right + 0.5,
          width: Math.round(box.width),
        };
      };
      const state = document.querySelector<HTMLElement>(".status-state")!;
      const stateBox = state.getBoundingClientRect();
      const left = document.querySelector(".status-left")!.getBoundingClientRect();
      const right = document.querySelector(".status-right")!.getBoundingClientRect();
      const name = document.querySelector<HTMLElement>(".build-progress-name");
      const project = document.querySelector(".status-project")!.getBoundingClientRect();
      const barWidth = Math.round(bar.width);
      const agent = document.querySelector<HTMLElement>(".status-external-agent");
      const agentBox = agent?.getBoundingClientRect();
      const contrast = (element: HTMLElement) => {
        const ctx = document.createElement("canvas").getContext("2d")!;
        const style = getComputedStyle(element);
        const luminance = (color: string) => {
          ctx.fillStyle = color;
          ctx.fillRect(0, 0, 1, 1);
          const channels = [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3).map(channel => {
            const value = channel / 255;
            return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
          });
          return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722;
        };
        const colors = [luminance(style.color), luminance(style.backgroundColor)];
        return (Math.max(...colors) + 0.05) / (Math.min(...colors) + 0.05);
      };
      return {
        // The transport state leads the left side and must survive the squeeze.
        state: {
          text: state.textContent,
          whole: state.scrollWidth <= state.clientWidth + 1 && stateBox.width > 1,
          insideBar: stateBox.left >= bar.left - 0.5 && stateBox.right <= left.left + 0.5,
        },
        overlap: right.left < left.right - 0.5,
        barWidth,
        barHeight: bar.height,
        // A box wider than its own track spills over its neighbours even when
        // its text is clipped to the box.
        project: {
          left: Math.round(project.left),
          right: Math.round(project.right),
          overlapsState: project.left < stateBox.right - 0.5,
          insideBar: project.left >= bar.left - 0.5 && project.right <= bar.right + 0.5,
        },
        nameCut: name && name.getBoundingClientRect().width > 1 ? name.scrollWidth > name.clientWidth : null,
        compact: painted(".build-progress-compact") !== null,
        chip: whole(".status-chip.build-progress"),
        label: whole(".build-progress-text"),
        time: whole(".status-transport-time"),
        history: whole(".undo-history-toggle"),
        agent: agent && agentBox ? {
          ...whole(".status-external-agent"),
          left: agentBox.left,
          right: agentBox.right,
          top: agentBox.top,
          contrast: contrast(agent),
        } : null,
      };
    });
  } finally {
    await page.close();
  }
}

describe("status bar while a project loads", () => {
  const agentCases = ["chromium", "webkit"].flatMap(engine => [
    { engine, locale: "en", theme: "dark" },
    { engine, locale: "es", theme: "ivory" },
    { engine, locale: "ja", theme: "signal" },
  ]);

  it.each(agentCases)("keeps the $locale agent status legible and stationary on a narrow $theme bar in $engine", async ({ engine, locale, theme }) => {
    const found = await Promise.all(["connected", "editing", "retry"].map(state =>
      measure(engine, agentMarkup.get(`${locale}-${state}`)!, { width: 933, height: 600 }, theme),
    ));
    expect(found[0].barWidth).toBeLessThan(540);
    for (const current of found) {
      expect(current.agent, JSON.stringify(current)).toMatchObject({ clipped: false, insideBar: true });
      expect(current.agent!.contrast).toBeGreaterThanOrEqual(4.5);
      expect(current.agent!.left).toBe(found[0].agent!.left);
      expect(current.agent!.right).toBe(found[0].agent!.right);
      expect(current.agent!.top).toBe(found[0].agent!.top);
      expect(current.barHeight).toBe(found[0].barHeight);
      expect(current.project).toEqual(found[0].project);
      for (const part of [current.chip, current.time, current.history]) {
        expect(part, JSON.stringify(current)).toMatchObject({ insideBar: true, clipped: false });
      }
    }
    expect(new Set(found.map(current => current.agent?.text)).size).toBe(3);
  });

  it("names a waiting Play once: the loading chip, not a second rendering chip", () => {
    const bar = new DOMParser().parseFromString(markup.foreground, "text/html").querySelector(".status-bar")!;
    expect(bar.querySelector(".status-chip.build-progress")).not.toBeNull();
    expect(bar.querySelectorAll(".status-chip.loading:not(.build-progress)")).toHaveLength(0);
  });

  const cases = [
    // 1400 x 900 points at 150 %, with the sidebar sharing the width.
    { name: "150 % dark", viewport: { width: 933, height: 600 }, theme: "dark" },
    // The same window with the sidebar dragged wider: a ~500 px bar.
    { name: "150 % dark, wide sidebar", viewport: { width: 933, height: 600 }, theme: "dark", sidebar: 420 },
    // 1147 points at 150 %: the sidebar floats over the main area.
    { name: "150 % narrow", viewport: { width: 764, height: 550 }, theme: "dark" },
    { name: "100 % light", viewport: { width: 1400, height: 900 }, theme: "light" },
    // A bar just above the narrow rules, and a project name long enough to ask
    // for more room than its track has.
    { name: "100 % dark, long name", viewport: { width: 1120, height: 700 }, theme: "dark", sidebar: 320, longName: true },
  ];
  for (const { name, viewport, theme, sidebar, longName } of cases) {
    const runs = ["chromium", "webkit"].flatMap((engine) => [...Object.keys(BUILDS), "foreground"].map((build) => [engine, build]));
    it.each(runs)(`${name}, %s: the %s chip and the transport time keep their text`, async (engine, build) => {
      const sized = sidebar === undefined ? markup[build] : markup[build].replace("width: 320px", `width: ${sidebar}px`);
      const body = longName ? sized.replace(">QA Dark Sidebar<", `>${LONG_PROJECT}<`) : sized;
      if (sidebar !== undefined) expect(body).toContain(`width: ${sidebar}px`);
      const found = await measure(engine, body, viewport, theme);
      for (const part of [found.chip, found.time, found.history]) {
        expect(part, JSON.stringify(part)).toMatchObject({ insideBar: true });
      }
      // The stage and the count stay whole; only an instrument name may give way.
      expect(found.time).toMatchObject({ clipped: false });
      expect(found.label, JSON.stringify(found)).toMatchObject({ clipped: false });
      expect(found.chip.width, JSON.stringify(found)).toBeGreaterThanOrEqual(180);
      expect(found.state, JSON.stringify(found)).toMatchObject({
        text: build === "foreground" ? "PLAY" : "STOP",
        whole: true,
        insideBar: true,
      });
      expect(found.overlap).toBe(false);
      expect(found.project, JSON.stringify(found.project)).toMatchObject({ overlapsState: false, insideBar: true });
      // The long preset name is the one that shows it was cut, unless the
      // bar is too narrow for any of it and the stage and count stand alone.
      // A narrow bar keeps the stage and count alone, whatever the window is.
      const named = build === "instrument";
      const narrow = found.barWidth < 720;
      expect(found.compact).toBe(named && narrow);
      expect(found.nameCut).toBe(named && !narrow ? true : null);
    });
  }
});
