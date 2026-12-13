import { chromium, expect, webkit } from "@playwright/test";
import { mkdir } from "node:fs/promises";
import path from "node:path";
import { assertNoUnexpectedInvokes, baseUrl, createSmokeSnapshot, installTauriMock, invokeCommands, lastInvoke } from "./ui-fixture.mjs";

const outDir = path.resolve("tmp/ui-interactions");

await mkdir(outDir, { recursive: true });

const engine = process.env.OCP_UI_BROWSER ?? "chromium";
if (!["chromium", "webkit"].includes(engine)) throw new Error(`Unsupported browser: ${engine}`);
const browser = await (engine === "webkit" ? webkit : chromium).launch({ headless: true });
const pageErrors = [];

async function openProfile(profile, snapshot) {
  const target = await browser.newPage({ locale: "en-US", viewport: { width: 1440, height: 960 } });
  target.setDefaultTimeout(5_000);
  target.on("pageerror", (error) => pageErrors.push(error.message));
  await installTauriMock(target, snapshot, { profile });
  return target;
}

const page = await openProfile("returning");

async function screenshotOnFailure(name, action, target = page) {
  try {
    await action();
  } catch (error) {
    try {
      await target.screenshot({ path: path.join(outDir, `${name}-failure.png`), fullPage: true, timeout: 5_000 });
    } catch (_) {}
    throw error;
  }
}

async function expectInvoke(cmd) {
  await expect.poll(() => lastInvoke(page, cmd), { message: `Expected ${cmd}` }).not.toBeNull();
}

async function noteCount() {
  return page.locator(".pianoroll-note:not(.note-preview):not(.note-ghost)").count();
}

async function firstNote() {
  const note = page.locator(".pianoroll-note:not(.note-preview):not(.note-ghost)").first();
  await note.scrollIntoViewIfNeeded();
  return note;
}

async function clickNote(locator, options = {}) {
  await locator.scrollIntoViewIfNeeded();
  const box = await locator.boundingBox();
  if (!box) throw new Error("Cannot click hidden Piano Roll note");
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  const hit = await page.evaluate(({ x, y }) => {
    const el = document.elementFromPoint(x, y);
    return { tag: el?.tagName, className: el?.className ?? "", text: el?.textContent ?? "" };
  }, { x, y });
  if (!String(hit.className).includes("pianoroll-note")) {
    throw new Error(`Piano Roll note click hit ${hit.tag}.${hit.className} text=${JSON.stringify(hit.text)}`);
  }
  for (const modifier of options.modifiers ?? []) await page.keyboard.down(modifier);
  await page.mouse.click(x, y, { button: options.button ?? "left" });
  for (const modifier of [...(options.modifiers ?? [])].reverse()) await page.keyboard.up(modifier);
}

async function drag(locator, dx, dy) {
  const box = await locator.boundingBox();
  if (!box) throw new Error(`Cannot drag hidden locator: ${locator}`);
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x + dx, y + dy, { steps: 8 });
  await page.mouse.up();
}

async function checkFirstRun(fresh) {
  const dialog = fresh.getByRole("dialog");
  await fresh.goto(baseUrl);
  await dialog.getByRole("radio", { name: "English" }).click();
  await dialog.getByRole("button", { name: "Continue" }).click();

  const skip = dialog.getByRole("button", { name: "Skip setup" });
  await expect(skip).toBeFocused();
  const jump = dialog.getByRole("combobox", { name: "Jump to a page" });
  const next = dialog.getByRole("button", { name: "Continue" });
  await expect(jump).toHaveValue("welcome");
  await fresh.keyboard.press("Shift+Tab");
  await expect(next).toBeFocused();
  await fresh.keyboard.press("Enter");
  await expect(jump).toHaveValue("preset");

  const discoveryCalls = async () => (await invokeCommands(fresh)).filter((cmd) => [
    "local_content_scan", "local_content_summary", "scan_plugins", "plugin_catalog",
    "plugin_index_status", "plugin_index_refresh", "soundfonts_list", "sound_packs_list", "network_diagnose",
  ].includes(cmd));
  await jump.selectOption("scan");
  const startScan = dialog.getByRole("button", { name: "Scan this computer" });
  await expect(startScan).toBeVisible();
  expect(await discoveryCalls()).toEqual([]);
  await startScan.click();
  await expect(dialog.getByRole("button", { name: "Scan again" })).toBeVisible();
  await expect.poll(() => lastInvoke(fresh, "local_content_scan")).toMatchObject({ args: { rescan: false } });
  const scan = dialog.locator(".onboarding-scan");
  for (const kind of ["plugins", "instruments", "samples"]) {
    const total = scan.locator(`[data-kind="${kind}"] .onboarding-local-count`);
    await expect(total).toBeVisible();
    await expect(total).toHaveText("0");
  }
  await expect(scan.getByRole("alert")).toHaveCount(0);
  await next.click();
  await expect(jump).toHaveValue("picks");
  const load = dialog.getByRole("button", { name: "Load catalog" });
  await expect(load).toBeVisible();
  expect(await discoveryCalls()).toEqual(["local_content_scan"]);
  await load.click();
  const retry = dialog.getByRole("button", { name: "Try again" });
  await expect(retry).toBeEnabled();
  await expect(dialog.getByRole("alert")).toBeVisible();
  expect(await discoveryCalls()).toContain("plugin_catalog");
  expect(await lastInvoke(fresh, "plugin_index_refresh")).toMatchObject({ args: { force: false } });

  await retry.press("Enter");
  await expect.poll(async () => (await lastInvoke(fresh, "plugin_index_refresh"))?.args.force).toBe(true);
  await expect(retry).toBeEnabled();
  await expect(dialog.getByRole("alert")).toBeVisible();
  await expect(retry).toBeFocused();
  expect((await discoveryCalls()).filter((cmd) => cmd !== "plugin_index_status")).toEqual([
    "local_content_scan", "plugin_catalog", "plugin_index_refresh", "plugin_index_refresh",
  ]);
  await skip.click();
  const workspace = fresh.getByRole("region", { name: "Workspace", exact: true });
  await expect(dialog).toHaveCount(0);
  await expect(workspace).toBeVisible();
  await expect(fresh.locator(".workspace-error, .status-error")).toHaveCount(0);
  await assertNoUnexpectedInvokes(fresh);

  // Completion prevents an automatic reopen. Help resumes the bookmarked page
  // without repeating the scan or catalog request.
  await fresh.reload();
  await expect(workspace).toBeVisible();
  await expect(fresh.locator(".onboarding-splash")).toHaveCount(0);
  await expect(dialog).toHaveCount(0);
  await fresh.getByRole("button", { name: "Preferences", exact: true }).click();
  await dialog.getByRole("button", { name: "Help & About" }).click();
  await dialog.getByRole("button", { name: "Getting started" }).click();
  await expect(jump).toHaveValue("picks");
  await expect(load).toBeVisible();
  expect(await discoveryCalls()).toEqual([]);
  await skip.click();
  await expect(dialog).toHaveCount(0);
  await expect(workspace).toBeVisible();
  await expect(fresh.locator(".workspace-error, .status-error")).toHaveCount(0);
  await assertNoUnexpectedInvokes(fresh);
}

async function checkNarrowWorkspace(fresh, projectName) {
  await fresh.goto(baseUrl);
  await expect(fresh.locator(".clip-block")).toHaveCount(2);
  await expect(fresh.locator(".timeline-marker-status, .status-error")).toHaveCount(0);
  expect(await lastInvoke(fresh, "set_loop_region")).toMatchObject({
    args: { startBeats: null, endBeats: null, enabled: false },
  });
  await fresh.setViewportSize({ width: 855, height: 585 });
  const assistant = fresh.getByRole("button", { name: "AI Assistant" });
  await assistant.click();
  const composer = fresh.locator(".ai-input");
  await composer.fill("Keep");
  await fresh.keyboard.press("Space");
  await expect(composer).toHaveValue("Keep ");
  await fresh.keyboard.type("this draft");
  await expect(fresh.getByRole("button", { name: /^No provider configured/ })).toBeVisible();
  await expect(fresh.getByRole("button", { name: "Send", exact: true })).toBeDisabled();
  expect(await invokeCommands(fresh)).toContain("load_ai_config");
  const state = fresh.locator(".status-state");
  await expect(state).toHaveText("STOP");
  expect(await invokeCommands(fresh)).not.toContain("transport_play");

  await fresh.locator(".timeline-ruler").click({ position: { x: 140, y: 10 } });
  await expect(composer).not.toBeFocused();
  await expect.poll(async () => (await lastInvoke(fresh, "transport_seek"))?.args.beat).toBeGreaterThan(0);
  await fresh.keyboard.press("Space");
  await expect(state).toHaveText("PLAY");
  await fresh.keyboard.press("Space");
  await expect(state).toHaveText("PAUSED");
  expect(await invokeCommands(fresh)).toEqual(expect.arrayContaining(["transport_play", "transport_pause"]));

  const title = fresh.locator(".status-project");
  const time = fresh.locator(".status-transport-time");
  await expect(title).toHaveText(projectName);
  await expect(title).toHaveCSS("text-overflow", "ellipsis");
  expect(await title.evaluate((el) => el.scrollWidth > el.clientWidth)).toBe(true);
  await expect(time).toHaveText(/\/ 1:36\.0$/);
  for (const item of [state, title, time]) await expect(item).toBeInViewport({ ratio: 1 });
  for (const item of [state, time]) {
    expect(await item.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  }
  const left = await state.boundingBox();
  const middle = await title.boundingBox();
  const right = await time.boundingBox();
  expect(left.x + left.width).toBeLessThanOrEqual(middle.x);
  expect(middle.x + middle.width).toBeLessThanOrEqual(right.x);

  await fresh.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(composer).toBeHidden();
  await assistant.click();
  await expect(composer).toHaveValue("Keep this draft");
  await assertNoUnexpectedInvokes(fresh);
}

try {
  const fresh = await openProfile("first-run");
  await screenshotOnFailure("first-run", () => checkFirstRun(fresh), fresh);
  await fresh.close();

  const snapshot = createSmokeSnapshot();
  snapshot.project.name = "Nocturne — " + "Extended variation ".repeat(12) + "Finale";
  const narrow = await openProfile("returning", snapshot);
  await screenshotOnFailure("narrow-workspace", () => checkNarrowWorkspace(narrow, snapshot.project.name), narrow);
  await narrow.close();

  await page.goto(baseUrl, { waitUntil: "domcontentloaded" });
  await expect(page.locator(".daw-root")).toBeVisible();
  await expect(page.locator(".clip-block")).toHaveCount(2);
  await expect(page.locator(".clip-block .clip-accent-flag").first()).toBeVisible();
  await expect(page.locator(".clip-block .clip-thumbnail").first()).toBeVisible();
  await expect(page.locator(".phrase-note-block", { hasText: "chord_pad" })).toBeVisible();
  await expect(page.locator(".phrase-note-block", { hasText: "chord_pad" }).locator(".clip-note-thumb").first()).toBeVisible();

  await screenshotOnFailure("themes", async () => {
    await page.getByRole("button", { name: "Preferences", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Preferences" });
    await dialog.getByRole("button", { name: "Keymap" }).click();
    await expect(dialog.getByRole("table", { name: "Keyboard shortcuts" })).toBeVisible();
    await expect(dialog.getByRole("button", { name: "Set a shortcut for Save", exact: true })).toHaveText("Cmd/Ctrl+S");
    await dialog.getByRole("button", { name: "Display" }).click();

    // The family select scopes the variant select and the preview grid.
    await expect(page.locator(".theme-preview-card")).toHaveCount(2);
    await expect(page.getByRole("button", { name: "Dark", exact: true }).locator(".theme-preview-mini")).toBeVisible();
    await page.selectOption(".theme-family-select", "classic");
    await expect(page.locator(".theme-preview-card")).toHaveCount(9);
    await expect(page.getByRole("button", { name: "Prism", exact: true }).locator(".theme-preview-mini")).toBeVisible();
    await page.waitForFunction(() => document.documentElement.dataset.theme === "midnight");

    // The variant select applies within the selected family.
    await page.selectOption(".theme-variant-select", "signal");
    await page.waitForFunction(() => document.documentElement.dataset.theme === "signal");
    await page.selectOption(".theme-variant-select", "vector");
    await page.waitForFunction(() => document.documentElement.dataset.theme === "vector");

    // Switching family falls back to that family's first variant.
    await page.selectOption(".theme-family-select", "catppuccin");
    await page.waitForFunction(() => document.documentElement.dataset.theme === "catppuccin-latte");
    await page.selectOption(".theme-variant-select", "mocha");
    await page.waitForFunction(() => document.documentElement.dataset.theme === "catppuccin-mocha");

    await page.selectOption(".theme-family-select", "default");
    await page.waitForFunction(() => document.documentElement.dataset.theme === "ivory");
    await dialog.getByRole("button", { name: "Close" }).click();
    await expect(dialog).toBeHidden();
  });

  await screenshotOnFailure("locales", async () => {
    await page.getByRole("button", { name: "Preferences", exact: true }).click();
    await page.selectOption(".locale-select", "zh-Hans");
    await page.waitForFunction(() => document.documentElement.lang === "zh-Hans");
    await expect(page.getByRole("dialog", { name: "偏好设置" })).toBeVisible();
    await expect(page.locator(".preferences-modal .theme-select-label", { hasText: "语言" })).toBeVisible();
    await page.selectOption(".locale-select", "en");
    await page.waitForFunction(() => document.documentElement.lang === "en");
    await page.keyboard.press("Escape");
    await expect(page.locator(".preferences-modal")).toBeHidden();
  });

  await screenshotOnFailure("transport-and-tempo", async () => {
    await page.getByRole("button", { name: "Play/Pause (Space)", exact: true }).click();
    await expectInvoke("transport_play");
    await expect(page.locator(".transport-btn.play")).toHaveClass(/active/);

    await page.getByRole("button", { name: "Stop (reset to beginning)", exact: true }).click();
    await expectInvoke("transport_stop");

    await page.locator(".tempo-input").fill("132");
    await page.locator(".tempo-input").press("Enter");
    await page.locator(".status-project").click();
    await expectInvoke("set_tempo");
    await expect(page.locator(".tempo-input")).toHaveValue("132");
  });

  await screenshotOnFailure("track-controls", async () => {
    await page.locator(".track-preview-btn").first().click();
    await expectInvoke("preview_track");
    await page.getByRole("button", { name: "Mute", exact: true }).first().click();
    await expectInvoke("set_track_mute");
    await expect(page.getByRole("button", { name: "Unmute", exact: true }).first()).toBeVisible();
    await page.getByRole("button", { name: "Solo", exact: true }).first().click();
    await expectInvoke("set_track_solo");
    await expect(page.getByRole("button", { name: "Unsolo", exact: true }).first()).toBeVisible();
    // The preview leaves the transport on its own pass; stop it so the next
    // step starts from a stopped arrangement.
    await page.getByRole("button", { name: "Stop (reset to beginning)", exact: true }).click();
    await expectInvoke("transport_stop");
  });

  await screenshotOnFailure("vertical-header-lane-sync", async () => {
    const lanes = page.locator(".timeline-lanes");
    const headers = page.locator(".track-headers");
    const previousStyle = await lanes.getAttribute("style");
    try {
      // flex-basis (not height) drives the scroller height in the flex column.
      await lanes.evaluate((el) => { el.style.flex = "0 0 90px"; el.style.minHeight = "0"; });
      await lanes.hover();
      await page.mouse.wheel(0, 35);
      await expect.poll(() => lanes.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
      const aligned = async () => {
        const a = await page.locator(".track-header").first().boundingBox();
        const b = await page.locator(".track-lane").first().boundingBox();
        return a && b ? Math.abs(a.y - b.y) : 999;
      };
      await expect.poll(aligned).toBeLessThan(1);
      // Headers share the scroller, so they stay aligned at the bottom too.
      await lanes.evaluate((el) => { el.scrollTop = 10000; });
      await expect.poll(aligned).toBeLessThan(1);
      await lanes.evaluate((el) => { el.scrollTop = 0; });
      await expect.poll(() => lanes.evaluate((el) => el.scrollTop)).toBe(0);
      expect(await headers.evaluate((el) => el.scrollTop)).toBe(0);
    } finally {
      await lanes.evaluate((el, style) => { el.scrollTop = 0; if (style === null) el.removeAttribute("style"); else el.setAttribute("style", style); }, previousStyle);
    }
  });

  await screenshotOnFailure("follow-and-manual-scroll", async () => {
    const lanes = page.locator(".timeline-lanes");
    const advance = async (beat) => {
      await page.evaluate((beat) => window.__TAURI_INTERNALS__.invoke("transport_seek", { beat }), beat);
      await expect.poll(async () => {
        const left = await page.locator(".playback-cursor").evaluate((el) => parseFloat(el.style.left));
        return Math.round(left / 24);
      }).toBe(beat);
    };
    await page.getByRole("button", { name: "Play/Pause (Space)", exact: true }).click();
    await advance(65);
    await expect.poll(() => lanes.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);
    await lanes.hover();
    await page.mouse.wheel(-1200, 0);
    await expect.poll(() => lanes.evaluate((el) => el.scrollLeft)).toBe(0);
    await advance(70);
    expect(await lanes.evaluate((el) => el.scrollLeft)).toBe(0);
    await page.getByRole("button", { name: "Play/Pause (Space)", exact: true }).click(); // pause
    await page.keyboard.press("Space"); // fresh Play reattaches
    await expect.poll(() => lanes.evaluate((el) => el.scrollLeft)).toBeGreaterThan(0);
    // A scrollbar change (no wheel event) must detach too.
    await lanes.evaluate((el) => new Promise((resolve) => {
      el.addEventListener("scroll", () => resolve(), { once: true });
      el.scrollLeft = 0;
    }));
    await advance(72);
    expect(await lanes.evaluate((el) => el.scrollLeft)).toBe(0);
    await page.getByRole("button", { name: "Stop (reset to beginning)", exact: true }).click();
  });

  await screenshotOnFailure("sidebar", async () => {
    await page.getByRole("button", { name: "DSL Editor (D)", exact: true }).click();
    await expect(page.locator(".right-sidebar")).toBeVisible();
    const before = await page.locator(".right-sidebar").boundingBox();
    await drag(page.locator(".sidebar-resize-handle"), -80, 0);
    const after = await page.locator(".right-sidebar").boundingBox();
    if (!before || !after || after.width <= before.width) throw new Error("Sidebar resize drag did not increase width");
    await page.locator('.sidebar-tab[aria-label="Plugins"]').click();
    await expect(page.locator(".sidebar-tab.active")).toHaveAttribute("aria-label", "Plugins");
    await page.locator('.sidebar-tab[aria-label="Store"]').click();
    await expect(page.locator(".sidebar-tab.active")).toHaveAttribute("aria-label", "Store");
    await page.locator('.sidebar-tab[aria-label="AI"]').click();
    await expect(page.locator(".sidebar-tab.active")).toHaveAttribute("aria-label", "AI");
  });

  await screenshotOnFailure("bottom-panels", async () => {
    await page.keyboard.press("KeyC");
    await expect(page.locator(".bottom-tab.active")).toContainText("Clips");
    await page.keyboard.press("KeyR");
    await expect(page.locator(".bottom-tab.active")).toContainText("Piano Roll");
    await page.keyboard.press("KeyP");
    await expect(page.locator(".bottom-tab.active")).toContainText("Presets");
    await page.keyboard.press("KeyM");
    await expect(page.locator(".bottom-tab.active")).toContainText("Mixer");

    const topBefore = await page.locator(".split-top").boundingBox();
    await drag(page.locator(".split-divider"), 0, -90);
    const topAfter = await page.locator(".split-top").boundingBox();
    if (!topBefore || !topAfter || topAfter.height >= topBefore.height) throw new Error("Split divider drag did not resize top panel");

    await page.keyboard.press("Escape");
    await expect(page.locator(".split-bottom")).toBeHidden();
  });

  await screenshotOnFailure("timeline-clicks-drags", async () => {
    await page.locator(".clip-block").first().dblclick();
    await expect(page.locator(".bottom-tab.active")).toContainText("Piano Roll");

    await expect(page.locator(".pianoroll-toolbar")).toContainText("piano_hook");

    await page.getByRole("button", { name: "Select tool", exact: true }).click();
    await expect(page.getByRole("button", { name: "Select tool", exact: true })).toHaveClass(/active/);
    await expect.poll(noteCount).toBeGreaterThanOrEqual(3);
    const initialNoteCount = await noteCount();

    await clickNote(await firstNote());
    await expect(page.locator(".pianoroll-note.note-selected")).toHaveCount(1);
    const secondNote = page.locator(".pianoroll-note:not(.note-preview):not(.note-ghost)").nth(1);
    await clickNote(secondNote, { modifiers: ["Shift"] });
    await expect(page.locator(".pianoroll-note.note-selected")).toHaveCount(2);

    await page.locator("[data-pianoroll-grid]").focus();
    await page.keyboard.press("Control+d");
    await expectInvoke("duplicate_notes");
    await expect.poll(noteCount).toBe(initialNoteCount + 2);

    await page.keyboard.press("ArrowRight");
    await expectInvoke("move_notes");
    expect((await lastInvoke(page, "move_notes")).args.moves).toHaveLength(2);

    await drag(await firstNote(), 48, 0);
    await expectInvoke("move_pattern_note");
    expect((await lastInvoke(page, "move_pattern_note")).args.newStartBeat).toBeGreaterThan(0);

    // Only G4 has no overlapping duplicate after the move.
    const contextNote = page.locator(".pianoroll-note", { hasText: "G4" });
    await contextNote.scrollIntoViewIfNeeded();
    await drag(contextNote.locator(".note-resize-handle"), 120, 0);
    await expectInvoke("set_pattern_note_duration");

    await contextNote.click({ button: "right" });
    await page.getByRole("menuitem", { name: "Velocity" }).click();
    await page.getByRole("menuitemradio", { name: "127 (FFF)" }).click();
    await expect.poll(async () => (await lastInvoke(page, "set_pattern_note_velocity"))?.args.velocity).toBe(127);
    await contextNote.click({ button: "right" });
    await page.locator(".context-menu-item", { hasText: "Mute note" }).click();
    await expectInvoke("set_pattern_note_muted");
    await contextNote.click({ button: "right" });
    await page.locator(".context-menu-item", { hasText: "Grace note" }).click();
    await expectInvoke("set_pattern_note_grace");

    await page.locator("[data-pianoroll-grid]").focus();
    await page.keyboard.press("Control+a");
    await expect(page.locator(".pianoroll-note.note-selected")).toHaveCount(await noteCount());
    await page.keyboard.press("Delete");
    await expectInvoke("remove_notes");
    await expect.poll(noteCount).toBe(0);

    await page.getByRole("button", { name: "Draw tool", exact: true }).click();
    const grid = page.locator(".pianoroll-grid-column");
    await grid.click({ position: { x: 80, y: 420 } });
    await expectInvoke("add_pattern_note");
    await expect.poll(noteCount).toBe(1);

    await (await firstNote()).click({ button: "right" });
    await page.locator(".context-menu-item", { hasText: "Delete note" }).click();
    await expectInvoke("remove_pattern_note");
    await expect.poll(noteCount).toBe(0);

    await drag(page.locator(".clip-block").first(), 72, 0);
    await expectInvoke("move_clip");
    const moveClip = await lastInvoke(page, "move_clip");
    if (!moveClip?.args || moveClip.args.startBar < 1) throw new Error("move_clip args were not recorded correctly");

    await page.keyboard.press("Escape");
    await page.locator(".timeline-ruler").click({ position: { x: 360, y: 12 } });
    await expect.poll(async () => (await lastInvoke(page, "transport_seek"))?.args.beat).toBe(15);

    const lane = page.locator(".track-lane").first();
    await lane.click({ button: "right", position: { x: 720, y: 36 } });
    await expect(page.locator(".context-menu-item", { hasText: "Create pattern here" })).toBeVisible();
    await page.locator(".context-menu-item", { hasText: "Create pattern here" }).click();
    await expectInvoke("add_pattern");
    await expectInvoke("add_clip");
    await expect(page.locator(".bottom-tab.active")).toContainText("Inspector");
    await expect(page.locator(".clip-inspector h2")).toHaveText((await lastInvoke(page, "add_clip")).args.patternName);
  });

  await screenshotOnFailure("add-track", async () => {
    const oldCount = await page.locator(".track-header").count();
    await page.getByRole("button", { name: "+ Add Track", exact: true }).click();
    await expectInvoke("add_track");
    await expect.poll(() => page.locator(".track-header").count()).toBe(oldCount + 1);
  });

  await screenshotOnFailure("pattern-panel-properties", async () => {
    await page.keyboard.press("KeyC");
    await expect(page.locator(".bottom-tab.active")).toContainText("Clips");

    await page.locator(".pattern-panel-header input[placeholder='Filter patterns...']").fill("drum");
    await expect(page.locator(".pattern-item")).toHaveCount(1);
    await expect(page.locator(".pattern-item")).toContainText("drum_room");
    await page.locator(".pattern-panel-header input[placeholder='Filter patterns...']").fill("");

    await page.locator(".pattern-item").first().click();
    await expect(page.locator(".pattern-item.selected")).toHaveCount(1);
    await page.locator('.pattern-properties span:text-is("Transpose") + input').fill("7");
    await expect.poll(async () => (await lastInvoke(page, "set_pattern_transpose"))?.args.transpose).toBe(7);
    const swing = page.getByRole("spinbutton", { name: "Swing" });
    await swing.fill("35");
    await swing.press("Tab");
    await expect.poll(async () => (await lastInvoke(page, "set_pattern_swing"))?.args.swing).toBe(35);
    await page.locator('.pattern-properties [data-pattern-color="#54a0ff"]').click();
    await expectInvoke("set_pattern_color");

    await page.getByRole("button", { name: "New pattern", exact: true }).click();
    await page.locator(".pattern-panel-header input[placeholder='name']").fill("browser_smoke_pattern");
    await page.locator(".pattern-panel-header select").selectOption("bass");
    await page.locator(".pattern-panel-header button", { hasText: "Create" }).click();
    await expect.poll(async () => (await lastInvoke(page, "add_pattern"))?.args.name).toBe("browser_smoke_pattern");
  });

  await screenshotOnFailure("preset-editor", async () => {
    await page.keyboard.press("KeyP");
    await expect(page.locator(".bottom-tab.active")).toContainText("Presets");
    const piano = page.locator(".preset-list-item", { hasText: "Graphite Piano" });
    await piano.click();
    await expect(page.locator(".preset-list-item.selected")).toContainText("Graphite Piano");
    await piano.locator(".preset-preview-btn").click();
    await expectInvoke("preview_preset");
    await expectInvoke("resume_audition");
    const trackCountBeforePreset = await page.locator(".track-header").count();
    await piano.locator(".preset-add-track-btn").click();
    await expect.poll(() => lastInvoke(page, "add_track")).toMatchObject({
      args: { preset: "Graphite Piano", instrumentCategory: "piano", instrumentName: "acoustic_grand" },
    });
    await expect.poll(() => page.locator(".track-header").count()).toBe(trackCountBeforePreset + 1);
    await expect(page.locator(".track-header .track-instrument").last()).toHaveText("Graphite Piano");
  });

  await screenshotOnFailure("mixer-and-effects", async () => {
    await page.keyboard.press("KeyM");
    await expect(page.locator(".bottom-tab.active")).toContainText("Mixer");
    // Preset/track additions above leave another track selected; inspect Piano Lead explicitly.
    await page.getByRole("button", { name: "Channel", exact: true }).click();
    await page.getByRole("option", { name: "Piano Lead", exact: true }).click();
    await expect(page.locator(".node-mixer")).toContainText("Piano Lead");

    await drag(page.locator(".mixer-fader-container").first(), 0, -32);
    await expectInvoke("update_track_mix");

    await page.locator(".bus-graph-node", { hasText: "Master" }).click();
    await expect(page.locator(".node-mixer")).toContainText("Master");
    await page.locator(".bus-graph-node", { hasText: "Piano Lead" }).click();
    await expect(page.locator(".node-mixer")).toContainText("Piano Lead");

    await page.locator(".effects-rack-add-btn").first().click();
    // Built-in devices now open the shared device picker.
    await page.getByRole("option", { name: /^Reverb/ }).first().click();
    await expectInvoke("add_effect");
    const reverbSlot = page.locator(".effect-slot", { hasText: "Reverb" }).first();
    await expect(reverbSlot).toBeVisible();
    const mixKnob = page.getByRole("slider", { name: "Reverb Mix", exact: true });
    // Adding expands the new slot; click collapses, a second click re-expands.
    await expect(reverbSlot).toHaveClass(/expanded/);
    await reverbSlot.click();
    await expect(mixKnob).toHaveCount(0);
    await reverbSlot.click();
    await expect(mixKnob).toBeVisible();
    const maximum = await mixKnob.getAttribute("aria-valuemax");
    expect(maximum).not.toBeNull();
    await expect(mixKnob).not.toHaveAttribute("aria-valuenow", maximum);
    const before = (await invokeCommands(page)).length;
    await mixKnob.focus();
    await page.keyboard.press("End");
    const gesture = () => page.evaluate((start) => window.__OCP_INVOKES__.slice(start).filter(({ cmd }) =>
      ["begin_parameter_gesture", "set_effect_param_owned", "end_owned_undo_gesture"].includes(cmd)), before);
    await expect.poll(gesture).toHaveLength(3);
    const [begin, write, end] = await gesture();
    expect(begin).toMatchObject({
      cmd: "begin_parameter_gesture", args: { scope: "preset" }, result: expect.stringMatching(/\S/),
    });
    expect(write).toMatchObject({
      cmd: "set_effect_param_owned",
      args: { target: "track:0", effectIndex: 0, paramName: "mix", paramValue: `${maximum}%`, token: begin.result },
      written: { Percentage: Number(maximum) },
    });
    expect(end).toMatchObject({ cmd: "end_owned_undo_gesture", args: { token: begin.result }, result: true });
    await expect(mixKnob).toHaveAttribute("aria-valuenow", maximum);
    await page.locator(".effect-slot-remove").first().click();
    await expectInvoke("remove_effect");
    await expect(reverbSlot).toHaveCount(0);
  });

  await screenshotOnFailure("plugins-and-dsl", async () => {
    await page.getByRole("button", { name: "DSL Editor (D)", exact: true }).click();
    await page.locator('.sidebar-tab[aria-label="Plugins"]').click();
    await expect(page.locator(".plugin-item", { hasText: "Demo Synth" })).toBeVisible();
    await page.locator(".plugin-search-input").fill("synth");
    await expect(page.locator(".plugin-item")).toHaveCount(1);
    const trackCountBeforePlugin = await page.locator(".track-header").count();
    await page.locator(".plugin-item", { hasText: "Demo Synth" }).dblclick();
    await expectInvoke("add_instrument_track");
    await expect.poll(() => page.locator(".track-header").count()).toBe(trackCountBeforePlugin + 1);
    await expect(page.locator(".track-header .track-instrument").last()).toHaveText("Demo Synth");
    await page.locator(".plugin-search-input").fill("");

    await page.locator('.sidebar-tab[aria-label="DSL"]').click();
    const editor = page.locator(".dsl-textarea");
    await editor.click();
    await editor.press("Control+End");
    await editor.press("Tab");
    await expect(editor).toHaveValue(/  $/);
    await editor.press(process.platform === "darwin" ? "Meta+Enter" : "Control+Enter");
    await expectInvoke("update_dsl");
    await expect(page.locator(".dsl-apply")).toBeDisabled();
  });

  await assertNoUnexpectedInvokes(page);
  await expect(page.locator(".status-error, .dsl-editor-error")).toHaveCount(0);
  expect(pageErrors).toEqual([]);
  await page.screenshot({ path: path.join(outDir, "success.png"), fullPage: true });
  console.info(`UI interaction smoke passed in ${engine}. Artifacts: ${outDir}`);
} finally {
  await browser.close();
}
