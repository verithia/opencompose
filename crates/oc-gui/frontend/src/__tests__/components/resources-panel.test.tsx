import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ResourcesDock, ResourcesToggle } from "../../components/ResourcesPanel";
import { closeNewClip, openNewClip, resourceDrag } from "../../stores/clipResources";
import { i18n } from "../../stores/i18n";
import { dispatchKeydown } from "../../stores/keymap";
import { panelStore } from "../../stores/panels";
import { store } from "../../stores/project";
import { expectInvoked, invokeMock, makeSnapshot } from "../setup";

const dawn = { id: 3, name: "Dawn", authored_length: { num: 4, den: 1 },
  content: { Instrument: { instruments: [] } } };
const wind = { ...dawn, id: 4, name: "Wind" };
const position = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const placed = (id: number, clip: typeof dawn, bar = 1) => ({ id,
  pass: { start: position(bar), end: position(bar + 1) }, content: { Shared: { id: clip.id, name: clip.name } } });
const row = (placements = [placed(10, dawn), placed(11, wind, 2)]) => ({ id: 9, name: "Keys", placements });
function snapshot(revision: number, tracks: ReturnType<typeof row>[], clips = [dawn, wind],
  buses: { name: string; mix: { gain: { Db: number } } }[] = []) {
  const project = { tracks, clips, buses };
  return { ...makeSnapshot(), revision, document_start: 1, save_epoch: 1, content_epoch: revision,
    authored: { project, playback_gap: null } };
}

let opened = snapshot(1, []);
beforeEach(async () => {
  i18n.setLocale("en");
  opened = snapshot(1, [row()]);
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "get_project") return opened;
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false };
    if (cmd === "clip_instrument_sources") return { plugins: [], programs: [], inventory_stamp: null };
    if (cmd === "local_sample_search") return { folders: 1, items: [
      { name: "Kick.wav", path: "/library/Kick.wav", relative: "Drums/Kick.wav", format: "WAV", duration_seconds: null },
    ] };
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
