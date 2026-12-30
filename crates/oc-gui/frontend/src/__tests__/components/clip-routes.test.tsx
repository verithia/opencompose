import { effectChainLookup, indexEffectPorts, type Preset } from "../../utils/clipMusic";
import { CLIP_CONTROLS } from "../../data/clipControls.gen";
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { closeContextMenu, ContextMenuLayer } from "../../components/ContextMenu";
import { i18n, LOCALES } from "../../stores/i18n";
import type { BusRouteOption, ClipBase, DetectorReceiver, DetectorRouteOption, RouteOptionsRequest } from "../../stores/projectApi";
import { store } from "../../stores/project";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import { synthPointer as pointer } from "../helpers/synthRange";
import { invokeMock, listenMock, makeSnapshot } from "../setup";

const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const keyReturn = { Sidechain: { owner: { Clip: { clip: "Song", instrument: "Keys", output: "Main" } },
  effect: { Label: "comp" }, input: 1 } };
const route = (destination: unknown) => ({ routes: { Explicit: [{ destination }] } });
const fixture = (revision = 10, start = 3) => {
  const score = {
    instruments: [{ id: 21, name: "Keys", preset: "Synth", main_mix: { gain: { Db: -3.14159265359 } }, events: [] }],
    outputs: [
      { id: 33, instrument: 21, selector: { Output: 2 }, mix: { routes: { Explicit: [] } } },
      { id: 34, instrument: 21, selector: { Output: 3 }, mix: route({ Bus: "Room" }) },
    ],
  };
  const project = {
    clips: [{ id: 8, name: "Song", content: { Instrument: score } }],
    tracks: [{ id: 1, name: "Keys", placements: [1, 2].map(bar => ({
      id: bar + 1, pass: { start: at(bar), end: at(bar + 1) }, content: { Shared: { id: 8, name: "Song" } },
    })) }],
    presets: [{ id: 11, name: "Synth", source: { Device: { kind: "Clap", plugin: "Keys" } } }],
    buses: [
      { id: 12, name: "Room", mix: route({ Bus: "Return" }), effects: [
        { id: 20, label: "trim", device: "Gain" }, { id: 22, label: "duck", device: "Compression" },
      ] },
      { id: 13, name: "Return", effects: [] },
      { id: 14, name: "Feedback", mix: route(keyReturn), effects: [] },
      { id: 15, name: "Via feedback", mix: route({ Bus: "Feedback" }), effects: [] },
    ],
  };
  return { ...makeSnapshot(), revision, content_epoch: revision + 1, document_start: start,
    save_epoch: 4, authored: { project, playback_gap: null } };
};
const requests = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_edit_output").map(([, args]) => args.request);
const button = (name: RegExp) => screen.getByRole("button", { name });
const localScope = () => fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "occurrence" } });
const add = () => button(/^Add send target/);
const input = () => screen.getByRole("combobox", { name: "Connection target" });
const search = (value: string) => fireEvent.input(input(), { target: { value } });
const key = (key: string) => fireEvent.keyDown(input(), { key });
let edit: () => Promise<ReturnType<typeof fixture>>;
type OptionsRequest = RouteOptionsRequest & { base: ClipBase };
const optionsRequest = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_route_options").at(-1)?.[1].request;
const option = (name: RegExp) => screen.findByRole("option", { name });

function nativeOptions(request: OptionsRequest) {
  // Fixtures describe IPC answers. The graph and retarget policy are exercised
  // by the native tests. These tests exercise target labels and user intents.
  const disconnected = request.output_id === 33;
  const master: BusRouteOption = { to: { kind: "master" },
    refusal: disconnected || request.replace != null ? null : "duplicate" };
  const buses = (store.authored()!.project as ReturnType<typeof fixture>["authored"]["project"]).buses;
  const choices: BusRouteOption[] = buses.map(bus => ({
    to: { kind: "bus", bus_id: bus.id },
    refusal: !disconnected && [14, 15].includes(bus.id) ? "feedback" : null,
  }));
  const detectors: DetectorRouteOption[] = buses.some(bus => bus.id === 12) ? [{
    receiver: { kind: "bus", bus_id: 12, effect_id: 22 },
    owner: { Bus: "Room" }, slot: 1, label: "duck", refusal: null,
  }] : [];
  return { base: request.base, choices: [master, ...choices], detectors };
}

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  edit = async () => fixture(11);
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") return nativeOptions(args.request);
    if (command === "get_project") return fixture();
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_edit_output") return edit();
    if (command === "terminal_edit_answer") return null;
    throw new Error("Unexpected command " + command);
  });
  await store.initProject();
  store.setSelectedPlacementId(2);
  render(() => <ClipEditor />);
});
afterEach(() => { closeContextMenu(false); cleanup(); store.editDraft(store.dslSource()); i18n.setLocale("en"); });

it("shows the existing graph, skips duplicate, feedback and unsupported inputs, and restores focus", async () => {
  const opener = add();
  fireEvent.click(opener);
  await waitFor(() => expect(input()).toHaveFocus());
  const list = within(screen.getByRole("listbox"));
  expect(screen.getByRole("dialog")).toHaveTextContent("→ Master");
  expect(await option(/^Bus · Room · → Bus · Return/)).toBeVisible();
  expect(list.queryByRole("option", { name: /^Master/ })).toBeNull();
  expect(list.queryByRole("option", { name: /feedback/i })).toBeNull();
  expect(list.queryByRole("option", { name: /trim/ })).toBeNull();
  key("PageDown");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName(/Room, sidechain input for slot 2, duck/);
  key("Escape");
  expect(opener).toHaveFocus();
  expect(requests()).toEqual([]);
});

it("adds the selected authored detector port with its guarded receiver identity", async () => {
  const native = fixture(11);
  Object.assign(native.authored.project.buses[0].effects[1], { device: { Plugin: "clap:org.opencompose.ducker" } });
  store.applyPreviewSnapshot(native);
  edit = async () => fixture(12);
  const previous = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_detector_ports") return ["External key", "Auxiliary key"];
    return previous(command, args);
  });
  fireEvent.click(add());
  const option = await screen.findByRole("option", { name: /^Room, sidechain input for slot 2, duck/ });
  fireEvent.click(option);
  fireEvent.change(await screen.findByRole("combobox", { name: "Key input" }), { target: { value: "2" } });
  fireEvent.click(button(/^Connect sidechain$/));
  await waitFor(() => expect(requests()).toHaveLength(1));
  const receiver = { kind: "bus", bus_id: 12, effect_id: 22 };
  expect(requests()[0]).toMatchObject({ placement_id: 2, instrument_id: 21,
    action: { kind: "add", to: { kind: "detector", receiver, input: 2, port_label: "Auxiliary key" } } });
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_detector_ports")?.[1])
    .toMatchObject({ request: { base: { document_start: 3, revision: 11, content_epoch: 12, save_epoch: 4 }, receiver } });
});

it("sends a clip output to the master insert's selected key input", async () => {
  const native = fixture(11);
  Object.assign(native.authored.project, { master: { effects: [
    { id: 27, label: "Duck", device: { Plugin: "clap:org.opencompose.master" } },
  ] } });
  store.applyPreviewSnapshot(native);
  edit = async () => fixture(12);
  const previous = invokeMock.getMockImplementation()!;
  const receiver: DetectorReceiver = { kind: "master", effect_id: 27 };
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") {
      const result = nativeOptions(args.request);
      result.detectors.push({ receiver, owner: "Master", slot: 0, label: "Duck", refusal: null });
      return result;
    }
    if (command === "clip_detector_ports") {
      expect(args).toMatchObject({ request: { receiver, base: { revision: 11 } } });
      return ["External key", "Auxiliary key"];
    }
    return previous(command, args);
  });
  fireEvent.click(add());
  fireEvent.click(await screen.findByRole("option", { name: /^Master, sidechain input for slot 1, Duck/ }));
  fireEvent.change(await screen.findByRole("combobox", { name: "Key input" }), { target: { value: "2" } });
  fireEvent.click(button(/^Connect sidechain$/));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ placement_id: 2, action: {
    kind: "add", to: { kind: "detector", receiver, input: 2, port_label: "Auxiliary key" },
  } });
});

it.each([
  { selector: { Output: 2 }, label: "out2" },
  { selector: { Port: "Snare" }, label: "Snare" },
])("routes to a detector on the selected $label instrument output", async ({ selector, label }) => {
  const update = fixture(11);
  const score = update.authored.project.clips[0].content.Instrument;
  Object.assign(score.outputs[0], { selector });
  Object.assign(update.authored.project.presets[0], { effects: [{ selector, chain: [
    { id: 45, label: "Aux compressor", device: "Compression" },
  ] }] });
  store.applyPreviewSnapshot(update);
  edit = async () => fixture(12);
  const previous = invokeMock.getMockImplementation()!;
  const receiver: DetectorReceiver = { kind: "clip", clip_id: 8, instrument_id: 21, output_id: 33, preset_id: 11, effect_id: 45 };
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") {
      const result = nativeOptions(args.request);
      result.detectors.push({ receiver, owner: { Clip: { clip: "Song", instrument: "Keys", output: selector } },
        slot: 0, label: "Aux compressor", refusal: null });
      return result;
    }
    if (command === "clip_detector_ports") {
      expect(args).toMatchObject({ request: { receiver, base: { revision: 11 } } });
      return ["External key"];
    }
    return previous(command, args);
  });
  fireEvent.click(add());
  fireEvent.click(await screen.findByRole("option", {
    name: new RegExp(`^Song / Keys / ${label}, sidechain input for slot 1, Aux compressor`),
  }));
  await screen.findByRole("option", { name: "External key" });
  fireEvent.click(button(/^Connect sidechain$/));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ placement_id: 2, action: {
    kind: "add", to: { kind: "detector", receiver, input: 1, port_label: "External key" },
  } });
});

it.each([
  { selector: "Main", output_id: undefined },
  { selector: { Output: 3 }, output_id: 34 },
])("opens the hosted insert picker from authored output $selector", async ({ selector, output_id }) => {
  const update = fixture(11);
  Object.assign(update.authored.project.presets[0], { effects: [{ selector, chain: [
    { id: 45, label: "Tone filter", device: { Plugin: "clap:org.opencompose.filter" } },
  ] }] });
  store.applyPreviewSnapshot(update);
  const previous = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "open_insert_automation_controls")
      return { session: 87, controls: [{ id: 3, title: "Cutoff" }], editor_open: false, has_editor: true };
    if (command === "create_insert_automation_clip") return fixture(12);
    if (command === "close_insert_automation_editor") return;
    return previous(command, args);
  });
  if (output_id !== undefined) fireEvent.click(button(/^out3/));
  const slot = screen.getByText("Tone filter · 1").closest("details")!;
  slot.open = true;
  fireEvent.click(within(slot).getByRole("button", { name: "List automation parameters" }));
  fireEvent.change(await within(slot).findByRole("combobox", { name: "Automation parameter" }), { target: { value: "3" } });
  fireEvent.click(within(slot).getByRole("button", { name: "Create automation clip" }));
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  const open = invokeMock.mock.calls.find(([command]) => command === "open_insert_automation_controls")?.[1];
  expect(open).toMatchObject({ authored: { kind: "clip", preset_id: 11, effect_id: 45,
    target: { placement_id: 2, clip_id: 8, instrument_id: 21, base: { revision: 11 } } }, editor: false });
  expect(open.authored.output_id).toBe(output_id);
  expect(invokeMock.mock.calls.find(([command]) => command === "create_insert_automation_clip")?.[1])
    .toMatchObject({ request: { session: 87, parameter: 3 } });
});

it("keeps a route search usable when an admitted replacement fails", async () => {
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());
  await option(/^Bus · Return/);
  search("Return");
  const owner = store.beginDocumentDecision()!;
  const identity = store.documentIdentity();
  const opening = store.confirmDiscardChanges(owner);
  store.answerUnsavedPrompt("discard");
  expect(await opening).toBe(true);
  const previous = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_project") throw new Error("Open failed");
    return previous(command, args);
  });
  try {
    expect(await store.openFile("/next.ocp", owner)).toBe(false);
  } finally { owner.release(); }
  expect(store.documentIdentity()).toBe(identity);
  expect(input()).toHaveValue("Return");
  expect(input()).toHaveFocus();
  key("Enter");
  await waitFor(() => expect(requests()).toHaveLength(1));
});

it("reconnects a disconnected auxiliary output after switching shared placement", async () => {
  fireEvent.click(button(/^out2/));
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "3" } });
  expect(screen.getByText("Disconnected")).toBeVisible();
  fireEvent.click(add());
  await waitFor(() => expect(screen.getByRole("option", { name: /^Bus · Feedback/ })).toBeVisible());
  fireEvent.click(screen.getByRole("option", { name: /^Master/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ placement_id: 3, output_id: 33, scope: "linked",
    action: { kind: "add", to: { kind: "master" } } });
});

it("localizes a refused level from its code and takes the dial ranges from the schema", async () => {
  edit = async () => { throw { code: "clip.level_range", message: "untranslated backend text" }; };
  const output = button(/^Level · out1$/);
  fireEvent.keyDown(output, { key: "End" });
  expect(await screen.findByRole("alert")).toHaveTextContent("Choose a level within the fader's range.");
  expect(requests()).toMatchObject([{ action: { kind: "gain", db: CLIP_CONTROLS.outputGainDb.max } }]);
  fireEvent.keyDown(button(/^Send level to Master$/), { key: "End" });
  await waitFor(() => expect(requests()).toHaveLength(2));
  expect(requests()[1]).toMatchObject({ action: { kind: "level", index: 0, db: CLIP_CONTROLS.sendLevelDb.max } });
});

it("keeps a rejected retarget open and retries with a single send replacement", async () => {
  edit = async () => { throw { code: "authored.routing_cycle", message: "Feedback" }; };
  fireEvent.click(button(/^out3/));
  fireEvent.click(button(/^Connection target/));
  search("Return");
  await option(/^Bus · Return/);
  key("Enter");
  expect(await screen.findByRole("alert")).toHaveTextContent("Feedback");
  expect(store.documentRevision()).toBe(10);
  expect(button(/^out3/)).toHaveAttribute("aria-pressed", "true");
  edit = async () => fixture(11);
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()[1]).toMatchObject({ output_id: 34, action: {
    kind: "retarget", index: 0, to: { kind: "bus", bus_id: 13 },
  } });
});

it("shows and submits linked ownership after a named clip loses its other placement", async () => {
  localScope();
  const doc = fixture(11);
  doc.authored.project.tracks[0].placements.pop();
  store.applyPreviewSnapshot(doc);
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  fireEvent.click(add());
  expect(screen.getByRole("dialog")).toHaveAccessibleDescription("Shared clip · 1 placement");
  search("room");
  await option(/^Bus · Room/);
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ scope: "linked", placement_id: 2, clip_id: 8 }]);
});

it("removes the implicit master without submitting a replacement", () => {
  const remove = button(/^Remove send to Master/);
  expect(remove).toHaveAttribute("title", remove.getAttribute("aria-label"));
  fireEvent.click(remove);
  expect(requests()[0].action).toEqual({ kind: "remove", index: 0 });
});

it("centers unity for the output and its send while wheel edits stay in dB", async () => {
  const snapshot = fixture(11);
  snapshot.authored.project.clips[0].content.Instrument.instruments[0].main_mix.gain.Db = 0;
  store.applyPreviewSnapshot(snapshot);
  const gain = button(/^Level · out1$/);
  const send = button(/^Send level to Master$/);
  for (const dial of [gain, send]) {
    expect(dial).toHaveAccessibleDescription("0 dB");
    expect(dial.parentElement?.style.getPropertyValue("--dial-position")).toBe("0.5");
  }
  edit = async () => fixture(12);
  fireEvent.wheel(send, { deltaY: -1 });
  await waitFor(() => expect(requests()).toMatchObject([
    { action: { kind: "level", index: 0, db: CLIP_CONTROLS.sendLevelDb.step } },
  ]));
});

it("edits the output gain separately from its implicit Master send and restores dial focus", async () => {
  const output = button(/^Level · out1$/);
  expect(output).toHaveAccessibleDescription("-3.142 dB");
  expect(button(/^Send level to Master$/)).toHaveAccessibleDescription("0 dB");
  edit = async () => {
    const doc = fixture(11);
    doc.authored.project.clips[0].content.Instrument.instruments[0].main_mix.gain.Db = -3.5;
    return doc;
  };
  output.focus();
  fireEvent.keyDown(output, { key: "ArrowDown" });
  await waitFor(() => {
    expect(output).not.toBeInTheDocument();
    expect(button(/^Level · out1$/)).toHaveFocus();
  });
  expect(button(/^Level · out1$/)).toHaveAccessibleDescription("-3.5 dB");
  expect(requests()).toMatchObject([{ placement_id: 2, instrument_id: 21, scope: "linked",
    action: { kind: "gain", db: -3.5 } }]);
});

it("opens numeric send entry on double-click and writes only on Enter", async () => {
  const send = button(/^Send level to Master$/);
  const numericInput = async () => {
    const field = screen.getByRole("spinbutton", { name: "Send level to Master" });
    await waitFor(() => expect(field).toHaveFocus());
    return field;
  };
  for (const id of [1, 2]) {
    pointer(send, "pointerdown", id, 80);
    pointer(window, "pointerup", id, 80);
    fireEvent.click(send, { detail: id });
  }
  fireEvent.doubleClick(send);
  const canceled = await numericInput();
  expect(requests()).toEqual([]);
  fireEvent.input(canceled, { target: { value: "-8.125" } });
  fireEvent.keyDown(canceled, { key: "Escape" });
  expect(send).toHaveFocus();
  expect(requests()).toEqual([]);
  expect(send).toHaveAttribute("aria-keyshortcuts", "F2");
  fireEvent.keyDown(send, { key: "F2" });
  const field = await numericInput();
  expect(field).toHaveValue(0);
  fireEvent.input(field, { target: { value: "13" } });
  fireEvent.keyDown(field, { key: "Enter" });
  expect(requests()).toEqual([]);
  fireEvent.input(field, { target: { value: "-8.125" } });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(requests()).toMatchObject([{ action: { kind: "level", index: 0, db: -8.125 } }]));
});

it("commits a bus dial once on release outside the row and discards canceled gestures", async () => {
  fireEvent.click(button(/^out3/));
  localScope();
  const send = button(/^Send level to Bus · Room$/);
  expect(send).toHaveAccessibleDescription("0 dB");
  expect(send).toHaveAttribute("aria-expanded", "false");
  pointer(send, "pointerdown", 4, 80);
  pointer(window, "pointermove", 4, 100);
  expect(send).toHaveAccessibleDescription("-15 dB");
  pointer(window, "pointercancel", 4, 100);
  expect(send).toHaveAccessibleDescription("0 dB");
  expect(requests()).toEqual([]);

  pointer(send, "pointerdown", 5, 80);
  pointer(window, "pointermove", 5, 100);
  fireEvent.keyDown(document, { key: "Escape" });
  pointer(window, "pointerup", 5, 100);
  expect(requests()).toEqual([]);

  edit = async () => {
    const doc = fixture(11);
    Object.assign(doc.authored.project.clips[0].content.Instrument.outputs[1].mix.routes.Explicit[0], { level: { Db: -1.5 } });
    return doc;
  };
  pointer(send, "pointerdown", 6, 80);
  pointer(window, "pointermove", 6, 100, { shiftKey: true });
  expect(send).toHaveAccessibleDescription("-1.5 dB");
  expect(requests()).toEqual([]);
  pointer(window, "pointerup", 6, 100);
  await waitFor(() => {
    expect(send).not.toBeInTheDocument();
    expect(button(/^Send level to Bus · Room$/)).toHaveFocus();
  });
  expect(button(/^Send level to Bus · Room$/)).toHaveAccessibleDescription("-1.5 dB");
  expect(requests()).toMatchObject([{ placement_id: 2, output_id: 34, scope: "occurrence",
    action: { kind: "level", index: 0, db: -1.5 } }]);
});

it("keeps the submitted output reserved across port navigation and an empty dock", async () => {
  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  fireEvent.click(button(/^Remove send to Master/));
  fireEvent.click(button(/^out3/));
  const port = button(/^out3/);
  expect(port).toHaveAttribute("aria-pressed", "true");
  expect(add()).toBeDisabled();
  fireEvent.keyDown(port, { key: "B", shiftKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(store.acceptsTerminalEdit(10)).toBe(false);

  store.setSelectedPlacementId(null);
  expect(screen.queryByRole("button", { name: /^Add send target/ })).toBeNull();
  expect(store.acceptsTerminalEdit(10)).toBe(false);
  store.setSelectedPlacementId(3);
  expect(add()).toBeDisabled();
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(store.selectedPlacementId()).toBe(3);
  expect(add()).toBeEnabled();
  expect(store.acceptsTerminalEdit(11)).toBe(true);
  expect(requests()).toMatchObject([{ placement_id: 2, action: { kind: "remove", index: 0 } }]);
});

it("keeps a replacement document independent even when it recycles the revision and placement", async () => {
  let reject!: (reason: unknown) => void;
  edit = () => new Promise((_, fail) => { reject = fail; });
  fireEvent.click(button(/^Remove send to Master/));
  const generation = store.documentIdentity().generation;
  await store.initProject();
  expect(store.documentIdentity().generation).not.toBe(generation);
  expect(store.selectedPlacementId()).toBe(2);
  expect(add()).toBeEnabled();
  expect(store.acceptsTerminalEdit(10)).toBe(true);

  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  fireEvent.click(button(/^Remove send to Master/));
  reject({ message: "Old output" });
  // Drain the previous IPC promise and all its continuations before inspecting the new owner.
  await new Promise<void>(resolve => setTimeout(resolve, 0));
  expect(store.error()).toBeNull();
  expect(add()).toBeDisabled();
  expect(store.acceptsTerminalEdit(10)).toBe(false);
  finish();
  await waitFor(() => expect(add()).toBeEnabled());
  expect(store.acceptsTerminalEdit(11)).toBe(true);
  expect(requests()).toHaveLength(2);
});

it("opens destinations from the editor, keeps selectors local and returns to the opener", async () => {
  const open = (target: Element) => fireEvent.keyDown(target, { key: "B", shiftKey: true });
  const origin = button(/^Main/);
  expect(add()).toHaveAttribute("aria-keyshortcuts", "Shift+B");
  open(screen.getByLabelText("Placement"));
  expect(screen.queryByRole("dialog")).toBeNull();
  origin.focus();
  open(origin);
  await waitFor(() => expect(input()).toHaveFocus());
  for (const modifiers of [{ repeat: true }, { altKey: true }, { isComposing: true }])
    fireEvent.keyDown(input(), { key: "Enter", ...modifiers });
  expect(requests()).toHaveLength(0);
  key("Escape");
  expect(origin).toHaveFocus();
});

it("leaves the keyboard choice in place while the pointer moves over other destinations", async () => {
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());
  const options = await screen.findAllByRole("option");
  expect(options.length).toBeGreaterThan(1);
  const chosen = () => screen.getAllByRole("option").findIndex(entry => entry.getAttribute("aria-selected") === "true");
  const before = chosen();
  key("ArrowDown");
  const keyboard = chosen();
  expect(keyboard).toBe((before + 1) % options.length);
  const other = screen.getAllByRole("option")[(keyboard + 1) % options.length];
  for (const type of ["pointerOver", "pointerEnter", "pointerMove", "mouseOver", "mouseMove"] as const) fireEvent[type](other);
  expect(chosen()).toBe(keyboard);
  expect(input()).toHaveAttribute("aria-activedescendant", screen.getAllByRole("option")[keyboard].id);
  expect(requests()).toHaveLength(0);
});

it("restores focus on the replacement route control after committing from the keyboard", async () => {
  const opener = add();
  fireEvent.click(opener);
  await waitFor(() => expect(input()).toHaveFocus());
  search("room");
  await option(/^Bus · Room/);
  key("Enter");
  await waitFor(() => expect(add()).toHaveFocus());
  expect(opener.isConnected).toBe(false);
  expect(requests()).toHaveLength(1);
});

const newBus = () => {
  fireEvent.click(button(/^Create bus$/));
  return screen.getByRole("textbox", { name: "New bus name" });
};
const connect = () => button(/^Create and connect$/);
const connection = () => screen.getByRole("combobox", { name: "Connection" });

it("creates the first bus from search without doubling the implicit Master path", async () => {
  const doc = fixture(11);
  doc.authored.project.buses = [];
  doc.authored.project.clips[0].content.Instrument.outputs = [];
  store.applyExternalSnapshot(doc, true);
  store.setSelectedPlacementId(2);
  edit = async () => {
    const updated = fixture(12);
    Object.assign(updated.authored.project.clips[0].content.Instrument.instruments[0].main_mix, route({ Bus: "Room" }));
    return updated;
  };
  localScope();
  const origin = button(/^Add send target/);
  origin.focus();
  fireEvent.keyDown(origin, { key: "B", shiftKey: true });
  await waitFor(() => expect(input()).toHaveFocus());
  expect(within(screen.getByRole("listbox")).queryByRole("option")).toBeNull();
  search(" Room ");
  const field = newBus();
  expect(field).toHaveFocus();
  expect(field).toHaveValue(" Room ");
  expect(connection()).toHaveValue("0");
  const panel = screen.getByRole("dialog");
  expect(panel).toHaveTextContent("This occurrence");
  expect(panel).toHaveTextContent("Project bus → Master");
  expect(panel).not.toHaveTextContent(/Parallel paths/);
  for (const modifiers of [{ repeat: true }, { altKey: true }, { isComposing: true }])
    fireEvent.keyDown(field, { key: "Enter", ...modifiers });
  expect(requests()).toEqual([]);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(button(/^Connection target · Bus · Room/)).toHaveFocus());
  expect(requests()).toEqual([{
    base: { document_start: 3, revision: 11, save_epoch: 4, content_epoch: 12 },
    placement_id: 2, clip_id: 8, scope: "occurrence", instrument_id: 21,
    action: { kind: "retarget", index: 0, to: { kind: "new_bus", name: "Room" } },
  }]);
});

it("offers an explicit parallel send and blocks repeats until the linked edit settles", async () => {
  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  expect(screen.getByLabelText("Edit scope")).toHaveValue("linked");
  fireEvent.click(add());
  const field = newBus();
  fireEvent.input(field, { target: { value: "Hall" } });
  fireEvent.change(connection(), { target: { value: "-1" } });
  expect(screen.getByRole("dialog")).toHaveTextContent("All 2 placements");
  expect(screen.getByRole("dialog")).toHaveTextContent("Parallel paths can raise the level");
  fireEvent.click(connect());
  fireEvent.keyDown(field, { key: "Enter" });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(connect()).toBeDisabled();
  expect(button(/^Cancel$/)).toBeDisabled();
  expect(requests()).toMatchObject([{ scope: "linked", placement_id: 2,
    action: { kind: "add", to: { kind: "new_bus", name: "Hall" } } }]);
  finish();
  await waitFor(() => expect(add()).toHaveFocus());
});

it("keeps the exact auxiliary send fixed on refusal and retries with a fresh bus name", async () => {
  localScope();
  fireEvent.click(button(/^out3/));
  fireEvent.click(button(/^Connection target/));
  const field = newBus();
  expect(screen.getByRole("dialog")).toHaveTextContent("Replace · Bus · Room");
  expect(screen.queryByRole("combobox", { name: "Connection" })).toBeNull();
  expect(connect()).toBeDisabled();
  for (const value of ["  ", "master", " Room "]) {
    fireEvent.input(field, { target: { value } });
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(connect()).toBeDisabled();
    fireEvent.keyDown(field, { key: "Enter" });
  }
  expect(requests()).toEqual([]);
  edit = async () => { throw { code: "clip.duplicate", message: "native duplicate" }; };
  fireEvent.input(field, { target: { value: "Hall" } });
  fireEvent.click(connect());
  expect(await screen.findByRole("alert")).toHaveTextContent("That name is already in use");
  expect(field).toHaveFocus();
  expect(store.documentRevision()).toBe(10);
  edit = async () => fixture(11);
  fireEvent.input(field, { target: { value: "Hall 2" } });
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(connect());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toHaveLength(2);
  expect(requests()[1]).toMatchObject({ output_id: 34, instrument_id: 21, scope: "occurrence",
    action: { kind: "retarget", index: 0, to: { kind: "new_bus", name: "Hall 2" } } });
});

it("connects a disconnected port directly without offering a nonexistent replacement", async () => {
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  search("Hall");
  newBus();
  expect(screen.queryByRole("combobox", { name: "Connection" })).toBeNull();
  fireEvent.click(connect());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "new_bus", name: "Hall" } } }]);
});

it("cancels to the original search and invalidates stale drafts on scope or document switch", () => {
  const opener = add();
  fireEvent.click(opener);
  search("Hall");
  const field = newBus();
  fireEvent.input(field, { target: { value: "Discard" } });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(input()).toHaveFocus();
  expect(input()).toHaveValue("Hall");
  key("Escape");
  expect(opener).toHaveFocus();
  fireEvent.click(add());
  search("Hall");
  const old = newBus();
  localScope();
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(old, { key: "Enter" });
  fireEvent.click(add());
  search("Hall");
  const stale = newBus();
  store.applyExternalSnapshot(fixture(12, 22), true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  expect(requests()).toEqual([]);
});

it("shows native safe choices and explains hidden feedback when a control link exists", async () => {
  const snap = fixture(11);
  Object.assign(snap.authored.project, { controls: { links: [{ name: "Duck" }] } });
  store.applyPreviewSnapshot(snap);
  fireEvent.click(add());
  expect(await option(/^Bus · Room/)).toBeVisible();
  expect(screen.getByRole("dialog")).toHaveTextContent(/destinations that would create feedback/i);
  search("feedback");
  key("Enter");
  expect(within(screen.getByRole("listbox")).queryByRole("option")).toBeNull();
  expect(requests()).toEqual([]);
  expect(optionsRequest()).toMatchObject({ placement_id: 2, clip_id: 8, instrument_id: 21, scope: "linked",
    base: { document_start: 3, revision: 11, content_epoch: 12, save_epoch: 4 } });
});

it("reports unverified plug-in outputs without offering existing destinations", async () => {
  const previous = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") {
      const { base, choices } = nativeOptions(args.request);
      return { base, choices: choices.map(choice => ({ ...choice, refusal: "needs_output_facts" })) };
    }
    return previous(command, args);
  });
  fireEvent.click(add());
  expect(await screen.findByText(/^Some plugin outputs are unverified/)).toHaveAttribute("role", "status");
  expect(within(screen.getByRole("listbox")).queryByRole("option")).toBeNull();
  key("Enter");
  expect(requests()).toEqual([]);
});

it("ignores a delayed option list after the output changes", async () => {
  const previous = invokeMock.getMockImplementation()!;
  let reply!: () => void;
  invokeMock.mockImplementation(async (command, args) => {
    const request = args?.request;
    if (command === "clip_route_options" && request.output_id === undefined) {
      return new Promise(resolve => { reply = () => resolve(nativeOptions(request)); });
    }
    return previous(command, args);
  });
  fireEvent.click(add());
  key("Escape");
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  expect(await option(/^Bus · Feedback/)).toBeVisible();
  reply();
  await Promise.resolve();
  expect(screen.getByRole("option", { name: /^Bus · Feedback/ })).toBeVisible();
  expect(optionsRequest()).toMatchObject({ output_id: 33 });
  expect(requests()).toEqual([]);
});

it("distinguishes Master from a same-name bus and prioritizes target matches over paths", async () => {
  const snap = fixture(11);
  snap.authored.project.buses.push({ id: 42, name: "Master", effects: [] });
  store.applyPreviewSnapshot(snap);
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  expect(await option(/^Master ·/)).toBeVisible();
  expect(screen.getByRole("option", { name: /^Bus · Master ·/ })).toBeVisible();
  search("return");
  expect(within(screen.getByRole("listbox")).getByRole("option", { selected: true })).toHaveAccessibleName(/^Bus · Return ·/);
  search("bus master");
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "bus", bus_id: 42 } } }]);
});

it("retires a picker after Save As publishes a new path and uses the new save epoch", async () => {
  const saved = { path: "/copy.ocp", revision: 10, save_epoch: 5, snapshot: null };
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());
  const stale = input();
  invokeMock.mockResolvedValueOnce({ ...saved, published: false });
  expect(await store.saveFile(saved.path)).toBe(false);
  expect(input()).toBe(stale);
  invokeMock.mockResolvedValueOnce({ ...saved, published: true });
  expect(await store.saveFile(saved.path)).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  expect(requests()).toEqual([]);
  edit = async () => ({ ...fixture(11), file_path: saved.path, save_epoch: 5 });
  fireEvent.click(add());
  search("room");
  await option(/^Bus · Room/);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(requests()).toMatchObject([{ base: { save_epoch: 5 }, action: { kind: "add", to: { kind: "bus", bus_id: 12 } } }]);
});

it("reports the original source on rejection without taking focus from another port", async () => {
  let reject!: (error: unknown) => void;
  edit = () => new Promise((_, fail) => { reject = fail; });
  fireEvent.click(button(/^Remove send to Master/));
  const port = button(/^out3/);
  port.focus();
  fireEvent.click(port);
  reject({ message: "Route unavailable" });
  await waitFor(() => expect(store.error()).toMatch(/Song .* Keys .* out1 .* Route unavailable/));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(port).toHaveFocus();
  expect(add()).toBeEnabled();
});

it("does not offer a placement-specific key as a replacement when creating a bus", () => {
  const snap = fixture(11);
  const part = snap.authored.project.clips[0].content.Instrument.instruments[0];
  Object.assign(part.main_mix, { routes: { Explicit: [
    { destination: keyReturn, scope: { kind: "placement", name: "Verse" }, name: "Pump" },
    { destination: "Master" },
  ] } });
  store.applyPreviewSnapshot(snap);
  expect(button(/^Connection target · Pump .* Verse/)).toBeDisabled();
  fireEvent.click(add());
  newBus();
  const modes = within(connection());
  expect(modes.getAllByRole("option")).toHaveLength(2);
  expect(modes.queryByRole("option", { name: /Pump/ })).toBeNull();
  expect(modes.getByRole("option", { name: /Master/ })).toHaveValue("1");
});

it("keeps the search, new bus and scope visible across locale changes", () => {
  fireEvent.click(add());
  search("North");
  const field = newBus();
  for (const locale of LOCALES) {
    i18n.setLocale(locale);
    expect(field).toHaveAccessibleName(i18n.t("routing.newBusName"));
    expect(field).toHaveValue("North");
    expect(screen.getByRole("dialog")).toHaveAccessibleDescription(i18n.t("clipEditor.linked", { n: 2 }));
    expect(screen.getByRole("button", { name: i18n.t("clipEditor.connectBus") })).toBeEnabled();
  }
  fireEvent.keyDown(field, { key: "Escape" });
  expect(screen.getByRole("combobox", { name: i18n.t("routing.targetLabel") })).toHaveValue("North");
  expect(requests()).toEqual([]);
});

it.each([true, false])("distinguishes literal Bus Master and Master in either declaration order (%s)", async reverse => {
  const snap = fixture(11);
  const buses = [
    { id: 42, name: "Master", effects: [] },
    { id: 43, name: "Bus Master", effects: [] },
    { id: 44, name: "Hall", effects: [], mix: route({ Bus: "Master" }) },
    { id: 45, name: "Key", effects: [], mix: route({ Bus: "Bus Master" }) },
  ];
  snap.authored.project.buses = reverse ? buses.reverse() : buses;
  Object.assign(snap.authored.project.clips[0].content.Instrument.instruments[0].main_mix, { routes: {
    Explicit: [{ destination: "Master" }, { destination: { Bus: "Master" } }, { destination: { Bus: "Bus Master" } }],
  } });
  store.applyPreviewSnapshot(snap);
  for (const label of ["Master", "Bus · Master", "Bus · Bus Master"]) {
    expect(screen.getByRole("button", { name: "Connection target · " + label })).toBeVisible();
    expect(screen.getByRole("button", { name: "Remove send to " + label })).toBeEnabled();
  }
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  const list = within(screen.getByRole("listbox"));
  expect(await option(/^Bus · Hall · → Bus · Master$/)).toBeVisible();
  expect(list.getByRole("option", { name: "Bus · Key · → Bus · Bus Master" })).toBeVisible();
  search("master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Master · Main");
  search("bus · master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Bus · Master · → Master");
  search("bus master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Bus · Bus Master · → Master");
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "bus", bus_id: 43 } } }]);
});

async function attach(ready = Promise.resolve()) {
  listenMock.mockClear();
  onTestFinished(mountExternalProjectChanges(ready));
  await Promise.resolve();
  const listener = (name: string) => listenMock.mock.calls.find(([event]) => event === name)![1];
  return {
    check(digit: string, accept: boolean) {
      const reply = "terminal-ready-" + digit.repeat(64);
      listener("terminal_edit_check")({ payload: { reply, revision: 10, content_epoch: 11, document_start: 3 } });
      expect(invokeMock).toHaveBeenCalledWith("terminal_edit_answer", { reply, accept });
    },
    publish(snapshot: ReturnType<typeof fixture>) {
      listener("agent_project_changed")({ payload: { snapshot, replaces_document: false } });
    },
  };
}

it("protects bus search and naming, and admits a terminal edit after both Escape steps", async () => {
  const terminal = await attach();
  fireEvent.click(add());
  search("Hall");
  terminal.check("a", false);
  expect(input()).toHaveValue("Hall");
  const field = newBus();
  fireEvent.input(field, { target: { value: "Long Hall" } });
  terminal.check("b", false);
  expect(field).toHaveValue("Long Hall");
  fireEvent.keyDown(field, { key: "Escape" });
  expect(input()).toHaveValue("Hall");
  terminal.check("c", false);
  key("Escape");
  invokeMock.mockResolvedValueOnce(fixture());
  terminal.check("d", true);
  await waitFor(() => expect(terminalEditing()).toBe(false));
  expect(requests()).toEqual([]);
});

it("refuses a terminal edit while a removed send is awaiting publication", async () => {
  const terminal = await attach();
  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  fireEvent.click(button(/^Remove send to Master/));
  terminal.check("a", false);
  expect(terminalEditing()).toBe(false);
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(requests()).toHaveLength(1);
  expect(add()).toBeEnabled();
});

it("reserves every route entry point through a stale snapshot until the terminal edit arrives", async () => {
  const terminal = await attach();
  let release!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { release = () => resolve(fixture(12)); }));
  terminal.check("a", true);
  const blocked = () => {
    for (const control of [add(), button(/^Connection target/), button(/^Remove send to Master/)]) {
      expect(control).toBeDisabled();
      fireEvent.click(control);
    }
    fireEvent.keyDown(button(/^Main/), { key: "B", shiftKey: true });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(requests()).toEqual([]);
  };
  try {
    blocked();
    release();
    await waitFor(() => expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "get_project")).toHaveLength(2));
    terminal.publish(fixture(11));
    blocked();
  } finally {
    release();
    terminal.publish(fixture(12));
  }
  await waitFor(() => expect(add()).toBeEnabled());
  fireEvent.keyDown(button(/^Main/), { key: "B", shiftKey: true });
  search("room");
  await option(/^Bus · Room/);
  edit = async () => fixture(13);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(13));
  expect(requests()[0].base).toMatchObject({ revision: 12, content_epoch: 13 });
});

it("submits a route with the newest inverse epoch buffered at startup", async () => {
  let ready!: () => void;
  const terminal = await attach(new Promise<void>(resolve => { ready = resolve; }));
  terminal.publish(fixture());
  terminal.publish({ ...fixture(), content_epoch: 13 });
  terminal.publish(fixture());
  terminal.publish({ ...fixture(), content_epoch: 14, transaction_id: 1 });
  terminal.publish({ ...fixture(10, 7), content_epoch: 15 });
  ready();
  await Promise.resolve();
  edit = async () => ({ ...fixture(11), content_epoch: 14 });
  fireEvent.click(button(/^Remove send to Master/));
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(requests()[0].base).toMatchObject({ revision: 10, content_epoch: 13 });
});

it("opens the authored send picker without writing and resets only that send", async () => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.clips[0].content.Instrument.outputs[1].mix, {
    routes: { Explicit: [{ destination: { Bus: "Room" }, level: { Db: -3.14159265359 }, tap: "pre" }] },
  });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.click(button(/^out3/));
  const send = button(/^Connection target .*Room/);
  fireEvent.keyDown(send, { key: "F10", shiftKey: true });
  const menu = screen.getByRole("menu", { name: /Room/ });
  await waitFor(() => expect(menu).toHaveFocus());
  fireEvent.keyDown(menu, { key: "Enter" });
  await waitFor(() => expect(input()).toHaveFocus());
  expect(optionsRequest()).toMatchObject({ output_id: 34, replace: 0 });
  key("Escape");
  expect(send).toHaveFocus();
  expect(requests()).toEqual([]);

  fireEvent.contextMenu(send, { clientX: 60, clientY: 70 });
  fireEvent.click(screen.getByRole("menuitem", { name: /Reset to default/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ instrument_id: 21, output_id: 34,
    action: { kind: "level", index: 0, db: 0 } });
});

it("lets a placement-specific send be removed while keeping its destination protected", async () => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  const part = snapshot.authored.project.clips[0].content.Instrument.instruments[0];
  Object.assign(part.main_mix, { routes: { Explicit: [
    { destination: "Master" },
    { destination: keyReturn, scope: { kind: "placement", name: "Verse" }, name: "Pump" },
  ] } });
  store.applyPreviewSnapshot(snapshot);
  const send = button(/^Connection target · Pump .* Verse/);
  const label = send.closest(".cr-route-target")!;
  fireEvent.contextMenu(label);
  expect(screen.getByRole("menuitem", { name: /^Replace · Pump/ })).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("menuitem", { name: /^Remove send to Pump/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ action: { kind: "remove", index: 1 } });
});

it("retires output actions after a scope change and preserves an exact output draft", async () => {
  render(() => <ContextMenuLayer />);
  const gain = button(/^Level · out1/);
  fireEvent.contextMenu(gain);
  expect(screen.getByRole("menu")).toBeVisible();
  localScope();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(requests()).toEqual([]);

  fireEvent.keyDown(gain, { key: "F2" });
  const exact = await screen.findByRole("spinbutton", { name: /^Level · out1/ });
  fireEvent.input(exact, { target: { value: "-4.123456789" } });
  const send = button(/^Connection target · Master/);
  fireEvent.pointerDown(send, { button: 2 });
  fireEvent.contextMenu(send, { button: 2 });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(exact).toHaveFocus();
  expect(exact).toHaveValue(-4.123456789);
  fireEvent.keyDown(exact, { key: "Escape" });
  fireEvent.contextMenu(gain);
  fireEvent.click(screen.getByRole("menuitem", { name: /Reset to default/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ scope: "occurrence", action: { kind: "gain", db: 0 } });
});

it("retires a route menu and picker when the content epoch advances at the same revision", async () => {
  render(() => <ContextMenuLayer />);
  const authored = store.authored();
  fireEvent.contextMenu(button(/^Connection target · Master/));
  const staleRemove = screen.getByRole("menuitem", { name: /^Remove send to Master/ });
  expect(store.applyExternalSnapshot({ ...fixture(), content_epoch: 12, dsl_source: store.dslSource(),
    file_path: store.filePath() })).toBe(true);
  expect(store.authored()).toBe(authored);
  expect(store.documentRevision()).toBe(10);
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(staleRemove);
  expect(requests()).toEqual([]);

  fireEvent.contextMenu(button(/^Connection target · Master/));
  fireEvent.click(screen.getByRole("menuitem", { name: /^Replace · Master/ }));
  const staleOption = await option(/^Bus · Room/);
  expect(optionsRequest().base).toMatchObject({ revision: 10, content_epoch: 12 });
  expect(store.applyExternalSnapshot({ ...fixture(), content_epoch: 13, dsl_source: store.dslSource(),
    file_path: store.filePath() })).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.click(staleOption);
  expect(requests()).toEqual([]);

  fireEvent.contextMenu(button(/^Connection target · Master/));
  fireEvent.click(screen.getByRole("menuitem", { name: /^Remove send to Master/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ base: { revision: 10, content_epoch: 13 }, action: { kind: "remove", index: 0 } });
});

it("does not select a Mac Ctrl-clicked inactive port until its menu action runs", async () => {
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  onTestFinished(() => platform.mockRestore());
  render(() => <ContextMenuLayer />);
  const main = button(/^Main/);
  const aux = button(/^out2/);
  expect(aux).toHaveAttribute("aria-haspopup", "menu");
  const label = aux.querySelector("span")!;
  fireEvent.click(label, { button: 0, ctrlKey: true });
  expect(main).toHaveAttribute("aria-pressed", "true");
  expect(aux).toHaveAttribute("aria-pressed", "false");
  fireEvent.contextMenu(label, { button: 0, ctrlKey: true });
  await screen.findByRole("menu", { name: /out2/ });
  expect(main).toHaveAttribute("aria-pressed", "true");
  expect(aux).toHaveAttribute("aria-pressed", "false");
  expect(requests()).toEqual([]);
  fireEvent.click(screen.getByRole("menuitem", { name: /^Add send target/ }));
  expect(aux).toHaveAttribute("aria-pressed", "true");
  await option(/^Bus · Room/);
  expect(optionsRequest()).toMatchObject({ instrument_id: 21, output_id: 33 });
  key("Escape");
  expect(aux).toHaveFocus();
  expect(requests()).toEqual([]);

  fireEvent.contextMenu(main);
  const stale = screen.getByRole("menuitem", { name: /^Add send target/ });
  fireEvent.click(button(/^out3/));
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(stale);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(requests()).toEqual([]);
});

it.each(["ContextMenu", "Enter"])("anchors the single output menu to the focused row with %s", async shortcut => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  snapshot.authored.project.clips[0].content.Instrument.outputs = [];
  store.applyPreviewSnapshot(snapshot);
  const main = button(/^Main/);
  main.getBoundingClientRect = () => new DOMRect(90, 120, 64, 28);
  main.focus();
  fireEvent.keyDown(main, { key: shortcut });
  // The browser dispatches a zero-coordinate click on keyboard activation.
  if (shortcut === "Enter") fireEvent.click(main, { detail: 0 });
  const menu = screen.getByRole("menu", { name: /out1/ });
  await waitFor(() => expect(menu).toHaveFocus());
  expect(menu).toHaveStyle({ left: "90px", top: "148px" });
  fireEvent.click(screen.getByRole("menuitem", { name: /^Add send target/ }));
  await option(/^Bus · Room/);
  expect(optionsRequest()).toMatchObject({ instrument_id: 21 });
  expect(optionsRequest().output_id).toBeUndefined();
  key("Escape");
  expect(main).toHaveFocus();
});

it("resets the exact output from the row menu without opening the destination picker", async () => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.clips[0].content.Instrument.outputs[1].mix, { gain: { Db: -4.25 } });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.keyDown(button(/^out3/), { key: "F10", shiftKey: true });
  fireEvent.click(screen.getByRole("menuitem", { name: /Reset to default/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ instrument_id: 21, output_id: 34, action: { kind: "gain", db: 0 } });
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("leaves a send intact when Mac Ctrl-click delivers a click before its context menu", () => {
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  onTestFinished(() => platform.mockRestore());
  render(() => <ContextMenuLayer />);
  const destination = button(/^Connection target · Master/);
  const remove = button(/^Remove send to Master/);
  for (const control of [destination, remove]) fireEvent.click(control, { button: 0, ctrlKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(requests()).toEqual([]);
  fireEvent.contextMenu(destination, { button: 0, ctrlKey: true });
  expect(screen.getByRole("menuitem", { name: /^Replace · Master/ })).toBeEnabled();
});

it("offers the existing append operations on the FX summary and retires them when the preset scope changes", async () => {
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  onTestFinished(() => platform.mockRestore());
  render(() => <ContextMenuLayer />);
  const summary = screen.getByLabelText(i18n.t("plugin.addEffect"));
  fireEvent.click(summary, { button: 0, ctrlKey: true });
  expect(summary.closest("details")).not.toHaveAttribute("open");
  fireEvent.contextMenu(summary.querySelector("span")!, { button: 0, ctrlKey: true });
  expect(summary.closest("details")).not.toHaveAttribute("open");
  expect(screen.getByRole("menu", { name: i18n.t("plugin.addEffect") })).toBeVisible();
  expect(requests()).toEqual([]);
  fireEvent.click(summary);
  fireEvent.change(screen.getByLabelText("Instrument Preset scope"), { target: { value: "occurrence" } });
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(screen.getByRole("checkbox", { name: "Copy preset automation" }));
  fireEvent.keyDown(summary, { key: "F10", shiftKey: true });
  fireEvent.click(screen.getByRole("menuitem", { name: /^Add Compression/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ scope: "occurrence", action: {
    kind: "append_effect", preset_id: 11, device: "compression", copy_automation: true,
  } });
});

it("retires the output menu on an output switch", async () => {
  render(() => <ContextMenuLayer />);
  fireEvent.contextMenu(button(/^Connection target · Master/));
  const stale = screen.getByRole("menuitem", { name: /^Remove send to Master/ });
  fireEvent.click(button(/^out3/));
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(stale);
  expect(requests()).toEqual([]);

  fireEvent.contextMenu(button(/^Connection target · Bus · Room/));
  fireEvent.click(screen.getByRole("menuitem", { name: /^Remove send to .*Room/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ output_id: 34, action: { kind: "remove", index: 0 } });
});

it("applies an effect context toggle to the selected preset scope and exact slot", async () => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: "Main", chain: [{ id: 71, label: "Trim", device: "Gain",
      attributes: [[{ SchemaPath: ["factor"] }, { Number: 2.375 }]] }],
  }] });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  const bypass = button(/^Bypass · Trim/);
  fireEvent.contextMenu(bypass);
  expect(screen.getByRole("menuitemcheckbox", { name: "Bypass" })).toHaveAttribute("aria-checked", "false");
  expect(screen.getByRole("menuitem", { name: /Reset to default/ })).not.toHaveAttribute("aria-disabled");
  fireEvent.change(screen.getByLabelText("Instrument Preset scope"), { target: { value: "occurrence" } });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(requests()).toEqual([]);
  fireEvent.contextMenu(bypass);
  fireEvent.click(screen.getByRole("menuitemcheckbox", { name: "Bypass" }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ clip_id: 8, placement_id: 2, scope: "occurrence", instrument_id: 21,
    action: { kind: "effect", preset_id: 11, effect_id: 71, setting: { kind: "bypass", value: true } } });
});

it("resets only the selected insert factor to its schema default", async () => {
  render(() => <ContextMenuLayer />);
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: "Main", chain: [{ id: 71, label: "Trim", device: "Gain",
      attributes: [[{ SchemaPath: ["factor"] }, { Number: 2.375 }]] }],
  }] });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  fireEvent.keyDown(button(/^Gain factor · Trim/), { key: "ContextMenu" });
  fireEvent.click(screen.getByRole("menuitem", { name: /Reset to default/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ scope: "linked", action: {
    kind: "effect", preset_id: 11, effect_id: 71, setting: { kind: "factor", value: 1 },
  } });
});

it("appends an insert to the explicitly selected output using the independent preset scope", async () => {
  const out = screen.getByRole("button", { name: /^out2/ });
  fireEvent.click(out);
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  fireEvent.change(screen.getByLabelText("Instrument Preset scope"), { target: { value: "occurrence" } });
  fireEvent.click(screen.getByRole("button", { name: "Add Gain" }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ base: { save_epoch: 4 }, clip_id: 8, placement_id: 2,
    scope: "occurrence", instrument_id: 21, output_id: 33,
    action: { kind: "append_effect", preset_id: 11, device: "gain" } });
});

it("commits a gain insert knob through the authored definition with no placement", async () => {
  const snapshot = fixture(11);
  snapshot.authored.project.tracks[0].placements = [];
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: "Main", chain: [{ id: 71, label: "Trim", device: "Gain",
      attributes: [[{ SchemaPath: ["factor"] }, { Number: 2 }]] }],
  }] });
  store.applyPreviewSnapshot(snapshot);
  store.openClipDefinition(8);
  edit = async () => { throw { code: "clip.effect", message: "Insert update refused" }; };
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  const knob = screen.getByRole("button", { name: "Gain factor · Trim" });
  fireEvent.keyDown(knob, { key: "F2" });
  const exact = await screen.findByRole("spinbutton", { name: "Gain factor · Trim" });
  fireEvent.input(exact, { target: { value: "2.375" } });
  expect(screen.getByRole("button", { name: "Bypass · Trim" })).toBeDisabled();
  fireEvent.keyDown(exact, { key: "Enter" });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ clip_id: 8, scope: "definition", instrument_id: 21,
    action: { kind: "effect", preset_id: 11, effect_id: 71, setting: { kind: "factor", value: 2.375 } } });
  expect(requests()[0].placement_id).toBeUndefined();
  expect(await screen.findByRole("alert")).toHaveTextContent("Insert update refused");
  expect(exact).toHaveValue(2.375);
  edit = async () => ({ ...snapshot, revision: 12 });
  fireEvent.keyDown(exact, { key: "Enter" });
  await waitFor(() => expect(requests()).toHaveLength(2));
  expect(requests()[1]).toEqual(requests()[0]);
});

it("fences an exact insert gain edit across a same-path save", async () => {
  const snapshot = { ...fixture(11), file_path: "/song.ocp" };
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: "Main", chain: [{ id: 71, label: "Trim", device: "Gain" }],
  }] });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  const knob = screen.getByRole("button", { name: "Gain factor · Trim" });
  fireEvent.keyDown(knob, { key: "F2" });
  const exact = await screen.findByRole("spinbutton", { name: "Gain factor · Trim" });
  invokeMock.mockResolvedValueOnce({ path: snapshot.file_path, revision: 11, save_epoch: 5, snapshot: null, published: true });
  expect(await store.saveFile()).toBe(true);
  fireEvent.input(exact, { target: { value: "2" } });
  fireEvent.keyDown(exact, { key: "Enter" });
  expect(requests()).toEqual([]);
  expect(screen.getByRole("alert")).toHaveTextContent(i18n.t("dsl.stale"));
  fireEvent.keyDown(exact, { key: "Escape" });
  expect(screen.getByRole("button", { name: "Bypass · Trim" })).toBeEnabled();
  edit = async () => ({ ...snapshot, revision: 12, save_epoch: 5 });
  fireEvent.keyDown(knob, { key: "ArrowUp" });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ base: { save_epoch: 5 },
    action: { kind: "effect", setting: { kind: "factor", value: 1.01 } } });
});

it("uses the shared preset scope when switching instruments in the same occurrence", () => {
  const snapshot = fixture(11);
  const score = snapshot.authored.project.clips[0].content.Instrument;
  score.instruments.push({ ...score.instruments[0], id: 22, name: "Lead", preset: "Other" });
  snapshot.authored.project.presets.push({ ...snapshot.authored.project.presets[0], id: 12, name: "Other" });
  store.applyPreviewSnapshot(snapshot);

  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  const scope = () => screen.getByLabelText(i18n.t("clipEditor.fxScope"));
  fireEvent.change(scope(), { target: { value: "occurrence" } });
  expect(scope()).toHaveValue("occurrence");
  const copy = () => screen.getByRole("checkbox", { name: "Copy preset automation" });
  fireEvent.click(copy());
  expect(copy()).toBeChecked();

  fireEvent.click(button(/^Lead/));
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  expect(scope()).toHaveValue("linked");
  fireEvent.change(scope(), { target: { value: "occurrence" } });
  expect(copy()).not.toBeChecked();
});

it("shows a preset automation loss only on the edited occurrence", async () => {
  const target = "preset(Synth).filter.cutoff";
  edit = async () => ({ ...fixture(11), warnings: [{ code: "clip.preset_automation_lost", owner: target }] });
  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  fireEvent.change(screen.getByLabelText("Instrument Preset scope"), { target: { value: "occurrence" } });
  fireEvent.click(screen.getByRole("button", { name: "Add Gain" }));
  expect(await screen.findByText("This instrument no longer inherits " + target + ".")).toHaveAttribute("role", "status");
  expect(requests()[0].action.copy_automation).toBeUndefined();
  store.setSelectedPlacementId(3);
  expect(screen.queryByText("This instrument no longer inherits " + target + ".")).toBeNull();
});

it("explains why the numbered output cannot append when another effect group uses a named port", () => {
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: { Port: "Right" }, chain: [{ id: 71, device: "Gain" }],
  }] });
  store.applyPreviewSnapshot(snapshot);

  fireEvent.click(button(/^out2/));
  expect(screen.queryByLabelText(i18n.t("plugin.addEffect"))).toBeNull();
  expect(screen.getByText(i18n.t("clipEditor.fxNamedPort"))).toBeVisible();
});

it("keeps the pending exact effect value read-only and restores editing after refusal", async () => {
  const snapshot = fixture(11);
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: "Main", chain: [{ id: 71, label: "Trim", device: "Gain" }],
  }] });
  store.applyPreviewSnapshot(snapshot);
  let refuse!: (reason: { code: string; message: string }) => void;
  edit = () => new Promise((_, reject) => { refuse = reject; });

  fireEvent.click(screen.getByLabelText(i18n.t("plugin.addEffect")));
  fireEvent.keyDown(button(/^Gain factor · Trim$/), { key: "F2" });
  const exact = await screen.findByRole("spinbutton", { name: "Gain factor · Trim" });
  await waitFor(() => expect(exact).toHaveFocus());
  fireEvent.input(exact, { target: { value: "2" } });
  fireEvent.keyDown(exact, { key: "Enter" });

  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(exact).toHaveAttribute("readonly");
  expect(exact).toHaveFocus();
  expect(requests()[0]).toMatchObject({ action: { setting: { kind: "factor", value: 2 } } });
  refuse({ code: "clip.effect", message: "Insert update refused" });
  expect(await screen.findByRole("alert")).toHaveTextContent("Insert update refused");
  expect(exact).not.toHaveAttribute("readonly");
  expect(exact).toHaveValue(2);
});

it("shows a numbered insert chain on its named output only with current port proof", async () => {
  const snapshot = fixture(11);
  const named = { Port: "Snare" };
  Object.assign(snapshot.authored.project.clips[0].content.Instrument.outputs[0], { selector: named });
  Object.assign(snapshot.authored.project.presets[0], { effects: [{
    selector: { Output: 2 }, chain: [{ id: 70, label: "Snare trim", device: "Gain" }],
  }] });
  const previous = invokeMock.getMockImplementation()!;
  let finish = () => {};
  invokeMock.mockImplementation(async (command, args) => {
    if (command !== "clip_read_output_ports") return previous(command, args);
    const { base, presets } = args.request;
    expect(presets).toEqual([{ slot: 0, preset_id: 11, selectors: [named] }]);
    await new Promise<void>(done => { finish = done; });
    return { base, presets: [{ preset_id: 11, ports: [{ selector: named, number: 2 }] }] };
  });
  store.applyPreviewSnapshot(snapshot);
  fireEvent.click(button(/^Snare/));
  expect(screen.getByText("The effect chain needs verified output mapping.")).toBeInTheDocument();
  await waitFor(() => expect(invokeMock.mock.calls.filter(([command]) => command === "clip_read_output_ports")).toHaveLength(1));
  finish();
  const effects = await screen.findByLabelText(i18n.t("clip.info.effects"));
  effects.closest("details")!.open = true;
  expect(button(/Bypass.*Snare trim/)).toBeEnabled();

  store.applyPreviewSnapshot({ ...snapshot, revision: 12, content_epoch: 13, dsl_source: "// note edit" });
  expect(screen.queryByRole("button", { name: /Bypass.*Snare trim/ })).toBeNull();
  expect(screen.getByText("The effect chain needs verified output mapping.")).toBeInTheDocument();
  expect(invokeMock.mock.calls.filter(([command]) => command === "clip_read_output_ports")).toHaveLength(1);
  fireEvent.click(button(/^Refresh output mapping$/));
  await waitFor(() => expect(invokeMock.mock.calls.filter(([command]) => command === "clip_read_output_ports")).toHaveLength(2));
  finish();
  expect(await screen.findByLabelText(i18n.t("clip.info.effects"))).toBeInTheDocument();
});

it("does not expose an editable effect chain when two groups resolve to the same output", () => {
  const named = { Port: "Snare" };
  const numbered = { Output: 2 };
  const preset: Preset = { id: 11, name: "Kit", source: {}, effects: [
    { selector: named, chain: [{ id: 70, device: "Gain" }] },
    { selector: numbered, chain: [{ id: 71, device: "Compression" }] },
  ] };
  const ports = indexEffectPorts(preset);
  expect(effectChainLookup(ports)(numbered)?.[0].id).toBe(71);
  const verified = effectChainLookup(ports, () => 2);
  expect(verified(named)).toBeUndefined();
  expect(verified(numbered)).toBeUndefined();
});

it("toggles the audio strip without remounting its chosen output or send controls", async () => {
  fireEvent.click(button(/^out3/));
  const toggle = button(/^Compact audio output$/);
  const gain = button(/^Level · out3$/);
  const send = button(/^Send level to Bus · Room$/);
  const output = screen.getByRole("region", { name: "Audio output" });
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(toggle).toHaveAttribute("title", "Expand audio output");
  expect(toggle).toHaveTextContent(/^Output$/);
  expect(output).toHaveAttribute("data-compact");
  expect(button(/^Level · out3$/)).toBe(gain);
  expect(button(/^Send level to Bus · Room$/)).toBe(send);
  expect(button(/^out3/)).toHaveAttribute("aria-pressed", "true");
  expect(requests()).toEqual([]);
  fireEvent.click(add());
  expect(await screen.findByRole("combobox", { name: "Connection target" })).toBeVisible();
  key("Escape");
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(output).not.toHaveAttribute("data-compact");
  expect(button(/^Level · out3$/)).toBe(gain);
});

it("does not discard an exact output draft when toggling the strip", async () => {
  const toggle = button(/^Compact audio output$/);
  const gain = button(/^Level · out1$/);
  gain.focus();
  fireEvent.keyDown(gain, { key: "F2" });
  const value = await screen.findByRole("spinbutton", { name: "Level · out1" });
  fireEvent.input(value, { target: { value: "-23.5" } });
  expect(toggle).toHaveAttribute("aria-disabled", "true");
  fireEvent.pointerDown(toggle);
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "false");
  expect(value).toHaveValue(-23.5);
  expect(value).toHaveFocus();
  expect(requests()).toEqual([]);
  fireEvent.keyDown(value, { key: "Escape" });
  expect(toggle).toHaveAttribute("aria-disabled", "false");
  fireEvent.click(toggle);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
});

it("keeps an exact output gain editable after refusal and commits it on retry", async () => {
  const toggle = button(/^Compact audio output$/);
  fireEvent.click(toggle);
  const gain = button(/^Level · out1$/);
  let refuse!: (cause: { code: string; message: string }) => void;
  edit = () => new Promise((_, reject) => { refuse = reject; });
  gain.focus();
  fireEvent.keyDown(gain, { key: "F2" });
  const value = await screen.findByRole("spinbutton", { name: "Level · out1" });
  fireEvent.input(value, { target: { value: "-19.25" } });
  fireEvent.keyDown(value, { key: "Enter" });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(value).toHaveAttribute("readonly");
  refuse({ code: "clip.target", message: "Output temporarily unavailable" });
  expect(await screen.findByRole("alert")).toHaveTextContent("Output temporarily unavailable");
  expect(value).not.toHaveAttribute("readonly");
  expect(value).toHaveValue(-19.25);
  expect(value).toHaveFocus();
  expect(toggle).toHaveAttribute("aria-disabled", "true");

  edit = async () => {
    const doc = fixture(11);
    doc.authored.project.clips[0].content.Instrument.instruments[0].main_mix.gain.Db = -19.25;
    return doc;
  };
  fireEvent.keyDown(value, { key: "Enter" });
  await waitFor(() => expect(button(/^Level · out1$/)).toHaveAccessibleDescription("-19.25 dB"));
  expect(requests().map(request => request.action)).toEqual([
    { kind: "gain", db: -19.25 }, { kind: "gain", db: -19.25 },
  ]);
  expect(toggle).toHaveAttribute("aria-pressed", "true");
  expect(toggle).toHaveAttribute("aria-disabled", "false");
  expect(screen.queryByRole("spinbutton", { name: "Level · out1" })).toBeNull();
});

function sampleFixture(revision = 20, routes?: unknown, gain: unknown = { Db: -6 }, mixGain: unknown = { Db: -3 }) {
  const project = {
    clips: [{
      id: 40, name: "Vocal",
      content: {
        Sample: {
          sample: "audio/vocal.wav",
          gain,
          speed: 1,
          stretch: 1,
          mix: { gain: mixGain, pan: 0.2, ...(routes !== undefined ? { routes } : {}) },
        },
      },
    }],
    tracks: [{
      id: 1, name: "Vox",
      placements: [
        { id: 50, name: "Verse", pass: { start: at(1), end: at(2) }, content: { Shared: { id: 40, name: "Vocal" } } },
        { id: 51, name: "Chorus", pass: { start: at(2), end: at(3) }, content: { Shared: { id: 40, name: "Vocal" } } },
      ],
    }],
    presets: [],
    buses: [
      { id: 12, name: "Room", effects: [] },
      { id: 13, name: "Master", effects: [] },
    ],
  };
  return { ...makeSnapshot(), revision, content_epoch: revision + 1, document_start: 3,
    save_epoch: 4, authored: { project, playback_gap: null } };
}

it("exposes sample output routing, replaces/adds/creates/disconnects routes, and restores focus", async () => {
  store.applyExternalSnapshot(sampleFixture(20) as never, true);
  store.setSelectedPlacementId(50);

  // Heading shows Output destination; duplicate read-only Gain/Routes-to metadata rows are omitted.
  expect(document.querySelector(".ce-sample-dest")).toHaveTextContent("Audio output: Master");
  const meta = document.querySelector(".ce-sample-meta")!;
  expect(meta).toHaveTextContent("audio/vocal.wav");
  expect(meta).not.toHaveTextContent("Routes to");
  expect(within(meta as HTMLElement).queryByText("Gain")).toBeNull();

  // Resting sample playback values are present inside the dials without hover.
  expect(screen.getByRole("button", { name: "Gain (dB)" })).toHaveTextContent("-6 dB");
  expect(screen.getByRole("button", { name: "Level · Vocal" })).toHaveAccessibleDescription("-3 dB");

  // Clicking the current Master destination retargets index 0 without instrument_id.
  edit = async () => sampleFixture(21, { Explicit: [{ destination: { Bus: "Room" } }] }) as never;
  const masterBtn = button(/^Connection target · Master/);
  fireEvent.click(masterBtn);
  await waitFor(() => expect(input()).toHaveFocus());
  expect(optionsRequest()).toMatchObject({ clip_id: 40, placement_id: 50, scope: "linked", replace: 0 });
  expect(optionsRequest().instrument_id).toBeUndefined();
  const roomOpt = await option(/^Bus · Room/);
  fireEvent.click(roomOpt);
  await waitFor(() => expect(button(/^Connection target · Bus · Room/)).toHaveFocus());
  expect(requests().at(-1)).toMatchObject({
    clip_id: 40, placement_id: 50, scope: "linked",
    action: { kind: "retarget", index: 0, to: { kind: "bus", bus_id: 12 } },
  });
  expect(requests().at(-1).instrument_id).toBeUndefined();

  // Shift+B opens Add send from the sample editor and appends a parallel route.
  const prevImpl = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") {
      return {
        base: args.request.base,
        choices: [
          { to: { kind: "master" }, refusal: null },
          { to: { kind: "bus", bus_id: 12 }, refusal: "duplicate" },
          { to: { kind: "bus", bus_id: 13 }, refusal: null },
        ],
        detectors: [],
      };
    }
    return prevImpl(command, args);
  });
  edit = async () => sampleFixture(22, { Explicit: [{ destination: { Bus: "Room" } }, { destination: "Master" }] }) as never;
  const roomRoute = button(/^Connection target · Bus · Room/);
  roomRoute.focus();
  fireEvent.keyDown(roomRoute, { key: "B", shiftKey: true });
  await waitFor(() => expect(input()).toHaveFocus());
  expect(optionsRequest().replace).toBeUndefined();
  const masterOpt = await option(/^Master · Main/);
  fireEvent.click(masterOpt);
  await waitFor(() => expect(add()).toHaveFocus());
  expect(requests().at(-1).action).toEqual({ kind: "add", to: { kind: "master" } });

  // Removing routes leads to explicit Disconnected state; New bus from implicit Master defaults to replace (0).
  edit = async () => sampleFixture(23, { Explicit: [] }) as never;
  fireEvent.click(button(/^Remove send to Bus · Room$/));
  await waitFor(() => expect(screen.getByText("Disconnected")).toBeVisible());

  store.applyExternalSnapshot(sampleFixture(24) as never, true);
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());
  fireEvent.click(button(/^Create bus$/));
  expect(screen.getByRole("combobox", { name: "Connection" })).toHaveValue("0");
  // Cancelling New Bus makes zero writes.
  const countBeforeCancel = requests().length;
  fireEvent.keyDown(screen.getByRole("textbox", { name: "New bus name" }), { key: "Escape" });
  fireEvent.keyDown(input(), { key: "Escape" });
  expect(requests()).toHaveLength(countBeforeCancel);
});

it("keeps sample output level distinct from source gain and coordinates dirty playback drafts", async () => {
  store.applyExternalSnapshot(sampleFixture(20, { Explicit: [{ destination: { Bus: "Room" }, level: { Db: -9 } }] }) as never, true);
  store.setSelectedPlacementId(50);

  // Editing Output level sends clip_edit_output gain (not clip_sample_settings).
  edit = async () => sampleFixture(21, { Explicit: [{ destination: { Bus: "Room" }, level: { Db: -9 } }] }, { Db: -6 }, { Db: -1.5 }) as never;
  const outGain = button(/^Level · Vocal$/);
  fireEvent.keyDown(outGain, { key: "F2" });
  const field = await screen.findByRole("spinbutton", { name: "Level · Vocal" });
  fireEvent.input(field, { target: { value: "-1.5" } });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(button(/^Level · Vocal$/)).toHaveAccessibleDescription("-1.5 dB"));
  expect(requests().at(-1).action).toEqual({ kind: "gain", db: -1.5 });
  expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_sample_settings")).toHaveLength(0);

  // Dirty sample playback draft disables scope select and route controls and blocks Shift+B.
  const speed = button(/^Speed \(×\)$/);
  fireEvent.wheel(speed, { deltaY: -40 });
  expect(screen.getByLabelText("Edit scope")).toBeDisabled();
  expect(add()).toBeDisabled();
  expect(button(/^Connection target · Bus · Room/)).toBeDisabled();
  fireEvent.keyDown(speed, { key: "B", shiftKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();

  // Cancelling the playback draft re-enables scope and routing.
  fireEvent.click(button(/^Cancel$/));
  expect(screen.getByLabelText("Edit scope")).toBeEnabled();
  expect(add()).toBeEnabled();
});

it("drops delayed sample route options after switching to another clip", async () => {
  store.applyExternalSnapshot(sampleFixture(20) as never, true);
  store.setSelectedPlacementId(50);

  let resolveOptions!: (value: unknown) => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_route_options") return new Promise(resolve => { resolveOptions = resolve; });
    return fallback(command, args);
  });
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());

  // Switching to a newer snapshot closes the picker and ignores the delayed options.
  store.applyExternalSnapshot(fixture(25) as never, true);
  store.setSelectedPlacementId(2);
  resolveOptions({ base: { document_start: 3, revision: 20, content_epoch: 21, save_epoch: 4 }, choices: [], detectors: [] });
  await Promise.resolve();
  expect(screen.queryByRole("dialog")).toBeNull();
});
