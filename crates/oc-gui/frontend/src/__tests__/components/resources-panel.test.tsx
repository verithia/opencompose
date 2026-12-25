import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { closeContextMenu, ContextMenuLayer } from "../../components/ContextMenu";
import { OpenedClips } from "../../components/OpenedClips";
import { ParameterKnob } from "../../components/ParameterKnob";
import { ResourcesDock, ResourcesToggle } from "../../components/ResourcesPanel";
import { Toolbar } from "../../components/Toolbar";
import { TooltipLayer } from "../../components/Tooltip";
import { CLIP_CONTROLS } from "../../data/clipControls.gen";
import { localSampleAdd } from "../../stores/api";
import {
  closeNewClip, closeProviderSearch, importResourceSample, newClipRequest, openNewClip, placeResource,
  providerSearchRequest, recentResourceSamples,
  rememberSampleUse, resourceDrag,
} from "../../stores/clipResources";
import { gridDivision } from "../../stores/grid";
import { i18n } from "../../stores/i18n";
import { dispatchKeydown, resetBinding, setBinding } from "../../stores/keymap";
import { parseBinding } from "../../stores/commands";
import { notifySampleCredentialsChanged } from "../../stores/sampleCredentials";
import { panelStore } from "../../stores/panels";
import { preferencesUi } from "../../stores/preferencesUi";
import { store } from "../../stores/project";
import { recordStore } from "../../stores/record";
import type { AuthoredPresetRaw } from "../../utils/authoredAdapters";
import { projectClock } from "../../utils/projectClock";
import { expectInvoked, invokeMock, makeSnapshot, TRANSPORT_STOPPED } from "../setup";

const dawn = { id: 3, name: "Dawn", authored_length: { num: 4, den: 1 },
  content: { Instrument: { instruments: [] } } };
const wind = { ...dawn, id: 4, name: "Wind" };
const position = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const placed = (id: number, clip: Pick<typeof dawn, "id" | "name">, bar = 1) => ({ id,
  pass: { start: position(bar), end: position(bar + 1) }, content: { Shared: { id: clip.id, name: clip.name } } });
const row = (placements = [placed(10, dawn), placed(11, wind, 2)]) => ({ id: 9, name: "Keys", placements });
function snapshot(revision: number, tracks: ReturnType<typeof row>[],
  clips: { id: number; name: string; content: object }[] = [dawn, wind],
  buses: { name: string; mix: { gain: { Db: number } } }[] = [], presets: AuthoredPresetRaw[] = []) {
  const project = { tracks, clips, buses, presets };
  return { ...makeSnapshot(), revision, document_start: 1, save_epoch: 1, content_epoch: revision,
    authored: { project, playback_gap: null } };
}

function placementReply(track: ReturnType<typeof row>, added: (typeof dawn)[] = []) {
  const { document_start, revision, content_epoch, save_epoch } = store.clockTarget();
  const count = store.authoredClipDefinitions().size;
  const next = snapshot(2, [track], added);
  const empty = { length: 0, changed: [] };
  return {
    ...next,
    dsl_source: "\n// placed",
    project: { ...next.project, presets: [] },
    edit_patch: {
      base: { document_start, revision, content_epoch, save_epoch },
      prefix: store.dslSource().length, suffix: 0, audio: empty, audio_clips: [],
      authored: {
        tracks: { length: 1, changed: [0] },
        definitions: { length: count + added.length, changed: added.map((_, i) => count + i) },
        presets: empty, buses: { length: store.authored()?.project.buses.length ?? 0, changed: [] },
      },
      score: { tracks: empty, definitions: empty, presets: { length: 1, changed: [] }, buses: empty },
    },
  };
}

let opened = snapshot(1, []);
const localSample = {
  name: "Kick.wav", path: "/library/Kick.wav", relative: "Drums/Kick.wav", format: "WAV", duration_seconds: null as number | null,
};
let catalogue = { folders: 1, items: [localSample] };
const provider = (id: string, label: string, state: { available: boolean; requires_key: boolean; search: boolean }) =>
  ({ id, label, license: "CC0", kinds: [], download: true, default_search: true, reason: null, ...state });
let providers = [provider("library", "Open Library", { available: true, requires_key: false, search: true })];
beforeEach(async () => {
  i18n.setLocale("en");
  store.adoptTransport(TRANSPORT_STOPPED());
  opened = snapshot(1, [row()]);
  catalogue = { folders: 1, items: [localSample] };
  providers = [provider("library", "Open Library", { available: true, requires_key: false, search: true })];
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "get_project" || cmd === "clip_project") return opened;
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
    if (cmd === "list_recoveries") return [];
    if (cmd === "clip_instrument_sources") return { plugins: [], programs: [], inventory_stamp: null };
    if (cmd === "local_sample_search") return catalogue;
    if (cmd === "sample_market_providers") return providers;
    if (cmd === "local_sample_add") return { ticket: "sample-1" };
    if (cmd === "sample_add_finish") return { status: "ok", snapshot: placementReply(row([placed(12, dawn)])), track: "Keys", placement_id: 12 };
    if (cmd === "clip_create") {
      const request = (args as { request: { source: { kind: string } } }).request;
      const clip = request.source.kind === "reuse" ? dawn : { ...dawn, id: 7, name: "New pattern" };
      const added = request.source.kind === "reuse" ? [] : [clip];
      return { snapshot: placementReply(row([placed(12, clip)]), added), track_id: 9, placement_id: 12 };
    }
    throw new Error(`Unexpected command ${cmd}`);
  });
  await store.initProject();
});

afterEach(() => {
  closeContextMenu();
  cleanup();
  closeNewClip();
  closeProviderSearch();
  if (preferencesUi.open()) preferencesUi.close();
  if (panelStore.resourcesOpen()) panelStore.toggleResources();
  panelStore.closeBottom();
});

it("opens with R outside fields, lists top-level clips and searches in recent order", () => {
  store.selectPlacement(11);
  render(() => <><ResourcesToggle /><ResourcesDock /><div contenteditable="true" tabIndex={0}>Editable text</div></>);
  window.addEventListener("keydown", dispatchKeydown);
  try {
    fireEvent.keyDown(document.body, { key: "r" });
    const panel = within(screen.getByRole("complementary", { name: "Resources" }));
    expect(panel.getAllByRole("button").filter(button => button.draggable).map(button => button.textContent)).toEqual([
      "WindInstrument", "DawnInstrument",
    ]);
    const search = panel.getByRole("searchbox");
    search.focus();
    fireEvent.keyDown(search, { key: "r" });
    expect(panelStore.resourcesOpen()).toBe(true);
    const editable = screen.getByText("Editable text");
    editable.focus();
    fireEvent.keyDown(editable, { key: "r" });
    expect(panelStore.resourcesOpen()).toBe(true);
    fireEvent.input(search, { target: { value: "dawn" } });
    expect(panel.queryByRole("button", { name: /Wind/ })).toBeNull();
    const payload = { setData: vi.fn(), effectAllowed: "none" };
    const match = panel.getByRole("button", { name: /Dawn/ });
    fireEvent.dragStart(match, { dataTransfer: payload });
    expect(resourceDrag()).toEqual({ kind: "clip", clipId: 3, label: "Dawn", duration: 4 });
    fireEvent.dragEnd(match);
    expect(resourceDrag()).toBeUndefined();
  } finally { window.removeEventListener("keydown", dispatchKeydown); }
});

it("keeps the originating track's color on a shared definition and honors authored colors", async () => {
  const first = { ...row(), color: "#407380" };
  const second = { ...row([placed(12, dawn)]), id: 10, color: "#e08050" };
  const sample = { id: 6, name: "Kick", color: "#30a481", content: { Sample: { sample: "Hit.wav" } } };
  const fixed = { ...wind, color: "#9372cd" };
  opened = snapshot(1, [first, second], [dawn, fixed, sample]);
  await store.initProject();
  const reveal = vi.fn();
  render(() => <><ResourcesToggle /><ResourcesDock />
    <OpenedClips clock={projectClock(store.project.properties)} reveal={reveal} />
  </>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const ink = (name: RegExp) => panel.getByRole("button", { name }).style.getPropertyValue("--resource-ink");
  expect(ink(/^Dawn,/)).toBe(first.color);
  expect(ink(/^Wind,/)).toBe(fixed.color);
  expect(ink(/^Kick,/)).toBe(sample.color);
  store.selectPlacement(12);
  expect(ink(/^Dawn,/)).toBe(second.color);
  fireEvent.dblClick(panel.getByRole("button", { name: /^Dawn,/ }));
  expect(store.selectedPlacementId()).toBeNull();
  expect(ink(/^Dawn,/)).toBe(second.color);
  const tabs = within(screen.getByRole("region", { name: "Opened clips" }));
  const definition = tabs.getByRole("button", { name: "Dawn" });
  expect((definition.closest(".ce-open-row") as HTMLElement).style.getPropertyValue("--ce-ink")).toBe(second.color);
  fireEvent.click(definition);
  expect(reveal).not.toHaveBeenCalled();
  fireEvent.click(panel.getByRole("button", { name: "Samples" }));
  expect(ink(/^Kick,/)).toBe(sample.color);
  expect((await panel.findByRole("button", { name: /^Kick\.wav,/ })).style.getPropertyValue("--resource-ink")).toBe("");
});

it("distinguishes clip kinds, local samples, and providers while keeping their details searchable", async () => {
  const lead = { ...dawn, content: { Instrument: { instruments: [{ id: 1, name: "Lead", preset: "Warm Piano", events: [] }] } } };
  opened = snapshot(1, [row()], [lead,
    { id: 5, name: "Snare", content: { Sample: { sample: "Snare.wav" } } },
    { id: 6, name: "Fade", content: { Automation: { target: { MasterMix: { control: "Vol" } } } } },
  ]);
  await store.initProject();
  catalogue = { folders: 1, items: [{ ...localSample, duration_seconds: 1.25 }] };
  render(() => <><ResourcesToggle /><ResourcesDock /><TooltipLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const search = panel.getByRole("searchbox");
  const clip = panel.getByRole("button", { name: "Dawn, Instrument" });
  const clipSample = panel.getByRole("button", { name: "Snare, Sample" });
  const clipAutomation = panel.getByRole("button", { name: "Fade, Automation" });
  const glyph = (entry: HTMLElement, kind: string) => {
    const icon = entry.querySelector(`svg[data-clip-kind="${kind}"]`);
    expect(icon).toHaveAttribute("aria-hidden", "true");
    return icon?.querySelector("path")?.getAttribute("d");
  };
  const keyboard = glyph(clip, "notes");
  const notes = glyph(clipSample, "sample");
  const automation = glyph(clipAutomation, "automation");

  const initialCalls = invokeMock.mock.calls.length;
  vi.useFakeTimers();
  try {
    fireEvent.mouseEnter(clip);
    vi.advanceTimersByTime(174);
    expect(screen.queryByRole("tooltip")).toBeNull();
    vi.advanceTimersByTime(1);
    const card = screen.getByRole("tooltip");
    expect(clip).toHaveAttribute("aria-describedby", card.id);
    expect(clip).not.toHaveAttribute("title");
    for (const value of ["Dawn", "Instrument", "4 quarter notes", "Keys", "Lead", "Warm Piano"]) {
      expect(within(card).getByText(value)).toBeInTheDocument();
    }
    fireEvent.mouseLeave(clip);
    expect(screen.queryByRole("tooltip")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
  clipSample.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("Snare.wav");
  clipAutomation.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("Master level");
  search.focus();
  expect(screen.queryByRole("tooltip")).toBeNull();
  expect(invokeMock).toHaveBeenCalledTimes(initialCalls);

  fireEvent.input(search, { target: { value: "automation" } });
  expect(panel.getByRole("button", { name: "Fade, Automation" })).toBeEnabled();
  expect(panel.queryByRole("button", { name: /Dawn/ })).toBeNull();
  fireEvent.click(panel.getByRole("button", { name: "Samples" }));
  expect(search).toHaveValue("");
  const sample = await panel.findByRole("button", { name: /Kick\.wav, WAV/ });
  expect(glyph(sample, "sample")).toBe(notes);
  sample.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("/library/Kick.wav");
  expect(screen.getByRole("tooltip")).toHaveTextContent("1.25 s");
  fireEvent.input(search, { target: { value: "cc0" } });
  fireEvent.click(panel.getByRole("button", { name: "Providers" }));
  const provider = (await panel.findByText("Open Library")).closest(".resource-list-row") as HTMLElement;
  const storeIcon = glyph(provider, "provider");
  expect(new Set([keyboard, notes, automation, storeIcon]).size).toBe(4);
  provider.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("Open Library");
  expect(screen.getByRole("tooltip")).toHaveTextContent("CC0");
  expect(screen.getByRole("tooltip")).toHaveTextContent("Search this provider");
  expect(search).toHaveValue("");
  fireEvent.click(panel.getByRole("button", { name: "Clips" }));
  expect(search).toHaveValue("automation");
  expect(panel.queryByRole("button", { name: /Open Library/ })).toBeNull();
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create" || command === "local_sample_add")).toBe(false);
});

it("shows the preset source, program, file, and effect count on keyboard focus", async () => {
  opened = snapshot(1, [row()], [dawn, wind], [], [{
    id: 7, name: "Warm Piano", source: { Device: { kind: "Soundfont", program: 5, file: "Keys.sf2" } },
    effects: [{ selector: "Main", chain: [{ device: "Gain" }] }],
  }]);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /><TooltipLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Presets" }));
  const preset = screen.getByRole("button", { name: /^Warm Piano/ });
  const commands = invokeMock.mock.calls.length;
  preset.focus();
  const tooltip = within(screen.getByRole("tooltip"));
  for (const value of ["Warm Piano", "Preset", "SoundFont", "5", "Keys.sf2", "Effect stages", "1"]) {
    expect(tooltip.getByText(value)).toBeInTheDocument();
  }
  expect(invokeMock).toHaveBeenCalledTimes(commands);
});

it("opens on an empty new project and keeps a manually folded dock closed through edits and remounts", async () => {
  const { unmount } = render(() => <><ResourcesToggle /><ResourcesDock /></>);
  const toggle = screen.getByRole("button", { name: "Resources" });
  expect(toggle).toHaveAttribute("aria-expanded", "false");

  const empty = { ...snapshot(2, [], []), file_path: "/Empty.ocp", document_start: 2 };
  opened = empty;
  expect(await store.newProjectAt(empty.file_path)).toBe(true);
  expect(toggle).toHaveAttribute("aria-expanded", "true");
  const dock = within(screen.getByRole("complementary", { name: "Resources" }));
  expect(dock.getByRole("button", { name: "New clip" })).toBeEnabled();

  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  const next = { ...empty, revision: 3, content_epoch: 3, dsl_source: empty.dsl_source + "\n// An edit" };
  expect(store.applyExternalSnapshot(next)).toBe(true);
  expect(toggle).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("complementary", { name: "Resources" })).toBeNull();

  unmount();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  const remounted = screen.getByRole("button", { name: "Resources" });
  expect(remounted).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(remounted);
  expect(remounted).toHaveAttribute("aria-expanded", "true");
});

it("places the first instrument clip and opens its editor with one command", async () => {
  opened = snapshot(1, [], []);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "New clip" }));
  const dialog = within(screen.getByRole("dialog", { name: "New clip" }));
  expect(dialog.getByRole("combobox", { name: "Track" })).toHaveDisplayValue("New track");
  fireEvent.click(dialog.getByRole("button", { name: "Place clip" }));
  await waitFor(() => expect(panelStore.bottomMode()).toBe("clips"));
  expect(store.selectedPlacementId()).toBe(12);
  expect(invokeMock).toHaveBeenCalledWith("clip_create", { request: expect.objectContaining({
    track_id: null, source: { kind: "instrument", source: { kind: "synth" } },
  }) });
  expect(invokeMock.mock.calls.filter(([name]) => name === "clip_create")).toHaveLength(1);
  expect(store.authoredClipDefinitions().get(7)?.name).toBe("New pattern");
  expect(store.dslSource()).toContain("// placed");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("shows the local and provider categories and imports a positioned sample through its receipt", async () => {
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  expect(await screen.findByText("Open Library")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  expect(await screen.findByRole("button", { name: /Kick.wav/ })).toBeEnabled();

  const definition = store.authoredClipDefinitions().get(dawn.id);
  openNewClip({ trackId: 9, start: "3q" });
  const dialog = within(await screen.findByRole("dialog", { name: "New clip" }));
  fireEvent.click(dialog.getByRole("button", { name: "Sample" }));
  await dialog.findByRole("option", { name: /Kick.wav/ });
  fireEvent.change(dialog.getByRole("listbox", { name: "Sample" }), { target: { value: "/library/Kick.wav" } });
  fireEvent.click(dialog.getByRole("button", { name: "Place clip" }));
  await waitFor(() => expect(store.selectedPlacementId()).toBe(12));
  expect(invokeMock).toHaveBeenCalledWith("local_sample_add", expect.objectContaining({
    path: "/library/Kick.wav", placement: { track_id: 9, start: "3q" },
  }));
  expectInvoked("sample_add_finish", { ticket: "sample-1", publishSample: true });
  expect(store.authoredClipDefinitions().get(dawn.id)).toBe(definition);
  expect(store.dslSource()).toContain("// placed");
  expect(invokeMock.mock.calls.filter(([command]) => command === "get_project")).toHaveLength(1);
});

it("recovers a stale sample patch with one full read and keeps the committed receipt", async () => {
  const track = row([placed(12, dawn)]);
  const committed = snapshot(2, [track]);
  const patch = placementReply(track);
  patch.edit_patch.base.content_epoch = 99;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockClear();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "sample_add_finish") return { status: "ok", track: track.name, snapshot: patch };
    if (command === "get_project") return committed;
    return fallback(command, args);
  });
  const result = await store.addSample(base => localSampleAdd(localSample.path, null, base), () => true);
  expect(result?.snapshot).toBe(committed);
  expect(store.documentRevision()).toBe(2);
  expect(store.authoredClipDefinitions().get(dawn.id)?.name).toBe(dawn.name);
  const commands = invokeMock.mock.calls.map(([command]) => command);
  expect(commands.filter(command => command === "sample_add_finish")).toHaveLength(1);
  expect(commands.filter(command => command === "get_project")).toHaveLength(1);
});

it("opens project samples with no sound folders and refreshes browse when folders are managed", async () => {
  const rain = { id: 7, name: "Rain", content: { Sample: { sample: "media/local-samples/rain.wav" } } };
  const pickup = { id: 8, name: "Pickup", content: { Sample: { sample: "media/local-samples/pickup.wav" } } };
  const inline = Object.assign(placed(16, pickup, 3), { content: { Inline: pickup } });
  opened = snapshot(1, [row([placed(10, dawn), placed(15, rain, 2), inline])], [dawn, rain]);
  catalogue = { folders: 0, items: [] };
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));

  const project = within(screen.getByRole("region", { name: "Project samples" }));
  const entry = project.getByRole("button", { name: "Rain, media/local-samples/rain.wav" });
  expect(entry.draggable).toBe(true);
  fireEvent.click(entry);
  expect(entry).toHaveAttribute("aria-pressed", "true");
  expect(store.selectedPlacementId()).toBe(10);
  expect(panelStore.bottomMode()).toBeNull();
  fireEvent.dblClick(entry);
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.activeOpenedClip()).toBe(rain.id);
  expect(panelStore.bottomMode()).toBe("clips");

  const inlineEntry = project.getByRole("button", { name: "Pickup, media/local-samples/pickup.wav" });
  expect(inlineEntry.draggable).toBe(false);
  fireEvent.contextMenu(inlineEntry);
  const inlineMenu = within(screen.getByRole("menu", { name: "Pickup" }));
  expect(inlineMenu.getAllByRole("menuitem").map(item => item.querySelector(".context-menu-label")?.textContent)).toEqual([
    "Open clip editor", "Show in timeline", "Preview clip",
  ]);
  expect(inlineMenu.getAllByRole("menuitem")[2].querySelector(".context-menu-hint")?.textContent).toBe("Plays Pickup");
  closeContextMenu();
  fireEvent.dblClick(inlineEntry);
  expect(store.selectedPlacementId()).toBe(16);
  expect(store.activeOpenedClip()).toBe(pickup.id);
  expect(store.documentRevision()).toBe(1);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create" || command === "local_sample_add")).toBe(false);
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("No sound folders were found"));
  expect(invokeMock).toHaveBeenCalledWith("local_sample_search", expect.objectContaining({
    args: expect.objectContaining({ browse: true, query: "" }),
  }));

  fireEvent.click(screen.getByRole("button", { name: "Manage folders" }));
  expect(preferencesUi.open()).toBe(true);
  expect(preferencesUi.page()).toBe("folders");
  catalogue = { folders: 1, items: [localSample] };
  preferencesUi.close();
  const local = await screen.findByRole("button", { name: /Kick\.wav, WAV/ });
  fireEvent.click(local);
  expect(local).toHaveAttribute("aria-pressed", "true");
  expect(entry).toHaveAttribute("aria-pressed", "false");
  expect(invokeMock.mock.calls.some(([command]) => command === "local_sample_add")).toBe(false);
  fireEvent.click(screen.getByRole("button", { name: "Add to project" }));
  await waitFor(() => expect(store.selectedPlacementId()).toBe(12));
  expectInvoked("sample_add_finish", { ticket: "sample-1", publishSample: true });
});

it("starts a bus automation clip at the selected fader's current level", async () => {
  opened = snapshot(1, [row()], undefined, [{ name: "Room", mix: { gain: { Db: -6 } } }]);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  openNewClip({ trackId: 9, start: "2q" });
  const dialog = within(await screen.findByRole("dialog", { name: "New clip" }));
  fireEvent.click(dialog.getByRole("button", { name: "Automation" }));
  fireEvent.change(dialog.getByRole("combobox", { name: "Target" }), { target: { value: "Room" } });
  fireEvent.click(dialog.getByRole("button", { name: "Place clip" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(invokeMock).toHaveBeenCalledWith("clip_create", { request: expect.objectContaining({
    track_id: 9, start: "2q",
    source: { kind: "automation", target: { BusMix: { bus: "Room", control: "Vol" } }, value: { Level: { Db: -6 } } },
  }) });
});

it.each(["double-click", "Enter"])("opens the shared definition by %s without selecting or placing an occurrence", async activation => {
  opened = snapshot(1, [row([placed(10, dawn), placed(11, wind, 2), placed(13, dawn, 3)])]);
  await store.initProject();
  store.selectPlacement(13);
  store.selectPlacement(11);
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const target = screen.getByRole("button", { name: /Dawn,/ });
  fireEvent.click(screen.getByRole("button", { name: /Wind,/ }));
  fireEvent.click(target);
  expect(target).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("button", { name: /Wind,/ })).toHaveAttribute("aria-pressed", "false");
  expect(panelStore.bottomMode()).toBeNull();
  expect(store.selectedPlacementId()).toBe(11);
  if (activation === "Enter") {
    target.focus();
    fireEvent.keyDown(target, { key: "Enter", repeat: true });
    expect(panelStore.bottomMode()).toBeNull();
    fireEvent.keyDown(target, { key: "Enter" });
  } else {
    fireEvent.click(target, { detail: 2 });
    expect(panelStore.bottomMode()).toBeNull();
    fireEvent.dblClick(target);
  }
  expect(panelStore.bottomMode()).toBe("clips");
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.openedClips().filter(entry => entry.clipId === dawn.id))
    .toEqual([{ clipId: dawn.id, placement: null }]);
  expect(store.documentRevision()).toBe(1);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create")).toBe(false);
});

it("opens an unplaced project clip as a definition without adding a timeline placement", async () => {
  opened = snapshot(1, [row([placed(11, wind, 2)])]);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const target = screen.getByRole("button", { name: "Dawn, Instrument" });
  fireEvent.click(target);
  expect(panelStore.bottomMode()).toBeNull();
  expect(store.selectedPlacementId()).toBe(11);
  fireEvent.dblClick(target);
  expect(panelStore.bottomMode()).toBe("clips");
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.openedClips()).toContainEqual(expect.objectContaining({ clipId: dawn.id, placement: null }));
  expect(store.documentRevision()).toBe(1);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create")).toBe(false);
});

const calls = (command: string) => invokeMock.mock.calls.filter(([name]) => name === command).length;

it("opens resource menus on macOS Ctrl-click without selecting or opening their rows", async () => {
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  onTestFinished(() => platform.mockRestore());
  const secondary = { button: 0, ctrlKey: true };
  providers.push(provider("keyed", "Keyed Sounds", { available: false, requires_key: true, search: true }));
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const dawn = screen.getByRole("button", { name: "Dawn, Instrument" });
  const wind = screen.getByRole("button", { name: "Wind, Instrument" });
  fireEvent.click(wind);
  fireEvent.click(dawn, secondary);
  fireEvent.dblClick(dawn, secondary);
  fireEvent.contextMenu(dawn, secondary);
  expect(screen.getByRole("menu", { name: "Dawn" })).toBeVisible();
  expect(wind).toHaveAttribute("aria-pressed", "true");
  expect(dawn).toHaveAttribute("aria-pressed", "false");
  expect(panelStore.bottomMode()).toBeNull();
  closeContextMenu();

  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const sample = await screen.findByRole("button", { name: /^Kick\.wav,/ });
  fireEvent.click(sample, secondary);
  fireEvent.contextMenu(sample, secondary);
  expect(screen.getByRole("menu", { name: "Kick.wav" })).toBeVisible();
  expect(sample).toHaveAttribute("aria-pressed", "false");
  expect(calls("local_sample_add") + calls("local_sample_preview")).toBe(0);
  closeContextMenu();

  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  const ready = await screen.findByRole("button", { name: "Open Library, CC0" });
  const keyed = screen.getByRole("button", { name: /^Keyed Sounds,/ });
  for (const target of [ready, keyed]) {
    fireEvent.click(target, secondary);
    fireEvent.contextMenu(target, secondary);
    expect(screen.getByRole("menu")).toBeVisible();
    expect(providerSearchRequest()).toBeUndefined();
    expect(preferencesUi.open()).toBe(false);
    closeContextMenu();
  }
});

it("opens, reveals, or places a clip only after choosing its context command", async () => {
  store.selectPlacement(11);
  const reveal = vi.fn();
  window.addEventListener("oc:reveal-placement", reveal);
  onTestFinished(() => window.removeEventListener("oc:reveal-placement", reveal));
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const target = screen.getByRole("button", { name: "Dawn, Instrument" });
  fireEvent.contextMenu(target.querySelector("path")!, { clientX: 12, clientY: 20 });
  expect(target).toHaveAttribute("aria-pressed", "false");
  expect(store.selectedPlacementId()).toBe(11);
  expect(calls("clip_create")).toBe(0);
  fireEvent.click(screen.getByRole("menuitem", { name: "Open clip editor" }));
  expect(store.openedClips()).toContainEqual({ clipId: dawn.id, placement: null });

  target.focus();
  fireEvent.keyDown(target, { key: "F10", shiftKey: true });
  await waitFor(() => expect(screen.getByRole("menu", { name: "Dawn" })).toHaveFocus());
  fireEvent.keyDown(screen.getByRole("menu"), { key: "Escape" });
  expect(target).toHaveFocus();
  fireEvent.keyDown(target, { key: "ContextMenu" });
  fireEvent.click(screen.getByRole("menuitem", { name: "Show in timeline" }));
  expect(store.selectedPlacementId()).toBe(10);
  expect(reveal.mock.calls[0]?.[0].detail).toEqual({ id: 10 });

  fireEvent.contextMenu(target);
  store.adoptTransport({ ...TRANSPORT_STOPPED(), position_beats: 2.5 });
  fireEvent.click(screen.getByRole("menuitem", { name: "Place at playhead" }));
  await waitFor(() => expect(store.selectedPlacementId()).toBe(12));
  const division = gridDivision();
  expect(invokeMock).toHaveBeenCalledWith("clip_create", { request: expect.objectContaining({
    track_id: 9, start: `${Math.round(2.5 * division)}/${division}q`, source: { kind: "reuse", clip_id: dawn.id },
  }) });
});

it("imports a local sample only on menu activation and dismisses a menu when the source draft changes", async () => {
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const sample = await screen.findByRole("button", { name: /^Kick\.wav,/ });
  fireEvent.contextMenu(sample);
  expect(calls("local_sample_add")).toBe(0);
  const place = screen.getByRole("menuitem", { name: "Place at playhead" });
  const original = store.dslSource();
  try {
    store.editDraft(original + "\n// uncommitted text");
    expect(screen.queryByRole("menu")).toBeNull();
    fireEvent.click(place);
    expect(calls("local_sample_add")).toBe(0);
  } finally {
    store.editDraft(original);
  }
  fireEvent.contextMenu(sample);
  fireEvent.click(screen.getByRole("menuitem", { name: "Place at playhead" }));
  await waitFor(() => expect(store.selectedPlacementId()).toBe(12));
  expect(invokeMock).toHaveBeenCalledWith("local_sample_add", expect.objectContaining({
    path: localSample.path, placement: { track_id: 9, start: `0/${gridDivision()}q` },
  }));
});

it("previews and stops a placed clip definition through the private transport", async () => {
  const regular = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "preview_authored" || command === "stop_audition") return;
    if (["pause_audition", "resume_audition", "get_transport_state"].includes(command)) return TRANSPORT_STOPPED();
    return regular(command, args);
  });
  store.selectPlacement(11);
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const clip = screen.getByRole("button", { name: "Dawn, Instrument" });
  try {
    fireEvent.contextMenu(clip);
    expect(calls("preview_authored")).toBe(0);
    const previewItem = screen.getByRole("menuitem", { name: /^Preview clip/ });
    expect(previewItem.querySelector(".context-menu-hint")?.textContent).toBe("Plays Dawn");
    fireEvent.click(previewItem);
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("preview_authored", {
      selection: { kind: "clip", id: 3 },
      base: { document_start: 1, revision: 1, content_epoch: 1, save_epoch: 1 }, startPaused: true,
    }));
    await waitFor(() => expect(calls("resume_audition")).toBe(1));
    expect(store.selectedPlacementId()).toBe(11);
    expect(clip).toHaveAttribute("aria-pressed", "false");
    expect(screen.getByRole("complementary", { name: "Resources" })).toHaveFocus();
    fireEvent.contextMenu(clip);
    expect(screen.getByRole("menuitem", { name: "Pause preview" })).toBeEnabled();
    fireEvent.click(screen.getByRole("menuitem", { name: "Stop preview" }));
    await waitFor(() => expect(calls("stop_audition")).toBe(1));
    await waitFor(() => expect(store.auditionActive()).toBe(false));
  } finally {
    if (store.auditionActive()) await store.stopAudition();
  }
});

it("previews the shared clip while reveal keeps the muted preferred placement", async () => {
  const mutedRow = { ...row([placed(10, dawn)]), muted: true };
  const preferred = { ...placed(12, dawn, 2), muted: true };
  opened = snapshot(1, [mutedRow, {
    ...row([preferred, placed(13, dawn, 3), placed(11, wind, 4)]), id: 15, name: "Rhythm",
  }]);
  await store.initProject();
  expect(store.selectPlacement(12)).toBe(true);
  expect(store.selectPlacement(11)).toBe(true);
  const regular = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "preview_authored" || command === "stop_audition") return;
    if (command === "resume_audition" || command === "get_transport_state") return TRANSPORT_STOPPED();
    return regular(command, args);
  });

  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const clip = screen.getByRole("button", { name: "Dawn, Instrument" });
  try {
    fireEvent.contextMenu(clip);
    fireEvent.click(screen.getByRole("menuitem", { name: /^Preview clip/ }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("preview_authored", {
      selection: { kind: "clip", id: 3 },
      base: { document_start: 1, revision: 1, content_epoch: 1, save_epoch: 1 },
      startPaused: true,
    }));
    expect(store.selectedPlacementId()).toBe(11);
    fireEvent.contextMenu(clip);
    fireEvent.click(screen.getByRole("menuitem", { name: "Show in timeline" }));
    expect(store.selectedPlacementId()).toBe(12);
  } finally { await store.stopAudition(); }
});

it("offers preview for muted and unplaced clip definitions and excludes automation", async () => {
  const fade = { id: 5, name: "Fade", content: { Automation: { target: { MasterMix: { control: "Vol" } } } } };
  const spare = { ...dawn, id: 6, name: "Spare" };
  const muted = { ...placed(10, dawn), muted: true };
  opened = snapshot(1, [row([muted, placed(11, wind), placed(13, fade)])],
    [dawn, wind, fade, spare]);
  await store.initProject();
  const preview = vi.spyOn(store, "previewAuthored").mockImplementation(() => undefined);
  onTestFinished(() => preview.mockRestore());
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  for (const [name, id] of [["Dawn", 3], ["Spare", 6]] as const) {
    fireEvent.contextMenu(screen.getByRole("button", { name: new RegExp("^" + name + ",") }));
    const previewItem = screen.getByRole("menuitem", { name: /^Preview clip/ });
    expect(previewItem).toBeEnabled();
    expect(previewItem.querySelector(".context-menu-hint")?.textContent).toBe("Plays " + name);
    fireEvent.click(previewItem);
    expect(preview).toHaveBeenLastCalledWith({ kind: "clip", id }, 0, name);
  }
  fireEvent.contextMenu(screen.getByRole("button", { name: /^Fade,/ }));
  expect(screen.getByRole("menu")).toBeVisible();
  expect(screen.queryByRole("menuitem", { name: /preview/i })).toBeNull();
  closeContextMenu();
});

it("copies a local path and stops only the resource audition when leaving Samples", async () => {
  const regular = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "local_sample_preview") return { status: "ok", seconds: 0.5 };
    if (command === "stop_audition") return;
    if (["pause_audition", "resume_audition", "get_transport_state"].includes(command)) return TRANSPORT_STOPPED();
    return regular(command, args);
  });
  const writeText = vi.fn().mockResolvedValue(undefined);
  const previous = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  onTestFinished(() => {
    if (previous) Object.defineProperty(navigator, "clipboard", previous);
    else Reflect.deleteProperty(navigator, "clipboard");
  });
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const sample = await screen.findByRole("button", { name: /^Kick\.wav,/ });
  fireEvent.contextMenu(sample);
  expect(calls("local_sample_preview")).toBe(0);
  expect(writeText).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("menuitem", { name: "Copy path" }));
  expect(writeText).toHaveBeenCalledWith(localSample.path);
  fireEvent.contextMenu(sample);
  fireEvent.click(screen.getByRole("menuitem", { name: "Preview" }));
  await waitFor(() => expectInvoked("local_sample_preview", {
    path: localSample.path, label: localSample.name, startPaused: true,
  }));
  fireEvent.contextMenu(sample);
  expect(screen.getByRole("menuitem", { name: "Pause preview" })).toBeEnabled();
  fireEvent.click(screen.getByRole("menuitem", { name: "Stop preview" }));
  await waitFor(() => expect(calls("stop_audition")).toBe(1));
  await waitFor(() => expect(store.auditionActive()).toBe(false));
  fireEvent.contextMenu(sample);
  fireEvent.click(screen.getByRole("menuitem", { name: "Preview" }));
  await waitFor(() => expect(calls("local_sample_preview")).toBe(2));
  fireEvent.click(screen.getByRole("button", { name: "Clips" }));
  await waitFor(() => expect(calls("stop_audition")).toBe(2));
  await waitFor(() => expect(store.auditionActive()).toBe(false));
  expect(calls("local_sample_add")).toBe(0);
});

it("stops the same preview after a queued pause, and keeps a replacement owner playing", async () => {
  const regular = invokeMock.getMockImplementation()!;
  let finishPause!: (value: ReturnType<typeof TRANSPORT_STOPPED>) => void;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "local_sample_preview") return { status: "ok", seconds: 0.5 };
    if (command === "stop_audition") return;
    if (command === "pause_audition") return new Promise(resolve => { finishPause = resolve; });
    if (command === "resume_audition" || command === "get_transport_state") return TRANSPORT_STOPPED();
    return regular(command, args);
  });

  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const sample = await screen.findByRole("button", { name: /^Kick\.wav,/ });
  const choose = (name: string) => fireEvent.click(screen.getByRole("menuitem", { name }));
  try {
    fireEvent.contextMenu(sample);
    choose("Preview");
    await waitFor(() => expect(calls("resume_audition")).toBe(1));
    fireEvent.contextMenu(sample);
    choose("Pause preview");
    await waitFor(() => expect(calls("pause_audition")).toBe(1));

    fireEvent.contextMenu(sample);
    expect(screen.getByRole("menuitem", { name: "Pause preview" })).toBeVisible();
    finishPause(TRANSPORT_STOPPED());
    await waitFor(() => expect(store.audition()?.paused).toBe(true));
    choose("Stop preview");
    await waitFor(() => expect(calls("stop_audition")).toBe(1));
    await waitFor(() => expect(store.auditionActive()).toBe(false));

    fireEvent.contextMenu(sample);
    choose("Preview");
    await waitFor(() => expect(calls("resume_audition")).toBe(2));
    fireEvent.contextMenu(sample);
    expect(screen.getByRole("menuitem", { name: "Stop preview" })).toBeVisible();
    const onError = vi.fn();
    await store.previewLocalSample("other-panel", localSample.path, localSample.name, onError);
    expect(onError).not.toHaveBeenCalled();
    choose("Stop preview");
    expect(calls("stop_audition")).toBe(1);
    expect(store.localSampleAction("other-panel", localSample.path)).toBe("pause");
  } finally { await store.stopAudition(); }
});

it("keeps an exact clip value focused when right-clicking a resource row", async () => {
  const apply = vi.fn();
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer />
    <ParameterKnob label="Clip gain" value={0} disabled={false} range={CLIP_CONTROLS.outputGainDb}
      format={String} draftBlocked={store.clipEditBlocked} capture={() => apply} />
  </>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const gain = screen.getByRole("button", { name: "Clip gain" });
  gain.focus();
  fireEvent.keyDown(gain, { key: "F2" });
  const exact = await screen.findByRole("spinbutton", { name: "Clip gain" });
  fireEvent.input(exact, { target: { value: "-5.25" } });

  const target = screen.getByRole("button", { name: "Dawn, Instrument" });
  fireEvent.pointerDown(target, { button: 2, buttons: 2 });
  fireEvent.contextMenu(target);
  expect(exact).toHaveValue(-5.25);
  expect(exact).toHaveFocus();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(apply).not.toHaveBeenCalled();
  expect(calls("clip_create")).toBe(0);
});

it("dispatches provider search and setup from their menus without starting a search on right-click", async () => {
  providers = [...providers,
    provider("keyed", "Keyed Sounds", { available: false, requires_key: true, search: true }),
    provider("pages", "Page Only", { available: false, requires_key: false, search: false }),
  ];
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  const ready = await screen.findByRole("button", { name: "Open Library, CC0" });
  fireEvent.contextMenu(ready);
  expect(providerSearchRequest()).toBeUndefined();
  expect(calls("sample_market_providers")).toBe(1);
  expect(calls("sample_market_search")).toBe(0);
  fireEvent.click(screen.getByRole("menuitem", { name: "Search this provider" }));
  expect(providerSearchRequest()).toEqual({ provider: "library", from: ready });
  closeProviderSearch();

  fireEvent.contextMenu(screen.getByRole("button", { name: /^Page Only,/ }));
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.contextMenu(screen.getByRole("button", { name: /^Keyed Sounds,/ }));
  expect(preferencesUi.open()).toBe(false);
  fireEvent.click(screen.getByRole("menuitem", { name: "Open source settings" }));
  expect(preferencesUi.page()).toBe("sources");
  expect(calls("sample_market_search")).toBe(0);
});

it("retires a search menu if the provider now needs source settings", async () => {
  const library = provider("library", "Open Library", { available: true, requires_key: true, search: true });
  providers = [library];
  render(() => <><ResourcesToggle /><ResourcesDock /><ContextMenuLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  const ready = await screen.findByRole("button", { name: "Open Library, CC0" });
  fireEvent.contextMenu(ready);
  const search = screen.getByRole("menuitem", { name: "Search this provider" });

  providers = [{ ...library, available: false }];
  notifySampleCredentialsChanged();
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(search);
  expect(providerSearchRequest()).toBeUndefined();
  expect(preferencesUi.open()).toBe(false);

  const needsKey = await screen.findByRole("button", { name: /^Open Library, Add an? Open Library API key/ });
  fireEvent.contextMenu(needsKey);
  fireEvent.click(screen.getByRole("menuitem", { name: "Open source settings" }));
  expect(preferencesUi.page()).toBe("sources");
  expect(calls("sample_market_search")).toBe(0);
});

it("puts New clip as a labelled icon beside search and keeps one creation action in the dock", () => {
  render(() => <><ResourcesToggle /><ResourcesDock /><TooltipLayer /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const create = panel.getByRole("button", { name: "New clip" });
  expect(panel.getAllByRole("button", { name: "New clip" })).toEqual([create]);
  create.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("New clip");
  expect(create.textContent).toBe("");
  expect(create.querySelector("svg")).toHaveAttribute("aria-hidden", "true");
  const search = panel.getByRole("searchbox");
  expect(create.parentElement).toBe(search.parentElement);
  expect(search.compareDocumentPosition(create) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  fireEvent.click(create);
  expect(newClipRequest()?.target.trackId).toBe(9);
  closeNewClip();
  search.focus();
  create.focus();
  i18n.setLocale("zh-Hans");
  expect(create).toHaveAccessibleName("新建乐段");
  expect(screen.getByRole("tooltip")).toHaveTextContent("新建乐段");
});

it("builds the toggle's tooltip and shortcut from the command binding", () => {
  onTestFinished(() => { resetBinding("view.togglePianoRoll"); });
  render(() => <><ResourcesToggle /><TooltipLayer /></>);
  const toggle = screen.getByRole("button", { name: "Resources" });
  toggle.focus();
  expect(screen.getByRole("tooltip")).toHaveTextContent("Resources (R)");
  expect(toggle).toHaveAttribute("aria-keyshortcuts", "R");
  expect(setBinding("view.togglePianoRoll", parseBinding("Mod+Shift+J")!).ok).toBe(true);
  expect(screen.getByRole("tooltip")).toHaveTextContent("Resources (Cmd/Ctrl+Shift+J)");
  expect(toggle).toHaveAttribute("aria-keyshortcuts", "Meta+Shift+J Control+Shift+J");
  i18n.setLocale("ja");
  expect(screen.getByRole("tooltip")).toHaveTextContent("リソース（Cmd/Ctrl+Shift+J）");
});

it("reserves the recording shortcut and toolbar button through a pending take command", async () => {
  onTestFinished(recordStore.dispose);
  const armed = { armed: "Keys", recording: false };
  let settle!: (record: { armed: string | null; recording: boolean }) => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation((command, args) => {
    if (command === "start_recording" || command === "stop_recording")
      return new Promise(done => { settle = record => done({ ...TRANSPORT_STOPPED(), record }); });
    return fallback(command, args);
  });
  render(() => <><Toolbar /><TooltipLayer /></>);
  const toggle = screen.getByRole("button", { name: "Resources" });
  const record = screen.getByRole("button", { name: "Record (R)" });
  const key = (repeat = false) => dispatchKeydown(new KeyboardEvent("keydown", { key: "r", repeat }));
  expect(toggle).toHaveAttribute("aria-keyshortcuts", "R");

  recordStore.adoptRecord(armed);
  expect(toggle).not.toHaveAttribute("aria-keyshortcuts");
  toggle.focus();
  expect(screen.getByRole("tooltip").textContent).toBe("Resources");
  expect(key()).toBe(true);
  expect(record).toBeDisabled();
  expect(key()).toBe(true);
  expect(key(true)).toBe(true);
  fireEvent.click(record);
  expect(calls("start_recording")).toBe(1);
  expect(panelStore.resourcesOpen()).toBe(false);
  fireEvent.click(toggle);
  expect(panelStore.resourcesOpen()).toBe(true);

  settle(armed);
  await waitFor(() => expect(record).toBeEnabled());
  expect(key(true)).toBe(true);
  expect(calls("start_recording")).toBe(1);
  recordStore.adoptRecord({ recording: true });
  expect(toggle).not.toHaveAttribute("aria-keyshortcuts");
  fireEvent.click(record);
  expect(record).toBeDisabled();
  expect(key()).toBe(true);
  expect(calls("stop_recording")).toBe(1);
  expect(panelStore.resourcesOpen()).toBe(true);

  settle({ armed: null, recording: false });
  await waitFor(() => expect(record).toBeEnabled());
  expect(toggle).toHaveAttribute("aria-keyshortcuts", "R");
  expect(key()).toBe(true);
  expect(panelStore.resourcesOpen()).toBe(false);
});

it("opens a searchable provider, sends an unconfigured one to its settings and marks the rest", async () => {
  providers = [
    provider("library", "Open Library", { available: true, requires_key: false, search: true }),
    provider("keyed", "Keyed Sounds", { available: false, requires_key: true, search: true }),
    provider("pages", "Page Only", { available: false, requires_key: false, search: false }),
  ];
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  const ready = await screen.findByRole("button", { name: "Open Library, CC0" });
  const keyed = screen.getByRole("button", { name: /^Keyed Sounds,/ });
  const inert = screen.getByRole("button", { name: /^Page Only,/ });
  expect([ready, keyed, inert].map(row => row.dataset.state)).toEqual(["ready", "needs-setup", "unavailable"]);
  expect(inert).toBeDisabled();
  ready.focus();
  expect(ready).toHaveFocus();
  fireEvent.click(ready);
  expect(providerSearchRequest()).toEqual({ provider: "library", from: ready });
  closeProviderSearch();
  fireEvent.click(keyed);
  expect(providerSearchRequest()).toBeUndefined();
  expect(preferencesUi.open()).toBe(true);
  expect(preferencesUi.page()).toBe("sources");
  expect(calls("sample_market_search")).toBe(0);
});

it("keeps visited categories mounted so switching never repeats the folder or provider queries", async () => {
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  expect(calls("local_sample_search") + calls("sample_market_providers")).toBe(0);
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const sample = await screen.findByRole("button", { name: /Kick\.wav, WAV/ });
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  await screen.findByRole("button", { name: /^Open Library,/ });
  for (const category of ["Clips", "Samples", "Providers", "Samples", "Clips", "Providers"]) {
    fireEvent.click(screen.getByRole("button", { name: category }));
  }
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  expect(screen.getByRole("button", { name: /Kick\.wav, WAV/ })).toBe(sample);
  expect(calls("local_sample_search")).toBe(1);
  expect(calls("sample_market_providers")).toBe(1);
  notifySampleCredentialsChanged();
  await waitFor(() => expect(calls("sample_market_providers")).toBe(2));
});

it("ranks a local sample first after any surface uses it", async () => {
  const snare = { ...localSample, name: "Snare.wav", path: "/library/Snare.wav", relative: "Drums/Snare.wav" };
  const zap = { ...localSample, name: "Zap.wav", path: "/library/Zap.wav", relative: "Fx/Zap.wav" };
  catalogue = { folders: 1, items: [zap, snare, localSample] };
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  const panel = within(screen.getByRole("region", { name: "Sound folders" }));
  const order = () => panel.getAllByRole("button", { name: /\.wav, WAV/ }).map(row => row.getAttribute("aria-label")?.split(", ")[0]);
  await waitFor(() => expect(order()).toEqual(["Kick.wav", "Snare.wav", "Zap.wav"]));
  fireEvent.click(panel.getByRole("button", { name: /^Zap\.wav,/ }));
  fireEvent.click(panel.getByRole("button", { name: "Add to project" }));
  await waitFor(() => expect(order()).toEqual(["Zap.wav", "Kick.wav", "Snare.wav"]));
  rememberSampleUse(snare.path);
  expect(order()).toEqual(["Snare.wav", "Zap.wav", "Kick.wav"]);
  expect(recentResourceSamples().slice(0, 2)).toEqual([snare.path, zap.path]);
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("local_sample_search", expect.objectContaining({
    args: expect.objectContaining({ browse: true, query: "" }),
    recentPaths: expect.arrayContaining([snare.path, zap.path]),
  })));
});

it("moves the original local file into recents after reusing its imported sample clip", async () => {
  const projectFile = "media/local-samples/Imported.wav";
  const originalPath = "/library/Imported.wav";
  const sample = { id: 6, name: "Imported", content: { Sample: { sample: projectFile } } };
  const fallback = invokeMock.getMockImplementation()!;
  const imported = snapshot(2, [row([placed(12, sample)])], [dawn, wind, sample]);
  const reused = snapshot(3, [row([placed(12, sample), placed(13, sample, 2)])], [dawn, wind, sample]);
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "sample_add_finish") return {
      status: "ok", track: "Keys", placement_id: 12, file: "/music/" + projectFile, snapshot: imported,
    };
    if (command === "clip_create") return { snapshot: reused, track_id: 9, placement_id: 13 };
    return fallback(command, args);
  });

  const target = { trackId: 9, start: "0q" };
  expect(await importResourceSample(originalPath, target)).toBe(true);
  rememberSampleUse(localSample.path);
  expect(recentResourceSamples().slice(0, 2)).toEqual([localSample.path, originalPath]);
  expect(await placeResource({ kind: "clip", clipId: sample.id, label: sample.name }, { ...target, start: "4q" })).toBe(true);
  expect(recentResourceSamples().slice(0, 2)).toEqual([originalPath, localSample.path]);
  expect(store.selectedPlacementId()).toBe(13);
  expect(calls("local_sample_search")).toBe(0);
  expect(calls("local_sample_add")).toBe(1);
});

it("opens the placement the import returned when two tracks share a name", async () => {
  const twin = { ...row([placed(20, wind)]), id: 30 };
  opened = snapshot(1, [row(), twin]);
  await store.initProject();
  const fallback = invokeMock.getMockImplementation()!;
  // Both rows are named Keys and each gains a placement at its end; only the
  // returned ID identifies the new one on the second row.
  const reply = placementReply(twin);
  reply.authored.project.tracks = [row([placed(10, dawn), placed(11, wind, 2), placed(12, dawn, 4)]),
    { ...twin, placements: [placed(20, wind), placed(21, dawn, 3)] }];
  reply.edit_patch.authored.tracks = { length: 2, changed: [0, 1] };
  invokeMock.mockImplementation(async (command, args) => command === "sample_add_finish"
    ? { status: "ok", track: "Keys", placement_id: 21, file: "media/local-samples/Kick.wav", snapshot: reply }
    : fallback(command, args));
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  openNewClip({ trackId: twin.id, start: "3q" });
  const dialog = within(await screen.findByRole("dialog", { name: "New clip" }));
  fireEvent.click(dialog.getByRole("button", { name: "Sample" }));
  await dialog.findByRole("option", { name: /Kick.wav/ });
  fireEvent.change(dialog.getByRole("listbox", { name: "Sample" }), { target: { value: localSample.path } });
  fireEvent.click(dialog.getByRole("button", { name: "Place clip" }));
  await waitFor(() => expect(store.selectedPlacementId()).toBe(21));
  expect(store.authoredRows().map(entry => entry.name)).toEqual(["Keys", "Keys"]);
});

it("keeps large clip lists bounded, scrollable and local without losing a focused row", async () => {
  const bank = Array.from({ length: 600 }, (_, i) => ({
    ...dawn, id: i + 20, name: "Clip " + String(i).padStart(3, "0"),
  }));
  opened = snapshot(2, [row([])], bank);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  invokeMock.mockClear();
  if (!panelStore.resourcesOpen()) panelStore.toggleResources();
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const first = panel.getByText("Clip 000").closest("button")!;
  const list = first.closest(".resource-clip-list")!;
  first.focus();
  const rows = () => list.querySelectorAll(".resource-list-row").length;
  expect(rows()).toBeLessThan(32);
  fireEvent.scroll(list, { target: { scrollTop: 36 * 500 } });
  expect(panel.getByText("Clip 500")).toBeInTheDocument();
  expect(rows()).toBeLessThan(32);
  expect(first).toHaveFocus();
  const next = panel.getByText("Clip 001").closest("button")!;
  next.focus();
  expect(next).toHaveFocus();
  expect(first).toBeInTheDocument();
  expect(panel.getByText("Clip 002")).toBeInTheDocument();
  next.blur();
  expect(first).not.toBeInTheDocument();
  fireEvent.input(panel.getByRole("searchbox"), { target: { value: "599" } });
  expect(list.scrollTop).toBe(0);
  expect(rows()).toBe(1);
  expect(panel.getByText("Clip 599")).toBeInTheDocument();
  panelStore.toggleResources();
  expect(invokeMock).not.toHaveBeenCalled();
});
