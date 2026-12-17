import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ResourcesDock, ResourcesToggle } from "../../components/ResourcesPanel";
import { closeNewClip, openNewClip, resourceDrag } from "../../stores/clipResources";
import { i18n } from "../../stores/i18n";
import { dispatchKeydown } from "../../stores/keymap";
import { panelStore } from "../../stores/panels";
import { preferencesUi } from "../../stores/preferencesUi";
import { store } from "../../stores/project";
import { expectInvoked, invokeMock, makeSnapshot } from "../setup";

const dawn = { id: 3, name: "Dawn", authored_length: { num: 4, den: 1 },
  content: { Instrument: { instruments: [] } } };
const wind = { ...dawn, id: 4, name: "Wind" };
const position = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const placed = (id: number, clip: Pick<typeof dawn, "id" | "name">, bar = 1) => ({ id,
  pass: { start: position(bar), end: position(bar + 1) }, content: { Shared: { id: clip.id, name: clip.name } } });
const row = (placements = [placed(10, dawn), placed(11, wind, 2)]) => ({ id: 9, name: "Keys", placements });
function snapshot(revision: number, tracks: ReturnType<typeof row>[],
  clips: { id: number; name: string; content: object }[] = [dawn, wind],
  buses: { name: string; mix: { gain: { Db: number } } }[] = []) {
  const project = { tracks, clips, buses };
  return { ...makeSnapshot(), revision, document_start: 1, save_epoch: 1, content_epoch: revision,
    authored: { project, playback_gap: null } };
}

let opened = snapshot(1, []);
const localSample = { name: "Kick.wav", path: "/library/Kick.wav", relative: "Drums/Kick.wav", format: "WAV", duration_seconds: null };
let catalogue = { folders: 1, items: [localSample] };
beforeEach(async () => {
  i18n.setLocale("en");
  opened = snapshot(1, [row()]);
  catalogue = { folders: 1, items: [localSample] };
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "get_project") return opened;
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
    if (cmd === "clip_instrument_sources") return { plugins: [], programs: [], inventory_stamp: null };
    if (cmd === "local_sample_search") return catalogue;
    if (cmd === "sample_market_providers") return [{ label: "Open Library", license: "CC0", available: true }];
    if (cmd === "local_sample_add") return { ticket: "sample-1" };
    if (cmd === "sample_add_finish") return { status: "ok", snapshot: snapshot(2, [row([placed(12, dawn)])]), track: "Keys" };
    if (cmd === "clip_create") {
      const request = (args as { request: { source: { kind: string } } }).request;
      const clip = request.source.kind === "reuse" ? dawn : { ...dawn, id: 7, name: "New pattern" };
      return { snapshot: snapshot(2, [row([placed(12, clip)])], [dawn, wind, clip]), track_id: 9, placement_id: 12 };
    }
    throw new Error(`Unexpected command ${cmd}`);
  });
  await store.initProject();
});

afterEach(() => {
  cleanup();
  closeNewClip();
  if (preferencesUi.open()) preferencesUi.close();
  if (panelStore.resourcesOpen()) panelStore.toggleResources();
  panelStore.closeBottom();
});

it("opens with R outside fields, lists top-level clips and searches in recent order", () => {
  store.selectPlacement(11);
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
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

it("shows authored colors and follows the same occurrence that opening a shared clip would select", async () => {
  const first = { ...row(), color: "#407380" };
  const second = { ...row([placed(12, dawn)]), id: 10, color: "#e08050" };
  const sample = { id: 6, name: "Kick", color: "#30a481", content: { Sample: { sample: "Hit.wav" } } };
  const fixed = { ...wind, color: "#9372cd" };
  opened = snapshot(1, [first, second], [dawn, fixed, sample]);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const ink = (name: RegExp) => panel.getByRole("button", { name }).style.getPropertyValue("--resource-ink");
  expect(ink(/^Dawn,/)).toBe(first.color);
  expect(ink(/^Wind,/)).toBe(fixed.color);
  expect(ink(/^Kick,/)).toBe(sample.color);
  store.selectPlacement(12);
  expect(ink(/^Dawn,/)).toBe(second.color);
  fireEvent.click(panel.getByRole("button", { name: "Samples" }));
  expect(ink(/^Kick,/)).toBe(sample.color);
  expect((await panel.findByRole("button", { name: /^Kick\.wav,/ })).style.getPropertyValue("--resource-ink")).toBe("");
});

it("distinguishes clip kinds, local samples, and providers while keeping their details searchable", async () => {
  opened = snapshot(1, [row()], [dawn,
    { id: 5, name: "Snare", content: { Sample: { sample: "Snare.wav" } } },
    { id: 6, name: "Fade", content: { Automation: { target: { MasterMix: { control: "Vol" } } } } },
  ]);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const panel = within(screen.getByRole("complementary", { name: "Resources" }));
  const search = panel.getByRole("searchbox");
  const glyph = (entry: HTMLElement, kind: string) => {
    const icon = entry.querySelector(`svg[data-clip-kind="${kind}"]`);
    expect(icon).toHaveAttribute("aria-hidden", "true");
    return icon?.querySelector("path")?.getAttribute("d");
  };
  const notes = glyph(panel.getByRole("button", { name: "Dawn, Instrument" }), "notes");
  const wave = glyph(panel.getByRole("button", { name: "Snare, Sample" }), "sample");
  const automation = glyph(panel.getByRole("button", { name: "Fade, Automation" }), "automation");
  fireEvent.input(search, { target: { value: "automation" } });
  expect(panel.getByRole("button", { name: "Fade, Automation" })).toBeEnabled();
  expect(panel.queryByRole("button", { name: /Dawn/ })).toBeNull();
  fireEvent.click(panel.getByRole("button", { name: "Samples" }));
  expect(search).toHaveValue("");
  const sample = await panel.findByRole("button", { name: /Kick\.wav, WAV/ });
  expect(glyph(sample, "sample")).toBe(wave);
  expect(sample).toHaveAttribute("title", "Kick.wav · WAV · Drums/Kick.wav");
  fireEvent.input(search, { target: { value: "cc0" } });
  fireEvent.click(panel.getByRole("button", { name: "Providers" }));
  const provider = (await panel.findByText("Open Library")).closest(".resource-list-row") as HTMLElement;
  const storeIcon = glyph(provider, "provider");
  expect(new Set([notes, wave, automation, storeIcon]).size).toBe(4);
  expect(provider).toHaveAttribute("title", "Open Library · CC0");
  expect(search).toHaveValue("");
  fireEvent.click(panel.getByRole("button", { name: "Clips" }));
  expect(search).toHaveValue("automation");
  expect(panel.queryByRole("button", { name: /Open Library/ })).toBeNull();
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create" || command === "local_sample_add")).toBe(false);
});

it("places the first instrument clip and opens its editor with one command", async () => {
  opened = snapshot(1, [], []);
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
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
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("shows the local and provider categories and imports a positioned sample through its receipt", async () => {
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Providers" }));
  expect(await screen.findByText("Open Library")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));
  expect(await screen.findByRole("button", { name: /Kick.wav/ })).toBeEnabled();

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
});

it("opens project samples with no sound folders and refreshes browse when folders are managed", async () => {
  const rain = { id: 7, name: "Rain", content: { Sample: { sample: "media/local-samples/rain.wav" } } };
  opened = snapshot(1, [row([placed(10, dawn), placed(15, rain, 2)])], [dawn, rain]);
  catalogue = { folders: 0, items: [] };
  await store.initProject();
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  fireEvent.click(screen.getByRole("button", { name: "Samples" }));

  const project = within(screen.getByRole("region", { name: "Project samples" }));
  const entry = project.getByRole("button", { name: "Rain, media/local-samples/rain.wav" });
  expect(entry.draggable).toBe(true);
  fireEvent.click(entry);
  expect(store.selectedPlacementId()).toBe(15);
  expect(store.documentRevision()).toBe(1);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create" || command === "local_sample_add")).toBe(false);
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("No sound folders were found"));
  expect(invokeMock).toHaveBeenCalledWith("local_sample_search", { args: expect.objectContaining({ browse: true, query: "" }) });

  fireEvent.click(screen.getByRole("button", { name: "Manage folders" }));
  expect(preferencesUi.open()).toBe(true);
  expect(preferencesUi.page()).toBe("folders");
  catalogue = { folders: 1, items: [localSample] };
  preferencesUi.close();
  const local = await screen.findByRole("button", { name: /Kick\.wav, WAV/ });
  fireEvent.click(local);
  expect(local).toHaveAttribute("aria-pressed", "true");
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

it("opens the last visited placement without creating a copy or committing an edit", async () => {
  opened = snapshot(1, [row([placed(10, dawn), placed(11, wind, 2), placed(13, dawn, 3)])]);
  await store.initProject();
  store.selectPlacement(13);
  store.selectPlacement(11);
  render(() => <><ResourcesToggle /><ResourcesDock /></>);
  fireEvent.click(screen.getByRole("button", { name: "Resources" }));
  const target = screen.getByRole("button", { name: /Dawn,/ });
  fireEvent.click(target);
  fireEvent.click(target);
  expect(panelStore.bottomMode()).toBe("clips");
  expect(store.selectedPlacementId()).toBe(13);
  expect(store.openedClips().filter(entry => entry.clipId === dawn.id)).toHaveLength(1);
  expect(store.documentRevision()).toBe(1);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create")).toBe(false);
});
