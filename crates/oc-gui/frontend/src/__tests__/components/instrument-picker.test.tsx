import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { ClipTimeline } from "../../components/ClipTimeline";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { store } from "../../stores/project";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import { panelStore } from "../../stores/panels";
import { i18n, LOCALES } from "../../stores/i18n";
import { invokeMock, listenMock, makeSnapshot } from "../setup";

function fixture(revision = 10, added = false, start = 3) {
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const clip = { id: 8, name: "Phrase", content: { Instrument: { instruments: [
    { id: 5, name: "Original", preset: "Bells", events: [] },
    ...(added ? [{ id: 7, name: "Added", preset: "Keys", events: [] }] : []),
  ] } } };
  const project = {
    name: "Demo", buses: [], clips: [clip],
    tracks: [{ id: 1, name: "Keys", placements: [1, 2].map(bar => ({
      id: bar + 1, pass: { start: at(bar), end: at(bar + 1) }, content: { Shared: { id: 8, name: "Phrase" } },
    })) }],
    presets: [
      { id: 11, name: "Bells", source: { Device: { kind: "Soundfont", program: 10 } }, effects: [] },
      { id: 12, name: "Keys", source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } },
        effects: [{ selector: "Main", chain: [{ device: "Gain" }] }] },
      { id: 13, name: "Rhythm", source: { Kit: { pads: [] } }, effects: [] },
    ],
  };
  return { ...makeSnapshot(), revision, content_epoch: revision + 1, document_start: start,
    save_epoch: 4, file_path: "/music/Demo.ocp", authored: { project, playback_gap: null } };
}

const catalog = {
  plugins: [
    { format: "Clap", id: "keys-a", name: "Bright", vendor: "Studio" },
    { format: "Vst3", id: "keys-b", name: "Bright", vendor: "Studio" },
  ],
  programs: [{ program: 1, name: "Verified piano" }],
  inventory_stamp: 42,
  plugin_inventory: "ready",
};
let inventory: typeof catalog | { plugins: []; programs: typeof catalog.programs; inventory_stamp: null; plugin_inventory: "unavailable" };
const requests = () => invokeMock.mock.calls.filter(([command]) => command === "clip_add_instrument").map(([, a]) => a.request);
const addButton = () => screen.getByRole("button", { name: "Add instrument" });
const combo = () => screen.getByRole("combobox", { name: "Instrument Preset" });
const find = (value: string) => fireEvent.input(combo(), { target: { value } });
const key = (key: string) => fireEvent.keyDown(combo(), { key });
const storage = new Map<string, string>();
let add: () => Promise<ReturnType<typeof fixture>>;

beforeEach(async () => {
  storage.clear();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  i18n.setLocale("en");
  add = async () => fixture(11, true);
  inventory = catalog;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return fixture();
    if (command === "clip_instrument_sources") return inventory;
    if (command === "clip_add_instrument") return add();
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    return undefined;
  });
  await store.initProject();
});

afterEach(() => {
  closeContextMenu();
  cleanup();
  panelStore.closeBottom();
  vi.unstubAllGlobals();
  i18n.setLocale("en");
});

it("adds one shared preset use to all placements by ID and ranks it only after success", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  await waitFor(() => expect(combo()).toHaveFocus());
  expect(screen.getByRole("option", { name: /Keys.*Demo.*FX 1/ })).toBeVisible();
  expect(screen.getByRole("option", { name: /Rhythm.*Demo.*Drum kit/ })).toBeVisible();
  expect(screen.getByRole("checkbox", { name: /all 2 placements/ })).toBeChecked();
  key("PageDown");
  key("ArrowDown");
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toEqual([{
    placement_id: 2, clip_id: 8, scope: "linked", source: { kind: "reuse", preset_id: 12 },
    base: { document_start: 3, revision: 10, save_epoch: 4, content_epoch: 11 },
  }]);
  expect(store.selectedClipPart()?.part).toBe(7);
  fireEvent.click(addButton());
  find("Demo");
  expect(within(screen.getByRole("listbox")).getAllByRole("option")[0]).toHaveTextContent("Keys");
});

it("keeps duplicate names distinct and allows retry without reordering after failure", async () => {
  render(() => <ClipEditor />);
  add = async () => { throw { message: "Plugin missing" }; };
  fireEvent.click(addButton());
  const dialog = await screen.findByRole("dialog");
  find("studio bright");
  await waitFor(() => expect(within(dialog).getAllByRole("option")).toHaveLength(2));
  const original = within(dialog).getAllByRole("option").map(option => option.textContent);
  fireEvent.click(screen.getByRole("option", { name: /keys-b/ }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Plugin missing");
  expect(combo()).toHaveFocus();
  expect(requests()[0]).toMatchObject({ placement_id: 2, scope: "linked",
    source: { kind: "plugin", format: "Vst3", plugin_id: "keys-b" } });
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
  expect(within(dialog).getAllByRole("option").map(option => option.textContent)).toEqual(original);
  add = async () => fixture(11, true);
  fireEvent.click(screen.getByRole("option", { name: /keys-b/ }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  fireEvent.click(addButton());
  find("bright");
  await waitFor(() => expect(within(screen.getByRole("listbox")).getAllByRole("option")[0]).toHaveTextContent("keys-b"));
});

it("keeps built-in instruments selectable when plugin discovery is unavailable", async () => {
  inventory = { plugins: [], programs: catalog.programs, inventory_stamp: null, plugin_inventory: "unavailable" };
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  expect(await screen.findByText("Scan for plugins to see installed instruments.")).toHaveAttribute("role", "status");
  expect(screen.queryByRole("option", { name: /Bright/ })).toBeNull();
  fireEvent.click(screen.getByRole("option", { name: /OpenSynth/ }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()[0].source).toEqual({ kind: "synth" });
});

it("refreshes a refused plugin choice in place and submits the refreshed inventory stamp", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  find("studio bright");
  const choice = await screen.findByRole("option", { name: /keys-b/ });
  fireEvent.pointerMove(choice);
  add = async () => {
    inventory = { ...catalog, inventory_stamp: 43 };
    throw { code: "clip.instrument_source_stale" };
  };
  fireEvent.click(choice);
  expect(await screen.findByRole("alert")).toHaveTextContent("The plugin list changed.");
  await waitFor(() => expect(combo()).toHaveFocus());
  expect(combo()).toHaveValue("studio bright");
  expect(screen.getByRole("option", { name: /keys-b/ })).toHaveAttribute("aria-selected", "true");
  add = async () => fixture(11, true);
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests().map(request => request.source.inventory_stamp)).toEqual([42, 43]);
});

it.each([
  ["Verified piano", { kind: "soundfont", program: 1 }],
  ["7 synthesized pads", { kind: "kit" }],
  ["OpenSynth", { kind: "synth" }],
] as const)("submits %s as a single create request", async (search, source) => {
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  await screen.findByRole("option", { name: /Verified piano/ });
  expect(screen.getAllByRole("option", { name: /SoundFont · #/ })).toHaveLength(1);
  find(search);
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toHaveLength(1);
  expect(requests()[0].source).toEqual(source);
});

it("opens with Tab on a selected placement, returns focus on escape and allows tabbing out", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const block = document.querySelector<HTMLButtonElement>('[data-placement="2"]')!;
  fireEvent.click(block);
  expect(block).toHaveFocus();
  expect(fireEvent.keyDown(block, { key: "Tab", shiftKey: true })).toBe(true);
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(false);
  await waitFor(() => expect(combo()).toHaveFocus());
  fireEvent.pointerMove(screen.getByRole("option", { name: /Keys.*Demo/ }));
  key("Escape");
  expect(block).toHaveFocus();
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(block, { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByText("Add instrument"));
  await waitFor(() => expect(combo()).toHaveFocus());
  key("Escape");
  expect(block).toHaveFocus();
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
  expect(requests()).toEqual([]);
});

async function mountTerminal() {
  listenMock.mockClear();
  onTestFinished(mountExternalProjectChanges(Promise.resolve()));
  await Promise.resolve();
  const check = listenMock.mock.calls.find(([name]) => name === "terminal_edit_check")![1];
  const reply = "terminal-ready-" + "a".repeat(64);
  return async (accepted: boolean) => {
    const { document_start, content_epoch, revision } = store.clockTarget();
    const stamp = { document_start, content_epoch, revision };
    invokeMock.mockResolvedValueOnce(stamp);
    check({ payload: { ...stamp, reply } });
    expect(invokeMock).toHaveBeenLastCalledWith("terminal_edit_answer", { reply, accept: accepted });
    await waitFor(() => expect(terminalEditing()).toBe(false));
  };
}

it("refuses terminal edits during a picker search and releases on Escape or unmount", async () => {
  const probe = await mountTerminal();
  const editor = render(() => <ClipEditor />);
  await probe(true);
  fireEvent.click(addButton());
  await waitFor(() => expect(combo()).toHaveFocus());
  find("studio bright");
  await probe(false);
  expect(fireEvent.keyDown(combo(), { key: "Escape", isComposing: true })).toBe(true);
  expect(combo()).toHaveValue("studio bright");
  expect(combo()).toHaveFocus();
  await probe(false);
  key("Escape");
  await probe(true);
  fireEvent.click(addButton());
  await probe(false);
  editor.unmount();
  await probe(true);
  expect(requests()).toEqual([]);
});

it("adopts an already approved terminal edit without dispatching a stale picker choice", async () => {
  const probe = await mountTerminal();
  render(() => <ClipEditor />);
  await probe(true);
  fireEvent.click(addButton());
  find("OpenSynth");
  const input = combo();
  const publish = listenMock.mock.calls.find(([name]) => name === "agent_project_changed")![1];
  publish({ payload: { snapshot: fixture(11, true), replaces_document: false } });
  expect(store.documentRevision()).toBe(11);
  fireEvent.keyDown(input, { key: "Enter" });
  expect(requests()).toEqual([]);
});

it("does not dispatch after the target changes or a draft starts", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  const old = combo();
  store.setSelectedPlacementId(3);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(old, { key: "Enter" });
  fireEvent.click(addButton());
  store.editDraft("pending");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(addButton()).toBeDisabled();
  expect(requests()).toEqual([]);
});

it("ignores double activation and a late success for another document with the same IDs", async () => {
  let finish!: (value: ReturnType<typeof fixture>) => void;
  add = () => new Promise(resolve => { finish = resolve; });
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  key("Enter");
  key("Enter");
  expect(requests()).toHaveLength(1);
  store.applyExternalSnapshot(fixture(12, false, 12), true);
  finish(fixture(11, true));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(store.selectedClipPart()?.part).toBe(5);
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
});

it("follows the new instrument after an isolated copy and leaves the other placement intact", async () => {
  add = async () => {
    const next = fixture(11);
    const shared = next.authored.project.clips[0];
    const copy = { ...fixture(11, true).authored.project.clips[0], id: 22, name: "Independent" };
    next.authored.project.clips = [shared, copy];
    next.authored.project.tracks[0].placements[0].content.Shared = { id: 22, name: copy.name };
    return next;
  };
  render(() => <ClipEditor />);
  fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "occurrence" } });
  fireEvent.click(addButton());
  find("Keys Demo");
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()[0].scope).toBe("occurrence");
  expect(store.selectedClipPart()).toMatchObject({ clip: 22, part: 7, placement: 2 });
  store.setSelectedPlacementId(3);
  expect(store.selectedClipPart()).toMatchObject({ clip: 8, part: 5, placement: 3 });
  expect(screen.queryByRole("button", { name: /^Added/ })).toBeNull();
});

it("does not offer instrument insertion on a sample placement", () => {
  const snapshot = fixture(11);
  const project = snapshot.authored.project;
  const sample = { ...project.clips[0], content: { Sample: { sample: "file.wav" } } };
  const updated = { ...snapshot, authored: {
    ...snapshot.authored, project: { ...project, clips: [sample] },
  } };
  store.applyPreviewSnapshot(updated);
  render(() => <><ClipTimeline /><ClipEditor /><ContextMenuLayer /></>);
  const block = document.querySelector<HTMLButtonElement>('[data-placement="2"]')!;
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(true);
  fireEvent.keyDown(block, { key: "F10", shiftKey: true });
  expect(screen.queryByText("Add instrument")).toBeNull();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_instrument_sources")).toBe(false);
});

it("localizes the primary picker controls", () => {
  for (const id of LOCALES) {
    for (const key of ["clipEditor.instrumentPreset", "clipEditor.addInstrument", "clipEditor.create",
      "clipEditor.reuse", "clipEditor.missingSource", "clipEditor.initial", "clipEditor.synthKit", "clipEditor.linkedAdd"] as const)
      expect(i18n.has(id, key)).toBe(true);
  }
});

it("inherits the current edit scope and restores the clicked opener without relying on browser focus", async () => {
  render(() => <ClipEditor />);
  fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "linked" } });
  const opener = addButton();
  fireEvent.click(opener);
  await waitFor(() => expect(combo()).toHaveFocus());
  expect(screen.getByRole("checkbox", { name: /all 2 placements/ })).toBeChecked();
  key("Escape");
  expect(opener).toHaveFocus();
});
