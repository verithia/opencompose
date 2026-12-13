import { afterEach, beforeEach, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { TooltipLayer } from "../../components/Tooltip";
import { i18n, LOCALES } from "../../stores/i18n";
import { panelStore } from "../../stores/panels";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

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
  return { ...makeSnapshot(), revision, content_epoch: revision, authored: { project, playback_gap: null } };
}

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async cmd => {
    if (cmd === "get_project") return fixture();
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    throw new Error("Unexpected command " + cmd);
  });
  await store.initProject();
});
afterEach(() => {
  cleanup();
  panelStore.closeSidebar();
  i18n.setLocale("en");
});

const button = (name: RegExp) => screen.getByRole("button", { name });
it("keeps one local performance and its note selection across audio outputs", () => {
  render(() => <><ClipEditor /><TooltipLayer /></>);
  const roll = screen.getByRole("group", { name: "Piano roll" });
  expect(roll).toHaveTextContent("MIDI channel 6");
  expect(within(roll).getAllByRole("button")).toHaveLength(3);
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
  expect(roll).toHaveTextContent("MIDI channel 6");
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

it("shows the selected shared occurrence on first open and separates identical overlapping uses", () => {
  const snap = fixture(2);
  const placements = snap.authored.project.tracks[0].placements;
  Object.assign(placements[1], placements[0], { id: 4 });
  store.applyPreviewSnapshot(snap);
  store.setSelectedPlacementId(4);
  render(() => <ClipEditor />);
  expect(screen.getByLabelText("Placement")).toHaveValue("4");
  const labels = screen.getAllByRole("option").map(option => option.textContent);
  expect(new Set(labels).size).toBe(2);
});

it("keeps a single output read-only and drops recycled picks after a source reparse", () => {
  const snap = fixture(2);
  snap.authored.project.clips[0].content.Instrument.outputs.splice(0, 1);
  store.applyPreviewSnapshot(snap);
  render(() => <ClipEditor />);
  const output = screen.getByRole("region", { name: "Audio output" });
  expect(output).toHaveTextContent("Main · -3 dB");
  expect(within(output).queryByRole("button")).toBeNull();
  fireEvent.click(button(/^Groove/));
  store.applyPreviewSnapshot({ ...fixture(3), dsl_source: "changed" });
  expect(screen.queryByRole("group")).toBeNull();
  fireEvent.click(button(/^Theme$/));
  expect(button(/^Upper/)).toHaveAttribute("aria-pressed", "true");
});

it("does not reuse a selected event ID across document replacements", async () => {
  render(() => <ClipEditor />);
  const generation = store.documentIdentity().generation;
  fireEvent.keyDown(button(/^C4 ·/), { key: "End" });
  expect(button(/^D4 ·/)).toHaveFocus();
  await store.initProject();
  expect(store.documentIdentity().generation).not.toBe(generation);
  expect(button(/^C4 ·/)).toHaveAttribute("aria-pressed", "true");
  expect(button(/^D4 ·/)).toHaveAttribute("aria-pressed", "false");
});
