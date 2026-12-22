import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { ClipTimeline } from "../../components/ClipTimeline";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { store } from "../../stores/project";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import { panelStore } from "../../stores/panels";
import { i18n, LOCALES } from "../../stores/i18n";
import { invokeMock, listenMock, makeSavedFile, makeSnapshot } from "../setup";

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
      { id: 13, name: "Rhythm", source: { Kit: {
        pads: [{ name: "Kick", note: { note: "C", octave: 2, accidental: "Sharp" } }],
      } }, effects: [] },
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

it("adds an instrument directly to an unplaced definition", async () => {
  const unplaced = (revision: number, added = false) => {
    const snapshot = fixture(revision, added);
    snapshot.authored.project.tracks.length = 0;
    return snapshot;
  };
  expect(store.applyExternalSnapshot(unplaced(11), true)).toBe(true);
  add = async () => unplaced(12, true);
  render(() => <ClipEditor />);
  expect(store.openClipDefinition(8)).toBe(true);
  fireEvent.click(addButton());
  await waitFor(() => expect(combo()).toHaveFocus());
  expect(screen.queryByRole("checkbox", { name: /placements/ })).toBeNull();
  fireEvent.click(screen.getByRole("option", { name: /Keys.*Demo.*FX 1/ }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toEqual([{
    clip_id: 8, scope: "definition", source: { kind: "reuse", preset_id: 12 },
    base: { document_start: 3, revision: 11, save_epoch: 4, content_epoch: 12 },
  }]);
  expect(store.selectedClipPart()).toMatchObject({ clip: 8, part: 7, placement: null });
  expect(screen.getByRole("region", { name: i18n.t("clipEditor.title") })).toHaveFocus();
  expect(store.authoredRows()).toEqual([]);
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

it("keeps the keyboard choice when the pointer hovers another option and submits it on Enter", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(addButton());
  await screen.findByRole("option", { name: /Verified piano/ });
  const selected = () => screen.getAllByRole("option").filter(entry => entry.getAttribute("aria-selected") === "true");
  const first = selected()[0];
  const hovered = screen.getByRole("option", { name: /Rhythm/ });
  expect(hovered).not.toBe(first);
  for (const type of ["pointerOver", "pointerEnter", "pointerMove", "mouseOver", "mouseMove"] as const) fireEvent[type](hovered);
  expect(selected()).toEqual([first]);
  expect(combo()).toHaveAttribute("aria-activedescendant", first.id);
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toHaveLength(1);
  expect(requests()[0].source).not.toEqual({ kind: "reuse", preset_id: 13 });
});

it("localizes the SoundFont program and effect count details", async () => {
  i18n.setLocale("zh-Hans");
  render(() => <ClipEditor />);
  fireEvent.click(screen.getByRole("button", { name: i18n.t("clipEditor.addInstrument") }));
  const program = await screen.findByRole("option", { name: /Verified piano/ });
  expect(program.querySelector("small")).toHaveTextContent("SoundFont 音色 · #1");
  expect(screen.getByRole("option", { name: /^Keys.*Demo/ }).querySelector("small")?.textContent).toMatch(/ · 效果器 1$/);
  expect(screen.getByRole("listbox").textContent).not.toMatch(/FX 1|SoundFont · #/);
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
      "clipEditor.changePreset", "clipEditor.presetKeeps", "clipEditor.presetPlayback", "clipEditor.presetIncompatible", "clipEditor.presetBound",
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

const swapButton = () => screen.getByRole("button", { name: "Change preset · Original" });
const swaps = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_replace_preset").map(([, args]) => args.request);

it.each(["linked", "occurrence"])("changes the sound on the existing %s performance without adding a part", async scope => {
  render(() => <ClipEditor />);
  const next = fixture(11);
  next.dsl_source = "changed preset";
  const clip = next.authored.project.clips[0];
  const part = clip.content.Instrument.instruments[0];
  if (scope === "linked") {
    part.preset = "Keys";
  } else {
    const copy = { ...clip, name: "Phrase copy", id: 30, content: {
      Instrument: { instruments: [{ ...part, id: 31, preset: "Keys" }] },
    } };
    next.authored.project.clips.push(copy);
    next.authored.project.tracks[0].placements[0].content.Shared = { name: copy.name, id: copy.id };
  }
  fireEvent.click(swapButton());
  const dialog = screen.getByRole("dialog", { name: "Change preset" });
  expect(dialog).toHaveTextContent(i18n.t("clipEditor.presetKeeps"));
  const projectGroup = within(dialog).getByRole("group", { name: /This project/ });
  expect(projectGroup).toBeVisible();
  expect(within(dialog).getByRole("group", { name: /Create from/ })).toBeVisible();
  expect(within(projectGroup).getByRole("option", { name: /^Keys/ })).toHaveTextContent("FX 1");
  expect(within(projectGroup).getByRole("option", { name: /^Bells/ })).toHaveAttribute("aria-disabled", "true");
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "clip_instrument_sources")).toBe(true);
  if (scope === "occurrence") fireEvent.click(within(dialog).getByRole("checkbox"));
  invokeMock.mockResolvedValueOnce(next);
  find("keys");
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(swaps()).toEqual([{
    base: { document_start: 3, revision: 10, save_epoch: 4, content_epoch: 11 },
    placement_id: 2, clip_id: 8, instrument_id: 5, from_preset_id: 11, preset_id: 12, scope,
  }]);
  expect(requests()).toHaveLength(0);
  expect(store.selectedClipPart()).toMatchObject({ placement: 2, name: "Original", part: scope === "linked" ? 5 : 31 });
  expect(storage.get("opencompose.instrument-picker.recent")).toContain("Keys");
  expect(document.querySelector(".clip-editor")).toHaveFocus();
});

it("leaves the current performance and reuse history intact on cancellation, refusal and stale work", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const stale = within(screen.getByRole("dialog")).getByRole("option", { name: /^Keys/ });
  key("Escape");
  expect(swapButton()).toHaveFocus();
  expect(swaps()).toHaveLength(0);
  fireEvent.click(swapButton());
  invokeMock.mockRejectedValueOnce({ code: "clip.preset_bound" });
  key("Enter");
  expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("clipEditor.presetBound"));
  expect(combo()).toHaveFocus();
  expect(store.documentRevision()).toBe(10);
  const next = within(screen.getByRole("dialog")).getByRole("option", { name: /^Keys/ });
  store.applyExternalSnapshot(fixture(12, false, 12), true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.click(next);
  fireEvent.click(stale);
  expect(swaps()).toHaveLength(1);
  expect(requests()).toHaveLength(0);
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
});

it("marks current and incompatible presets with explicit reasons instead of hiding them", async () => {
  const project = fixture(13);
  project.authored.project.presets.splice(1, 1);
  store.applyExternalSnapshot(project, true);
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const dialog = within(screen.getByRole("dialog"));
  const projectGroup = within(dialog.getByRole("group", { name: /This project/ }));
  const currentOpt = projectGroup.getByRole("option", { name: /^Bells/ });
  const kitOpt = projectGroup.getByRole("option", { name: /^Rhythm/ });
  expect(currentOpt).toHaveAttribute("aria-disabled", "true");
  expect(currentOpt).toHaveAttribute("data-status", "current");
  expect(kitOpt).toHaveAttribute("aria-disabled", "true");
  expect(kitOpt).toHaveAttribute("data-status", "incompatible");
  fireEvent.click(kitOpt);
  expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("clipEditor.presetIncompatible"));
  expect(swaps()).toHaveLength(0);
});

it.each(["inverse", "save", "part", "draft"])("drops a preset choice after a same-revision %s change", async reason => {
  invokeMock.mockResolvedValueOnce(fixture(10, true));
  await store.initProject();
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const old = combo();
  if (reason === "inverse") {
    expect(store.applyExternalSnapshot({ ...fixture(10, true), content_epoch: 13 })).toBe(true);
  } else if (reason === "save") {
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile("/music/Demo.ocp"), revision: 10, save_epoch: 5 });
    expect(await store.saveFile()).toBe(true);
  } else if (reason === "part") {
    fireEvent.click(screen.getByRole("button", { name: /^Added/ }));
  } else store.editDraft("pending");
  fireEvent.keyDown(old, { key: "Enter" });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(swaps()).toHaveLength(0);
  expect(store.documentRevision()).toBe(10);
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
});

it("keeps a newer edit and its selection when the preset reply arrives late", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  let finish!: (snapshot: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  key("Enter");
  key("Enter");
  expect(swaps()).toHaveLength(1);
  const current = fixture(12, true);
  current.dsl_source = "newer edit";
  expect(store.applyExternalSnapshot(current)).toBe(true);
  store.setSelectedPlacementId(2);
  fireEvent.click(screen.getByRole("button", { name: /^Added/ }));
  const late = fixture(11);
  late.authored.project.clips[0].content.Instrument.instruments[0].preset = "Keys";
  finish(late);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(store.documentRevision()).toBe(12);
  expect(store.selectedClipPart()).toMatchObject({ part: 7, name: "Added" });
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
});

it("classifies kit recipes by compatibility and opens inline pad mapping when pads differ", async () => {
  const snapshot = fixture(11);
  snapshot.authored.project.clips[0].content.Instrument.instruments[0].preset = "Rhythm";
  const kit = (id: number, name: string, note: string, accidental: string, pad = "Kick") => ({
    id, name, source: { Kit: { pads: [{ name: pad, note: { note, octave: 2, accidental } }] } }, effects: [],
  });
  snapshot.authored.project.presets.push(
    kit(14, "Compatible", "D", "Flat"),
    kit(15, "Different key", "D", "Natural"), kit(16, "Different pad", "C", "Sharp", "Hat"));
  store.applyExternalSnapshot(snapshot, true);
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const dialog = within(screen.getByRole("dialog"));
  const projectGroup = within(dialog.getByRole("group", { name: /This project/ }));
  const opts = projectGroup.getAllByRole("option");
  expect(opts[0]).toHaveTextContent("Compatible");
  expect(opts[0]).toHaveAttribute("data-status", "compatible");
  const diffPad = projectGroup.getByRole("option", { name: /^Different pad/ });
  expect(diffPad).toHaveAttribute("data-status", "needs_mapping");

  // Selecting a kit that needs mapping opens the inline pad mapping confirmation step.
  fireEvent.click(diffPad);
  expect(await screen.findByText(/Map kit pads · Different pad/)).toBeVisible();
  expect(screen.getByRole("combobox", { name: "Kick" })).toHaveValue("Hat");
  // Pressing Escape leaves mapping back to search without committing.
  fireEvent.keyDown(document, { key: "Escape" });
  expect(swaps()).toEqual([]);

  // Re-open mapping and confirm submits explicit pad_map.
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("option", { name: /^Different pad/ }));
  const next = fixture(12);
  next.authored.project.clips[0].content.Instrument.instruments[0].preset = "Different pad";
  invokeMock.mockResolvedValueOnce(next);
  fireEvent.click(screen.getByRole("button", { name: "Replace preset" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(swaps()[0]).toMatchObject({
    instrument_id: 5, from_preset_id: 13,
    source: { kind: "reuse", preset_id: 16 },
    pad_map: { Kick: "Hat" },
  });
});

it("creates a new preset directly from Change preset and copies presets from another project", async () => {
  const baseImpl = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_external_project_presets") {
      return {
        project_name: "OtherSong",
        path: "/music/OtherSong.ocp",
        presets: [
          { name: "WarmPad", kind: "device", detail: "OpenSynth", effect_count: 1, assets: [], missing_assets: [] },
          { name: "BrokenSample", kind: "device", detail: "missing.wav", effect_count: 0,
            assets: [{ field: "file", path: "missing.wav", exists: false }], missing_assets: ["missing.wav"] },
        ],
      };
    }
    return baseImpl(command, args);
  });

  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const dialog = within(screen.getByRole("dialog"));
  // Change preset offers Create from -> OpenSynth directly.
  const createGroup = within(dialog.getByRole("group", { name: /Create from/ }));
  const next = fixture(11);
  next.authored.project.clips[0].content.Instrument.instruments[0].preset = "OpenSynth";
  invokeMock.mockResolvedValueOnce(next);
  fireEvent.click(createGroup.getByRole("option", { name: /^OpenSynth/ }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(swaps()[0]).toMatchObject({
    instrument_id: 5, from_preset_id: 11, source: { kind: "synth" }, scope: "linked",
  });
  expect(requests()).toHaveLength(0);
});

it("changes a non-default part in the selected scope without moving the live pick on success", async () => {
  invokeMock.mockResolvedValueOnce(fixture(10, true));
  await store.initProject();
  render(() => <ClipEditor />);
  fireEvent.click(screen.getByRole("button", { name: /^Added/ }));
  fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "occurrence" } });
  fireEvent.click(screen.getByRole("button", { name: "Change preset · Added" }));
  expect(screen.getByRole("checkbox")).not.toBeChecked();
  fireEvent.click(screen.getByRole("checkbox"));
  let finish!: (snapshot: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  key("Enter");
  expect(swaps()[0]).toMatchObject({ instrument_id: 7, from_preset_id: 12, preset_id: 11, scope: "linked" });
  fireEvent.click(screen.getByRole("button", { name: /^Original/ }));
  const changed = fixture(11, true);
  changed.authored.project.clips[0].content.Instrument.instruments[1].preset = "Bells";
  finish(changed);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(store.documentRevision()).toBe(11);
  expect(store.selectedClipPart()).toMatchObject({ part: 5, name: "Original" });
  expect(screen.getByRole("button", { name: /^Added/ })).toHaveTextContent("Bells");
});

it("keeps modified keys and repeated Enter out of preset choices and explains a playback refusal", async () => {
  const project = fixture(11);
  project.authored.project.presets.push({ ...project.authored.project.presets[1], id: 14, name: "Piano" });
  store.applyExternalSnapshot(project, true);
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const active = () => combo().getAttribute("aria-activedescendant");
  const initial = active();
  for (const modifiers of [{ ctrlKey: true }, { altKey: true }, { metaKey: true }, { shiftKey: true }]) {
    fireEvent.keyDown(combo(), { key: "ArrowDown", ...modifiers });
    expect(active()).toBe(initial);
    fireEvent.keyDown(combo(), { key: "Enter", ...modifiers });
  }
  fireEvent.keyDown(combo(), { key: "Enter", repeat: true });
  expect(swaps()).toEqual([]);
  key("ArrowDown");
  expect(active()).not.toBe(initial);
  invokeMock.mockRejectedValueOnce({ code: "clip.playback", message: "Unsupported fade" });
  key("Enter");
  expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("clipEditor.presetPlayback"));
  expect(swaps()[0].preset_id).toBe(14);
  expect(store.documentRevision()).toBe(11);
  expect(storage.has("opencompose.instrument-picker.recent")).toBe(false);
});

function performanceClip(offset: number, changed: boolean) {
  const clip = fixture(10, true).authored.project.clips[0];
  const parts = clip.content.Instrument.instruments;
  const notes = (pitches: string[]) => ({ Notes: {
    pitches: pitches.map(note => ({ note, octave: 4, accidental: "Natural" })), performance: { velocity: 80 },
  } });
  for (const part of parts) part.id += offset;
  if (changed) parts[1].preset = "Bells";
  Object.assign(parts[1], { events: [
    { id: 21 + offset, kind: notes(["A"]) },
    { id: 22 + offset, kind: { Rest: { duration: { num: 1, den: 2 } } } },
    { id: 23 + offset, kind: notes(["C", "E"]) },
  ] });
  return { ...clip, id: clip.id + offset, name: offset ? "Phrase copy" : clip.name };
}

it.each(["linked", "occurrence"])("retains the live chord member on a later part after a %s swap", async scope => {
  const before = fixture(11, true);
  before.authored.project.clips[0] = performanceClip(0, false);
  store.applyExternalSnapshot(before, true);
  render(() => <ClipEditor />);
  fireEvent.click(screen.getByRole("button", { name: /^Added/ }));
  fireEvent.keyDown(screen.getByRole("button", { name: /^A4 ·/ }), { key: "End" });
  const member = () => screen.getByRole("button", { name: /^E4 ·/ });
  expect(member()).toHaveAttribute("aria-pressed", "true");
  fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: scope } });
  fireEvent.click(screen.getByRole("button", { name: "Change preset · Added" }));
  const after = fixture(12, true);
  const project = after.authored.project;
  const offset = scope === "linked" ? 0 : 100;
  const changed = performanceClip(offset, true);
  project.clips = offset ? [performanceClip(0, false), changed] : [changed];
  project.tracks[0].placements[0].content.Shared = { id: changed.id, name: changed.name };
  const empty = { length: 0, changed: [] };
  const retain = (length: number) => ({ length, changed: [] });
  invokeMock.mockResolvedValueOnce({
    ...after,
    dsl_source: "\n// new preset",
    project: { ...after.project, presets: [] },
    authored: { ...after.authored, project: { ...project, clips: [changed], presets: [], tracks: offset ? project.tracks : [] } },
    edit_patch: {
      base: { document_start: 3, revision: 11, content_epoch: 12, save_epoch: 4 },
      prefix: before.dsl_source.length, suffix: 0, audio: empty, audio_clips: [],
      authored: {
        tracks: { length: 1, changed: offset ? [0] : [] },
        definitions: { length: offset ? 2 : 1, changed: [offset ? 1 : 0] },
        presets: retain(3), buses: empty,
      },
      score: { tracks: empty, definitions: empty, presets: retain(1), buses: empty },
    },
  });
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(swaps()[0]).toMatchObject({ scope, instrument_id: 7 });
  expect(member()).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByLabelText("MIDI pitch")).toHaveValue(64);
  invokeMock.mockResolvedValueOnce({ ...after, revision: 13, content_epoch: 14 });
  fireEvent.keyDown(member(), { key: "ArrowUp" });
  const edits = invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_notes");
  expect(edits[0][1].request).toMatchObject({ instrument_id: 7 + offset, change: { event_id: 23 + offset, member: 1 } });
  await waitFor(() => expect(store.documentRevision()).toBe(13));
});

it("leaves the insertion intact when the timeline shortcut or a stale picker tries to add or replace", async () => {
  render(() => <><ClipTimeline /><ClipEditor /></>);
  fireEvent.click(swapButton());
  const stale = combo();
  fireEvent.click(screen.getByRole("button", { name: "Insert note" }));
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  const block = document.querySelector<HTMLButtonElement>('[data-placement="2"]')!;
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(true);
  expect(addButton()).toBeDisabled();
  expect(swapButton()).toBeDisabled();
  expect(screen.getByLabelText("MIDI pitch")).toHaveValue(60);
  fireEvent.keyDown(screen.getByLabelText("MIDI pitch"), { key: "Escape" });
  expect(swaps()).toEqual([]);
  expect(requests()).toEqual([]);
  expect(addButton()).toBeEnabled();
  expect(swapButton()).toBeEnabled();
  fireEvent.click(addButton());
  await waitFor(() => expect(combo()).toHaveFocus());
  key("Escape");
});

it("reserves both dock buttons and timeline entry points during a pending route removal", async () => {
  render(() => <><ClipTimeline /><ClipEditor /><ContextMenuLayer /></>);
  let finish!: (snapshot: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  fireEvent.click(screen.getByRole("button", { name: /^Remove send to Master/ }));
  expect(store.clipMenuPending()).toBe(true);
  expect(addButton()).toBeDisabled();
  expect(swapButton()).toBeDisabled();
  const block = document.querySelector<HTMLButtonElement>('[data-placement="2"]')!;
  fireEvent.keyDown(block, { key: "F10", shiftKey: true });
  expect(await screen.findByRole("menuitem", { name: "Add instrument" })).toHaveAttribute("aria-disabled", "true");
  closeContextMenu();
  expect(fireEvent.keyDown(block, { key: "Tab" })).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "clip_instrument_sources")).toBe(false);

  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.clips[0].content.Instrument.instruments[0], { main_mix: { routes: { Explicit: [] } } });
  finish(snapshot);
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(addButton()).toBeEnabled();
  expect(swapButton()).toBeEnabled();
  expect(fireEvent.keyDown(document.querySelector('[data-placement="2"]')!, { key: "Tab" })).toBe(false);
  await waitFor(() => expect(combo()).toHaveFocus());
  key("Escape");
});

it("invalidates an open preset picker during a pending route removal and allows retry after refusal", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(swapButton());
  const stale = combo();
  let refuse!: (reason: Error) => void;
  invokeMock.mockImplementationOnce(() => new Promise((_, reject) => { refuse = reject; }));
  fireEvent.click(screen.getByRole("button", { name: /^Remove send to Master/ }));
  expect(store.clipMenuPending()).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  expect(swaps()).toEqual([]);
  refuse(new Error("Route refused"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Route refused");
  fireEvent.click(swapButton());
  await waitFor(() => expect(combo()).toHaveFocus());
  key("Escape");
});
