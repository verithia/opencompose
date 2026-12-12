import { fireEvent, render, waitFor } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";
import { Mixer } from "../../components/Mixer";
import { PresetEditor } from "../../components/PresetEditor";
import { store } from "../../stores/project";
import type { Project } from "../../types/project";
import { invokeMock, makePattern, makeSnapshot, makeTrack, selectPreset, TRANSPORT_STOPPED } from "../setup";

const piano = makeSnapshot().project.presets[0];
const grand = { instrumentCategory: "piano", instrumentName: "acoustic_grand" };
const drums = { instrumentCategory: "drums", instrumentName: "acoustic_kit" };
const beat = { ...makePattern("Beat"), preset: piano.name };
const drumTrack = { ...makeTrack("Beat", 0), instrument: beat.instrument, phrases: [] };
const kit = { ...piano, source: "builtin", plugin: "builtin.drumkit", program: null };
const child = { ...piano, source: null, program: null, extends: "Parent" };

async function openProject(project: Partial<Project>, rejectAdd = false) {
  const before = makeSnapshot(project);
  let added = false;
  invokeMock.mockImplementation(async (command, args) => {
    switch (command) {
      case "get_project": return before;
      case "scan_plugins": return [];
      case "track_latency_readout": return null;
      case "get_undo_state": return { can_undo: added, can_redo: false };
      case "history_undo":
        added = false;
        return { status: "applied", snapshot: before };
      case "add_track": {
        if (rejectAdd) throw new Error("refused");
        const track = {
          ...makeTrack(args.name, before.track_count), preset: args.preset,
          instrument: { category: args.instrumentCategory, name: args.instrumentName },
        };
        added = true;
        return makeSnapshot({ ...before.project, tracks: [...before.project.tracks, track] });
      }
      default: throw new Error(`Unexpected command: ${command}`);
    }
  });
  await store.initProject();
  await store.refreshUndoState();
  const { container } = render(() => <><PresetEditor /><Mixer /></>);
  const row = container.querySelector(".preset-list-item")!;
  const data = new Map<string, string>();
  const dataTransfer = {
    get types() { return [...data.keys()]; },
    setData: (key: string, value: string) => data.set(key, value),
    getData: (key: string) => data.get(key) ?? "",
  };
  invokeMock.mockClear();
  return {
    container, row,
    click: () => fireEvent.click(row.querySelector(".preset-add-track-btn")!),
    start: () => fireEvent.dragStart(row, { dataTransfer }),
    drop: () => fireEvent.drop(container.querySelector(".mixer-panel")!, { dataTransfer }),
  };
}

const edits = () => invokeMock.mock.calls.filter(([command]) =>
  ["add_track", "set_track_preset", "add_instrument_track"].includes(command));

describe.each(["button", "mixer"])("creating a preset track by %s", (gesture) => {
  function add(view: Awaited<ReturnType<typeof openProject>>) {
    if (gesture === "button") view.click();
    else {
      view.start();
      view.drop();
    }
  }

  it.each([
    { title: "unused program zero", project: {}, expected: grand, label: "Acoustic Grand Piano" },
    { title: "existing piano", project: { tracks: [makeTrack("Keys", 0)] }, expected: grand, label: "Acoustic Grand Piano" },
    { title: "drum track", project: { tracks: [drumTrack] }, expected: drums, label: "Standard drum kit" },
    { title: "nonzero drum program", project: { tracks: [drumTrack], presets: [{ ...piano, program: 33 }] },
      expected: drums, label: "Drum kit (33)" },
    { title: "drum pattern", project: { patterns: [beat] }, expected: drums, label: "Standard drum kit" },
    { title: "inline kit pattern", project: { tracks: [{ ...makeTrack("Other", 1),
      inline_patterns: [{ ...beat, instrument: { category: "kit", name: "basic" } }] }] },
      expected: drums, label: "Standard drum kit" },
    { title: "mixed assignments", project: {
      tracks: [...Array.from({ length: 16 }, (_, i) => ({ ...drumTrack, name: `Beat ${i}` })), makeTrack("Keys", 0)],
      patterns: [beat] },
      expected: grand, label: "Acoustic Grand Piano" },
    { title: "drum track and melodic pattern", project: { tracks: [drumTrack],
      patterns: [{ ...beat, instrument: makeTrack("Keys", 0).instrument, hits: [] }] },
      expected: grand, label: "Acoustic Grand Piano" },
    { title: "mixed track and pattern", project: { tracks: [makeTrack("Keys", 0)], patterns: [beat] },
      expected: grand, label: "Acoustic Grand Piano" },
    { title: "built-in kit", project: { presets: [kit], tracks: [makeTrack("Keys", 0)] },
      expected: { ...drums, instrumentName: "drumkit" }, source: "Drum kit" },
    { title: "inherited kit", project: { presets: [child, { ...kit, name: "Parent" }] },
      expected: { ...drums, instrumentName: "drumkit" }, source: "Drum kit" },
    { title: "inherited piano", project: { presets: [child, { ...piano, name: "Parent" }] },
      expected: grand, label: "Acoustic Grand Piano", readOnly: true },
    { title: "CLAP instrument", project: { presets: [{ ...piano, source: "clap", plugin: "fixture.keys", program: null }] },
      expected: { instrumentCategory: "synth", instrumentName: "clap_Piano_1" }, source: "Fixture Keys" },
    { title: "VST3 instrument", project: { presets: [{ ...piano, source: "vst3", plugin: "fixture.pad", program: null }] },
      expected: { instrumentCategory: "keys", instrumentName: "piano" }, source: "Fixture PAD" },
    { title: "nonzero program", project: { presets: [{ ...piano, program: 33 }] },
      expected: { instrumentCategory: "keys", instrumentName: "piano" }, label: "Finger Bass" },
  ])("adds the $title in one undo step", async ({ project, expected, label, source, readOnly }) => {
    const view = await openProject(project);
    if (label) {
      selectPreset(view.container, piano.name);
      expect(view.container.querySelector(".preset-workspace .preset-detail-value")).toHaveTextContent(label);
      if (readOnly) expect(view.container.querySelector(".preset-program-btn")).toBeNull();
      else expect(view.container.querySelector(".preset-program-btn.active")).toHaveTextContent(label);
    } else {
      expect(view.row.querySelector(".preset-list-item-info")).toHaveTextContent(source!);
    }
    const count = store.project.tracks.length;
    add(view);
    await waitFor(() => expect(store.undoState().canUndo).toBe(true));
    expect(edits()).toEqual([["add_track", { name: "Piano", preset: piano.name, ...expected }]]);
    expect(store.project.tracks).toHaveLength(count + 1);
    expect(store.project.tracks.at(-1)?.preset).toBe(piano.name);
    await store.undo();
    expect(store.project.tracks).toHaveLength(count);
    expect(store.undoState().canUndo).toBe(false);
  });

  it("leaves no track or history entry when the edit fails", async () => {
    const view = await openProject({}, true);
    add(view);
    await waitFor(() => expect(store.error()).not.toBeNull());
    expect(edits()).toEqual([["add_track", { name: "Piano", preset: piano.name, ...grand }]]);
    expect(store.project.tracks).toHaveLength(0);
    expect(store.undoState().canUndo).toBe(false);
  });

  it("keeps the exact preset name and ignores unrelated drum assignments", async () => {
    const name = "Drums ♫ 12";
    const view = await openProject({ presets: [{ ...piano, name }, kit], tracks: [drumTrack] });
    add(view);
    await waitFor(() => expect(store.project.tracks).toHaveLength(2));
    expect(edits()).toEqual([["add_track", { name: "Drums ♫", preset: name, ...grand }]]);
  });

  it.each([
    ["Lumen_1", "clap_Lumen_1"],
    ["Keys ♫", "clap_Keys_"],
  ])("keeps the CLAP preset name %s separate from its instrument identifier", async (name, instrumentName) => {
    const preset = { ...piano, name, source: "clap", plugin: "fixture.keys", program: null };
    const view = await openProject({ presets: [preset] });
    expect(view.row.querySelector(".preset-list-item-name")?.textContent).toBe(name);
    add(view);
    await waitFor(() => expect(store.project.tracks).toHaveLength(1));
    expect(edits()).toEqual([["add_track", {
      name, preset: name, instrumentCategory: "synth", instrumentName,
    }]]);
  });

  it("allows a preset edit while playback prepares in the same document", async () => {
    const view = await openProject({});
    invokeMock.mockResolvedValueOnce(TRANSPORT_STOPPED());
    const playing = store.play();
    expect(store.loading()).toBe(true);
    add(view);
    await playing;
    expect(edits()).toEqual([["add_track", { name: "Piano", preset: piano.name, ...grand }]]);
  });

  it("refuses a preset edit during document replacement", async () => {
    const view = await openProject({});
    invokeMock.mockResolvedValueOnce(makeSnapshot());
    const replacing = store.initProject();
    add(view);
    await replacing;
    expect(edits()).toEqual([]);
  });

  it("skips cyclic preset inheritance", async () => {
    const view = await openProject({ presets: [child, { ...child, name: "Parent", extends: child.name }] });
    add(view);
    expect(edits()).toEqual([]);
  });
});

it("keeps the zero tile on the drum bank before and after selecting it", async () => {
  const { container } = await openProject({ tracks: [drumTrack], presets: [{ ...piano, program: 1 }] });
  selectPreset(container, piano.name);
  const zero = () => container.querySelector(".preset-program-btn")!;
  const label = zero().textContent;
  expect(label).toContain("Standard drum kit");
  expect(zero()).not.toHaveClass("active");
  invokeMock.mockResolvedValueOnce(makeSnapshot({ tracks: [drumTrack] }));
  fireEvent.click(zero());
  await waitFor(() => expect(zero()).toHaveClass("active"));
  expect(invokeMock).toHaveBeenCalledWith("set_preset_program", { name: piano.name, program: 0 });
  expect(zero().textContent).toBe(label);
  expect(container.querySelector(".preset-workspace .preset-detail-value")).toHaveTextContent("Standard drum kit");
});

it("ignores a preset removed during a drag", async () => {
  const view = await openProject({});
  view.start();
  expect(store.applyExternalSnapshot({ ...makeSnapshot({ presets: [] }), revision: 1 })).toBe(true);
  view.drop();
  expect(edits()).toEqual([]);
});

it("ignores a drop after another document opens with the same preset name", async () => {
  const view = await openProject({});
  view.start();
  await store.initProject();
  view.drop();
  expect(edits()).toEqual([]);
});
