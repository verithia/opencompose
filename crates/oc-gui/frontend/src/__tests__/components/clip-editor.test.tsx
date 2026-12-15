import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { TooltipLayer } from "../../components/Tooltip";
import { i18n, LOCALES } from "../../stores/i18n";
import { panelStore } from "../../stores/panels";
import { setGridDivision } from "../../stores/grid";
import { store } from "../../stores/project";
import { mountExternalProjectChanges } from "../../stores/externalProjectChanges";
import { invokeMock, listenMock, makeSavedFile, makeSnapshot } from "../setup";

const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const pitch = (note: string) => ({ note, accidental: "Natural", octave: 4 });
const half = { num: 1, den: 2 };
const performance = { velocity: 75, duration: half };
function fixture(revision = 1, clone = false) {
  const score = (offset: number) => ({
    instruments: [
      { id: 10 + offset, name: "Upper", preset: "Keys", midi_channel: 6,
        events: [
          { id: 20 + offset, kind: { Notes: { pitches: [pitch("C"), pitch("E")], performance } } },
          { id: 21 + offset, kind: { Rest: { duration: half } } },
          { id: 22 + offset, channel: 7, kind: { Notes: { pitches: [pitch("D")], performance } } },
        ],
        main_mix: { gain: { Db: -3 }, routes: "Omitted" } },
      { id: 11 + offset, name: "Groove", preset: "Kit", midi_channel: 10,
        events: [{ id: 23 + offset, kind: { Hits: { pads: ["Rim"], performance } } }] },
    ],
    step: "Follow",
    outputs: [
      { id: 50 + offset, instrument: 10 + offset, selector: { Output: 2 },
        mix: { gain: { Db: -9 }, pan: 0.25, routes: { Explicit: [{ destination: { Bus: "Room" }, level: { Percent: 80 }, tap: "pre_fx" }] } } },
      { id: 51 + offset, instrument: 11 + offset, selector: { Port: "Shells" }, mix: { routes: { Explicit: [] } } },
      { id: 52 + offset, instrument: 11 + offset, selector: { Port: "Hats" }, mix: { routes: "Omitted" } },
    ],
  });
  const shared = { id: 2, name: "Theme", content: { Instrument: score(0) } };
  const placement = { id: 3, name: "Intro", pass: { start: at(1), end: at(2) },
    content: { Shared: { name: "Theme", id: 2 } } };
  const copy = { id: 42, name: "Independent", content: { Instrument: score(100) } };
  const sample = { id: 6, name: "Sweep", content: { Sample: { sample: "audio/sweep.wav", gain: { Db: -6 } } } };
  const project = {
    tracks: [
      { id: 1, name: "Phrases", placements: [
        clone ? { ...placement, content: { Inline: copy } } : placement,
        { ...placement, id: 4, name: "Repeat", pass: { start: at(2), end: at(3) } },
      ] },
      { id: 9, name: "FX", placements: [{ id: 8, pass: placement.pass, content: { Inline: sample } }] },
    ],
    clips: [shared], buses: [{ id: 601, name: "Room" }],
    presets: [
      { id: 1001, name: "Keys", source: { Device: { kind: "Clap", plugin: "Bright Keys" } },
        effects: [{ selector: { Output: 2 }, chain: [{ device: "Reverb" }, { device: "Gain", label: "Trim" }] }] },
      { id: 1002, name: "Kit", source: { Kit: { pads: [{ name: "Rim", note: pitch("D") }, { name: "Hat", note: pitch("F") }] } }, effects: [] },
    ],
  };
  return { ...makeSnapshot(), document_start: 3, save_epoch: 5, revision, content_epoch: revision, authored: { project, playback_gap: null } };
}

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "get_project") return fixture();
    if (cmd === "clip_notes") return fixture(store.documentRevision() + 1);
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    throw new Error("Unexpected command " + cmd);
  });
  await store.initProject();
});
afterEach(() => {
  cleanup();
  setGridDivision(4);
  panelStore.closeSidebar();
  i18n.setLocale("en");
});

// A typed local operation carries the editor's placement IDs forward.
async function applyClipEdit(snapshot: ReturnType<typeof fixture>) {
  expect(await store.scopedEdit(store.documentRevision(), async () => snapshot)).toBe(true);
}

const button = (name: RegExp) => screen.getByRole("button", { name });
it("keeps one local performance and its note selection across audio outputs", () => {
  render(() => <><ClipEditor /><TooltipLayer /></>);
  const roll = screen.getByRole("group", { name: "Piano roll" });
  expect(within(roll).getByLabelText("MIDI channel")).toHaveValue("6");
  expect(within(roll).getAllByRole("button", { name: / · Clip position / })).toHaveLength(3);
  expect(button(/^D4 · Clip position 1q · 0.5q · MIDI channel 7/)).toBeVisible();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  const key = button(/^E4 ·/);
  expect(key).toHaveFocus();
  fireEvent.focusIn(button(/^Upper/));
  expect(screen.getByRole("tooltip")).toHaveTextContent("Reverb → Trim");
  fireEvent.keyDown(button(/^Main/), { key: "ArrowDown" });
  expect(button(/^out2.*-9 dB/)).toHaveFocus();
  const output = screen.getByRole("region", { name: "Audio output" });
  expect(output).toHaveTextContent("Reverb → Trim");
  expect(output).toHaveTextContent("Room · 80% · PRE FX");
  expect(output).toHaveTextContent("Pan 0.25");
  expect(within(roll).getByLabelText("MIDI channel")).toHaveValue("6");
  expect(key).toHaveAttribute("aria-pressed", "true");
  expect(screen.getAllByRole("group")).toHaveLength(1);
});

it("uses real kit lanes and keeps the chosen named port across refresh, remount and isolation", async () => {
  const first = render(() => <ClipEditor />);
  fireEvent.keyDown(button(/^Upper/), { key: "End" });
  const drums = screen.getByRole("group", { name: "Drum roll" });
  expect(drums).toHaveTextContent("Hat");
  expect(button(/^Rim ·/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /^Main/ })).toBeNull();
  expect(screen.getByText("Disconnected")).toBeVisible();
  fireEvent.click(button(/^Hats/));
  const next = fixture(2);
  next.authored.project.clips[0].content.Instrument.instruments.reverse();
  next.authored.project.clips[0].content.Instrument.outputs.reverse();
  await applyClipEdit(next);
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  first.unmount();
  render(() => <ClipEditor />);
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  await applyClipEdit(fixture(3, true));
  expect(screen.getByRole("group", { name: "Drum roll" })).toBeVisible();
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  await store.initProject();
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Main/)).toHaveAttribute("aria-pressed", "true");
});

it("navigates definitions and individual occurrences without an edit, and retains source access", () => {
  render(() => <ClipEditor />);
  expect(screen.getByText(/Shared clip · Placements · 2/)).toBeVisible();
  const clips = screen.getByRole("region", { name: "Placed clips" });
  expect(within(clips).getAllByRole("button")).toHaveLength(2);
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  fireEvent.click(button(/^Theme$/));
  expect(store.selectedPlacementId()).toBe(4);
  fireEvent.keyDown(button(/^Theme$/), { key: "ArrowDown" });
  expect(button(/^Sweep$/)).toHaveFocus();
  expect(store.selectedPlacementId()).toBe(8);
  expect(screen.queryByRole("group")).toBeNull();
  expect(screen.getByText(/audio\/sweep.wav/)).toBeVisible();
  fireEvent.click(button(/^Edit clip source$/));
  expect(panelStore.sidebarTab()).toBe("dsl");
  expect(panelStore.sidebarOpen()).toBe(true);
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "clip_operation")).toBe(false);
  expect(store.documentRevision()).toBe(1);
});

it("advances fixed steps over controllers and retains the cropped head in clip-local time", async () => {
  const snap = fixture(2);
  const project = snap.authored.project;
  const music = project.clips[0].content.Instrument;
  Object.assign(music, { step: { Fixed: half } });
  Object.assign(music.instruments[0].events[1], { kind: { Controller: {} }, position: at(2) });
  Object.assign(project.tracks[0].placements[0], { offset: { Quarters: { num: 2, den: 1 } } });
  await applyClipEdit(snap);
  render(() => <ClipEditor />);
  expect(button(/^C4 · Clip position 0q/)).toBeVisible();
  expect(button(/^D4 · Clip position 4.5q/)).toBeVisible();
});

it("updates navigation labels in every locale without changing selections", () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Groove/));
  for (const locale of LOCALES) {
    i18n.setLocale(locale);
    expect(screen.getByRole("region", { name: i18n.t("clipEditor.title") })).toBeVisible();
    expect(screen.getByRole("group", { name: i18n.t("clipEditor.drums") })).toHaveTextContent("Hat");
    expect(button(/^Groove/)).toHaveAttribute("aria-pressed", "true");
  }
});

it("shows the selected shared occurrence on first open and separates identical overlapping uses", async () => {
  const snap = fixture(2);
  const placements = snap.authored.project.tracks[0].placements;
  Object.assign(placements[1], placements[0], { id: 4 });
  await applyClipEdit(snap);
  store.setSelectedPlacementId(4);
  render(() => <ClipEditor />);
  expect(screen.getByLabelText("Placement")).toHaveValue("4");
  const labels = within(screen.getByLabelText("Placement")).getAllByRole("option").map(option => option.textContent);
  expect(new Set(labels).size).toBe(2);
});

it("keeps a single port label read-only while allowing routing and drops recycled picks after a source reparse", async () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.outputs.splice(0, 1);
  await applyClipEdit(snap);
  render(() => <ClipEditor />);
  const output = screen.getByRole("region", { name: "Audio output" });
  expect(output).toHaveTextContent("Main · -3 dB");
  expect(within(output).queryByRole("button", { name: /^Main/ })).toBeNull();
  expect(within(output).getByRole("button", { name: /^Add send target/ })).toBeEnabled();
  fireEvent.click(button(/^Groove/));
  store.applyPreviewSnapshot({ ...fixture(3), dsl_source: "changed" });
  expect(screen.queryByRole("group")).toBeNull();
  fireEvent.click(button(/^Theme$/));
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
});

const edits = () => invokeMock.mock.calls.filter(([command]) => command === "clip_notes").map(([, args]) => args);
const enter = (name: string, value: string) => fireEvent.input(screen.getByLabelText(name), { target: { value } });

const localScope = () => fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "occurrence" } });

it("starts shared editing linked and resets the local choice only when the owner changes", async () => {
  render(() => <ClipEditor />);
  const scope = () => screen.getByLabelText("Edit scope");
  expect(scope()).toHaveDisplayValue("All 2 placements");
  localScope();
  fireEvent.click(button(/^out2/));
  fireEvent.click(button(/^Groove/));
  expect(scope()).toHaveValue("occurrence");
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  expect(scope()).toHaveDisplayValue("All 2 placements");
  localScope();
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "3" } });
  expect(scope()).toHaveValue("linked");
  localScope();
  await store.initProject();
  expect(scope()).toHaveDisplayValue("All 2 placements");
  expect(edits()).toEqual([]);
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  expect(edits()[0].request).toMatchObject({ placement_id: 3, instrument_id: 10, scope: "linked" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("keeps an inline placement local and a sole reference attached to its named definition", async () => {
  store.applyExternalSnapshot(fixture(2, true), true);
  render(() => <ClipEditor />);
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  expect(edits()[0].request).toMatchObject({ placement_id: 3, instrument_id: 110, scope: "occurrence" });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  store.applyExternalSnapshot(fixture(4, true), true);
  store.setSelectedPlacementId(4);
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  expect(edits()[1].request).toMatchObject({ placement_id: 4, instrument_id: 10, scope: "linked" });
  await waitFor(() => expect(store.documentRevision()).toBe(5));
});

it("publishes one scoped chord edit and restores the selected member after isolation", async () => {
  render(() => <ClipEditor />);
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  expect(screen.getByText(/deletion affect all 2/)).toBeVisible();
  localScope();
  expect(screen.getByLabelText("Edit scope")).toHaveValue("occurrence");
  enter("MIDI pitch", "65");
  enter("Velocity", "100");
  enter("Clip position", "1/3");
  enter("Gate", "2/3q");
  const next = fixture(2, true);
  const target = next.authored.project.tracks[0].placements[0].content;
  if (!("Inline" in target && "Instrument" in target.Inline.content)) throw new Error("Expected instrument fixture");
  const event = target.Inline.content.Instrument.instruments[0].events[0];
  if (!("Notes" in event.kind) || !event.kind.Notes) throw new Error("Expected chord");
  event.kind.Notes.pitches[1] = pitch("F");
  invokeMock.mockResolvedValueOnce(next);
  fireEvent.click(button(/^Apply$/));
  expect(edits()).toEqual([{
    base: { document_start: 3, revision: 1, content_epoch: 1, save_epoch: 5 },
    request: { placement_id: 3, instrument_id: 10, scope: "occurrence",
      change: { action: "update", event_id: 20, member: 1, pitch: 65, velocity: 100, start: "1/3q", duration: "2/3q" } },
  }]);
  await waitFor(() => expect(button(/^F4 ·/)).toHaveAttribute("aria-pressed", "true"));
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  fireEvent.keyDown(button(/^F4 ·/), { key: "Delete" });
  expect(edits()[1].request).toEqual({ placement_id: 3, instrument_id: 110, scope: "occurrence",
    change: { action: "delete", event_id: 120 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

function delayNoteEdit() {
  let finish!: (snap: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  return async (next = fixture(2, true)) => {
    finish(next);
    await waitFor(() => {
      expect(store.documentRevision()).toBe(2);
      expect(screen.getByLabelText("MIDI channel")).toBeEnabled();
    });
  };
}

function pendingTranspose() {
  const key = button(/^E4 ·/);
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  expect(key).toHaveFocus();
  const finish = delayNoteEdit();
  fireEvent.keyDown(key, { key: "ArrowUp" });
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 20, member: 1, pitch: 65 });
  expect(screen.getByLabelText("MIDI channel")).toBeDisabled();
  return finish;
}

it.each([false, true])("drops reused note IDs on direct project replacement (pending=%s)", async pending => {
  render(() => <ClipEditor />);
  const generation = store.documentIdentity().generation;
  fireEvent.keyDown(button(/^C4 ·/), { key: "End" });
  expect(button(/^D4 ·/)).toHaveFocus();
  let reply!: (snap: ReturnType<typeof fixture>) => void;
  if (pending) {
    invokeMock.mockImplementationOnce(() => new Promise(resolve => { reply = resolve; }));
    fireEvent.keyDown(button(/^D4 ·/), { key: "ArrowUp" });
    expect(edits()[0].request.change.event_id).toBe(22);
  }
  await store.initProject();
  expect(store.documentIdentity().generation).not.toBe(generation);
  expect(screen.getByLabelText("MIDI channel")).toBeEnabled();
  if (pending) reply(fixture(2, true));
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(store.documentRevision()).toBe(1);
  fireEvent.click(button(/^Delete event$/));
  expect(edits().at(-1).request.change).toEqual({ action: "delete", event_id: 20 });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it.each([false, true])("keeps later note navigation and Delete on the focused event during a pending edit (copy=%s)", async copy => {
  render(() => <ClipEditor />);
  if (copy) localScope();
  const finish = pendingTranspose();
  fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
  expect(button(/^D4 ·/)).toHaveFocus();
  await finish(fixture(2, copy));
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^D4 ·/)).toHaveFocus();
  fireEvent.keyDown(document.activeElement!, { key: "Delete" });
  expect(edits()[1].request).toEqual({ placement_id: 3, instrument_id: copy ? 110 : 10,
    scope: copy ? "occurrence" : "linked", change: { action: "delete", event_id: copy ? 122 : 22 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it.each([true, false])("keeps later navigation when a pending deletion retains a rest (%s)", async keepRest => {
  render(() => <ClipEditor />);
  localScope();
  const key = button(/^C4 ·/);
  key.focus();
  const finish = delayNoteEdit();
  fireEvent.keyDown(key, { key: "Delete" });
  fireEvent.keyDown(key, { key: "End" });
  expect(button(/^D4 ·/)).toHaveFocus();
  const next = fixture(2, true);
  const content = next.authored.project.tracks[0].placements[0].content;
  if (!("Inline" in content && "Instrument" in content.Inline.content)) throw new Error("Expected instrument fixture");
  const events = content.Inline.content.Instrument.instruments[0].events;
  if (keepRest) Object.assign(events[0], { kind: { Rest: { duration: half } } });
  else events.shift();
  await finish(next);
  expect(button(/^D4 ·/)).toHaveFocus();
  fireEvent.keyDown(document.activeElement!, { key: "Delete" });
  expect(edits()[1].request.change).toEqual({ action: "delete", event_id: 122 });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("keeps keyboard focus on a newly chosen instrument while an earlier note edit completes", async () => {
  render(() => <ClipEditor />);
  localScope();
  const finish = pendingTranspose();
  fireEvent.keyDown(button(/^Upper/), { key: "ArrowDown" });
  expect(button(/^Groove/)).toHaveFocus();
  await finish();
  expect(button(/^Groove/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Rim ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Groove/)).toHaveFocus();
});

it("remaps a note chosen on a different instrument before the placement becomes independent", async () => {
  render(() => <ClipEditor />);
  localScope();
  fireEvent.click(button(/^Groove/));
  const key = button(/^Rim ·/);
  key.focus();
  const finish = delayNoteEdit();
  fireEvent.keyDown(key, { key: "ArrowDown" });
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 23, member: 0, pad: "Hat" });
  fireEvent.keyDown(button(/^Groove/), { key: "Home" });
  fireEvent.keyDown(button(/^C4 ·/), { key: "End" });
  expect(button(/^D4 ·/)).toHaveFocus();
  await finish();
  expect(button(/^D4 ·/)).toHaveFocus();
  fireEvent.keyDown(document.activeElement!, { key: "Delete" });
  expect(edits()[1].request).toMatchObject({ instrument_id: 110, change: { action: "delete", event_id: 122 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("leaves focus on the output chosen during a pending note edit", async () => {
  render(() => <ClipEditor />);
  localScope();
  const finish = pendingTranspose();
  fireEvent.keyDown(button(/^Main/), { key: "ArrowDown" });
  expect(button(/^out2/)).toHaveFocus();
  await finish();
  expect(button(/^out2/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^out2/)).toHaveFocus();
});

it("does not reclaim external focus when a note edit resolves", async () => {
  render(() => <><ClipEditor /><input aria-label="Search" /></>);
  localScope();
  const finish = pendingTranspose();
  const outside = screen.getByLabelText("Search");
  outside.focus();
  await finish();
  expect(outside).toHaveFocus();
});

it("links drum edits by default and separates a drum hit from its instrument channel", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Groove/));
  expect(screen.getByLabelText("Edit scope")).toHaveValue("linked");
  fireEvent.change(screen.getByLabelText("Pad"), { target: { value: "Hat" } });
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(screen.getByLabelText("MIDI channel")).toBeEnabled());
  expect(edits()[0].request).toEqual({ placement_id: 3, instrument_id: 11, scope: "linked",
    change: { action: "update", event_id: 23, member: 0, pad: "Hat" } });
  expect(screen.getByLabelText("Edit scope")).toHaveValue("linked");
  fireEvent.change(screen.getByLabelText("MIDI channel"), { target: { value: "16" } });
  expect(edits()[1].request.change).toEqual({ action: "channel", channel: 16 });
  await waitFor(() => expect(screen.getByLabelText("MIDI channel")).toBeEnabled());
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  expect(screen.getByLabelText("Edit scope")).toHaveValue("linked");
  localScope();
  fireEvent.keyDown(button(/^Rim ·/), { key: "Insert" });
  fireEvent.change(screen.getByLabelText("Pad"), { target: { value: "Hat" } });
  fireEvent.click(button(/^Insert note$/));
  expect(edits()[2].request).toEqual({ placement_id: 4, instrument_id: 11, scope: "occurrence",
    change: { action: "insert", pad: "Hat", start: "2/4q", duration: "1/4q", velocity: 96 } });
  await waitFor(() => expect(store.documentRevision()).toBe(4));
});

it("keeps triplet grid timing exact and keyboard edits local to the intended field", async () => {
  setGridDivision(3);
  render(() => <ClipEditor />);
  button(/^C4 ·/).focus();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight", shiftKey: true });
  await waitFor(() => {
    expect(store.documentRevision()).toBe(2);
    expect(button(/^C4 ·/)).toHaveFocus();
  });
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  await waitFor(() => {
    expect(store.documentRevision()).toBe(3);
    expect(button(/^C4 ·/)).toHaveFocus();
  });
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowDown", shiftKey: true });
  await waitFor(() => expect(store.documentRevision()).toBe(4));
  const target = { action: "update", event_id: 20, member: 0 };
  expect(edits().map(args => args.request.change)).toEqual([
    { ...target, start: "1/3q" }, { ...target, pitch: 61 }, { ...target, velocity: 74 },
  ]);
});

it("cancels inserts and unsent fields when the edit target, scope, draft or revision changes", async () => {
  render(() => <ClipEditor />);
  enter("Velocity", "99");
  localScope();
  expect(screen.getByLabelText("Velocity")).toHaveValue(75);
  fireEvent.click(button(/^Insert note$/));
  enter("MIDI pitch", "81");
  fireEvent.keyDown(screen.getByLabelText("MIDI pitch"), { key: "Escape" });
  expect(screen.getByLabelText("MIDI pitch")).toHaveValue(60);
  enter("Gate", "1/3q");
  await applyClipEdit(fixture(2));
  expect(screen.getByLabelText("Gate")).toHaveValue("1/2q");
  fireEvent.click(button(/^Insert note$/));
  fireEvent.click(button(/^Groove/));
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  store.editDraft("work in progress");
  expect(button(/^Delete event$/)).toBeDisabled();
  fireEvent.keyDown(button(/^Rim ·/), { key: "Backspace" });
  store.editDraft(store.dslSource());
  expect(edits()).toEqual([]);
});

function drumsBoard() {
  fireEvent.click(button(/^Groove/));
  const key = button(/^Rim ·/);
  const grid = key.closest<HTMLElement>(".ce-grid")!;
  const roll = grid.closest<HTMLElement>(".ce-roll")!;
  const lane = roll.querySelector<HTMLElement>(".ce-lanes > div")!;
  grid.getBoundingClientRect = () => new DOMRect(0, 0, 400, 40);
  roll.getBoundingClientRect = () => new DOMRect(0, 0, 400, 40);
  lane.getBoundingClientRect = () => new DOMRect(0, 0, 96, 20);
  return { grid, key };
}

it("discards unsent note fields only when Save As publishes the new path", async () => {
  render(() => <ClipEditor />);
  const generation = store.documentIdentity().generation;
  enter("Velocity", "99");
  const saved = { path: "/copy.ocp", revision: 1, save_epoch: 6, snapshot: null };
  invokeMock.mockResolvedValueOnce({ ...saved, published: false });
  expect(await store.saveFile(saved.path)).toBe(false);
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);
  invokeMock.mockResolvedValueOnce({ ...saved, published: true });
  expect(await store.saveFile(saved.path)).toBe(true);
  expect(store.documentIdentity().generation).toBe(generation);
  expect(store.documentRevision()).toBe(1);
  expect(screen.getByLabelText("Velocity")).toHaveValue(75);
  expect(button(/^Apply$/)).toBeDisabled();
  expect(edits()).toEqual([]);
});

it("submits the fresh numeric edit stamp after an inverse leaves the revision unchanged", async () => {
  render(() => <ClipEditor />);
  const { key } = drumsBoard();
  expect(store.applyExternalSnapshot({ ...fixture(1), content_epoch: 7 })).toBe(true);
  expect(store.documentRevision()).toBe(1);
  invokeMock.mockResolvedValueOnce({ ...fixture(2), content_epoch: 8 });
  fireEvent.keyDown(key, { key: "ArrowDown" });
  expect(edits()[0].base).toEqual({ document_start: 3, revision: 1, content_epoch: 7, save_epoch: 5 });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("cancels a held pad drag when Save As changes only the path", async () => {
  render(() => <ClipEditor />);
  const { key, grid } = drumsBoard();
  const release = { pointerId: 7, clientX: 210, clientY: 30 };
  fireEvent.pointerDown(key, { button: 0, pointerId: 7, clientX: 10, clientY: 10 });
  fireEvent.pointerMove(window, release);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  invokeMock.mockResolvedValueOnce({ published: true, path: "/copy.ocp", revision: 1, save_epoch: 6, snapshot: null });
  expect(await store.saveFile("/copy.ocp")).toBe(true);
  fireEvent.pointerUp(window, release);
  expect(edits()).toEqual([]);
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  const next = { ...fixture(2), file_path: "/copy.ocp", save_epoch: 6 };
  invokeMock.mockResolvedValueOnce(next);
  fireEvent.keyDown(key, { key: "ArrowDown" });
  expect(edits()[0].base.save_epoch).toBe(6);
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("previews a pad drag and commits only the final release, or nothing outside the roll", async () => {
  render(() => <ClipEditor />);
  const { key, grid } = drumsBoard();
  const down = { button: 0, pointerId: 7, clientX: 10, clientY: 10 };
  const move = { pointerId: 7, clientX: 110, clientY: 30 };
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  expect(edits()).toEqual([]);
  fireEvent.pointerUp(window, { ...move, clientX: 410 });
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  fireEvent.keyDown(window, { key: "Escape" });
  fireEvent.pointerUp(window, move);
  expect(edits()).toEqual([]);
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  fireEvent.pointerUp(window, { ...move, clientX: 210 });
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 23, member: 0, pad: "Hat", start: "2q" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("discards stale drags and resizes the gate without changing onset or pitch", async () => {
  render(() => <ClipEditor />);
  const { key } = drumsBoard();
  const down = { pointerId: 1, button: 0, clientX: 46, clientY: 10 };
  const release = { pointerId: 1, clientX: 96, clientY: 10 };
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, release);
  await applyClipEdit(fixture(2));
  fireEvent.pointerUp(window, release);
  expect(edits()).toEqual([]);
  const current = drumsBoard();
  fireEvent.pointerDown(current.key.querySelector(".ce-resize")!, down);
  fireEvent.pointerMove(window, release);
  fireEvent.pointerUp(window, release);
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 23, member: 0, duration: "1q" });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("inserts mapped kit notes as pitches and keeps pad names on the grid", async () => {
  const snap = fixture(2);
  const drums = snap.authored.project.clips[0].content.Instrument.instruments[1];
  Object.assign(drums.events[0], { kind: { Notes: { pitches: [pitch("D")], performance } } });
  await applyClipEdit(snap);
  render(() => <ClipEditor />);
  const { grid } = drumsBoard();
  fireEvent.dblClick(grid, { clientX: 100, clientY: 30 });
  expect(screen.getByLabelText("MIDI pitch")).toHaveValue(65);
  expect(screen.getByLabelText("Clip position")).toHaveValue("1q");
  expect(screen.queryByLabelText("Pad")).toBeNull();
  fireEvent.click(button(/^Insert note$/));
  expect(edits()[0].request.change).toEqual({ action: "insert", pitch: 65, start: "1q", duration: "1/4q", velocity: 96 });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("does not display an uncommitted channel when validation refuses an edit", async () => {
  render(() => <ClipEditor />);
  invokeMock.mockRejectedValueOnce({ code: "clip.playback", message: "Unsupported routing" });
  fireEvent.change(screen.getByLabelText("MIDI channel"), { target: { value: "15" } });
  await waitFor(() => expect(store.error()).toBe("Unsupported routing"));
  expect(screen.getByLabelText("MIDI channel")).toHaveValue("6");
  expect(store.documentRevision()).toBe(1);
});
// The narrow editor removes the inactive column from layout. Simulate
// WebKit delivering a zero size followed by the first visible layout.
function hiddenRoll() {
  const observers = new Set<() => void>();
  vi.stubGlobal("ResizeObserver", class {
    private notify: () => void;
    constructor(notify: () => void) { this.notify = notify; }
    observe(target: Element) { if (target.matches(".ce-roll")) observers.add(this.notify); }
    disconnect() { observers.delete(this.notify); }
  });
  const { container } = render(() => <ClipEditor />);
  const columns = container.querySelectorAll<HTMLButtonElement>(".ce-switch button");
  const resize = () => observers.forEach(notify => notify());
  const show = (anchor: HTMLElement) => {
    const viewport = container.querySelector<HTMLElement>(".ce-roll")!;
    resize();
    expect(viewport.scrollTop).toBe(0);
    Object.defineProperties(viewport, { clientHeight: { value: 100 }, clientWidth: { value: 160 } });
    Object.defineProperty(container.querySelector(".ce-grid")!, "offsetLeft", { value: 96 });
    Object.defineProperties(anchor, { offsetTop: { value: 1340 }, offsetHeight: { value: 20 },
      offsetLeft: { value: 950 }, offsetWidth: { value: 10 } });
    columns[3].focus();
    fireEvent.click(columns[3]);
    resize();
    expect(columns[3]).toHaveFocus();
    expect(viewport.scrollTop).toBeLessThanOrEqual(1340);
    expect(viewport.scrollTop + 100).toBeGreaterThanOrEqual(1360);
    expect(edits()).toEqual([]);
    return viewport;
  };
  return { columns, resize, show, container };
}

it("reveals the latest instrument's note when its hidden column opens, then respects manual scroll", async () => {
  try {
    const snap = fixture(2);
    Object.assign(snap.authored.project.clips[0].content.Instrument.instruments[0].events[0], { position: at(6) });
    await applyClipEdit(snap);
    const { columns, resize, show } = hiddenRoll();
    fireEvent.click(columns[1]);
    fireEvent.click(button(/^Groove/));
    fireEvent.click(button(/^Upper/));
    const key = button(/^C4 ·/);
    const viewport = show(key);
    expect(key).toHaveAttribute("aria-pressed", "true");
    expect(viewport.scrollLeft).toBeLessThanOrEqual(950);
    expect(viewport.scrollLeft + 64).toBeGreaterThanOrEqual(960);
    viewport.scrollTop = 80;
    viewport.scrollLeft = 30;
    resize();
    expect([viewport.scrollTop, viewport.scrollLeft]).toEqual([80, 30]);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("starts an empty piano roll on the default insertion lane", async () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.instruments[0].events = [];
  await applyClipEdit(snap);
  try {
    const { show, container } = hiddenRoll();
    expect(container.querySelector(".ce-key")).toBeNull();
    const viewport = show(container.querySelector<HTMLElement>('.ce-lanes > [title="C4"]')!);
    expect(viewport.scrollLeft).toBe(0);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("keeps a short roll zoomable after shrinking a long definition", async () => {
  const snap = fixture(2, true);
  snap.authored.project.tracks[0].placements[0].pass.end = at(257);
  invokeMock.mockResolvedValueOnce(snap);
  await store.initProject();
  const { container } = render(() => <ClipEditor />);
  const zoom = (name: string) =>
    fireEvent.click(container.querySelector<HTMLButtonElement>('[data-zoom="' + name + '"]')!);
  function layout() {
    const grid = container.querySelector<HTMLElement>(".ce-grid")!;
    const board = grid.parentElement!;
    const width = () => Math.round(parseFloat(board.style.width || board.style.minWidth) - 96);
    Object.defineProperty(grid, "offsetWidth", { configurable: true, get: width });
    grid.getBoundingClientRect = () => new DOMRect(96, 0, width(), 2560);
    return width;
  }
  const long = layout();
  expect(long()).toBe(51200);
  for (let i = 0; i < 30; i++) zoom("time-out");
  expect(long()).toBe(96);
  fireEvent.click(button(/^Theme$/));
  expect(store.selectedPlacementId()).toBe(4);
  const short = layout();
  const before = short();
  expect(before).toBeGreaterThanOrEqual(96);
  zoom("time-in");
  expect(short()).toBeGreaterThan(before);
  expect(edits()).toEqual([]);
});

it("accumulates subpixel pinch changes on a narrow roll", () => {
  const { container } = render(() => <ClipEditor />);
  const grid = container.querySelector<HTMLElement>(".ce-grid")!;
  const board = grid.parentElement!;
  const width = () => board.style.width ? Math.round(parseFloat(board.style.width) - 96) : 200;
  Object.defineProperty(grid, "offsetWidth", { get: width });
  grid.getBoundingClientRect = () => new DOMRect(96, 0, width(), 2560);
  const gesture = (type: string, scale: number) =>
    fireEvent(grid, Object.assign(new Event(type, { bubbles: true, cancelable: true }), { clientX: 196, clientY: 40, scale }));
  gesture("gesturestart", 1);
  for (let i = 1; i <= 100; i++) gesture("gesturechange", 1 + i / 500);
  gesture("gestureend", 1.2);
  expect(Math.abs(width() - 240)).toBeLessThanOrEqual(1);
  expect(edits()).toEqual([]);
});

it("cancels a pad drag on zoom and keeps a draft when fitting", () => {
  const { container } = render(() => <ClipEditor />);
  const { key, grid } = drumsBoard();
  Object.defineProperty(grid, "offsetWidth", { value: 400 });
  const release = { pointerId: 7, clientX: 210, clientY: 30 };
  fireEvent.pointerDown(key, { button: 0, pointerId: 7, clientX: 10, clientY: 10 });
  fireEvent.pointerMove(window, release);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  fireEvent.wheel(grid, { cancelable: true, ctrlKey: true, deltaY: -90, clientX: 210, clientY: 30 });
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  fireEvent.pointerUp(window, release);
  enter("Velocity", "99");
  fireEvent.click(container.querySelector<HTMLButtonElement>('[data-zoom="fit"]')!);
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);
  expect(edits()).toEqual([]);
});

it("zooms only the local roll, holding time and pitch under the pointer", () => {
  const { container } = render(() => <ClipEditor />);
  const roll = container.querySelector<HTMLElement>(".ce-roll")!;
  const grid = roll.querySelector<HTMLElement>(".ce-grid")!;
  const labels = roll.querySelector<HTMLElement>(".ce-lanes")!;
  const board = grid.parentElement!;
  const row = labels.firstElementChild as HTMLElement;
  const width = () => parseFloat(board.style.width) - 96 || 600;
  const height = () => parseFloat(roll.style.getPropertyValue("--ce-height")) || 20;
  Object.defineProperties(roll, { clientWidth: { value: 496 }, clientHeight: { value: 160 } });
  Object.defineProperties(grid, { offsetLeft: { value: 96 }, offsetWidth: { get: width } });
  roll.getBoundingClientRect = () => new DOMRect(20, 100, 496, 160);
  grid.getBoundingClientRect = () => new DOMRect(116 - roll.scrollLeft, 100 - roll.scrollTop, width(), height() * 128);
  row.getBoundingClientRect = () => new DOMRect(20, 100 - roll.scrollTop, 96, height());
  roll.scrollLeft = 100;
  roll.scrollTop = 600;
  const wheel = (mod: WheelEventInit) => fireEvent.wheel(grid, {
    bubbles: true, cancelable: true, deltaY: -100, clientX: 216, clientY: 140, ...mod,
  });
  expect(wheel({})).toBe(true);
  expect(board.style.width).toBe("");
  expect(wheel({ metaKey: true })).toBe(false);
  expect(width()).toBeGreaterThan(600);
  expect((roll.scrollLeft + 100) / width()).toBeCloseTo(1 / 3);
  expect(roll.scrollTop).toBe(600);
  const enlarged = width();
  expect(wheel({ ctrlKey: true, deltaY: 100 })).toBe(false);
  expect(width()).toBeLessThan(enlarged);
  expect(wheel({ altKey: true })).toBe(false);
  expect(height()).toBeGreaterThan(20);
  expect((roll.scrollTop + 40) / height()).toBeCloseTo(32);
  expect(edits()).toEqual([]);
});

it("offers keyboard-accessible time and row controls on both rolls without writing the project", () => {
  const { container } = render(() => <ClipEditor />);
  for (const drums of [false, true]) {
    if (drums) fireEvent.click(button(/^Groove/));
    const panel = screen.getByRole("group", { name: drums ? "Drum roll" : "Piano roll" });
    const zoom = (action: string) => {
      const control = panel.querySelector<HTMLButtonElement>('[data-zoom="' + action + '"]')!;
      expect(control).toHaveAccessibleName();
      fireEvent.click(control);
    };
    const board = container.querySelector<HTMLElement>(".ce-board")!;
    const roll = container.querySelector<HTMLElement>(".ce-roll")!;
    const grid = container.querySelector<HTMLElement>(".ce-grid")!;
    Object.defineProperty(grid, "offsetWidth", { configurable: true, get: () => parseFloat(board.style.width) - 96 || 480 });
    Object.defineProperty(grid, "offsetLeft", { configurable: true, value: 96 });
    const row = container.querySelector<HTMLElement>(".ce-lanes > div")!;
    row.getBoundingClientRect = () => new DOMRect(0, 0, 96, parseFloat(roll.style.getPropertyValue("--ce-height")) || 20);
    zoom("time-out");
    const small = parseFloat(board.style.width);
    expect(small).toBeLessThan(576);
    zoom("time-in");
    expect(parseFloat(board.style.width)).toBeGreaterThan(small);
    zoom("row-in");
    const tall = parseFloat(roll.style.getPropertyValue("--ce-height"));
    expect(tall).toBeGreaterThan(20);
    zoom("row-out");
    expect(parseFloat(roll.style.getPropertyValue("--ce-height"))).toBeLessThan(tall);
    zoom("fit");
    expect(roll.scrollLeft).toBe(0);
    expect(edits()).toEqual([]);
  }
});

const base = { document_start: 3, revision: 10, content_epoch: 20, save_epoch: 5 };
function song(revision: number, bar: number, content_epoch = revision * 2, save_epoch = 5) {
  const snap = fixture(revision);
  snap.authored.project.tracks[0].placements[1].pass = { start: at(bar), end: at(bar + 1) };
  return { ...snap, file_path: "/music/session.ocp", content_epoch, save_epoch,
    dsl_source: "repeat starts at " + bar };
}

it("keeps the selected part and named port on an attached move, then rejects a replaced output", async () => {
  invokeMock.mockResolvedValueOnce(song(10, 3));
  await store.initProject();
  render(() => <ClipEditor />);
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  fireEvent.click(button(/^Groove/));
  fireEvent.click(button(/^Hats/));
  expect(store.applyExternalSnapshot(song(11, 4), false, base)).toBe(true);
  expect(store.selectedPlacementId()).toBe(4);
  expect(store.selectedClipPart()).toMatchObject({ placement: 4, clip: 2, part: 11, output: "port:Hats" });
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  expect(screen.getByRole("group", { name: "Drum roll" })).toBeVisible();

  const next = song(12, 5);
  next.authored.project.clips[0].content.Instrument.outputs[2].id = 99;
  expect(store.applyExternalSnapshot(next, false, { ...base, revision: 11, content_epoch: 22 })).toBe(true);
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.selectedClipPart()).toBeUndefined();
});

it("keeps the second placement displayed after an inverse, a no-op and repeated terminal changes", async () => {
  invokeMock.mockResolvedValueOnce(song(10, 2));
  await store.initProject();
  render(() => <ClipEditor />);
  const placement = screen.getByLabelText("Placement");
  fireEvent.change(placement, { target: { value: "4" } });
  fireEvent.click(button(/^Groove/));
  const check = (bar: number) => {
    expect(store.selectedPlacementId()).toBe(4);
    expect(button(/^Groove/)).toHaveAttribute("aria-pressed", "true");
    expect(placement).toHaveValue("4");
    expect(placement).toHaveDisplayValue(`2 · Phrases · Repeat · ${bar}:1:0`);
  };
  const inverse = song(10, 2, 22);
  expect(store.applyExternalSnapshot(inverse)).toBe(true);
  expect(store.applyExternalSnapshot(inverse)).toBe(false);
  check(2);
  const mute = song(11, 2, 24);
  mute.dsl_source += " muted";
  Object.assign(mute.authored.project.tracks[0].placements[1], { muted: true });
  expect(store.applyExternalSnapshot(mute, false, { ...base, content_epoch: 22 })).toBe(true);
  check(2);
  expect(store.applyExternalSnapshot(song(12, 2, 26), false, { ...base, revision: 11, content_epoch: 24 })).toBe(true);
  check(2);
  expect(store.applyExternalSnapshot(song(13, 3, 28), false, { ...base, revision: 12, content_epoch: 26 })).toBe(true);
  check(3);
  store.setSelectedPlacementId(3);
  expect(placement).toHaveValue("3");
  store.setSelectedPlacementId(4);
  check(3);
});

it.each(["mute", "move batch"])("keeps an attached %s through adjacent Undo and Redo", async action => {
  const muted = action === "mute";
  // Each changed operation and the final publication advance the content epoch.
  const epoch = muted ? 22 : 23;
  const changed = (revision: number, content: number, save = 5) => {
    const snap = song(revision, muted ? 3 : 4, content, save);
    if (muted) {
      Object.assign(snap.authored.project.tracks[0].placements[1], { muted: true });
      snap.dsl_source += " muted";
    }
    return snap;
  };
  const before = song(10, 3);
  invokeMock.mockResolvedValueOnce(before);
  await store.initProject();
  render(() => <ClipEditor />);
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  fireEvent.click(button(/^Groove/));
  fireEvent.click(button(/^Hats/));
  const check = (revision: number, applied: boolean) => {
    expect(store.documentRevision()).toBe(revision);
    expect(store.authoredRows()[0].placements[1]).toMatchObject({
      start: !muted && applied ? 12 : 8, muted: muted && applied,
    });
    expect(screen.getByLabelText("Placement")).toHaveValue("4");
    expect(store.selectedPlacementId()).toBe(4);
    expect(store.selectedClipPart()).toMatchObject({ placement: 4, clip: 2, part: 11, output: "port:Hats" });
    expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("group", { name: "Drum roll" })).toBeVisible();
  };
  listenMock.mockClear();
  const stop = mountExternalProjectChanges(Promise.resolve());
  try {
    await Promise.resolve();
    const listener = (name: string) => listenMock.mock.calls.find(([event]) => event === name)![1];
    listener("terminal_attachment")({ payload: true });
    listener("agent_project_changed")({ payload: {
      snapshot: { ...changed(11, epoch), dirty: true }, replaces_document: false, terminal_placement_base: base,
    } });
  } finally {
    stop();
  }
  check(11, true);
  expect(store.dirty()).toBe(true);
  let saveEpoch = 5;
  if (!muted) {
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile(before.file_path), revision: 11, save_epoch: ++saveEpoch });
    expect(await store.saveFile()).toBe(true);
    check(11, true);
    expect(store.dirty()).toBe(false);
  }
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: song(12, 3, epoch + 1, saveEpoch) });
  await store.undo();
  check(12, false);
  if (!muted) {
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile(before.file_path), revision: 12, save_epoch: ++saveEpoch });
    expect(await store.saveFile()).toBe(true);
  }
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: changed(13, epoch + 2, saveEpoch) });
  await store.redo();
  check(13, true);
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: song(14, 3, epoch + 3, saveEpoch) });
  await store.undo();
  check(14, false);
  // Even a batch consumes only one entry. The preceding rewrite reused IDs.
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: song(15, 2, epoch + 4, saveEpoch) });
  await store.undo();
  expect(store.documentRevision()).toBe(15);
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.selectedClipPart()).toBeUndefined();
});

it.each(["local no-op", "committed inverse"])("keeps exactly one proven terminal step after a %s", async kind => {
  invokeMock.mockResolvedValueOnce(song(10, 3));
  await store.initProject();
  store.setSelectedPlacementId(4);
  const pick = { placement: 4, clip: 2, part: 11, name: "Groove", output: "port:Hats" };
  store.setSelectedClipPart(pick);
  expect(store.applyExternalSnapshot(song(11, 4), false, base)).toBe(true);
  const content = kind === "local no-op" ? 22 : 24;
  const refresh = song(11, 4, content);
  if (kind === "local no-op") expect(await store.scopedEdit(11, async () => refresh)).toBe(true);
  else expect(store.applyExternalSnapshot(refresh)).toBe(true);
  expect(store.selectedClipPart()).toEqual(pick);
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: song(12, 3, content + 1) });
  await store.undo();
  expect(store.documentRevision()).toBe(12);
  expect(store.selectedPlacementId()).toBe(4);
  expect(store.selectedClipPart()).toEqual(pick);
  // The refresh does not authorize a step before the attached edit.
  invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: song(13, 2, content + 2) });
  await store.undo();
  expect(store.documentRevision()).toBe(13);
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.selectedClipPart()).toBeUndefined();
});

it.each(["save as", "missed save", "unmarked rewrite"])(
  "does not carry an attached history proof across %s", async boundary => {
    const before = song(10, 3);
    invokeMock.mockResolvedValueOnce(before);
    await store.initProject();
    expect(store.applyExternalSnapshot(song(11, 4), false, base)).toBe(true);
    const rewrite = boundary === "unmarked rewrite";
    if (rewrite) expect(store.applyExternalSnapshot(song(12, 5, 23), false)).toBe(true);
    const revision = rewrite ? 12 : 11;
    const path = boundary === "save as" ? "/music/other.ocp" : undefined;
    const saved = { ...makeSavedFile(path ?? before.file_path), revision, save_epoch: boundary === "missed save" ? 7 : 6 };
    invokeMock.mockResolvedValueOnce(saved);
    expect(await store.saveFile(path)).toBe(true);
    store.setSelectedPlacementId(4);
    store.setSelectedClipPart({ placement: 4, clip: 2, part: 11, name: "Groove", output: "port:Hats" });
    const snapshot = song(revision + 1, rewrite ? 4 : 3, rewrite ? 24 : 23, saved.save_epoch);
    snapshot.file_path = saved.path;
    invokeMock.mockResolvedValueOnce({ status: "applied", snapshot });
    await store.undo();
    expect(store.documentRevision()).toBe(revision + 1);
    expect(store.selectedPlacementId()).toBeNull();
    expect(store.selectedClipPart()).toBeUndefined();
  },
);

it.each(["isolated", "part", "preset", "selector", "port", "gap", "jump"])(
  "clears a pick when Undo cannot establish identity (%s)", async reason => {
    invokeMock.mockResolvedValueOnce(song(10, 3));
    await store.initProject();
    expect(store.applyExternalSnapshot(song(11, 4), false, base)).toBe(true);
    store.setSelectedPlacementId(3);
    store.setSelectedClipPart({ placement: 3, clip: 2, part: 11, name: "Groove", output: "port:Hats" });
    const restored = song(12, 3, 23);
    if (reason === "isolated") restored.authored = fixture(12, true).authored;
    if (reason === "gap") restored.content_epoch++;
    const score = restored.authored.project.clips[0].content.Instrument;
    if (reason === "part") score.instruments[1].id++;
    if (reason === "preset") score.instruments[1].preset = "Other";
    if (reason === "selector") score.outputs[2].selector.Port = "Other";
    if (reason === "port") score.outputs[2].id++;
    if (reason === "jump") {
      invokeMock.mockResolvedValueOnce({ entries: [], applied: 1, total: 1, journaled: false });
      await store.refreshHistory();
    }
    invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: restored });
    if (reason === "jump") await store.restoreUndoLevel(0);
    else await store.undo();
    expect(store.documentRevision()).toBe(12);
    expect(store.selectedPlacementId()).toBeNull();
    expect(store.selectedClipPart()).toBeUndefined();
  },
);

it("uses the live pick when a different placement is selected during Undo", async () => {
  invokeMock.mockResolvedValueOnce(song(10, 3));
  await store.initProject();
  expect(store.applyExternalSnapshot(song(11, 4), false, base)).toBe(true);
  let release!: () => void;
  invokeMock.mockReturnValueOnce(new Promise(resolve => {
    release = () => resolve({ status: "applied", snapshot: song(12, 3, 23) });
  }));
  const pending = store.undo();
  store.setSelectedPlacementId(4);
  const pick = { placement: 4, clip: 2, part: 10, name: "Upper", output: "out1" };
  store.setSelectedClipPart(pick);
  release();
  await pending;
  expect(store.selectedPlacementId()).toBe(4);
  expect(store.selectedClipPart()).toEqual(pick);
});

it.each(["jump", "missed publication", "single publication"])(
  "clears a reused occurrence ID when identical text hides a new identity map (%s)", async path => {
    invokeMock.mockResolvedValueOnce(song(10, 3));
    await store.initProject();
    render(() => <ClipEditor />);
    fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
    fireEvent.click(button(/^Groove/));
    fireEvent.click(button(/^Hats/));
    expect(store.selectedPlacementId()).toBe(4);
    expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");

    // A reparse can allocate an earlier event before either placement.
    // ID 4 now names the first occurrence of the very same definition.
    const revision = path === "missed publication" ? 12 : 11;
    const next = song(revision, 3);
    const occurrences = next.authored.project.tracks[0].placements;
    occurrences[0].id = 4;
    occurrences[1].id = 5;
    expect(next.dsl_source).toBe(store.dslSource());
    if (path === "jump") {
      invokeMock.mockResolvedValueOnce({ entries: [], applied: 2, total: 2, journaled: false });
      await store.refreshHistory();
      invokeMock.mockResolvedValueOnce({ status: "applied", snapshot: next });
      await store.restoreUndoLevel(0);
    } else {
      expect(store.applyExternalSnapshot(next)).toBe(true);
    }
    expect(store.documentRevision()).toBe(revision);
    expect(store.authoredRows()[0].placements[0].id).toBe(4);
    expect(store.selectedPlacementId()).toBeNull();
    expect(store.selectedClipPart()).toBeUndefined();
    expect(screen.queryByRole("group", { name: "Drum roll" })).toBeNull();
  },
);

it("keeps the pick through a same-revision save, inverse and a trusted local edit", async () => {
  const current = song(10, 3);
  invokeMock.mockResolvedValueOnce(current);
  await store.initProject();
  store.setSelectedPlacementId(4);
  const pick = { placement: 4, clip: 2, part: 11, name: "Groove", output: "port:Hats" };
  store.setSelectedClipPart(pick);
  const check = () => {
    expect(store.selectedPlacementId()).toBe(4);
    expect(store.selectedClipPart()).toEqual(pick);
  };
  expect(store.applyExternalSnapshot({ ...current, save_epoch: 6 })).toBe(true);
  check();
  expect(store.applyExternalSnapshot({ ...current, save_epoch: 6, content_epoch: 24 })).toBe(true);
  check();
  expect(await store.scopedEdit(10, async () => song(11, 4, 25, 6))).toBe(true);
  check();
});

function isolatedOutput() {
  const doc = fixture(2);
  const content = fixture(2, true).authored.project.tracks[0].placements[0].content;
  if (!("Inline" in content && "Instrument" in content.Inline.content)) throw new Error("Expected instrument fixture");
  const copy = content.Inline;
  const project = doc.authored.project;
  project.clips.push({ id: copy.id, name: copy.name, content: { Instrument: content.Inline.content.Instrument } });
  Object.assign(project.tracks[0].placements[0].content, { Shared: { id: copy.id, name: copy.name } });
  return doc;
}

it("tracks the latest part and note selected while another instrument's send is changing", async () => {
  render(() => <ClipEditor />);
  localScope();
  fireEvent.click(button(/^Groove/));
  fireEvent.click(button(/^Hats/));
  const finish = delayNoteEdit();
  fireEvent.click(button(/^Remove send to Master/));
  fireEvent.click(button(/^Upper/));
  fireEvent.click(button(/^D4 ·/));
  const next = isolatedOutput();
  Object.assign(next.authored.project.clips[1].content.Instrument.outputs[2].mix, { routes: { Explicit: [] } });
  await finish(next);
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(button(/^Delete event$/));
  expect(edits()[0].request).toMatchObject({ instrument_id: 110, change: { action: "delete", event_id: 122 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("does not guess a member by ordinal after an unrelated replacement with matching local names", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^E4 ·/));
  await applyClipEdit(isolatedOutput());
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^E4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(edits()).toHaveLength(0);
});

it.each(["field", "insertion"])("protects a note %s from every routing entry point until cancellation", mode => {
  render(() => <ClipEditor />);
  if (mode === "insertion") fireEvent.keyDown(button(/^C4 ·/), { key: "Insert" });
  else enter("Gate", "2/3q");
  fireEvent.click(button(/^out2/));
  const controls = [button(/^Add send target/), button(/^Connection target/), button(/^Remove send to Bus · Room/)];
  for (const control of controls) {
    expect(control).toBeDisabled();
    fireEvent.click(control);
  }
  fireEvent.keyDown(button(/^out2/), { shiftKey: true, key: "B" });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(invokeMock.mock.calls.filter(([command]) => command === "clip_edit_output")).toHaveLength(0);
  expect(screen.getByLabelText("Gate")).toHaveValue(mode === "insertion" ? "1/4q" : "2/3q");
  if (mode === "insertion") fireEvent.keyDown(screen.getByLabelText("Gate"), { key: "Escape" });
  else fireEvent.click(button(/^Cancel$/));
  for (const control of controls) expect(control).toBeEnabled();
  fireEvent.keyDown(button(/^out2/), { shiftKey: true, key: "B" });
  expect(screen.getByRole("dialog")).toBeVisible();
  expect(edits()).toEqual([]);
});

it("keeps routes disabled until the note edit has actually committed", async () => {
  render(() => <ClipEditor />);
  enter("Velocity", "99");
  const finish = delayNoteEdit();
  fireEvent.click(button(/^Apply$/));
  fireEvent.click(button(/^D4 ·/));
  expect(button(/^Remove send to Master/)).toBeDisabled();
  await finish(fixture(2));
  expect(button(/^Remove send to Master/)).toBeEnabled();
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "true");
});

it("finishes a spelling-only note correction locally so it cannot hold routing", () => {
  render(() => <ClipEditor />);
  enter("Velocity", "75.0");
  expect(button(/^Add send target/)).toBeDisabled();
  fireEvent.click(button(/^Apply$/));
  expect(button(/^Add send target/)).toBeEnabled();
  expect(button(/^Apply$/)).toBeDisabled();
  expect(edits()).toEqual([]);
});

it("allows note navigation but no new edits while a routing request is pending", async () => {
  render(() => <ClipEditor />);
  const finish = delayNoteEdit();
  fireEvent.click(button(/^Remove send to Master/));
  expect(screen.getByLabelText("MIDI pitch")).toBeDisabled();
  expect(button(/^Insert note$/)).toBeDisabled();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  expect(button(/^E4 ·/)).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(button(/^E4 ·/), { key: "Insert" });
  fireEvent.keyDown(button(/^E4 ·/), { key: "ArrowUp" });
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  fireEvent.click(button(/^Groove/));
  expect(screen.getByLabelText("Pad")).toBeDisabled();
  expect(button(/^Delete event$/)).toBeDisabled();
  await finish(fixture(2));
  expect(screen.getByLabelText("Pad")).toBeEnabled();
  expect(button(/^Insert note$/)).toBeEnabled();
  expect(edits()).toEqual([]);
});

it("retains a refused note edit and releases routing only on correction", async () => {
  render(() => <ClipEditor />);
  enter("Velocity", "86");
  invokeMock.mockRejectedValueOnce({ message: "Note refused" });
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.error()).toBe("Note refused"));
  expect(screen.getByLabelText("Velocity")).toHaveValue(86);
  expect(button(/^Add send target/)).toBeDisabled();
  expect(screen.getByRole("status")).toHaveTextContent(i18n.t("clipEditor.finishNote"));
  enter("Velocity", "75");
  expect(button(/^Add send target/)).toBeEnabled();
  expect(screen.queryByRole("status")).toBeNull();
});

it("protects an incomplete optional velocity even when the input still reports an empty value", async () => {
  const doc = fixture(2);
  const event = doc.authored.project.clips[0].content.Instrument.instruments[0].events[0];
  Object.assign(event.kind, { Notes: { pitches: [pitch("C")], performance: { duration: half } } });
  await applyClipEdit(doc);
  render(() => <ClipEditor />);
  const velocity = screen.getByLabelText<HTMLInputElement>("Velocity");
  expect(velocity.value).toBe("");
  Object.defineProperty(velocity, "validity", { value: { badInput: true } });
  fireEvent.input(velocity);
  expect(button(/^Add send target/)).toBeDisabled();
  fireEvent.keyDown(velocity, { key: "Escape" });
  expect(button(/^Add send target/)).toBeEnabled();
});
