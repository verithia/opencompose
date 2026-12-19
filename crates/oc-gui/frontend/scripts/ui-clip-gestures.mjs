// Run against a Vite server with Playwright's Chromium and WebKit installed.
// The fixture records native commands. Device pixel ratio and the persisted
// interface setting vary here; Tauri's native webview zoom is outside the mock.
import { chromium, expect, webkit } from "@playwright/test";
import { baseUrl, createSmokeSnapshot, installTauriMock } from "./ui-fixture.mjs";

const snapshot = createSmokeSnapshot();
snapshot.revision = 7;
snapshot.project.properties.tempo = 120;
snapshot.project.tracks = [{
  ...snapshot.project.tracks[0],
  name: "Tape",
  instrument: { category: "audio", name: "clip" },
  preset: null,
  clips: [],
  phrases: [],
}];
snapshot.track_count = 1;
snapshot.project.properties.audio_clips = [{
  name: "Gesture fixture",
  file: "media/gesture.wav",
  track: snapshot.project.tracks[0].name,
  time_range: {
    start: { bar: 1, beat: 1, subdivision: 0 },
    end: { bar: 3, beat: 1, subdivision: 0 },
  },
  offset_seconds: 0,
  gain_db: 0,
  fade_in_seconds: 0,
  fade_out_seconds: 0,
  stretch: 1,
  stretch_mode: "musical",
  warp_markers: [{ source_seconds: 0.5, target_seconds: 0.512 }],
}];

async function editCalls(page) {
  return page.evaluate(() => window.__OCP_INVOKES__
    .filter(({ cmd }) => ["set_audio_clip_playback", "trim_audio_clip", "set_audio_clip_envelope"].includes(cmd)));
}

async function drag(page, control, offsetX, dx, editCount, readCalls = editCalls) {
  await control.scrollIntoViewIfNeeded();
  const rect = await control.boundingBox();
  expect(rect).not.toBeNull();
  const x = rect.x + offsetX(rect.width);
  const y = rect.y + rect.height / 2;
  expect(await control.evaluate((element, { x, y }) => element.contains(document.elementFromPoint(x, y)), { x, y }))
    .toBe(true);
  return dragPointer(page, x, y, dx, 0, editCount, readCalls);
}

async function dragPointer(page, x, y, dx, dy, editCount, readCalls) {
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx, y + dy, { steps: 6 });
  expect(await readCalls(page)).toHaveLength(editCount);
  await page.mouse.up();
  await expect.poll(() => readCalls(page)).toHaveLength(editCount + 1);
  return (await readCalls(page)).at(-1);
}

const automation = createSmokeSnapshot();
const at = (bar) => ({ bar, beat: 1, subdivision: 0 });
const point = (id, quarter, db) => ({
  id,
  position: {
    ...at(1), authored: quarter + "q",
    exact: { anchored: false, musical: { num: Math.round(quarter * 100), den: 100 }, has_time: false },
  },
  value: { Level: { Db: db } },
});
automation.document_start = 4;
automation.content_epoch = automation.revision = 1;
automation.authored = { playback_gap: null, project: {
  presets: [], buses: [],
  clips: [{
    id: 2, name: "Automation anchors", authored_length: { num: 44, den: 1 },
    content: { Automation: { target: { MasterMix: { control: "Vol" } }, step: "Follow",
      points: [point(6, 0, -60), point(7, 16, 0), point(8, 31, -12),
        point(9, 31.24, -12), point(10, 44, 12)],
    } },
  }],
  tracks: [{ id: 3, name: "Test row", placements: [
    { id: 4, pass: { start: at(1), end: at(12) }, content: { Shared: { id: 2, name: "Automation anchors" } } },
  ] }],
} };

async function checkAutomationAnchors(page, theme, scale) {
  await page.addInitScript(({ theme, scale }) => {
    localStorage.setItem("opencompose.theme", theme);
    localStorage.setItem("opencompose.uiScale", String(scale));
    localStorage.setItem("opencompose.locale", "en");
    localStorage.setItem("opencompose.onboarding.v1", "{}");
  }, { theme, scale });
  await installTauriMock(page, automation);
  await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
  const root = page.locator("html");
  await expect(root).toHaveAttribute("data-theme", theme === "dark" ? "graphite" : "ivory");
  await expect.poll(() => root.evaluate(el => el.style.getPropertyValue("--ui-scale"))).toBe(String(scale));
  await page.locator('.clip-use[data-placement="4"]').dblclick();
  const graph = page.locator(".ce-envelope-graph");
  const anchors = graph.getByRole("button");
  await expect(anchors).toHaveCount(5);
  const [first, middle, left, right, last] = await anchors.all();
  await graph.scrollIntoViewIfNeeded();
  await expect(graph.locator(".ce-envelope-anchor-dot")).toHaveCount(5);
  const appearance = await graph.evaluate(element => {
    const chart = element.closest(".ce-envelope-chart").getBoundingClientRect();
    return [...element.querySelectorAll("button")].map(button => {
      const dot = button.querySelector(".ce-envelope-anchor-dot");
      const style = getComputedStyle(dot);
      const visible = dot.getBoundingClientRect();
      const hit = button.getBoundingClientRect();
      const hitStyle = getComputedStyle(button);
      // Sample the visible circle near each edge, including where a marker
      // overhangs the grid. Hit testing accounts for clipping and occlusion.
      const x = visible.left + visible.width / 2;
      const y = visible.top + visible.height / 2;
      const exposed = [[visible.left + .5, y], [visible.right - .5, y],
        [x, visible.top + .5], [x, visible.bottom - .5]]
        .every(([x, y]) => button.contains(document.elementFromPoint(x, y)));
      return {
        width: visible.width, height: visible.height, radius: style.borderRadius,
        fill: style.backgroundColor, border: style.borderTopColor, hitFill: hitStyle.backgroundColor,
        inside: visible.left >= chart.left && visible.right <= chart.right &&
          visible.top >= chart.top && visible.bottom <= chart.bottom, exposed,
        hitWidth: hit.width, hitHeight: hit.height,
        centerX: hit.left + hit.width / 2,
      };
    });
  });
  for (const anchor of appearance) {
    expect(anchor).toMatchObject({ radius: "50%", inside: true, hitFill: "rgba(0, 0, 0, 0)" });
    expect(anchor.width).toBeCloseTo(anchor.height);
    expect(anchor.width).toBeGreaterThanOrEqual(5);
    expect(anchor.width).toBeLessThanOrEqual(9);
    expect(anchor.hitWidth).toBeGreaterThan(anchor.width + 4);
    expect(anchor.hitHeight).toBeGreaterThan(anchor.height + 4);
  }
  expect(appearance[0].exposed).toBe(true);
  expect(appearance.at(-1).exposed).toBe(true);
  await expect(first).toHaveAttribute("aria-pressed", "true");
  expect(appearance[0].fill).toBe(appearance[0].border);
  expect(appearance[1].fill).not.toBe(appearance[1].border);

  await first.focus();
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(first).toBeFocused();
  await page.keyboard.press("End");
  await expect(last).toBeFocused();
  await expect(last).toHaveAttribute("aria-pressed", "true");
  await expect(last.locator(".ce-envelope-anchor-dot")).toHaveCSS("outline-style", "solid");
  await page.keyboard.press("ArrowLeft");
  await expect(right).toBeFocused();
  await expect(right).toHaveAttribute("aria-pressed", "true");

  const [, , leftPoint, rightPoint] = appearance;
  const gap = rightPoint.centerX - leftPoint.centerX;
  expect(gap).toBeGreaterThan((leftPoint.width + rightPoint.width) / 2 - 1);
  expect(gap).toBeLessThan(Math.min(leftPoint.hitWidth, rightPoint.hitWidth) / 2);
  // Use the actual dot centers. An actionability-checked locator click
  // would wait for overlapping buttons to stop intercepting pointer events.
  for (const neighbor of [left, right]) {
    await neighbor.scrollIntoViewIfNeeded();
    const { x, y, width, height } = await neighbor.boundingBox();
    await page.mouse.click(x + width / 2, y + height / 2);
    await expect(neighbor).toHaveAttribute("aria-pressed", "true");
  }

  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect(middle).toBeFocused();
  await expect(middle).toHaveAttribute("aria-pressed", "true");

  expect(2).toBeLessThan((appearance[1].hitWidth - appearance[1].width) / 2);
  const width = (await graph.boundingBox()).width;
  // The boundary records the request; this probe does not emulate the edit backend.
  const automationCalls = (page) => page.evaluate(() => window.__OCP_INVOKES__
    .filter(({ cmd }) => cmd === "clip_automation_points"));
  const edit = await drag(page, middle, () => 2, width / 11, 0, automationCalls);
  expect(edit).toMatchObject({ args: { request: { change: {
    action: "update", point_id: 7, position: "20q",
  } } } });
  await expect(right).toBeEnabled();
  await right.click();
  await expect(right).toHaveAttribute("aria-pressed", "true");
  const { x, y, width: hitWidth, height: hitHeight } = await left.boundingBox();
  const overlapEdit = await dragPointer(page, x + hitWidth / 2, y + hitHeight / 2, 0, 16, 1, automationCalls);
  expect(overlapEdit).toMatchObject({ args: { request: { change: {
    action: "update", point_id: 8, value: { Level: { Db: expect.any(Number) } },
  } } } });
}

for (const engine of [webkit, chromium]) {
  const browser = await engine.launch({ headless: true });
  try {
    for (const [scale, deviceScaleFactor] of [[0.7, 1], [1, 2], [1.5, 2]]) {
      const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, deviceScaleFactor });
      page.setDefaultTimeout(7_000);
      try {
        await page.addInitScript((scale) => {
          localStorage.setItem("opencompose.uiScale", String(scale));
          localStorage.setItem("opencompose.locale", "en");
          localStorage.setItem("opencompose.onboarding.v1", "{}");
        }, scale);
        await installTauriMock(page, snapshot);
        await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
        await expect.poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue("--ui-scale")))
          .toBe(String(scale));

        const clip = page.locator(".audio-clip-block");
        await expect(clip).toBeVisible();
        const before = await clip.boundingBox();
        await clip.click({ position: { x: 60, y: 20 } });
        const handle = clip.locator(".audio-clip-stretch-handle");
        await expect(handle).toBeVisible();

        // The handle is inset from the clip boundary. Drag two beats from
        // the actual grab point and expect the original end plus two beats.
        const stretch = await drag(page, handle, (width) => width / 2, before.width / 4, 0);
        expect(stretch).toMatchObject({
          cmd: "set_audio_clip_playback",
          args: { clipIndex: 0, expectedRevision: 7, playback: { stretch_to: { bar: 3, beat: 3, subdivision: 0 } } },
        });

        // The mock records edits without rewriting this fixture. Grab the
        // marker off-centre and move it one beat on the same timeline.
        const marker = clip.locator(".audio-clip-warp-marker");
        await expect(marker).toBeVisible();
        const markerBox = await marker.boundingBox();
        const markerX = markerBox.x + markerBox.width / 2;
        const markerY = markerBox.y + markerBox.height / 2;
        const initialLeft = await marker.evaluate((element) => element.style.left);
        await page.mouse.move(markerX, markerY);
        await page.mouse.down();
        await page.mouse.move(markerX, markerY + 12);
        await page.mouse.up();
        expect(await marker.evaluate((element) => element.style.left)).toBe(initialLeft);
        expect(await editCalls(page)).toHaveLength(1);

        await page.mouse.move(markerX, markerY);
        await page.mouse.down();
        await page.mouse.move(markerX + before.width / 8, markerY);
        await expect.poll(() => marker.evaluate((element) => element.style.left)).not.toBe(initialLeft);
        await page.keyboard.press("Escape");
        await page.mouse.up();
        expect(await marker.evaluate((element) => element.style.left)).toBe(initialLeft);
        expect(await editCalls(page)).toHaveLength(1);

        const warp = await drag(page, marker, (width) => width * 0.75, before.width / 8, 1);
        expect(warp).toMatchObject({
          cmd: "set_audio_clip_playback",
          args: { clipIndex: 0, expectedRevision: 7, playback: { warp_markers: [{ source_seconds: 0.5, target_seconds: 1 }] } },
        });

        console.log(`${engine.name()} passed at interface setting ${scale}, DPR ${deviceScaleFactor}`);
      } finally {
        await page.close();
      }
    }
    if (engine === webkit) {
      for (const [theme, scale] of [["dark", 1], ["light", 1.5]]) {
        const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
        try {
          await checkAutomationAnchors(page, theme, scale);
          console.log(`webkit automation anchors passed in ${theme} at interface setting ${scale}`);
        } finally {
          await page.close();
        }
      }
    }
  } finally {
    await browser.close();
  }
}
