import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { ClipEditor } from "../../components/ClipEditor";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { ClipTimeline } from "../../components/ClipTimeline";
import { DslEditor } from "../../components/DslEditor";
import { Toolbar } from "../../components/Toolbar";
import { TooltipLayer } from "../../components/Tooltip";
import { i18n, LOCALES } from "../../stores/i18n";
import { openResourceClip } from "../../stores/clipResources";
import { panelStore } from "../../stores/panels";
import { dispatchKeydown } from "../../stores/keymap";
import { setGridDivision } from "../../stores/grid";
import { store } from "../../stores/project";
import { hasClipDraft, holdDocumentWrite } from "../../stores/documentAdmission";
import { mountExternalProjectChanges, terminalEditing } from "../../stores/externalProjectChanges";
import * as clipMusic from "../../utils/clipMusic";
import { synthPointer as pointer } from "../helpers/synthRange";
import { invokeMock, listenMock, makeSnapshot, saveDialogMock } from "../setup";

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
  const sample = { id: 6, name: "Sweep", content: { Sample: { sample: "audio/sweep.wav", gain: { Db: -6.123456 }, pitch: { semitones: 2, cents: 37.125 }, reverse: true } } };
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

function repeatedSampleFixture(revision: number) {
  const snapshot = fixture(revision);
  const { project } = snapshot.authored;
  const [phraseTrack, sampleTrack] = project.tracks;
  const placement = sampleTrack.placements[0];
  if (!("Inline" in placement.content) || !placement.content.Inline) throw new Error("Expected a sample clip");
  const clip = placement.content.Inline;
  const content = { Shared: { name: clip.name, id: clip.id } };
  return { ...snapshot, authored: { ...snapshot.authored, project: {
    ...project,
    clips: [...project.clips, clip],
    tracks: [phraseTrack, { ...sampleTrack, placements: [
      { ...placement, content },
      { id: 7, pass: { start: at(2), end: at(3) }, content },
    ] }],
  } } };
}

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "get_project") return fixture();
    if (cmd === "clip_notes") return fixture(store.documentRevision() + 1);
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    if (cmd === "set_clip_audition_focus") return;
    throw new Error("Unexpected command " + cmd);
  });
  await store.initProject();
});
afterEach(() => {
  closeContextMenu();
  cleanup();
  setGridDivision(4);
  panelStore.closeSidebar();
  panelStore.closePanel("clips");
  i18n.setLocale("en");
});

const button = (name: RegExp) => screen.getByRole("button", { name });
const sampleDial = (name: string) => screen.getByRole("button", { name });
function sampleNumber(name: string) {
  fireEvent.doubleClick(sampleDial(name));
  return screen.getByRole<HTMLInputElement>("spinbutton", { name });
}
/** Type into exact entry and confirm it, as an operator does. */
function enterSample(name: string, value: string) {
  const field = sampleNumber(name);
  fireEvent.input(field, { target: { value } });
  fireEvent.keyDown(field, { key: "Enter" });
}

it.each([[4, 2, "Theme"], [8, 6, "Sweep"]])(
  "auditions the clip at the local start when placement %i and its track are muted",
  (placementId, clipId, label) => {
    const snapshot = fixture(2);
    const project = snapshot.authored.project;
    store.applyPreviewSnapshot({ ...snapshot, authored: { ...snapshot.authored, project: { ...project,
      tracks: project.tracks.map(track => ({ ...track, muted: true, placements: track.placements.map(placement => ({
        ...placement, name: "Muted placement", muted: true,
      })) })),
    } } });
    store.selectPlacement(placementId);
    const preview = vi.spyOn(store, "previewAuthored").mockImplementation(() => undefined);
    onTestFinished(() => preview.mockRestore());
    render(() => <ClipEditor />);
    fireEvent.click(screen.getByRole("button", { name: "Preview clip" }));
    expect(preview).toHaveBeenCalledWith({ kind: "clip", id: clipId }, 0, label);
    expect(store.selectedPlacementId()).toBe(placementId);
  },
);

it("auditions the focused clip with Space in the editor", () => {
  store.selectPlacement(4);
  const preview = vi.spyOn(store, "previewAuthored").mockImplementation(() => undefined);
  onTestFinished(() => preview.mockRestore());
  panelStore.openBottom("clips");
  panelStore.setActiveRegion("bottom");
  onTestFinished(() => { panelStore.setActiveRegion("timeline"); });
  render(() => <ClipEditor />);
  const editor = screen.getByRole("region", { name: i18n.t("clipEditor.title") });
  editor.focus();
  expect(dispatchKeydown(new KeyboardEvent("keydown", { key: " ", bubbles: true }))).toBe(true);
  expect(preview).toHaveBeenCalledWith({ kind: "clip", id: 2 }, 0, "Theme");
});

it("updates audition focus for clip changes, automation, and a covered editor", async () => {
  const [visible, setVisible] = createSignal(true);
  const focusCalls = () => invokeMock.mock.calls.filter(([command]) => command === "set_clip_audition_focus");
  const desired = () => focusCalls().map(([, args]) => args.clipId);
  const initial = fixture(2);
  const project = initial.authored.project;
  const fade = { id: 91, name: "Fade", content: { Automation: { target: { MasterMix: { control: "Vol" } }, points: [] } } };
  const snapshot = { ...initial, authored: { ...initial.authored, project: { ...project, clips: [...project.clips, fade] } } };
  store.applyPreviewSnapshot(snapshot);
  store.selectPlacement(3);
  render(() => <ClipEditor visible={visible()} />);
  await waitFor(() => expect(focusCalls()).toEqual([["set_clip_audition_focus", {
    clipId: 2, base: expect.objectContaining({ document_start: 3, revision: 2, content_epoch: 2, save_epoch: 5 }),
  }]]));

  expect(store.selectPlacement(4)).toBe(true);
  expect(store.applyPreviewSnapshot({ ...snapshot, revision: 3, content_epoch: 3 })).toBe(true);
  await Promise.resolve();
  expect(desired()).toEqual([2]);

  expect(store.selectPlacement(8)).toBe(true);
  await waitFor(() => expect(desired()).toEqual([2, 6]));
  expect(store.openClipDefinition(91)).toBe(true);
  expect(screen.queryByRole("button", { name: "Preview clip" })).toBeNull();
  await waitFor(() => expect(desired()).toEqual([2, 6, null]));

  expect(store.selectPlacement(8)).toBe(true);
  await waitFor(() => expect(desired()).toEqual([2, 6, null, 6]));
  setVisible(false);
  await waitFor(() => expect(desired()).toEqual([2, 6, null, 6, null]));
});

it("keeps focus on the replacement editor when an earlier focus command finishes late", async () => {
  let finishFirst!: () => void;
  const first = new Promise<void>(resolve => { finishFirst = resolve; });
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => command === "set_clip_audition_focus" && args.clipId === 2
    ? first : fallback(command, args));
  const desired = () => invokeMock.mock.calls.filter(([command]) => command === "set_clip_audition_focus")
    .map(([, args]) => args.clipId);
  store.selectPlacement(3);
  const old = render(() => <ClipEditor />);
  try {
    await waitFor(() => expect(desired()).toEqual([2]));
    old.unmount();
    store.selectPlacement(8);
    const next = render(() => <ClipEditor />);
    finishFirst();
    await waitFor(() => expect(desired()).toEqual([2, 6]));
    next.unmount();
    await waitFor(() => expect(desired()).toEqual([2, 6, null]));
  } finally {
    finishFirst();
  }
});

it("keeps the open roll's note projection when only instrument gain changes", () => {
  const initial = fixture();
  store.applyPreviewSnapshot(initial);
  store.setSelectedPlacementId(3);
  const timing = vi.spyOn(clipMusic, "rollTiming");
  onTestFinished(() => timing.mockRestore());
  render(() => <ClipEditor />);
  expect(timing).toHaveBeenCalled();
  timing.mockClear();

  const { project } = initial.authored;
  const [clip] = project.clips;
  const score = clip.content.Instrument;
  const [part, ...otherParts] = score.instruments;
  if (!part.main_mix) throw new Error("Expected an instrument with a main mix");
  const gainEdit = { ...part, main_mix: { ...part.main_mix, gain: { Db: -6 } } };
  const publish = (revision: number, instrument: typeof part) => {
    const snapshot = {
      ...initial, revision, content_epoch: revision,
      authored: { ...initial.authored, project: { ...project, clips: [{
        ...clip, content: { Instrument: { ...score, instruments: [instrument, ...otherParts] } },
      }] } },
    };
    return store.applyPreviewSnapshot(snapshot);
  };
  expect(publish(2, gainEdit)).toBe(true);
  expect(timing).not.toHaveBeenCalled();

  expect(publish(3, { ...gainEdit, events: gainEdit.events.slice(0, 1) })).toBe(true);
  expect(timing).toHaveBeenCalledTimes(1);
});

it("applies a sparse sample patch with the chosen occurrence scope and original precision", async () => {
  store.applyPreviewSnapshot(repeatedSampleFixture(2));
  store.setSelectedPlacementId(8);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => command === "clip_sample_settings"
    ? repeatedSampleFixture(3) : fallback?.(command, args));
  render(() => <ClipEditor />);
  const scope = screen.getByRole("combobox", { name: "Edit scope" });
  expect(scope).toHaveValue("linked");
  expect(sampleNumber("Gain (dB)")).toHaveValue(-6.123456);
  expect(sampleNumber("Pitch (semitones)")).toHaveValue(2.37125);
  expect(screen.getByRole("switch", { name: "Keep Pitch" })).toBeChecked();
  expect(screen.getByText("audio/sweep.wav")).toBeVisible();
  expect(button(/^Apply$/)).toBeDisabled();

  fireEvent.change(scope, { target: { value: "occurrence" } });
  enterSample("Speed (×)", "1.234567");
  fireEvent.click(screen.getByRole("switch", { name: "Reverse playback" }));
  expect(invokeMock.mock.calls.filter(([command]) => command === "clip_sample_settings")).toHaveLength(0);
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock.mock.calls.filter(([command]) => command === "clip_sample_settings")).toEqual([
    ["clip_sample_settings", { request: {
      base: { document_start: 3, revision: 2, content_epoch: 2, save_epoch: 5 },
      placement_id: 8, clip_id: 6, scope: "occurrence", changes: { speed: 1.234567, reverse: false },
    } }],
  ]);
});

it("stages wheel, relative drag and exact sample settings until Apply", async () => {
  store.setSelectedPlacementId(8);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => command === "clip_sample_settings"
    ? fixture(2) : fallback?.(command, args));
  render(() => <ClipEditor />);
  for (const name of ["Gain (dB)", "Speed (×)", "Stretch (×)", "Pitch (semitones)", "Source tempo (BPM)",
    "Formant shift (semitones)"]) {
    expect(sampleDial(name)).toBeEnabled();
  }
  expect(screen.queryByRole("spinbutton")).toBeNull();
  const speed = sampleDial("Speed (×)");
  expect(fireEvent.wheel(speed, { deltaY: -40 })).toBe(false);
  expect(speed).toHaveAccessibleDescription("1.01 ×");
  pointer(speed, "pointerdown", 1, 100);
  pointer(window, "pointermove", 1, 96);
  expect(speed).toHaveAccessibleDescription("1.08 ×");
  pointer(window, "pointercancel", 1, 96);
  expect(speed).toHaveAccessibleDescription("1.01 ×");

  const formant = sampleDial("Formant shift (semitones)");
  pointer(formant, "pointerdown", 2, 100);
  pointer(window, "pointermove", 2, 80);
  pointer(window, "pointerup", 2, 80);
  expect(formant).toHaveAccessibleDescription("3 st");

  const tempoLabel = "Source tempo (BPM)";
  expect(sampleDial(tempoLabel)).toHaveAccessibleDescription("—");
  fireEvent.keyDown(sampleDial(tempoLabel), { key: "F2" });
  const tempo = screen.getByRole("spinbutton", { name: tempoLabel });
  await waitFor(() => expect(tempo).toHaveFocus());
  expect(tempo).toHaveValue(null);
  fireEvent.input(tempo, { target: { value: "132.1234567" } });
  fireEvent.keyDown(tempo, { key: "Enter" });
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_sample_settings")).toBe(false);
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_sample_settings")?.[1])
    .toMatchObject({ request: { changes: { speed: 1.01, formant: 3, source_tempo: 132.1234567 } } });
});

it("protects a sample draft when changing placement, clip, or panel", () => {
  store.applyPreviewSnapshot(repeatedSampleFixture(2));
  store.selectPlacement(3);
  store.setSelectedPlacementId(8);
  panelStore.openBottom("clips");
  render(() => <ClipEditor />);
  const speed = () => sampleNumber("Speed (×)");
  const placement = screen.getByRole("combobox", { name: "Placement" });
  const other = button(/^Theme$/);

  enterSample("Speed (×)", "1.75");
  expect(placement).toBeDisabled();
  expect(other).toBeDisabled();
  expect(button(/^Close Sweep$/)).toBeDisabled();
  fireEvent.change(placement, { target: { value: "7" } });
  fireEvent.click(other);
  expect(store.selectedPlacementId()).toBe(8);
  expect(placement).toHaveValue("8");
  expect(speed()).toHaveValue(1.75);

  panelStore.openBottom("mixer");
  panelStore.openDetail();
  panelStore.closeBottom();
  panelStore.detachPanel("clips");
  expect(panelStore.bottomMode()).toBe("clips");
  expect(panelStore.getFloating("clips")).toBeUndefined();
  expect(speed()).toHaveValue(1.75);

  // Escape first leaves exact entry, then cancels the staged draft.
  fireEvent.keyDown(speed(), { key: "Escape" });
  fireEvent.keyDown(sampleDial("Speed (×)"), { key: "Escape" });
  expect(hasClipDraft()).toBe(false);
  expect(speed()).toHaveValue(1);
  expect(placement).toBeEnabled();
  fireEvent.change(placement, { target: { value: "7" } });
  expect(store.selectedPlacementId()).toBe(7);
  panelStore.openBottom("mixer");
  expect(panelStore.bottomMode()).toBe("mixer");
  panelStore.closeBottom();
  expect(panelStore.bottomMode()).toBeNull();
});

it("protects a sample draft from the DSL selector and timeline during a pending clip write", () => {
  store.applyPreviewSnapshot(repeatedSampleFixture(2));
  store.setSelectedPlacementId(8);
  const { container } = render(() => <><ClipEditor /><DslEditor /><ClipTimeline /></>);
  const source = within(container.querySelector<HTMLElement>(".dsl-editor-panel")!);
  const placement = source.getByRole("combobox", { name: "Placement" });
  const other = container.querySelector<HTMLButtonElement>('[data-placement="7"]')!;
  enterSample("Speed (×)", "1.75");
  const speed = sampleNumber("Speed (×)");
  expect(placement).toBeDisabled();
  fireEvent.change(placement, { target: { value: "7" } });
  expect(placement).toHaveValue("8");

  const release = holdDocumentWrite(() => true, "clip");
  try {
    expect(store.clipMenuPending()).toBe(true);
    fireEvent.click(other);
    fireEvent.dblClick(other);
    fireEvent.keyDown(other, { key: "Enter" });
    expect(store.selectedPlacementId()).toBe(8);
    expect(speed).toHaveValue(1.75);
  } finally {
    release();
  }

  fireEvent.click(button(/^Cancel$/));
  expect(placement).toBeEnabled();
  fireEvent.change(placement, { target: { value: "7" } });
  expect(store.selectedPlacementId()).toBe(7);
  expect(sampleNumber("Speed (×)")).toHaveValue(1);
});

it.each(["note", "DSL position"])("keeps a %s draft when changing shared placements", draft => {
  store.selectPlacement(3);
  const { container } = render(() => <><ClipEditor /><DslEditor /></>);
  const placements = screen.getAllByRole("combobox", { name: "Placement" });
  expect(placements).toHaveLength(2);
  if (draft === "note") showNoteDetails();
  const field = draft === "note" ? screen.getByLabelText("Velocity")
    : within(container.querySelector<HTMLElement>(".dsl-editor-panel")!).getByLabelText("New position");
  const value = draft === "note" ? 99 : "4:1";
  fireEvent.input(field, { target: { value: String(value) } });
  expect(hasClipDraft()).toBe(true);

  for (const placement of placements) {
    expect(placement).toBeDisabled();
    fireEvent.change(placement, { target: { value: "4" } });
    expect(placement).toHaveValue("3");
    expect(store.selectedPlacementId()).toBe(3);
    expect(field).toHaveValue(value);
  }

  fireEvent.keyDown(field, { key: "Escape" });
  expect(hasClipDraft()).toBe(false);
  for (const placement of placements) expect(placement).toBeEnabled();
  fireEvent.change(placements[0], { target: { value: "4" } });
  expect(store.selectedPlacementId()).toBe(4);
});

it("keeps a submitted note form on its placement when the edit is refused", async () => {
  store.selectPlacement(3);
  render(() => <ClipEditor />);
  enter("Velocity", "99");
  const field = screen.getByLabelText("Velocity");
  const placement = screen.getByRole("combobox", { name: "Placement" });
  let refuse!: (error: Error) => void;
  invokeMock.mockImplementationOnce(() => new Promise((_resolve, reject) => { refuse = reject; }));
  fireEvent.click(button(/^Apply$/));
  expect(store.clipMenuPending()).toBe(true);
  expect(placement).toBeDisabled();
  fireEvent.change(placement, { target: { value: "4" } });
  expect(store.selectedPlacementId()).toBe(3);
  expect(placement).toHaveValue("3");

  refuse(new Error("Note edit refused"));
  await waitFor(() => expect(store.error()).toBe("Note edit refused"));
  expect(button(/^Apply$/)).toBeEnabled();
  expect(field).toHaveValue(99);
  expect(placement).toBeDisabled();

  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(placement).toBeEnabled());
  fireEvent.change(placement, { target: { value: "4" } });
  expect(store.selectedPlacementId()).toBe(4);
});

it("protects a sample draft while its editor floats", () => {
  store.setSelectedPlacementId(8);
  panelStore.detachPanel("clips");
  render(() => <ClipEditor />);
  enterSample("Speed (×)", "2");
  const speed = sampleNumber("Speed (×)");
  panelStore.toggleMinimize("clips");
  panelStore.dockPanel("clips");
  panelStore.closePanel("clips");
  expect(panelStore.getFloating("clips")?.minimized).toBe(false);
  expect(speed).toHaveValue(2);

  fireEvent.click(button(/^Cancel$/));
  panelStore.toggleMinimize("clips");
  expect(panelStore.getFloating("clips")?.minimized).toBe(true);
  panelStore.dockPanel("clips");
  expect(panelStore.getFloating("clips")).toBeUndefined();
  expect(panelStore.bottomMode()).toBe("clips");
});

it("does not submit a sample draft to a newer external snapshot", () => {
  store.applyPreviewSnapshot(repeatedSampleFixture(2));
  store.setSelectedPlacementId(8);
  render(() => <ClipEditor />);
  const speed = () => sampleNumber("Speed (×)");
  enterSample("Speed (×)", "2");
  expect(button(/^Apply$/)).toBeEnabled();
  store.applyPreviewSnapshot(repeatedSampleFixture(3));
  expect(speed()).toHaveValue(1);
  expect(button(/^Apply$/)).toBeDisabled();
  fireEvent.click(button(/^Apply$/));
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_sample_settings")).toBe(false);
});

it("keeps a rejected sample draft, displays its issue, and releases the edit claim on cancel", async () => {
  store.setSelectedPlacementId(8);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_sample_settings") throw { kind: "unsupported", message: "Source tempo is required for tempo following." };
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  const follow = screen.getByRole("switch", { name: "Follow project tempo" });
  enterSample("Speed (×)", "1.25");
  fireEvent.click(follow);
  expect(hasClipDraft()).toBe(true);
  expect(button(/^Apply$/)).toBeEnabled();
  fireEvent.click(button(/^Apply$/));

  expect(await screen.findByRole("status")).toHaveTextContent("Source tempo is required for tempo following.");
  expect(sampleNumber("Speed (×)")).toHaveValue(1.25);
  expect(follow).toBeChecked();
  expect(hasClipDraft()).toBe(true);
  fireEvent.click(button(/^Cancel$/));
  expect(sampleNumber("Speed (×)")).toHaveValue(1);
  expect(follow).not.toBeChecked();
  expect(hasClipDraft()).toBe(false);
  expect(within(follow.closest("form")!).queryByRole("status")).toBeNull();
  expect(button(/^Apply$/)).toBeDisabled();
});

it("holds exact sample entry locally, keeps authored values outside the dial and clears a set tempo", async () => {
  const snapshot = fixture(2);
  const placement = snapshot.authored.project.tracks[1].placements[0];
  if (!("Inline" in placement.content) || !placement.content.Inline) throw new Error("Expected a sample clip");
  const sample = placement.content.Inline as unknown as { content: { Sample: Record<string, unknown> } };
  Object.assign(sample.content.Sample, { stretch: 8, source_tempo: 96 });
  store.applyPreviewSnapshot(snapshot);
  store.setSelectedPlacementId(8);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => command === "clip_sample_settings"
    ? fixture(3) : fallback?.(command, args));
  render(() => <ClipEditor />);
  const group = screen.getByRole("group", { name: "Sample playback" });
  const flags = within(group).getAllByRole("switch");
  expect(flags.map(flag => flag.getAttribute("aria-label") ?? flag.closest("label")!.textContent)).toHaveLength(6);
  expect(within(group).queryAllByRole("checkbox")).toEqual([]);

  // An authored stretch beyond the dial is shown as written and never pushed further out.
  const stretch = sampleDial("Stretch (×)");
  expect(stretch).toHaveAccessibleDescription("8 ×");
  fireEvent.keyDown(stretch, { key: "ArrowUp" });
  fireEvent.wheel(stretch, { deltaY: -40 });
  expect(stretch).toHaveAccessibleDescription("8 ×");
  expect(button(/^Apply$/)).toBeDisabled();
  expect(sampleNumber("Stretch (×)")).toHaveValue(8);
  fireEvent.keyDown(screen.getByRole("spinbutton", { name: "Stretch (×)" }), { key: "Escape" });

  // Typing stays in the field: blanks and values outside the accepted domain never stage.
  for (const value of ["", "0", "-1"]) {
    const speed = sampleNumber("Speed (×)");
    fireEvent.input(speed, { target: { value } });
    expect(button(/^Apply$/)).toBeDisabled();
    fireEvent.keyDown(speed, { key: "Enter" });
    expect(speed).toHaveAttribute("aria-invalid", "true");
    expect(button(/^Apply$/)).toBeDisabled();
    fireEvent.keyDown(speed, { key: "Escape" });
  }
  const pitch = sampleNumber("Pitch (semitones)");
  fireEvent.input(pitch, { target: { value: "30" } });
  fireEvent.keyDown(pitch, { key: "Enter" });
  expect(pitch).toHaveAttribute("aria-invalid", "true");
  // Escape restores the staged value and keeps the draft untouched.
  fireEvent.keyDown(pitch, { key: "Escape" });
  expect(screen.queryByRole("spinbutton")).toBeNull();
  expect(sampleDial("Pitch (semitones)")).toHaveAccessibleDescription("2.37125 st");
  expect(hasClipDraft()).toBe(false);

  // A value beyond the dial is still a valid authored stretch.
  enterSample("Speed (×)", "6");
  expect(sampleDial("Speed (×)")).toHaveAccessibleDescription("6 ×");
  expect(screen.queryByRole("spinbutton")).toBeNull();
  expect(sampleDial("Speed (×)")).toHaveFocus();
  const tempo = sampleDial("Source tempo (BPM)");
  expect(tempo).toHaveAccessibleDescription("96 BPM");
  enterSample("Source tempo (BPM)", "");
  expect(tempo).toHaveAccessibleDescription("—");
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_sample_settings")?.[1])
    .toMatchObject({ request: { changes: { speed: 6, source_tempo: null } } });
});

it("captures the selected hosted instrument and parameter on the captured document", async () => {
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_hosted_automation_controls") {
      return { preset: "clip.Theme.Upper@3", controls: [{ id: 0, label: "Cutoff" }, { id: 43, label: "Cutoff" }] };
    }
    if (command === "create_clip_hosted_automation") {
      const next = fixture(2);
      const retain = (length: number) => ({ length, changed: [] });
      const empty = retain(0);
      return {
        ...next,
        dsl_source: "\n// automation",
        project: { ...next.project, presets: [] },
        authored: { ...next.authored, project: { tracks: [{ id: 30, name: "Cutoff", placements: [] }],
          clips: [], buses: [], presets: [] } },
        edit_patch: {
          base: { document_start: 3, revision: 1, content_epoch: 1, save_epoch: 5 },
          prefix: store.dslSource().length, suffix: 0, audio: empty, audio_clips: [],
          authored: {
            tracks: { length: 3, changed: [2] }, definitions: retain(1), presets: retain(2), buses: retain(1),
          },
          score: { tracks: empty, definitions: empty, presets: retain(1), buses: empty },
        },
      };
    }
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  const picker = button(/^Pick parameter$/);
  fireEvent.click(picker);
  expect(await screen.findByRole("option", { name: "Cutoff · #43" })).toBeVisible();
  fireEvent.change(screen.getByRole("combobox", { name: "Parameter" }), { target: { value: "0" } });
  fireEvent.click(button(/^Create automation clip$/));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(store.authoredRows().map(row => row.name)).toEqual(["Phrases", "FX", "Cutoff"]);
  expect(store.dslSource()).toContain("// automation");
  const target = { placement_id: 3, clip_id: 2, instrument_id: 10,
    base: { document_start: 3, revision: 1, content_epoch: 1, save_epoch: 5 } };
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_hosted_automation_controls")?.[1])
    .toMatchObject({ target });
  expect(invokeMock.mock.calls.find(([command]) => command === "create_clip_hosted_automation")?.[1])
    .toMatchObject({ request: { target, parameter_id: 0, range: { start: at(1), end: at(2) } } });
  await waitFor(() => expect(picker).toHaveFocus());
});

it("discards hosted choices when the selected authored instrument changes", async () => {
  const fallback = invokeMock.getMockImplementation();
  let reply!: (catalogue: { preset: string; controls: { id: number; label: string }[] }) => void;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_hosted_automation_controls") return new Promise(resolve => { reply = resolve; });
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Pick parameter$/));
  fireEvent.click(button(/^Groove/));
  reply({ preset: "clip.Theme.Upper@3", controls: [{ id: 7, label: "Stale Cutoff" }] });
  await new Promise(resolve => queueMicrotask(() => resolve(undefined)));
  expect(screen.queryByText("Stale Cutoff")).toBeNull();
  expect(screen.queryByRole("button", { name: "Create automation clip" })).toBeNull();
});

it("captures a fresh native touch on the exact authored receiver and closes its editor", async () => {
  const fallback = invokeMock.getMockImplementation();
  const presetName = "clip.Theme.Upper@3";
  let touch = { generation: 9, parameter_id: 42, editor_session: 13 };
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_hosted_automation_controls") {
      return { preset: presetName, controls: [{ id: 42, label: "Tone" }, { id: 43, label: "Drive" }] };
    }
    if (command === "open_plugin_gui") return [320, 200, 13];
    if (command === "poll_plugin_gui_closed") return false;
    if (command === "poll_plugin_host_events") return { native_touch: touch };
    if (command === "create_clip_hosted_automation") return fixture(2);
    if (command === "close_plugin_gui") return;
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Pick parameter$/));
  fireEvent.click(await screen.findByRole("button", { name: "Open plugin editor" }));
  await screen.findByText("Touch a control in the plugin window.");
  await waitFor(() => expect(invokeMock.mock.calls.filter(([command]) => command === "poll_plugin_host_events").length)
    .toBeGreaterThan(1));
  expect(button(/^Create automation clip$/)).toBeDisabled();
  touch = { generation: 10, parameter_id: 43, editor_session: 13 };
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Drive"));
  fireEvent.click(button(/^Create automation clip$/));
  await waitFor(() => expect(invokeMock.mock.calls.find(([command]) => command === "close_plugin_gui")?.[1])
    .toMatchObject({ presetName, editorSession: 13, base: { document_start: 3, revision: 2 } }));
  expect(invokeMock.mock.calls.find(([command]) => command === "open_plugin_gui")?.[1])
    .toMatchObject({ presetName, base: { document_start: 3, revision: 1 } });
  expect(invokeMock.mock.calls.find(([command]) => command === "create_clip_hosted_automation")?.[1])
    .toMatchObject({ request: { target: { placement_id: 3, instrument_id: 10 },
      parameter_id: 43, touch: { generation: 10, parameter_id: 43, editor_session: 13 } } });
});

it.each(["Vst2", "Au", "Lv2"])("binds a listed %s instrument by name without an editor", async kind => {
  const snap = fixture(2);
  Object.assign(snap.authored.project.presets[0], { source: { Device: { kind, plugin: "fixture" } } });
  store.applyPreviewSnapshot(snap);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_hosted_automation_controls") {
      return { preset: "Upper", listed: true, controls: [{ id: 0, label: "Output Level" }] };
    }
    if (command === "create_clip_hosted_automation") return fixture(3);
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Pick parameter$/));
  expect(await screen.findByRole("option", { name: "Output Level · #0" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Open plugin editor" })).toBeNull();
  fireEvent.change(screen.getByRole("combobox", { name: "Parameter" }), { target: { value: "0" } });
  fireEvent.click(button(/^Create automation clip$/));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock.mock.calls.find(([command]) => command === "create_clip_hosted_automation")?.[1])
    .toMatchObject({ request: { parameter_id: 0, expected_label: "Output Level" } });
});

it("lists an authored LV2 insert without offering a native editor", async () => {
  const snap = fixture(2);
  Object.assign(snap.authored.project.presets[0], { effects: [
    { selector: "Main", chain: [{ id: 1003, label: "Trim", device: { Plugin: "lv2.urn:fixture" } }] },
  ] });
  store.applyPreviewSnapshot(snap);
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "open_insert_automation_controls") {
      return { session: 42, controls: [{ id: 4, title: "Gain" }], editor_open: false, has_editor: false };
    }
    if (command === "close_insert_automation_editor") return;
    return fallback?.(command, args);
  });
  render(() => <ClipEditor />);
  fireEvent.click(screen.getByText("Trim · 1"));
  expect(screen.queryByRole("button", { name: "Open plugin editor" })).toBeNull();
  fireEvent.click(button(/^List automation parameters$/));
  await screen.findByRole("option", { name: "Gain" });
  expect(invokeMock.mock.calls.find(([command]) => command === "open_insert_automation_controls")?.[1])
    .toMatchObject({ editor: false, authored: { kind: "clip", preset_id: 1001, effect_id: 1003 } });
});

it("explains why a captured placement is inactive after its hosted source changes", () => {
  const snap = fixture(2);
  const automation = { id: 65, name: "Cutoff", content: { Automation: { target: "cutoff", points: [] } } };
  Object.assign(snap.authored.project.tracks[1].placements[0], { content: { Inline: automation } });
  Object.assign(snap.authored, { dormant_hosted_automation: [65] });
  store.applyPreviewSnapshot(snap);
  store.setSelectedPlacementId(8);
  render(() => <ClipEditor />);
  expect(screen.getByText("Automation is inactive because the plugin changed.")).toBeVisible();
});

it("keeps one local performance and its note selection across audio outputs", () => {
  render(() => <><ClipEditor /><TooltipLayer /></>);
  const roll = screen.getByRole("group", { name: "Piano roll" });
  expect(screen.getByLabelText("MIDI channel")).toHaveValue("6");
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
  expect(screen.getByLabelText("MIDI channel")).toHaveValue("6");
  expect(key).toHaveAttribute("aria-pressed", "true");
  expect(screen.getAllByRole("group", { name: "Piano roll" })).toHaveLength(1);
});

it("uses real kit lanes and keeps the chosen named port across refresh, remount and isolation", async () => {
  const first = render(() => <ClipEditor />);
  fireEvent.keyDown(button(/^Upper/), { key: "End" });
  const drums = screen.getByRole("group", { name: "Drum roll" });
  expect(drums).toHaveTextContent("Hat");
  const used = within(drums).getByRole("button", { name: "Used only" });
  fireEvent.click(used);
  expect(drums.querySelector(".ce-pad[title=Hat]")).toBeNull();
  expect(drums.querySelector(".ce-pad[title=Rim]")).toBeVisible();
  fireEvent.click(used);
  expect(drums.querySelector(".ce-pad[title=Hat]")).toBeVisible();
  expect(button(/^Rim ·/)).toBeVisible();
  expect(screen.queryByRole("button", { name: /^Main/ })).toBeNull();
  expect(screen.getByText("Disconnected")).toBeVisible();
  fireEvent.click(button(/^Hats/));
  const next = fixture(2);
  next.authored.project.clips[0].content.Instrument.instruments.reverse();
  next.authored.project.clips[0].content.Instrument.outputs.reverse();
  store.applyPreviewSnapshot(next);
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  first.unmount();
  render(() => <ClipEditor />);
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  store.applyPreviewSnapshot(fixture(3, true));
  expect(screen.getByRole("group", { name: "Drum roll" })).toBeVisible();
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
  await store.initProject();
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Main/)).toHaveAttribute("aria-pressed", "true");
});

it("navigates definitions and individual occurrences without an edit, and retains source access", () => {
  render(() => <ClipEditor />);
  expect(screen.queryByText(/Shared clip · Placements · 2/)).toBeNull();
  expect(screen.getByLabelText("Edit scope")).toHaveDisplayValue("All 2 placements");
  const clips = screen.getByRole("region", { name: "Opened clips" });
  expect(within(clips).queryByRole("button", { name: "Sweep" })).toBeNull();
  store.selectPlacement(8);
  store.selectPlacement(3);
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  fireEvent.click(button(/^Theme$/));
  expect(store.selectedPlacementId()).toBe(4);
  fireEvent.keyDown(button(/^Theme$/), { key: "ArrowDown" });
  expect(button(/^Sweep$/)).toHaveFocus();
  expect(store.selectedPlacementId()).toBe(8);
  expect(screen.queryByRole("group", { name: "Piano roll" })).toBeNull();
  expect(screen.getByRole("group", { name: "Sample playback" })).toBeVisible();
  expect(screen.getByText(/audio\/sweep.wav/)).toBeVisible();
  fireEvent.click(button(/^Edit clip source$/));
  expect(panelStore.sidebarTab()).toBe("dsl");
  expect(panelStore.sidebarOpen()).toBe(true);
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "clip_operation")).toBe(false);
  expect(store.documentRevision()).toBe(1);
});

it("edits an unplaced instrument resource and keeps its definition active through undo", async () => {
  const unplaced = (revision: number, changed = false) => {
    const snapshot = fixture(revision);
    const { clips } = snapshot.authored.project;
    const clip = clips[0];
    clip.id = 90;
    clip.name = "Unplaced melody";
    if (changed) {
      const kind = clip.content.Instrument.instruments[0].events[0].kind;
      if (!("Notes" in kind) || !kind.Notes) throw new Error("Expected chord");
      kind.Notes.pitches[0] = { ...pitch("C"), accidental: "Sharp" };
    }
    snapshot.authored.project.tracks[0].placements.length = 0;
    return snapshot;
  };
  store.applyPreviewSnapshot(unplaced(2));
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_notes") return unplaced(3, true);
    if (command === "history_undo") return { status: "applied", snapshot: unplaced(4) };
    return fallback(command, args);
  });
  render(() => <ClipEditor />);

  openResourceClip(90);

  const opened = screen.getByRole("region", { name: "Opened clips" });
  expect(within(opened).getByRole("button", { name: "Unplaced melody" })).toHaveAttribute("draggable", "true");
  expect(screen.getByRole("group", { name: "Piano roll" })).toBeVisible();
  expect(screen.queryByLabelText("Placement")).toBeNull();
  expect(store.selectedPlacementId()).toBeNull();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  expect(edits()[0].request).toEqual({ clip_id: 90, instrument_id: 10, scope: "definition",
    change: { action: "update", event_id: 20, member: 0, pitch: 61 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(button(/^C[#♯]4 · Clip position 0q/)).toHaveAttribute("aria-pressed", "true");
  expect(store.authoredClipUses().byClip.get(90)).toBeUndefined();
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create")).toBe(false);
  await store.undo();
  expect(store.activeOpenedClip()).toBe(90);
  expect(store.selectedPlacementId()).toBeNull();
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "true");
  fireEvent.click(button(/^Edit clip source$/));
  expect(panelStore.sidebarTab()).toBe("dsl");
  expect(panelStore.sidebarOpen()).toBe(true);
});

it("edits the source of a placed sample opened from Resources", async () => {
  store.applyPreviewSnapshot(repeatedSampleFixture(2));
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command !== "clip_sample_settings") return fallback(command, args);
    const snapshot = repeatedSampleFixture(3);
    const clip = snapshot.authored.project.clips.find(clip => clip.id === 6)!;
    if (!("Sample" in clip.content)) throw new Error("Expected sample clip");
    Object.assign(clip.content.Sample, { speed: 1.25 });
    return snapshot;
  });
  render(() => <ClipEditor />);
  openResourceClip(6);
  expect(store.activeOpenedClip()).toBe(6);
  expect(store.selectedPlacementId()).toBeNull();
  expect(screen.queryByLabelText("Placement")).toBeNull();
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  enterSample("Speed (×)", "1.25");
  expect(store.selectPlacement(8)).toBe(false);
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_sample_settings")?.[1].request)
    .toEqual({ base: { document_start: 3, revision: 2, content_epoch: 2, save_epoch: 5 },
      clip_id: 6, scope: "definition", changes: { speed: 1.25 } });
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.authoredClipUses().byClip.get(6)?.map(use => use.item.id)).toEqual([8, 7]);
  expect(sampleDial("Speed (×)")).toHaveAccessibleDescription("1.25 ×");
});

it("edits automation anchors on an unplaced definition", async () => {
  const automate = (revision: number, next = false) => {
    const snapshot = fixture(revision);
    const clip = { id: 91, name: "Envelope", content: {
      Automation: { target: { MasterMix: { control: "Vol" } },
        points: [{ id: 92, position: { ...at(1), authored: "0q" }, value: { Level: { Db: next ? -3 : -1 } } }] },
    } };
    const project = { ...snapshot.authored.project, clips: [...snapshot.authored.project.clips, clip] };
    return { ...snapshot, authored: { ...snapshot.authored, project } };
  };
  store.applyPreviewSnapshot(automate(2));
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => command === "clip_automation_points" ? automate(3, true)
    : fallback(command, args));
  render(() => <ClipEditor />);
  openResourceClip(91);
  const value = () => screen.getByRole("spinbutton", { name: /Anchor value/ });
  expect(value()).toHaveValue(-1);
  fireEvent.input(value(), { target: { value: "-3" } });
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_automation_points")?.[1].request)
    .toEqual({ base: { document_start: 3, revision: 2, content_epoch: 2, save_epoch: 5 },
      clip_id: 91, scope: "definition", change: { action: "update", point_id: 92, value: { Level: { Db: -3 } } } });
  expect(store.selectedPlacementId()).toBeNull();
  expect(value()).toHaveValue(-3);
});

it("uses the preferred placement clock for automation without opening an occurrence", async () => {
  const automation = (revision: number, inserted = false) => {
    const snapshot = fixture(revision);
    const project = snapshot.authored.project;
    snapshot.project.properties.tempo = 120;
    snapshot.project.properties.tempo_map = [{ position: at(2), bpm: 70 }, { position: at(3), bpm: 60 }];
    const point = (id: number, authored: string, num: number, den: number, elapsed: number) => ({ id,
      position: { ...at(1), authored, exact: { anchored: false, musical: { num, den },
        time: { mantissa: elapsed, scale: 0 }, has_time: elapsed !== 0 } }, value: { Number: 0.5 } });
    const points = [point(92, "1s", 0, 1, 1), point(93, "1.5q", 3, 2, 0)];
    if (inserted) points.splice(1, 0, point(94, "5/4q", 5, 4, 0));
    const clip = { id: 91, name: "Envelope", content: { Automation: { target: { MasterMix: { control: "Vol" } }, points } } };
    const placement = (id: number, bar: number) => ({ id, pass: { start: at(bar), end: at(bar + 1) },
      content: { Shared: { name: clip.name, id: clip.id } } });
    return { ...snapshot, authored: { ...snapshot.authored, project: { ...project,
      clips: [...project.clips, clip], tracks: [...project.tracks,
        { id: 95, name: "Controls", placements: [placement(96, 2), placement(97, 3)] }],
    } } };
  };
  store.applyPreviewSnapshot(automation(2));
  store.selectPlacement(97);
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => command === "clip_automation_points" ? automation(3, true)
    : fallback(command, args));
  render(() => <ClipEditor />);
  openResourceClip(91);

  expect(button(/^Anchor at 1s$/)).toHaveStyle({ left: "25%" });
  expect(screen.queryByLabelText("Placement")).toBeNull();
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  fireEvent.click(button(/Add anchor/));
  fireEvent.input(screen.getByRole("textbox", { name: "Clip position" }), { target: { value: "5/4q" } });
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(button(/^Anchor at 5\/4q$/)).toBeVisible());
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_automation_points")?.[1].request)
    .toMatchObject({ clip_id: 91, scope: "definition", timing_placement_id: 97,
      change: { action: "insert", position: "5/4q" } });
  expect(invokeMock.mock.calls.find(([command]) => command === "clip_automation_points")?.[1].request)
    .not.toHaveProperty("placement_id");
  expect(store.selectedPlacementId()).toBeNull();
});

it("opens hosted instrument and insert controls on the preferred placement of a definition", async () => {
  const snapshot = fixture(2);
  const { project } = snapshot.authored;
  const [keys, kit] = project.presets;
  const hostedProject = { ...project, presets: [
    { ...keys, effects: [{ selector: "Main", chain: [{ id: 1003, label: "Shape", device: { Plugin: "clap:shape" } }] }] }, kit,
  ] };
  store.applyPreviewSnapshot({ ...snapshot, authored: { ...snapshot.authored, project: hostedProject } });
  store.selectPlacement(4);
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_hosted_automation_controls") return { preset: "clip.Theme.Upper@4", controls: [] };
    if (command === "open_insert_automation_controls") return { session: 22, controls: [], editor_open: false, has_editor: false };
    if (command === "close_insert_automation_editor") return;
    return fallback(command, args);
  });
  render(() => <ClipEditor />);
  openResourceClip(2);
  fireEvent.click(button(/^Pick parameter$/));
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("clip_hosted_automation_controls", {
    target: expect.objectContaining({ placement_id: 4, clip_id: 2, instrument_id: 10 }),
  }));
  const insert = screen.getByText("Shape · 1").closest("details")!;
  insert.open = true;
  fireEvent.click(within(insert).getByRole("button", { name: "List automation parameters" }));
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("open_insert_automation_controls", {
    editor: false, authored: { kind: "clip", preset_id: 1001, effect_id: 1003,
      target: expect.objectContaining({ placement_id: 4, clip_id: 2, instrument_id: 10 }) },
  }));
  expect(store.selectedPlacementId()).toBeNull();
  expect(screen.queryByLabelText("Placement")).toBeNull();
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
});

it("advances fixed steps over controllers and retains the cropped head in clip-local time", () => {
  const snap = fixture(2);
  const project = snap.authored.project;
  const music = project.clips[0].content.Instrument;
  Object.assign(music, { step: { Fixed: half } });
  Object.assign(music.instruments[0].events[1], { kind: { Controller: {} }, position: at(2) });
  Object.assign(project.tracks[0].placements[0], { offset: { Quarters: { num: 2, den: 1 } } });
  store.applyPreviewSnapshot(snap);
  render(() => <ClipEditor />);
  expect(button(/^C4 · Clip position 0q/)).toBeVisible();
  expect(button(/^D4 · Clip position 4.5q/)).toBeVisible();
});

function largePlacedClips() {
  const snapshot = fixture(2);
  const clips = Array.from({ length: 393 }, (_, i) => ({
    id: 1000 + i, name: "Extended clip variation " + String(i).padStart(4, "0"),
    content: { Instrument: { ...snapshot.authored.project.clips[0].content.Instrument, instruments: [], outputs: [] } },
  }));
  const tracks = Array.from({ length: 27 }, (_, track) => ({
    id: 10000 + track, name: "Track " + track,
    placements: Array.from({ length: track < 15 ? 68 : 67 }, (_, row) => {
      const index = track * 68 - Math.max(0, track - 15) + row;
      const { id, name } = clips[index % clips.length];
      return { id: 20000 + index, pass: { start: at(row + 1), end: at(row + 2) }, content: { Shared: { id, name } } };
    }),
  }));
  return { ...snapshot, authored: { ...snapshot.authored, project: { ...snapshot.authored.project, clips, tracks } } };
}

it("bounds mounted tabs even after opening hundreds by hand and reaches offscreen clips by keyboard", () => {
  store.applyPreviewSnapshot(largePlacedClips());
  for (let i = 0; i < 393; i++) store.selectPlacement(20000 + i);
  store.setSelectedPlacementId(20000);
  const { container } = render(() => <ClipEditor />);
  const clips = screen.getByRole("region", { name: "Opened clips" });
  const rows = () => clips.querySelectorAll("[data-clip-id]");
  const list = container.querySelector<HTMLDivElement>(".ce-open-list")!;
  expect(rows().length).toBeLessThanOrEqual(20);
  for (const index of [70, 200, 390, 40]) {
    list.scrollTop = index * 23;
    fireEvent.scroll(list);
    expect(within(clips).getByRole("button", { name: "Extended clip variation " + String(index).padStart(4, "0") })).toBeInTheDocument();
    expect(rows().length).toBeLessThanOrEqual(20);
  }
  const first = within(clips).getByRole("button", { name: /^Extended.*0000$/ });
  first.focus();
  fireEvent.keyDown(first, { key: "End" });
  const last = within(clips).getByRole("button", { name: /^Extended.*0392$/ });
  expect(last).toHaveFocus();
  expect(last).toHaveAttribute("aria-pressed", "true");
  expect(store.selectedPlacementId()).toBe(20392);
  fireEvent.keyDown(last, { key: "ArrowUp" });
  expect(within(clips).getByRole("button", { name: /^Extended.*0391$/ })).toHaveFocus();
  expect(store.selectedPlacementId()).toBe(20391);
});

it("keeps only opened clips in stable order, remembers a shared occurrence and closes without editing", async () => {
  store.applyPreviewSnapshot(largePlacedClips());
  store.selectPlacement(20000);
  store.selectPlacement(20392);
  store.selectPlacement(20021);
  store.selectPlacement(20785);
  render(() => <ClipEditor />);
  const clips = screen.getByRole("region", { name: "Opened clips" });
  const names = () => [...clips.querySelectorAll("[data-clip-id]")].map(el => el.getAttribute("aria-label")?.slice(-4));
  expect(names()).toEqual(["0000", "0392", "0021"]);
  expect(clips.querySelector("input,header")).toBeNull();
  expect(clips.querySelectorAll('[data-clip-kind="notes"]')).toHaveLength(3);
  const revision = store.documentRevision();
  fireEvent.click(within(clips).getByRole("button", { name: /^Extended.*0021$/ }));
  fireEvent.click(within(clips).getByRole("button", { name: /^Extended.*0392$/ }));
  expect(names()).toEqual(["0000", "0392", "0021"]);
  expect(store.selectedPlacementId()).toBe(20785);
  const close = (suffix: string) => fireEvent.click(within(clips).getByRole("button", { name: new RegExp("^Close .*" + suffix + "$") }));
  close("0000");
  expect(store.selectedPlacementId()).toBe(20785);
  close("0392");
  expect(names()).toEqual(["0021"]);
  expect(store.selectedPlacementId()).toBe(20021);
  close("0021");
  expect(names()).toEqual([]);
  expect(store.selectedPlacementId()).toBeNull();
  expect(screen.getByText("Select a clip on the timeline.")).toBeVisible();
  expect(store.documentRevision()).toBe(revision);
  store.selectPlacement(20021);
  expect(names()).toEqual(["0021"]);
  await store.initProject();
  expect(store.recentClipUses()).toEqual([]);
  expect(store.selectedPlacementId()).toBe(3);
  expect(clips.querySelectorAll("[data-clip-id]")).toHaveLength(1);
  expect(within(clips).getByRole("button", { name: "Theme" })).toBeVisible();
});

it("updates navigation labels in every locale without changing selections", () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Groove/));
  for (const locale of LOCALES) {
    i18n.setLocale(locale);
    expect(screen.getByRole("region", { name: i18n.t("clipEditor.title") })).toBeVisible();
    expect(screen.getByRole("group", { name: i18n.t("clipEditor.drums") })).toHaveTextContent("Hat");
    expect(screen.getByRole("button", { name: i18n.t("clipEditor.rollOptions") })).toHaveAttribute("aria-expanded", "false");
    expect(button(/^Groove/)).toHaveAttribute("aria-pressed", "true");
  }
});

it("shows the selected shared occurrence on first open and separates identical overlapping uses", () => {
  const snap = fixture(2);
  const placements = snap.authored.project.tracks[0].placements;
  Object.assign(placements[1], placements[0], { id: 4 });
  store.applyPreviewSnapshot(snap);
  store.setSelectedPlacementId(4);
  render(() => <ClipEditor />);
  expect(screen.getByLabelText("Placement")).toHaveValue("4");
  const labels = within(screen.getByLabelText("Placement")).getAllByRole("option").map(option => option.textContent);
  expect(new Set(labels).size).toBe(2);
});

it("keeps the shared placement picker on the selected occurrence after a snapshot rebuilds its options", () => {
  render(() => <ClipEditor />);
  store.setSelectedPlacementId(4);
  const placement = () => screen.getByLabelText("Placement");
  expect(placement()).toHaveValue("4");
  expect(screen.getByLabelText("Edit scope")).toHaveDisplayValue("All 2 placements");

  const revised = { ...fixture(2), dsl_source: "edited" };
  const second = revised.authored.project.tracks[0].placements.find(item => item.id === 4);
  if (!second || !("name" in second)) throw new Error("Missing named second placement");
  second.name = "Second pass";
  store.applyPreviewSnapshot(revised);
  expect(store.selectedPlacementId()).toBe(4);
  expect(placement()).toHaveValue("4");
  expect(placement()).toHaveDisplayValue(/Second pass/);
  expect(placement()).toHaveAttribute("title", expect.stringContaining("Second pass"));

  store.applyPreviewSnapshot({ ...fixture(3), dsl_source: "undone" });
  expect(store.selectedPlacementId()).toBe(4);
  expect(placement()).toHaveValue("4");
  expect(placement()).toHaveDisplayValue(/Repeat/);
});

it("holds the output column when WebKit focuses the editor before a button click", () => {
  const { container } = render(() => <ClipEditor />);
  const editor = container.querySelector<HTMLElement>(".clip-editor")!;
  const columns = container.querySelectorAll(".ce-switch button");
  fireEvent.click(columns[2]);
  expect(editor.dataset.column).toBe("outputs");
  editor.focus();
  expect(editor.dataset.column).toBe("outputs");
  editor.dispatchEvent(new CustomEvent("oc:show-clip-roll"));
  expect(editor.dataset.column).toBe("roll");
});

it.each(["C:\\Instruments\\Bright Keys.clap", "/Instruments/Bright Keys.clap"])(
  "shows only the preset name below the instrument and keeps %s in the tooltip", async path => {
    const snap = fixture();
    snap.authored.project.presets[0].source.Device!.plugin = path;
    invokeMock.mockImplementation(async cmd => {
      if (cmd === "get_project") return snap;
      if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
      throw new Error("Unexpected command " + cmd);
    });
    await store.initProject();
    render(() => <><ClipEditor /><TooltipLayer /></>);
    const part = button(/^Upper/);
    expect(part.querySelector(":scope > span")).toHaveTextContent(/^Keys$/);
    expect(part).not.toHaveTextContent(/CLAP|Bright Keys|Instruments/);
    fireEvent.focusIn(part);
    expect(screen.getByRole("tooltip")).toHaveTextContent(path);
  },
);

it("keeps both rows for a matching instrument and preset name while preserving the source tooltip", () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.instruments[0].name = "Keys";
  expect(store.applyPreviewSnapshot(snap)).toBe(true);
  render(() => <><ClipEditor /><TooltipLayer /></>);
  const part = button(/^Keys/);
  expect(part.querySelector("strong")).toHaveTextContent("Keys");
  expect(part.querySelector("span")).toHaveTextContent("Keys");
  expect(part.querySelector("small")).toHaveTextContent("2 outputs");
  fireEvent.focusIn(part);
  expect(part).toHaveAccessibleDescription(/CLAP · Bright Keys/);
});

it("shows a built-in preset without inline attribution and keeps its source in the tooltip", () => {
  const snap = fixture(2);
  Object.assign(snap.authored.project.presets[0].source.Device!, {
    kind: "Builtin",
    plugin: "builtin.open_synth",
  });
  expect(store.applyPreviewSnapshot(snap)).toBe(true);
  render(() => <><ClipEditor /><TooltipLayer /></>);
  const part = button(/^Upper/);
  expect(within(part).getByText("Keys", { exact: true })).toBeVisible();
  expect(part).not.toHaveTextContent(/Built-in|OpenSynth/);
  fireEvent.focusIn(part);
  expect(screen.getByRole("tooltip")).toHaveTextContent(/Keys · Built-in · OpenSynth/i);
});

it("opens an unselected instrument menu without changing the roll and directs each action to that instrument", async () => {
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) => command === "clip_instrument_sources"
    ? { plugins: [], programs: [], inventory_stamp: null, plugin_inventory: "ready" } : fallback?.(command, args));
  const { container } = render(() => <><ClipEditor /><ContextMenuLayer /></>);
  const upper = button(/^Upper/);
  const groove = button(/^Groove/);
  const menu = () => screen.getByRole("menu", { name: "Instrument options for Groove" });
  upper.focus();
  fireEvent.contextMenu(within(groove).getByText("Kit", { exact: true }), { clientX: 99, clientY: 70, button: 2 });
  expect(upper).toHaveAttribute("aria-pressed", "true");
  await waitFor(() => expect(menu()).toHaveFocus());
  fireEvent.keyDown(menu(), { key: "Escape" });
  expect(groove).toHaveFocus();
  expect(store.selectedClipPart()?.part).toBe(10);

  fireEvent.keyDown(groove, { key: "F10", shiftKey: true });
  fireEvent.click(within(menu()).getByRole("menuitem", { name: "Show audio outputs" }));
  expect(groove).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Shells/)).toBeVisible();
  expect(container.querySelector(".clip-editor")).toHaveAttribute("data-column", "outputs");

  fireEvent.click(upper);
  const secondaryLabel = within(groove).getByText(/outputs/);
  const platform = vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  try {
    fireEvent.click(secondaryLabel, { button: 0, ctrlKey: true });
    fireEvent.contextMenu(secondaryLabel, { button: 0, ctrlKey: true });
    expect(upper).toHaveAttribute("aria-pressed", "true");
  } finally { platform.mockRestore(); }
  fireEvent.click(within(menu()).getByRole("menuitem", { name: "Change preset" }));
  expect(screen.getByRole("dialog", { name: "Change preset" })).toHaveTextContent("Groove · Kit");
  expect(store.selectedClipPart()?.part).toBe(11);
});

it("refuses an instrument menu during a note draft and ignores an action from the previous placement", () => {
  render(() => <><ClipEditor /><ContextMenuLayer /></>);
  const groove = button(/^Groove/);
  fireEvent.contextMenu(groove);
  const outputs = screen.getByRole("menuitem", { name: "Show audio outputs" });
  expect(store.selectPlacement(4)).toBe(true);
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(outputs);
  expect(store.selectedClipPart()).toMatchObject({ placement: 4, part: 10 });

  showNoteDetails();
  enter("Gate", "1/3q");
  const gate = screen.getByLabelText("Gate");
  expect(hasClipDraft()).toBe(true);
  gate.focus();
  expect(fireEvent.pointerDown(groove, { button: 2 })).toBe(false);
  fireEvent.contextMenu(groove);
  expect(screen.queryByRole("menu")).toBeNull();
  expect(gate).toHaveFocus();
  expect(gate).toHaveValue("1/3q");
  expect(store.selectedClipPart()?.part).toBe(10);
});

it("retires an instrument menu when a save publishes without changing the document revision", () => {
  const snap = fixture();
  render(() => <><ClipEditor /><ContextMenuLayer /></>);
  const groove = button(/^Groove/);
  fireEvent.contextMenu(groove);
  const change = screen.getByRole("menuitem", { name: "Change preset" });
  expect(store.applyExternalSnapshot({ ...snap, save_epoch: snap.save_epoch + 1 })).toBe(true);
  expect(store.documentRevision()).toBe(snap.revision);
  expect(screen.queryByRole("menu")).toBeNull();
  fireEvent.click(change);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(store.selectedClipPart()?.part).toBe(10);
});

it("keeps an exact output gain draft through right pointerdown and contextmenu on another route", async () => {
  render(() => <><ClipEditor /><ContextMenuLayer /></>);
  fireEvent.keyDown(button(/^Level · out1$/), { key: "F2" });
  const gain = await screen.findByRole("spinbutton", { name: "Level · out1" });
  await waitFor(() => expect(gain).toHaveFocus());
  fireEvent.input(gain, { target: { value: "-19.25" } });
  expect(hasClipDraft()).toBe(true);
  const route = button(/^Send level to Master$/);
  const revision = store.documentRevision();
  invokeMock.mockClear();
  expect(fireEvent.pointerDown(route, { button: 2, clientX: 60, clientY: 70 })).toBe(false);
  fireEvent.contextMenu(route, { button: 2, clientX: 60, clientY: 70 });
  expect(screen.queryByRole("menu")).toBeNull();
  expect(gain).toHaveFocus();
  expect(gain).toHaveValue(-19.25);
  expect(hasClipDraft()).toBe(true);
  expect(store.documentRevision()).toBe(revision);
  expect(invokeMock).not.toHaveBeenCalled();

  fireEvent.keyDown(gain, { key: "Escape" });
  expect(hasClipDraft()).toBe(false);
  fireEvent.pointerDown(route, { button: 2 });
  fireEvent.contextMenu(route, { button: 2 });
  expect(screen.getByRole("menu", { name: "Master" })).toBeVisible();
});

it("keeps a named output on the second use across an attached edit, undo and redo", async () => {
  render(() => <ClipEditor />);
  store.setSelectedPlacementId(4);
  fireEvent.click(button(/^Groove/));
  fireEvent.click(button(/^Hats/));
  const check = () => {
    expect(screen.getByLabelText("Placement")).toHaveValue("4");
    expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");
    expect(store.selectedClipPart()).toMatchObject({ placement: 4, part: 11, output: "port:Hats" });
  };
  function moved(revision: number) {
    const snap = fixture(revision);
    snap.authored.project.tracks[0].placements.reverse();
    snap.authored.project.clips[0].content.Instrument.instruments.reverse();
    snap.authored.project.clips[0].content.Instrument.outputs.reverse();
    return { ...snap, dsl_source: "reordered" };
  }
  expect(store.applyExternalSnapshot(moved(2))).toBe(true);
  check();
  const fallback = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "history_undo") return { status: "applied", snapshot: fixture(3) };
    if (cmd === "history_redo") return { status: "applied", snapshot: moved(4) };
    return fallback!(cmd, args);
  });
  await store.undo();
  expect(store.documentRevision()).toBe(3);
  check();
  await store.redo();
  expect(store.documentRevision()).toBe(4);
  expect(store.applyExternalSnapshot({ ...fixture(5), document_start: 1 })).toBe(false);
  check();
  const removed = fixture(5);
  removed.authored.project.tracks[0].placements.pop();
  expect(store.applyExternalSnapshot(removed)).toBe(true);
  // The definition is still open. Its other placement has a fresh instrument selection.
  expect(store.selectedPlacementId()).toBe(3);
  expect(store.selectedClipPart()).toMatchObject({ placement: 3, part: 10 });
  const deleted = fixture(6);
  deleted.authored.project.tracks[0].placements.length = 0;
  expect(store.applyExternalSnapshot(deleted)).toBe(true);
  expect(store.selectedPlacementId()).toBeNull();
  expect(store.selectedClipPart()).toMatchObject({ clip: 2, placement: null, part: 10 });
});

it("keeps routing accessible and preserves only surviving picks after a source edit", () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.outputs.splice(0, 1);
  store.applyPreviewSnapshot(snap);
  render(() => <ClipEditor />);
  const output = screen.getByRole("region", { name: "Audio output" });
  expect(output).toHaveTextContent("Main · -3 dB");
  expect(within(output).getByRole("button", { name: /^Main/ })).toHaveAttribute("aria-haspopup", "menu");
  expect(within(output).getByRole("button", { name: /^Add send target/ })).toBeEnabled();
  fireEvent.click(button(/^Groove/));
  fireEvent.click(button(/^Hats/));
  const reordered = { ...fixture(3), dsl_source: "reordered" };
  reordered.authored.project.tracks[0].placements.reverse();
  store.applyPreviewSnapshot(reordered);
  expect(store.selectedPlacementId()).toBe(3);
  expect(button(/^Hats/)).toHaveAttribute("aria-pressed", "true");

  const removed = { ...fixture(4), dsl_source: "removed" };
  removed.authored.project.tracks[0].placements.shift();
  store.applyPreviewSnapshot(removed);
  expect(store.selectedPlacementId()).toBe(4);
  expect(screen.getByRole("group", { name: "Piano roll" })).toBeVisible();
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
});

const edits = () => invokeMock.mock.calls.filter(([command]) => command === "clip_notes").map(([, args]) => args);
function showNoteDetails() {
  // Exact fields describe an explicit selection. Pick the first note as a
  // keyboard user would when nothing is chosen yet.
  const roll = document.querySelector(".ce-grid");
  if (roll && !roll.querySelector(".ce-key[aria-pressed=true]")) {
    const first = roll.querySelector<HTMLButtonElement>(".ce-key");
    if (first) fireEvent.click(first);
  }
  const toggle = button(/^Note details$/);
  if (toggle.getAttribute("aria-pressed") !== "true") fireEvent.click(toggle);
}
function enter(name: string, value: string) {
  showNoteDetails();
  fireEvent.input(screen.getByLabelText(name), { target: { value } });
}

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
  await waitFor(() => expect(edits()).toHaveLength(2));
  expect(edits()[1].request).toMatchObject({ placement_id: 4, instrument_id: 10, scope: "linked" });
  await waitFor(() => expect(store.documentRevision()).toBe(5));
});

it("publishes one scoped chord edit and restores the selected member after isolation", async () => {
  render(() => <ClipEditor />);
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  showNoteDetails();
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
    change: { action: "batch", changes: [{ action: "delete", event_id: 120, member: 1 }] } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

function delayNoteEdit() {
  type NoteReply = ReturnType<typeof fixture> & { retired_event_slots?: number[] };
  let finish!: (snap: NoteReply) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  return async (next: NoteReply = fixture(2, true)) => {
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
    expect(store.acceptsTerminalEdit(1)).toBe(false);
  }
  await store.initProject();
  expect(store.documentIdentity().generation).not.toBe(generation);
  expect(screen.getByLabelText("MIDI channel")).toBeEnabled();
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  if (pending) reply(fixture(2, true));
  // A replaced document keeps no selection, so no event action can guess one.
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(screen.queryByRole("button", { name: /^Delete event$/ })).toBeNull();
  expect(store.documentRevision()).toBe(1);
  fireEvent.click(button(/^C4 ·/));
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
  await waitFor(() => expect(edits()).toHaveLength(2));
  expect(edits()[1].request).toEqual({ placement_id: 3, instrument_id: copy ? 110 : 10,
    scope: copy ? "occurrence" : "linked", change: { action: "delete", event_id: copy ? 122 : 22 } });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it.each([true, false])("keeps later navigation when a pending deletion retains a rest (%s)", async keepRest => {
  render(() => <ClipEditor />);
  localScope();
  const key = button(/^C4 ·/);
  key.focus();
  fireEvent.click(key);
  const finish = delayNoteEdit();
  fireEvent.click(button(/^Delete event$/));
  expect(edits()[0].request.change).toEqual({ action: "delete", event_id: 20 });
  fireEvent.keyDown(key, { key: "End" });
  expect(button(/^D4 ·/)).toHaveFocus();
  const next = fixture(2, true);
  const content = next.authored.project.tracks[0].placements[0].content;
  if (!("Inline" in content && "Instrument" in content.Inline.content)) throw new Error("Expected instrument fixture");
  const events = content.Inline.content.Instrument.instruments[0].events;
  if (keepRest) Object.assign(events[0], { kind: { Rest: { duration: half } } });
  else events.shift();
  await finish({ ...next, retired_event_slots: keepRest ? undefined : [0] });
  expect(button(/^D4 ·/)).toHaveFocus();
  fireEvent.keyDown(document.activeElement!, { key: "Delete" });
  expect(edits()[1].request.change).toEqual({ action: "delete", event_id: 122 });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it.each([false, true])("keeps the surviving note after mixed erase and occurrence isolation (queued=%s)", async queued => {
  const initial = fixture();
  const anchor = (num: number) => ({ bar: 1, beat: 1, subdivision: 0,
    exact: { anchored: false, has_time: false, musical: { num, den: 2 }, time: { mantissa: 0, scale: 0 } } });
  const addedNote = (id: number, note: "F" | "G", num: number): clipMusic.Part["events"][number] =>
    ({ id, position: anchor(num), kind: { Notes: { pitches: [{ note, accidental: "Natural", octave: 4 }], performance } } });
  const source = initial.authored.project.clips[0].content.Instrument.instruments[0].events as clipMusic.Part["events"];
  source[1].position = anchor(1);
  source.push(addedNote(24, "F", 3), addedNote(25, "G", 4));
  store.applyPreviewSnapshot(initial);
  const { grid, at } = noteBoard();
  localScope();
  for (const [name, q, midi] of [["C", 0.1, 60], ["E", 0.1, 64], ["G", 2.1, 67]] as const)
    fireEvent.pointerDown(button(new RegExp("^" + name + "4 ·")), { button: 0, ctrlKey: true, ...at(q, midi) });
  expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")).toHaveLength(3);
  type Reply = ReturnType<typeof fixture> & { retired_event_slots?: number[] };
  let finish!: (next: Reply) => void;
  let finishQueued!: (next: Reply) => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd !== "clip_notes") return fallback(cmd, args);
    if (!finish) return new Promise(resolve => { finish = resolve; });
    return new Promise(resolve => { finishQueued = resolve; });
  });
  fireEvent.keyDown(grid, { key: "Delete" });
  expect(edits()[0].request.change).toMatchObject({ action: "batch", changes: [
    { action: "delete", event_id: 20, member: 0 }, { action: "delete", event_id: 20, member: 1 },
    { action: "delete", event_id: 25, member: 0 },
  ] });
  const survivor = button(/^D4 ·/);
  fireEvent.click(survivor);
  survivor.focus();
  if (queued) {
    fireEvent.pointerDown(survivor, { button: 2, ...at(1.1, 62) });
    fireEvent.pointerUp(window, at(1.1, 62));
  }
  expect(edits()).toHaveLength(1);

  const next = fixture(2, true);
  const content = next.authored.project.tracks[0].placements[0].content;
  if (!("Inline" in content && "Instrument" in content.Inline.content)) throw new Error("Expected instrument fixture");
  const copied = content.Inline.content.Instrument.instruments[0].events as clipMusic.Part["events"];
  copied.shift();
  copied[0].position = anchor(1);
  copied.push(addedNote(124, "F", 3), { id: 125, position: anchor(4), kind: { Rest: { duration: half } } });
  finish({ ...next, retired_event_slots: [0] });
  await waitFor(() => expect(button(/^D4 ·/)).toHaveFocus());
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^F4 ·/)).toHaveAttribute("aria-pressed", "false");
  if (queued) {
    await waitFor(() => expect(edits()).toHaveLength(2));
    expect(edits()[1].request).toMatchObject({ instrument_id: 110,
      change: { action: "delete", event_id: 122 } });
    const final = structuredClone(next);
    const target = final.authored.project.tracks[0].placements[0].content;
    if (!("Inline" in target && "Instrument" in target.Inline.content)) throw new Error("Expected instrument fixture");
    target.Inline.content.Instrument.instruments[0].events.splice(1, 1);
    finishQueued({ ...final, revision: 3, content_epoch: 3, retired_event_slots: [1] });
    await waitFor(() => expect(store.documentRevision()).toBe(3));
    expect(screen.queryByRole("button", { name: /^D4 ·/ })).toBeNull();
  } else {
    expect(edits()).toHaveLength(1);
  }
});

it("returns focus to Insert after deleting the last drum event", async () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^Groove/));
  const rim = button(/^Rim ·/);
  rim.focus();
  const finish = delayNoteEdit();
  fireEvent.keyDown(rim, { key: "Delete" });
  expect(edits()[0].request.change).toEqual({ action: "delete", event_id: 23 });
  const next = fixture(2);
  next.authored.project.clips[0].content.Instrument.instruments[1].events.length = 0;
  await finish(next);
  expect(button(/^Insert note$/)).toBeEnabled();
  expect(button(/^Insert note$/)).toHaveFocus();
});

it("keeps keyboard focus on a newly chosen instrument while an earlier note edit completes", async () => {
  render(() => <ClipEditor />);
  localScope();
  const finish = pendingTranspose();
  fireEvent.keyDown(button(/^Upper/), { key: "ArrowDown" });
  expect(button(/^Groove/)).toHaveFocus();
  await finish();
  expect(button(/^Groove/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^Rim ·/)).toHaveAttribute("aria-pressed", "false");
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
  await waitFor(() => expect(edits()).toHaveLength(2));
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
  showNoteDetails();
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
  showNoteDetails();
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
  // Onset and velocity belong to the whole chord, so editing one member splits it.
  expect(edits().map(args => args.request.change)).toEqual([
    { action: "batch", changes: [{ ...target, start: "1/3q" }] }, { ...target, pitch: 61 },
    { action: "batch", changes: [{ ...target, velocity: 74 }] },
  ]);
});

it("refuses terminal edits for unsent, rejected and seeded note or drum changes", async () => {
  listenMock.mockClear();
  onTestFinished(mountExternalProjectChanges(Promise.resolve()));
  await Promise.resolve();
  const check = listenMock.mock.calls.find(([name]) => name === "terminal_edit_check")![1];
  const reply = "terminal-ready-" + "a".repeat(64);
  const probe = async (ready: boolean) => {
    const { document_start, content_epoch, revision } = store.clockTarget();
    const stamp = { document_start, content_epoch, revision };
    invokeMock.mockResolvedValueOnce(stamp);
    check({ payload: { ...stamp, reply } });
    expect(invokeMock).toHaveBeenLastCalledWith("terminal_edit_answer", { reply, accept: ready });
    await waitFor(() => expect(terminalEditing()).toBe(false));
  };
  const root = render(() => <ClipEditor />);
  fireEvent.click(button(/^C4 ·/));
  screen.getByLabelText("Velocity").focus();
  await probe(true);
  enter("Velocity", "128");
  fireEvent.blur(screen.getByLabelText("Velocity"));
  await probe(false);
  enter("Velocity", "75");
  await probe(true);
  enter("Gate", "invalid");
  invokeMock.mockRejectedValueOnce({ message: "Invalid duration" });
  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(button(/^Apply$/)).toBeEnabled());
  expect(screen.getByLabelText("Gate")).toHaveValue("invalid");
  await probe(false);
  fireEvent.keyDown(screen.getByLabelText("Gate"), { key: "Escape" });
  await probe(true);
  fireEvent.click(button(/^Insert note$/));
  await probe(false);
  fireEvent.click(button(/^Groove/));
  await probe(true);
  showNoteDetails();
  fireEvent.change(screen.getByLabelText("Pad"), { target: { value: "Hat" } });
  await probe(false);
  fireEvent.click(button(/^Cancel$/));
  await probe(true);
  fireEvent.keyDown(button(/^Rim ·/), { key: "Insert" });
  await probe(false);
  root.unmount();
  await probe(true);
  expect(edits()).toHaveLength(1);
});

it("keeps invalid pitch drafts editable without showing a misleading note name", () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^C4 ·/));
  const field = screen.getByLabelText("MIDI pitch");
  const label = field.closest("label")!;
  expect(label).toHaveTextContent("C4");
  enter("MIDI pitch", "61");
  expect(label).toHaveTextContent("C♯4");
  for (const value of ["60.5", "-1", "128"]) {
    enter("MIDI pitch", value);
    expect(field).toHaveValue(Number(value));
    expect(label).toHaveTextContent(/^MIDI pitch$/);
    expect(store.acceptsTerminalEdit(1)).toBe(false);
  }
  enter("MIDI pitch", "0");
  expect(label).toHaveTextContent("C-1");
  enter("MIDI pitch", "127");
  expect(label).toHaveTextContent("G9");
  enter("MIDI pitch", "60");
  expect(label).toHaveTextContent("C4");
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  expect(edits()).toEqual([]);
});

it("normalizes equivalent note values locally on Apply and still submits a real change", async () => {
  render(() => <ClipEditor />);
  enter("Velocity", "075");
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  fireEvent.click(button(/^Apply$/));
  expect((screen.getByLabelText("Velocity") as HTMLInputElement).value).toBe("75");
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  enter("MIDI pitch", "060");
  enter("Gate", "1/2");
  fireEvent.click(button(/^Apply$/));
  expect(screen.getByLabelText("Gate")).toHaveValue("1/2q");
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  expect(edits()).toEqual([]);
  enter("Velocity", "076");
  fireEvent.click(button(/^Apply$/));
  expect(edits().map(edit => edit.request.change)).toEqual([
    { action: "update", event_id: 20, member: 0, velocity: 76 },
  ]);
  await waitFor(() => expect(store.acceptsTerminalEdit(2)).toBe(true));
});

it.each(["Escape", "Cancel", "correction"])("releases an incomplete optional velocity on %s", action => {
  const next = structuredClone(fixture(2));
  const kind = next.authored.project.clips[0].content.Instrument.instruments[0].events[0].kind;
  if (!("Notes" in kind && kind.Notes)) throw new Error("Expected a pitched note");
  Reflect.deleteProperty(kind.Notes.performance, "velocity");
  store.applyPreviewSnapshot(next);
  render(() => <ClipEditor />);
  showNoteDetails();
  const field = screen.getByLabelText("Velocity") as HTMLInputElement;
  expect(field.value).toBe("");
  expect(store.acceptsTerminalEdit(2)).toBe(true);
  // jsdom has no native number editor for an intermediate minus sign.
  let incomplete = true;
  Object.defineProperty(field.validity, "badInput", { get: () => incomplete });
  fireEvent.input(field);
  expect(store.acceptsTerminalEdit(2)).toBe(false);
  expect(button(/^Cancel$/)).toBeEnabled();
  expect(button(/^Apply$/)).toBeDisabled();
  expect(fireEvent.keyDown(field, { key: "Escape", isComposing: true })).toBe(true);
  expect(screen.getByLabelText("Velocity")).toBe(field);
  expect(store.acceptsTerminalEdit(2)).toBe(false);
  if (action === "Escape") fireEvent.keyDown(field, { key: "Escape" });
  else if (action === "Cancel") fireEvent.click(button(/^Cancel$/));
  else {
    incomplete = false;
    fireEvent.input(field);
  }
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  expect(store.acceptsTerminalEdit(2)).toBe(true);
  expect(edits()).toEqual([]);
});

it("keeps a submitted note reserved after its panel closes until the answer arrives", async () => {
  const root = render(() => <ClipEditor />);
  let finish!: (snap: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  root.unmount();
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  finish(fixture(2));
  await waitFor(() => expect(store.acceptsTerminalEdit(2)).toBe(true));
});

it("cancels inserts and unsent fields when the edit target, scope, draft or revision changes", () => {
  render(() => <ClipEditor />);
  enter("Velocity", "99");
  localScope();
  expect(screen.getByLabelText("Velocity")).toHaveValue(75);
  fireEvent.click(button(/^Insert note$/));
  enter("MIDI pitch", "81");
  fireEvent.keyDown(screen.getByLabelText("MIDI pitch"), { key: "Escape" });
  expect(screen.getByLabelText("MIDI pitch")).toHaveValue(60);
  enter("Gate", "1/3q");
  store.applyPreviewSnapshot(fixture(2));
  expect(screen.getByLabelText("Gate")).toHaveValue("1/2q");
  fireEvent.click(button(/^Insert note$/));
  fireEvent.click(button(/^Groove/));
  expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
  fireEvent.click(button(/^Rim ·/));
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

async function reserveEditor() {
  listenMock.mockClear();
  onTestFinished(mountExternalProjectChanges(Promise.resolve()));
  await Promise.resolve();
  const listener = (name: string) => listenMock.mock.calls.find(([event]) => event === name)![1];
  const reply = "terminal-ready-" + "a".repeat(64);
  const stamp = { revision: 1, document_start: 3, content_epoch: 1 };
  let finish!: (end: typeof stamp) => void;
  let protectedAtAnswer = false;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => {
    protectedAtAnswer = screen.getByRole("button", { name: "Insert note" }).matches(":disabled");
    finish = resolve;
  }));
  listener("terminal_edit_check")({ payload: { ...stamp, reply } });
  expect(invokeMock).toHaveBeenCalledWith("terminal_edit_answer", { reply, accept: true });
  expect(protectedAtAnswer).toBe(true);
  return {
    release: (revision: number) => finish({ ...stamp, revision, content_epoch: revision }),
    publish: () => listener("agent_project_changed")({ payload: {
      replaces_document: false, snapshot: { ...fixture(2), dsl_source: store.dslSource().replace("128", "131") },
    } }),
  };
}

it("protects the pitch field before answering a terminal request through publication", async () => {
  render(() => <ClipEditor />);
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowRight" });
  showNoteDetails();
  const pitch = screen.getByLabelText("MIDI pitch");
  pitch.focus();
  expect(pitch).toHaveValue(64);
  const { release, publish } = await reserveEditor();
  expect(pitch).toBeDisabled();
  expect(button(/^Insert note$/)).toBeDisabled();
  fireEvent.keyDown(button(/^E4 ·/), { key: "ArrowUp" });
  expect(edits()).toEqual([]);
  publish();
  expect(store.documentRevision()).toBe(2);
  expect(pitch).not.toBeInTheDocument();
  expect(document.querySelector(".clip-editor")).toHaveAttribute("aria-busy", "true");
  release(2);
  await waitFor(() => expect(document.querySelector(".clip-editor")).not.toHaveAttribute("aria-busy", "true"));
  fireEvent.click(button(/^Theme$/));
  enter("MIDI pitch", "65");
  expect(button(/^Apply$/)).toBeEnabled();
});

it("prevents fresh pad drags until a cancelled terminal edit releases", async () => {
  render(() => <ClipEditor />);
  const { grid, key } = drumsBoard();
  const down = { button: 0, pointerId: 7, clientX: 10, clientY: 10 };
  const move = { pointerId: 7, clientX: 110, clientY: 30 };
  const { release } = await reserveEditor();
  fireEvent.click(key);
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  fireEvent.pointerUp(window, move);
  release(1);
  await waitFor(() => expect(screen.getByLabelText("Pad")).toBeEnabled());
  expect(edits()).toEqual([]);
  fireEvent.keyDown(key, { key: "ArrowDown" });
  expect(edits()[0].request.change).toMatchObject({ pad: "Hat" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it.each([null, "/original.ocp"])("protects unsent notes before saving under a new path (%s)", async original => {
  invokeMock.mockResolvedValueOnce({ ...fixture(), file_path: original });
  await store.initProject();
  render(() => <ClipEditor />);
  saveDialogMock.mockClear();
  enter("Velocity", "99");
  expect(await store.saveAsFile()).toBe(false);
  expect(saveDialogMock).not.toHaveBeenCalled();
  expect(await store.saveFile("/copy.ocp")).toBe(false);
  expect(invokeMock.mock.calls.filter(([command]) => command === "save_file")).toHaveLength(0);
  expect(store.error()).toBe(i18n.t("project.finishDraft"));
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);

  if (original) {
    invokeMock.mockResolvedValueOnce({ published: true, path: original, revision: 1, save_epoch: 6, snapshot: null });
    expect(await store.saveFile()).toBe(true);
    expect(screen.getByLabelText("Velocity")).toHaveValue(99);
    expect(button(/^Apply$/)).toBeEnabled();
  }
  fireEvent.click(button(/^Cancel$/));
  invokeMock.mockResolvedValueOnce({ published: true, path: "/copy.ocp", revision: 1, save_epoch: 7, snapshot: null });
  expect(await store.saveFile("/copy.ocp")).toBe(true);
  expect(store.filePath()).toBe("/copy.ocp");
  expect(edits()).toEqual([]);
});

it("rechecks note admission after the Save As picker returns", async () => {
  render(() => <ClipEditor />);
  let selectPath!: (path: string) => void;
  saveDialogMock.mockImplementationOnce(() => new Promise(resolve => { selectPath = resolve; }));
  const saving = store.saveAsFile();
  await waitFor(() => expect(selectPath).toBeDefined());
  enter("Velocity", "99");
  selectPath("/copy.ocp");
  expect(await saving).toBe(false);
  expect(invokeMock.mock.calls.some(([command]) => command === "save_file")).toBe(false);
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);
});

it.each(["save_file", "move_project"])("reserves note editing throughout %s and releases it on failure", async command => {
  invokeMock.mockResolvedValueOnce({ ...fixture(), file_path: "/original.ocp" });
  await store.initProject();
  render(() => <ClipEditor />);
  fireEvent.click(button(/^C4 ·/));
  let refuse!: (error: Error) => void;
  invokeMock.mockImplementationOnce(() => new Promise((_resolve, reject) => { refuse = reject; }));
  const saving = command === "save_file" ? store.saveFile("/copy.ocp") : store.moveProject("/copy.ocp");
  expect(invokeMock).toHaveBeenCalledWith(command, expect.anything());
  expect(screen.getByLabelText("Velocity")).toBeDisabled();
  expect(button(/^Insert note$/)).toBeDisabled();
  fireEvent.keyDown(button(/^C4 ·/), { key: "ArrowUp" });
  expect(edits()).toEqual([]);
  refuse(new Error("disk full"));
  expect(await saving).toBe(false);
  expect(screen.getByLabelText("Velocity")).toBeEnabled();
});

it("shares admission between note fields, tempo and meter", async () => {
  render(() => <><Toolbar /><ClipEditor /></>);
  const tempo = screen.getByLabelText(i18n.t("toolbar.tempo")) as HTMLInputElement;
  const meter = screen.getByRole("button", { name: "4/4" });
  enter("Velocity", "99");
  expect(tempo).toHaveAttribute("readonly");
  expect(meter).toHaveAttribute("aria-disabled", "true");
  await store.setTimeSignature(3, 4);
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_clock")).toBe(false);
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);

  fireEvent.click(button(/^Apply$/));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  let finish!: (snap: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  fireEvent.change(tempo, { target: { value: "134" } });
  expect(invokeMock).toHaveBeenCalledWith("clip_clock", expect.objectContaining({ request: expect.objectContaining({
    edit: { kind: "tempo", tempo: 134 },
  }) }));
  expect(screen.getByLabelText("Velocity")).toBeDisabled();
  expect(await store.saveFile("/copy.ocp")).toBe(false);
  const snapshot = fixture(3);
  snapshot.project.properties.tempo = 134;
  finish(snapshot);
  await waitFor(() => expect(tempo).toHaveValue(134));
  expect(screen.getByLabelText("Velocity")).toBeEnabled();
});

it("keeps Undo and Redo out of a note draft or submitted note, and locks the fields during a history step", async () => {
  render(() => <ClipEditor />);
  enter("Velocity", "99");
  await store.undo();
  await store.redo();
  expect(invokeMock.mock.calls.some(([command]) => command.startsWith("history_"))).toBe(false);
  expect(screen.getByLabelText("Velocity")).toHaveValue(99);

  let finishNote!: (snap: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finishNote = resolve; }));
  fireEvent.click(button(/^Apply$/));
  await store.undo();
  expect(await store.saveFile("/copy.ocp")).toBe(false);
  expect(invokeMock.mock.calls.some(([command]) => command === "history_undo" || command === "save_file")).toBe(false);
  finishNote(fixture(2));
  await waitFor(() => expect(screen.getByLabelText("Velocity")).toBeEnabled());

  let finishUndo!: (result: unknown) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finishUndo = resolve; }));
  const undoing = store.undo();
  expect(screen.getByLabelText("Velocity")).toBeDisabled();
  finishUndo({ status: "applied", snapshot: fixture(3) });
  await undoing;
  expect(screen.getByLabelText("Velocity")).toBeEnabled();
  expect(store.documentRevision()).toBe(3);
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

it("blocks a path-changing save during a pad drag and cancels the drag if an external save publishes", async () => {
  render(() => <ClipEditor />);
  const { key, grid } = drumsBoard();
  const release = { pointerId: 7, clientX: 210, clientY: 30 };
  fireEvent.pointerDown(key, { button: 0, pointerId: 7, clientX: 10, clientY: 10 });
  fireEvent.pointerMove(window, release);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  expect(await store.saveFile("/copy.ocp")).toBe(false);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  expect(store.applyExternalSnapshot({ ...fixture(), file_path: "/copy.ocp", save_epoch: 6 })).toBe(true);
  fireEvent.pointerUp(window, release);
  expect(edits()).toEqual([]);
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  const next = { ...fixture(2), file_path: "/copy.ocp", save_epoch: 6 };
  invokeMock.mockResolvedValueOnce(next);
  fireEvent.keyDown(button(/^Rim ·/), { key: "ArrowDown" });
  expect(edits()[0].base.save_epoch).toBe(6);
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("previews a pad drag and commits only the final release, or nothing outside the roll", async () => {
  render(() => <ClipEditor />);
  const { key, grid } = drumsBoard();
  const down = { button: 0, pointerId: 7, clientX: 10, clientY: 10 };
  const move = { pointerId: 7, clientX: 110, clientY: 30 };
  fireEvent.pointerDown(key, down);
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  fireEvent.pointerMove(window, move);
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  expect(edits()).toEqual([]);
  fireEvent.pointerUp(window, { ...move, clientX: 410 });
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  fireEvent.keyDown(window, { key: "Escape" });
  fireEvent.pointerUp(window, move);
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  expect(edits()).toEqual([]);
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, move);
  fireEvent.pointerUp(window, { ...move, clientX: 210 });
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 23, member: 0, pad: "Hat", start: "2q" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  await waitFor(() => expect(screen.getByLabelText("MIDI channel")).toBeEnabled());
  expect(store.acceptsTerminalEdit(2)).toBe(true);
});

it("discards stale drags and resizes the gate without changing onset or pitch", async () => {
  render(() => <ClipEditor />);
  const { key } = drumsBoard();
  const down = { pointerId: 1, button: 0, clientX: 46, clientY: 10 };
  const release = { pointerId: 1, clientX: 96, clientY: 10 };
  fireEvent.pointerDown(key, down);
  fireEvent.pointerMove(window, release);
  store.applyPreviewSnapshot(fixture(2));
  fireEvent.pointerUp(window, release);
  expect(edits()).toEqual([]);
  const current = drumsBoard();
  fireEvent.pointerDown(current.key.querySelector(".ce-resize")!, down);
  fireEvent.pointerMove(window, release);
  fireEvent.pointerUp(window, release);
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 23, member: 0, duration: "1q" });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it.each(["move", "resize"] as const)("avoids a layout read when an in-view pointer %s settles", async change => {
  render(() => <ClipEditor />);
  const { key } = drumsBoard();
  const viewport = key.closest<HTMLElement>(".ce-roll")!;
  const height = vi.fn(() => 100);
  Object.defineProperties(viewport, { clientHeight: { get: height }, clientWidth: { value: 400 } });
  fireEvent.click(key);
  expect(height).toHaveBeenCalledTimes(1);
  height.mockClear();

  const reply = fixture(2);
  const hit = reply.authored.project.clips[0].content.Instrument.instruments[1].events[0];
  if (!("Hits" in hit.kind)) throw new Error("Expected a kit hit");
  if (change === "move") Object.assign(hit, {
    position: { exact: { musical: { num: 1, den: 2 } } },
  });
  else hit.kind.Hits.performance = { ...hit.kind.Hits.performance, duration: { num: 1, den: 1 } };
  invokeMock.mockResolvedValueOnce(reply);
  const down = { pointerId: 1, button: 0, clientX: 46, clientY: 10 };
  const release = { pointerId: 1, clientX: 96, clientY: 10 };
  fireEvent.pointerDown(change === "resize" ? key.querySelector(".ce-resize")! : key, down);
  fireEvent.pointerMove(window, release);
  fireEvent.pointerUp(window, release);
  expect(edits()).toHaveLength(1);
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(key).toHaveAttribute("aria-pressed", "true");
  expect(height).not.toHaveBeenCalled();

  viewport.scrollTop = 120;
  fireEvent.keyDown(key, { key: "Home" });
  expect(height).toHaveBeenCalledTimes(1);
  expect(viewport.scrollTop).toBe(0);
});

it.each(["key", "time"] as const)("reveals an off-screen same-ID note after an accepted keyboard %s shift", async kind => {
  render(() => <ClipEditor />);
  const { key } = drumsBoard();
  const viewport = key.closest<HTMLElement>(".ce-roll")!;
  const height = vi.fn(() => 100);
  Object.defineProperties(viewport, { clientHeight: { get: height }, clientWidth: { value: 100 } });
  Object.defineProperties(key, {
    offsetTop: { get: () => store.documentRevision() === 2 && kind === "key" ? 180 : 0 },
    offsetLeft: { get: () => store.documentRevision() === 2 && kind === "time" ? 180 : 0 },
    offsetHeight: { value: 20 }, offsetWidth: { value: 20 },
  });
  fireEvent.click(key);
  height.mockClear();

  const reply = fixture(2);
  const hit = reply.authored.project.clips[0].content.Instrument.instruments[1].events[0];
  if (!("Hits" in hit.kind)) throw new Error("Expected a kit hit");
  if (kind === "key") hit.kind.Hits.pads = ["Hat"];
  else Object.assign(hit, { position: { exact: { musical: { num: 1, den: 4 } } } });
  let publish!: (snapshot: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { publish = resolve; }));
  fireEvent.keyDown(key, { key: kind === "key" ? "ArrowDown" : "ArrowRight", shiftKey: kind === "time" });
  expect(edits()).toHaveLength(1);
  expect(height).not.toHaveBeenCalled();
  publish(reply);
  await waitFor(() => expect(height).toHaveBeenCalledTimes(1));
  expect(key).toHaveAttribute("aria-pressed", "true");
  expect(kind === "key" ? viewport.scrollTop : viewport.scrollLeft).toBeGreaterThan(100);
});

it("inserts mapped kit notes as pitches and keeps pad names on the grid", async () => {
  const snap = fixture(2);
  const drums = snap.authored.project.clips[0].content.Instrument.instruments[1];
  Object.assign(drums.events[0], { kind: { Notes: { pitches: [pitch("D")], performance } } });
  store.applyPreviewSnapshot(snap);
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

it("reveals the latest instrument's note when its hidden column opens, then respects manual scroll", () => {
  try {
    const snap = fixture(2);
    Object.assign(snap.authored.project.clips[0].content.Instrument.instruments[0].events[0], { position: at(6) });
    store.applyPreviewSnapshot(snap);
    const { columns, resize, show } = hiddenRoll();
    fireEvent.click(columns[1]);
    fireEvent.click(button(/^Groove/));
    fireEvent.click(button(/^Upper/));
    const key = button(/^C4 ·/);
    fireEvent.click(key);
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

it("starts an empty piano roll on the default insertion lane", () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.instruments[0].events = [];
  store.applyPreviewSnapshot(snap);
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
    const gutter = parseFloat(board.style.getPropertyValue("--ce-gutter"));
    const width = () => Math.round(parseFloat(board.style.width || board.style.minWidth) - gutter);
    Object.defineProperty(grid, "offsetWidth", { configurable: true, get: width });
    grid.getBoundingClientRect = () => new DOMRect(gutter, 0, width(), 2560);
    return width;
  }
  const long = layout();
  expect(long()).toBe(51200);
  for (let i = 0; i < 30; i++) zoom("time-out");
  expect(long()).toBe(96);
  store.selectPlacement(4);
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
  const gutter = parseFloat(board.style.getPropertyValue("--ce-gutter"));
  const width = () => board.style.width ? Math.round(parseFloat(board.style.width) - gutter) : 200;
  Object.defineProperty(grid, "offsetWidth", { get: width });
  grid.getBoundingClientRect = () => new DOMRect(gutter, 0, width(), 2560);
  const gesture = (type: string, scale: number) =>
    fireEvent(grid, Object.assign(new Event(type, { bubbles: true, cancelable: true }), { clientX: gutter + 100, clientY: 40, scale }));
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
  const gutter = parseFloat(board.style.getPropertyValue("--ce-gutter"));
  const width = () => parseFloat(board.style.width) - gutter || 600;
  const height = () => parseFloat(roll.style.getPropertyValue("--ce-height")) || 20;
  Object.defineProperties(roll, { clientWidth: { value: 496 }, clientHeight: { value: 160 } });
  Object.defineProperties(grid, { offsetLeft: { value: gutter }, offsetWidth: { get: width } });
  roll.getBoundingClientRect = () => new DOMRect(20, 100, 496, 160);
  grid.getBoundingClientRect = () => new DOMRect(20 + gutter - roll.scrollLeft, 100 - roll.scrollTop, width(), height() * 128);
  row.getBoundingClientRect = () => new DOMRect(20, 100 - roll.scrollTop, gutter, height());
  roll.scrollLeft = 100;
  roll.scrollTop = 600;
  const wheel = (mod: WheelEventInit) => fireEvent.wheel(grid, {
    bubbles: true, cancelable: true, deltaY: -100, clientX: 20 + gutter + 100, clientY: 140, ...mod,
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
  const toggle = vi.spyOn(store, "togglePlayPause").mockResolvedValue(undefined);
  onTestFinished(() => toggle.mockRestore());
  const { container } = render(() => <ClipEditor />);
  for (const drums of [false, true]) {
    if (drums) fireEvent.click(button(/^Groove/));
    const heading = container.querySelector(".ce-heading")!;
    const zoom = (action: string) => {
      const control = heading.querySelector<HTMLButtonElement>('[data-zoom="' + action + '"]')!;
      expect(control).toHaveAccessibleName();
      control.focus();
      fireEvent.click(control, { detail: 1 });
      expect(roll).toHaveFocus();
    };
    const board = container.querySelector<HTMLElement>(".ce-board")!;
    const roll = container.querySelector<HTMLElement>(".ce-roll")!;
    const grid = container.querySelector<HTMLElement>(".ce-grid")!;
    const gutter = parseFloat(board.style.getPropertyValue("--ce-gutter"));
    expect(gutter).toBe(drums ? 96 : 52);
    Object.defineProperty(grid, "offsetWidth", { configurable: true, get: () => parseFloat(board.style.width) - gutter || 480 });
    Object.defineProperty(grid, "offsetLeft", { configurable: true, value: gutter });
    const row = container.querySelector<HTMLElement>(".ce-lanes > div")!;
    row.getBoundingClientRect = () => new DOMRect(0, 0, gutter, parseFloat(roll.style.getPropertyValue("--ce-height")) || 20);
    zoom("time-out");
    const small = parseFloat(board.style.width);
    expect(small).toBeLessThan(gutter + 480);
    zoom("time-in");
    expect(parseFloat(board.style.width)).toBeGreaterThan(small);
    zoom("row-in");
    const tall = parseFloat(roll.style.getPropertyValue("--ce-height"));
    expect(tall).toBeGreaterThan(20);
    zoom("row-out");
    expect(parseFloat(roll.style.getPropertyValue("--ce-height"))).toBeLessThan(tall);
    const note = grid.querySelector<HTMLButtonElement>(".ce-key")!;
    fireEvent.click(note, { detail: 1 });
    expect(note).toHaveFocus();
    expect(dispatchKeydown(new KeyboardEvent("keydown", { key: " ", code: "Space" }))).toBe(true);
    zoom("fit");
    const fit = heading.querySelector<HTMLButtonElement>('[data-zoom="fit"]')!;
    fit.focus();
    fireEvent.click(fit);
    expect(fit).toHaveFocus();
    expect(roll.scrollLeft).toBe(0);
    expect(edits()).toEqual([]);
  }
  expect(toggle).toHaveBeenCalledTimes(2);
});

it("protects edited note fields through Apply and a held drag through Escape from both instrument actions", async () => {
  render(() => <ClipEditor />);
  const actions = () => [button(/^Add instrument$/), button(/^Change preset ·/)];
  function blocked() {
    for (const action of actions()) {
      expect(action).toBeDisabled();
      fireEvent.click(action);
    }
    expect(screen.queryByRole("dialog")).toBeNull();
  }
  enter("Gate", "1/3q");
  blocked();
  expect(screen.getByLabelText("Gate")).toHaveValue("1/3q");
  const complete = delayNoteEdit();
  fireEvent.click(button(/^Apply$/));
  expect(edits()[0].request.change.duration).toBe("1/3q");
  blocked();
  await complete(fixture(2));
  for (const action of actions()) expect(action).toBeEnabled();
  const { key } = drumsBoard();
  fireEvent.pointerDown(key, { button: 0, pointerId: 7, clientX: 10, clientY: 10 });
  blocked();
  fireEvent.pointerMove(window, { pointerId: 7, clientX: 110, clientY: 30 });
  blocked();
  fireEvent.keyDown(window, { key: "Escape" });
  for (const action of actions()) expect(action).toBeEnabled();
  expect(edits()).toHaveLength(1);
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

it("does not guess a member by ordinal after an unrelated replacement with matching local names", () => {
  render(() => <ClipEditor />);
  fireEvent.click(button(/^E4 ·/));
  store.applyPreviewSnapshot(isolatedOutput());
  // Nothing is selected rather than a guessed or default note.
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(button(/^E4 ·/)).toHaveAttribute("aria-pressed", "false");
  expect(screen.queryByRole("button", { name: /^Delete event$/ })).toBeNull();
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
  fireEvent.click(button(/^C4 ·/));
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
  fireEvent.click(button(/^Rim ·/));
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

it("protects an incomplete optional velocity even when the input still reports an empty value", () => {
  const doc = fixture(2);
  const event = doc.authored.project.clips[0].content.Instrument.instruments[0].events[0];
  Object.assign(event.kind, { Notes: { pitches: [pitch("C")], performance: { duration: half } } });
  store.applyPreviewSnapshot(doc);
  render(() => <ClipEditor />);
  showNoteDetails();
  const velocity = screen.getByLabelText<HTMLInputElement>("Velocity");
  expect(velocity.value).toBe("");
  Object.defineProperty(velocity, "validity", { value: { badInput: true } });
  fireEvent.input(velocity);
  expect(button(/^Add send target/)).toBeDisabled();
  fireEvent.keyDown(velocity, { key: "Escape" });
  expect(button(/^Add send target/)).toBeEnabled();
});

it.each([0.8, 1.25].flatMap(scale => [false, true].map(drums => ({ scale, drums }))))(
  "uses the rendered gutter for scrolled roll hits at scale $scale (drums=$drums)", async ({ scale, drums }) => {
    const { container } = render(() => <ClipEditor />);
    if (drums) fireEvent.click(button(/^Groove/));
    const viewport = container.querySelector<HTMLElement>(".ce-roll")!;
    const grid = viewport.querySelector<HTMLElement>(".ce-grid")!;
    const labels = viewport.querySelector<HTMLElement>(".ce-lanes")!;
    const row = labels.firstElementChild as HTMLElement;
    const gutter = 96 * scale;
    const rowHeight = 20 * scale;
    Object.defineProperty(grid, "offsetLeft", { value: 96 });
    viewport.scrollLeft = 100;
    viewport.getBoundingClientRect = () => new DOMRect(20, 100, 450, 160);
    labels.getBoundingClientRect = () => new DOMRect(20, 100, gutter, rowHeight);
    row.getBoundingClientRect = () => new DOMRect(20, 100, gutter, rowHeight);
    grid.getBoundingClientRect = () => new DOMRect(20 + gutter - 100 * scale, 100, 400 * scale, rowHeight * (drums ? 2 : 128));
    const y = 100 + rowHeight * (drums ? 0.5 : 1.5);
    const edge = 20 + gutter;
    const note = button(drums ? /^Rim ·/ : /^C4 ·/);

    fireEvent.dblClick(grid, { clientX: edge - 1, clientY: y });
    expect(button(/^Insert note$/)).toBeVisible();
    fireEvent.dblClick(grid, { clientX: edge + 1, clientY: y });
    expect(screen.getByLabelText("Clip position")).toHaveValue("1q");
    expect(screen.getByLabelText(drums ? "Pad" : "MIDI pitch")).toHaveValue(drums ? "Rim" : 126);

    fireEvent.click(button(/^Cancel$/));
    grid.getBoundingClientRect = () => new DOMRect(20 + gutter - 100 * scale,
      100 - (drums ? 0 : 66) * rowHeight, 400 * scale, rowHeight * (drums ? 2 : 128));
    const drag = (release: number) => {
      fireEvent.pointerDown(note, { button: 0, pointerId: 7, clientX: edge + 1, clientY: y });
      fireEvent.pointerMove(window, { pointerId: 7, clientX: edge + 30 * scale, clientY: y });
      fireEvent.pointerUp(window, { pointerId: 7, clientX: release, clientY: y });
    };
    drag(edge - 1);
    expect(edits()).toEqual([]);
    drag(edge + 30 * scale);
    await waitFor(() => expect(edits()).toHaveLength(1));
    const change = { action: "update", start: "1/4q" };
    expect(edits()[0].request.change).toMatchObject(drums ? change : { action: "batch", changes: [change] });
  },
);

it("renders A5 at MIDI 81 and keeps authored pitch spellings in the roll and editor", () => {
  const snapshot = fixture(2);
  const score = snapshot.authored.project.clips[0].content.Instrument;
  const kind = score.instruments[0].events[0].kind;
  if (!("Notes" in kind && kind.Notes)) throw new Error("Expected chord fixture");
  kind.Notes.pitches = [{ ...pitch("A"), octave: 5 }, { ...pitch("G"), accidental: "Flat" }];
  store.applyExternalSnapshot(snapshot, true);
  const { container } = render(() => <ClipEditor />);

  showNoteDetails();
  const pitchInput = () => screen.getByRole("spinbutton", { name: "MIDI pitch" });
  const readout = () => pitchInput().closest("label");
  fireEvent.click(button(/^A5 ·/));
  expect(pitchInput()).toHaveValue(81);
  expect(readout()).toHaveTextContent("A5");
  expect(container.querySelector(".ce-lanes > .ce-current")).toHaveTextContent("A5");
  expect(container.querySelector(".ce-lanes > .ce-octave[title=C5]")).toBeVisible();
  expect(screen.getByTitle("G♭4 / F♯4")).toHaveTextContent(/^G♭4$/);

  const flat = button(/^Gb4 ·/);
  expect(flat).toHaveTextContent("G♭4");
  fireEvent.click(flat);
  expect(pitchInput()).toHaveValue(66);
  expect(readout()).toHaveTextContent("G♭4");
  enter("MIDI pitch", "70");
  expect(readout()).toHaveTextContent("B♭4");
  enter("MIDI pitch", "81");
  expect(readout()).toHaveTextContent("A5");
  enter("MIDI pitch", "128");
  expect(readout()).toHaveTextContent(/^MIDI pitch$/);
  enter("MIDI pitch", "66");
  expect(readout()).toHaveTextContent("G♭4");
});

it("uses the MIDI lane name when written pitch spellings differ and leaves pad names intact", () => {
  const snapshot = fixture(2);
  const score = snapshot.authored.project.clips[0].content.Instrument;
  const chord = score.instruments[0].events[0].kind;
  const hit = score.instruments[1].events[0].kind;
  if (!("Notes" in chord && chord.Notes && "Hits" in hit)) throw new Error("Expected notes and hits");
  chord.Notes.pitches = [
    { ...pitch("F"), accidental: "Sharp" },
    { ...pitch("G"), accidental: "Flat" },
  ];
  hit.Hits.pads = ["b# Pad"];
  store.applyExternalSnapshot(snapshot, true);
  render(() => <ClipEditor />);

  expect(screen.getByTitle("F♯4")).toHaveTextContent(/^F♯4$/);
  expect(screen.queryByTitle("G♭4 / F♯4")).toBeNull();
  expect(button(/^F#4 ·/)).toHaveTextContent("F♯4");
  expect(button(/^Gb4 ·/)).toHaveTextContent("G♭4");
  fireEvent.click(button(/^Groove/));
  expect(button(/^b# Pad ·/)).toHaveTextContent("b# Pad");
});

it("labels the instrument column exactly Inst in English with a visible count and full accessible name", () => {
  i18n.setLocale("en");
  render(() => <ClipEditor />);
  const parts = screen.getByRole("region", { name: "Instruments · 2" });
  const count = parts.querySelector<HTMLElement>(".ce-part-count")!;
  expect(count.querySelector("span")!.textContent).toBe("Inst");
  expect(count.querySelector("b")!.textContent).toBe("2");
  expect(count).toHaveAttribute("title", "Instruments · 2");
});

it("keeps a localized instrument count beside both preset actions", () => {
  i18n.setLocale("zh-Hans");
  render(() => <ClipEditor />);
  const count = i18n.t("clipEditor.instrumentCount", { n: 2 });
  expect(count).toBe("乐器 · 2");
  const parts = within(screen.getByRole("region", { name: count }));
  expect(parts.getByTitle(count)).toHaveTextContent("乐器2");
  expect(parts.getByRole("button", { name: i18n.t("clipEditor.addInstrument") })).toBeEnabled();
  expect(parts.getByRole("button", { name: i18n.t("clipEditor.changePreset") + " · Upper" })).toBeEnabled();
});

it("exposes untruncated clip, instrument and output details on focus and hover", () => {
  render(() => <><ClipEditor /><TooltipLayer /></>);
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "4" } });
  const clip = button(/^Theme$/);
  fireEvent.focusIn(clip);
  expect(clip).toHaveAccessibleDescription(/Theme · Phrases · Repeat · 2:1:0/);
  fireEvent.focusOut(clip);
  const part = button(/^Upper/);
  fireEvent.focusIn(part);
  expect(part).toHaveAccessibleDescription(/Keys · CLAP · Bright Keys/);
  fireEvent.focusOut(part);
  fireEvent.click(button(/^Groove/));
  const port = button(/^Hats/);
  vi.useFakeTimers();
  try {
    fireEvent.mouseEnter(port);
    vi.advanceTimersByTime(450);
    expect(port).toHaveAccessibleDescription("Hats");
    fireEvent.mouseLeave(port);
    expect(screen.queryByRole("tooltip")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

function noteBoard() {
  const { container } = render(() => <ClipEditor />);
  const viewport = container.querySelector<HTMLElement>(".ce-roll")!;
  const grid = container.querySelector<HTMLElement>(".ce-grid")!;
  const keyboard = container.querySelector<HTMLElement>(".ce-lanes")!;
  viewport.getBoundingClientRect = () => new DOMRect(0, 0, 452, 240);
  keyboard.getBoundingClientRect = () => new DOMRect(0, -1200, 52, 2560);
  keyboard.firstElementChild!.getBoundingClientRect = () => new DOMRect(0, -1200, 52, 20);
  grid.getBoundingClientRect = () => new DOMRect(52, -1200, 400, 2560);
  const at = (q: number, midi: number) => ({
    pointerId: 31, clientX: 52 + q * 100, clientY: (127 - midi) * 20 - 1190,
  });
  return { viewport, grid, at };
}

it("draws from a single press, moves before release and keeps precise entry optional", async () => {
  const { grid, at, viewport } = noteBoard();
  expect(viewport.querySelector(".ce-ruler")).toHaveTextContent("1");
  expect(screen.queryByRole("spinbutton", { name: "MIDI pitch" })).toBeNull();
  fireEvent.pointerDown(grid, { button: 0, ...at(2, 61) });
  expect(grid.querySelector(".ce-ghost")).toBeTruthy();
  fireEvent.pointerMove(window, at(2.24, 63));
  expect(edits()).toHaveLength(0);
  fireEvent.pointerUp(window, at(2.24, 63));
  expect(edits()[0].request.change).toEqual({ action: "insert", pitch: 63, velocity: 96, start: "2q", duration: "1/4q" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  fireEvent.doubleClick(button(/^D4 ·/));
  expect(screen.getByRole("spinbutton", { name: "MIDI pitch" })).toHaveValue(62);
});

it("marquees chord members, moves as one batch and erases the selected group only", async () => {
  const { grid, at } = noteBoard();
  fireEvent.click(button(/^Select tool$/));
  fireEvent.pointerDown(grid, { button: 0, ...at(0.75, 65) });
  fireEvent.pointerMove(window, at(0, 59));
  expect(grid.querySelector(".ce-marquee")).toBeTruthy();
  fireEvent.pointerUp(window, at(0, 59));
  expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")).toHaveLength(2);
  fireEvent.pointerDown(button(/^C4 ·/), { button: 0, ...at(0.1, 60) });
  fireEvent.pointerMove(window, at(0.6, 61));
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(2);
  expect(edits()).toHaveLength(0);
  fireEvent.pointerUp(window, at(0.6, 61));
  expect(edits()[0].request.change).toEqual({ action: "batch", changes: [
    { action: "update", event_id: 20, member: 0, pitch: 61, start: "2/4q" },
    { action: "update", event_id: 20, member: 1, pitch: 65, start: "2/4q" },
  ] });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  await waitFor(() => expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")).toHaveLength(2));
  fireEvent.keyDown(grid, { key: "Backspace" });
  await waitFor(() => expect(edits()).toHaveLength(2));
  expect(edits()[1].request.change).toEqual({ action: "batch", changes: [
    { action: "delete", event_id: 20, member: 0 }, { action: "delete", event_id: 20, member: 1 },
  ] });
});

it("selects all, cancels a group resize and erases one member with the secondary button", async () => {
  const { grid, at } = noteBoard();
  fireEvent.keyDown(grid, { key: "a", metaKey: true });
  expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")).toHaveLength(3);
  fireEvent.pointerDown(button(/^E4 ·/).querySelector(".ce-resize")!, { button: 0, ...at(.48, 64) });
  fireEvent.pointerMove(window, at(.98, 64));
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(3);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  expect(edits()).toHaveLength(0);
  fireEvent.pointerDown(button(/^E4 ·/), { button: 2, ...at(.1, 64) });
  fireEvent.pointerUp(window, { button: 2, ...at(.1, 64) });
  expect(edits()[0].request.change).toEqual({ action: "batch", changes: [{ action: "delete", event_id: 20, member: 1 }] });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it.each(["start", "duration"] as const)("keeps exact off-grid group %s offsets and reuses the ghost nodes", async field => {
  const snapshot = fixture(2);
  const events = snapshot.authored.project.clips[0].content.Instrument.instruments[0].events;
  const third = { num: 1, den: 3 };
  Object.assign(events[1], { kind: { Rest: { duration: third } } });
  Object.assign(events[2], { kind: { Notes: { pitches: [pitch("D")], performance: { velocity: 75, duration: third } } } });
  store.applyPreviewSnapshot(snapshot);
  const { grid, at } = noteBoard();
  fireEvent.keyDown(grid, { key: "a", metaKey: true });
  const key = button(/^C4 ·/);
  const press = field === "start" ? .1 : .48;
  fireEvent.pointerDown(field === "start" ? key : key.querySelector(".ce-resize")!, { button: 0, ...at(press, 60) });
  fireEvent.pointerMove(window, at(press + .25, 60));
  const ghosts = Array.from(grid.querySelectorAll<HTMLElement>(".ce-ghost"));
  expect(ghosts).toHaveLength(3);
  fireEvent.pointerMove(window, at(press + .5, 60));
  for (const [index, ghost] of grid.querySelectorAll(".ce-ghost").entries()) expect(ghost).toBe(ghosts[index]);
  const style = field === "start" ? ghosts[2].style.left : ghosts[2].style.width;
  expect(parseFloat(style)).toBeCloseTo((field === "start" ? 4 / 3 : 5 / 6) * 25);
  expect(edits()).toHaveLength(0);
  fireEvent.pointerUp(window, at(press + .5, 60));
  expect(edits()[0].request.change).toEqual({ action: "batch", changes: [
    { action: "update", event_id: 20, member: 0, [field]: field === "start" ? "2/4q" : "1q" },
    { action: "update", event_id: 20, member: 1, [field]: field === "start" ? "2/4q" : "1q" },
    { action: "update", event_id: 22, member: 0, [field]: field === "start" ? "4/3q" : "5/6q" },
  ] });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("moves an elapsed-time note with a musical selection using a parseable quarter position", async () => {
  const snapshot = fixture(2);
  const events = snapshot.authored.project.clips[0].content.Instrument.instruments[0].events;
  Object.assign(events[2], { position: { authored: "1.234s", exact: {
    anchored: false, musical: { num: 0, den: 1 }, has_time: true, time: { mantissa: 1234, scale: 3 },
  } } });
  store.applyPreviewSnapshot(snapshot);
  const { grid, at } = noteBoard();
  fireEvent.keyDown(grid, { key: "a", metaKey: true });
  fireEvent.pointerDown(button(/^C4 ·/), { button: 0, ...at(.1, 60) });
  fireEvent.pointerMove(window, at(1.1, 60));
  fireEvent.pointerUp(window, at(1.1, 60));
  expect(edits()[0].request.change).toEqual({ action: "batch", changes: [
    { action: "update", event_id: 20, member: 0, start: "1q" },
    { action: "update", event_id: 20, member: 1, start: "1q" },
    { action: "update", event_id: 22, member: 0, start: "3.632533q" },
  ] });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
});

it("reveals an occupied drum lane and restores the user's scroll when switching instruments", () => {
  const snapshot = fixture(2);
  const pads = snapshot.authored.project.presets[1].source.Kit!.pads;
  pads.unshift(...Array.from({ length: 20 }, (_, i) => ({ name: "Unused" + i, note: pitch("C") })));
  store.applyPreviewSnapshot(snapshot);
  try {
    const { show, container } = hiddenRoll();
    fireEvent.click(button(/^Groove/));
    const rim = container.querySelector<HTMLElement>('.ce-lanes > [title="Rim"]')!;
    const viewport = show(rim);
    viewport.scrollTop = 290;
    viewport.scrollLeft = 33;
    fireEvent.scroll(viewport);
    fireEvent.click(button(/^Upper/));
    fireEvent.click(button(/^Groove/));
    expect(viewport.scrollTop).toBe(290);
    expect(viewport.scrollLeft).toBe(33);
  } finally {
    vi.unstubAllGlobals();
  }
});

it.each([
  { edge: "ce-resize-start", vertical: true, patch: { pitch: 61 } },
  { edge: "ce-resize", vertical: false, patch: { duration: "3/4q" } },
])("resolves a narrow note's $edge from the first drag direction", async ({ edge, vertical, patch }) => {
  const { at } = noteBoard();
  const key = button(/^D4 ·/);
  key.getBoundingClientRect = () => new DOMRect(152, 110, 13, 16);
  const press = 1 + (vertical ? .03 : .12);
  fireEvent.pointerDown(key.querySelector("." + edge)!, { button: 0, ...at(press, 62) });
  const finish = vertical ? at(press, 61) : at(press + .25, 62);
  fireEvent.pointerMove(window, finish);
  expect(document.body.style.cursor).toBe(vertical ? "move" : "ew-resize");
  fireEvent.pointerUp(window, finish);
  expect(edits()[0].request.change).toEqual({ action: "update", event_id: 22, member: 0, ...patch });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});
